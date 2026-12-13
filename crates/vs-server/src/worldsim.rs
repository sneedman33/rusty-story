//! Background world simulation: random block ticks, gravity, fluids, crops,
//! saplings, fire, snow/ice and farmland moisture.
//!
//! The official client remains authoritative for its own movement and block
//! breaking, but every environmental change is applied server-side so it
//! survives reconnects and is visible to other players. Simulation work is
//! limited to chunks around online players and to blocks explicitly queued by
//! a block edit, so an idle server costs almost nothing.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use prost::Message;
use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::blocks::effective_block_id;
use crate::packets;
use crate::persistence::SavedFarmland;
use crate::session::ServerState;
use crate::treeattr::{self, Attr, Tree};
use crate::world::Position;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TickKind {
    Fluid,
    Falling,
    Support,
    Fire,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RoomInfo {
    pub exit_count: i32,
    pub skylight_count: i32,
    pub non_skylight_count: i32,
    pub cooling_wall_count: i32,
    pub non_cooling_wall_count: i32,
    pub is_small_room: bool,
    pub fully_loaded: bool,
    /// `Room.Location` (inclusive absolute block bounds).
    pub min: (i32, i32, i32),
    pub max: (i32, i32, i32),
}

impl RoomInfo {
    /// `Cuboidi.SizeX/Y/Z` (`Max - Min`, not inclusive).
    pub fn location_size(&self) -> (i32, i32, i32) {
        (
            self.max.0 - self.min.0,
            self.max.1 - self.min.1,
            self.max.2 - self.min.2,
        )
    }
}

fn add_room_wall_retention(
    state: &ServerState,
    pos: (i32, i32, i32),
    block: Option<&vs_proto::BlockType>,
    face: usize,
    cooling: &mut i32,
    non_cooling: &mut i32,
) {
    let retention = heat_retention(state, pos, block, face);
    if retention < 0 {
        *cooling -= retention;
    } else {
        *non_cooling += retention;
    }
}

fn block_material_retention(block: Option<&vs_proto::BlockType>) -> i32 {
    match block.and_then(|block| block.block_material).unwrap_or(0) {
        // EnumBlockMaterial.Soil, Stone, Ore, Ceramic
        1 | 6 | 7 | 15 => -1,
        _ => 1,
    }
}

/// Port the server-relevant `Block.GetRetention(..., Heat)` overrides.
fn heat_retention(
    state: &ServerState,
    pos: (i32, i32, i32),
    block: Option<&vs_proto::BlockType>,
    face: usize,
) -> i32 {
    let Some(block) = block else {
        return 1;
    };
    let class = block.blockclass.as_deref().unwrap_or("");
    let code = block.code.as_deref().unwrap_or("");
    if let Some(cover_id) = state.world.cover_at(pos) {
        if let Some(cover) = state
            .assets
            .as_deref()
            .and_then(|assets| assets.block(cover_id))
        {
            // BlockBehaviorCoverable.GetRetention: stone/ore/soil/ceramic
            // covers are cooling walls, all other cover materials are
            // ordinary walls.
            return match cover.block_material.unwrap_or(0) {
                1 | 6 | 7 | 14 => -1,
                _ => 1,
            };
        }
    }
    if class == "BlockFarmland" {
        return if face == 4 { 0 } else { 3 };
    }
    if class == "BlockGlassPane" {
        let orientation = block
            .variant
            .iter()
            .find(|part| part.code.as_deref() == Some("type"))
            .and_then(|part| part.value.as_deref())
            .unwrap_or("");
        let solid = match orientation {
            "ns" => face == 0 || face == 2,
            "ew" => face == 1 || face == 3,
            _ => false,
        };
        return i32::from(solid);
    }
    if class == "BlockMicroBlock" || class == "BlockChisel" {
        if let Some(micro) = state.world.microblock_at(pos) {
            let almost = micro.side_almost_solid.unwrap_or(0);
            let side = 1u8 << face;
            let opposite = 1u8 << (face ^ 1);
            if micro.volume_rel() >= 0.999
                || (micro.volume_rel() >= 0.5 && (almost & side != 0 || almost & opposite != 0))
            {
                let material_id = micro
                    .cuboids
                    .first()
                    .map(|packed| {
                        let material = ((packed >> 24) & 0xFF) as usize;
                        micro.materials.get(material).copied()
                    })
                    .flatten();
                let material_block = material_id
                    .and_then(|id| state.assets.as_deref().and_then(|assets| assets.block(id)));
                return block_material_retention(material_block.or(Some(block)));
            }
        }
        return 0;
    }
    if class == "BlockTrapdoor" || code.starts_with("trapdoor-") {
        if code.split('-').any(|part| part == "opened")
            || state
                .world
                .trapdoor_state(pos)
                .is_some_and(|trapdoor| trapdoor.opened)
        {
            return 3;
        }
        let airtight = block
            .attributes
            .as_deref()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            .and_then(|value| value.get("airtight").and_then(|value| value.as_bool()))
            .unwrap_or(true);
        return if airtight {
            block_material_retention(Some(block))
        } else {
            0
        };
    }
    if class.contains("Door") || code.starts_with("door-") {
        if let Some((base, _)) = crate::blocks::door_base(state, pos) {
            if state
                .world
                .door_state(base)
                .map(|door| door.opened)
                .unwrap_or(false)
            {
                return 3;
            }
        }
        return block_material_retention(Some(block));
    }
    block_material_retention(Some(block))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TickKey {
    pos: (i32, i32, i32),
    kind: TickKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Scheduled {
    due: u64,
    seq: u64,
    key: TickKey,
}

impl Ord for Scheduled {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.due, self.seq).cmp(&(other.due, other.seq))
    }
}

impl PartialOrd for Scheduled {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Default)]
struct TickQueue {
    heap: BinaryHeap<Reverse<Scheduled>>,
    pending: HashSet<TickKey>,
}

#[derive(Clone)]
struct LiquidSim {
    block_id: i32,
    replaceable: i32,
    code: String,
    liquid_code: String,
    family_code: String,
    flow: String,
    /// Variant used by carver rivulets (`water`/`rapidwater`).
    variant_type: Option<String>,
    carver: bool,
    level: i32,
    flow_rate: f32,
    spread_delay_ms: u64,
    collides_with: Option<String>,
    source_replacement: Option<String>,
    flowing_replacement: Option<String>,
    multiply_spread: bool,
}

#[derive(Clone)]
struct BlockSimData {
    replaceable: i32,
    barrier: [f32; 6],
    liquid: Option<LiquidSim>,
}

impl BlockSimData {
    fn air() -> Self {
        Self {
            replaceable: 9999,
            barrier: [0.0; 6],
            liquid: None,
        }
    }
}

#[derive(Clone)]
struct CalendarConfig {
    days_per_month: f64,
    hours_per_day: f64,
    growth_rate_mul: f64,
    fertility_recovery_speed: f32,
    allow_underground_farming: bool,
    process_crops: bool,
    allow_crop_death: bool,
    sea_level: i32,
}

impl Default for CalendarConfig {
    fn default() -> Self {
        Self {
            days_per_month: 9.0,
            hours_per_day: 24.0,
            growth_rate_mul: 1.0,
            fertility_recovery_speed: 0.25,
            allow_underground_farming: false,
            process_crops: true,
            allow_crop_death: true,
            sea_level: 110,
        }
    }
}

#[derive(Clone)]
struct PumpkinVineState {
    total_hours_next_stage: f64,
    can_bloom: bool,
    pumpkin_hours: [f64; 4],
    pumpkin_growth_tries: i32,
    parent: (i32, i32, i32),
    preferred_dir: usize,
    internal_stage: i32,
    last_tick: Option<std::time::Instant>,
}

#[derive(Clone)]
struct DeadCropState {
    crop_block_id: i32,
    death_reason: i32,
}

struct FarmlandState {
    nutrients: [f32; 3],
    slow_release: [f32; 3],
    original_fertility: [i32; 3],
    moisture: f32,
    last_water_distance: f32,
    last_water_searched_hours: f64,
    last_moisture_days: f64,
    total_hours_last_update: f64,
    total_hours_next_stage: f64,
    ripe_cold_damaged: bool,
    unripe_cold_damaged: bool,
    unripe_heat_damaged: bool,
    damage_accum: [f32; 5],
    roomness: i32,
    last_roomness_check_hours: f64,
    perma_boosts: HashSet<String>,
    fertilizer_overlay: HashMap<String, f32>,
    /// `cropAttrs.vineGrowthQuantity` for PumpkinCropBehavior.
    vine_growth_quantity: f32,
    last_tick: Option<std::time::Instant>,
}

struct CaveInLayer {
    due: u64,
    positions: Vec<(i32, i32, i32)>,
    start: (i32, i32, i32),
    y: i32,
}

pub struct WorldSim {
    queue: Mutex<TickQueue>,
    cave_in_layers: Mutex<Vec<CaveInLayer>>,
    current_tick: AtomicU64,
    next_seq: AtomicU64,
    random_state: AtomicU64,
    /// Number of active chunks visited during the last random-tick pass.
    pub last_chunk_count: AtomicU64,
    last_game_seconds: std::sync::atomic::AtomicI64,
    /// Blocks with `transientProps` (lit torches, oil lamps) and their
    /// absolute game-time deadline plus the code to convert into.
    transient_due: Mutex<HashMap<(i32, i32, i32), (i64, String)>>,
    /// Cached immutable fluid/barrier data by block id.
    block_data: Mutex<HashMap<i32, Arc<BlockSimData>>>,
    /// Farmland block-entity state keyed by position.
    farmland: Mutex<HashMap<(i32, i32, i32), FarmlandState>>,
    /// Farmland positions discovered from edited/official chunks.
    farmland_positions: Mutex<HashSet<(i32, i32, i32)>>,
    /// Chunks already scanned for farmland block entities.
    scanned_chunks: Mutex<HashSet<(i32, i32, i32)>>,
    /// Dead-crop block-entity data (the crop block and stress reason).
    dead_crops: Mutex<HashMap<(i32, i32, i32), DeadCropState>>,
    /// Pumpkin vine block entities and growth timers.
    pumpkins: Mutex<HashMap<(i32, i32, i32), PumpkinVineState>>,
    /// Calendar and farming world-config values read once from the save.
    calendar: OnceLock<CalendarConfig>,
    /// `RoomRegistry` cache: detected rooms by the chunk of their start
    /// position.
    rooms: Mutex<rustc_hash::FxHashMap<(i32, i32, i32), Vec<CachedRoom>>>,
}

/// Room search radius around the start block (`RoomRegistry` uses 14).
const ROOM_RADIUS: i32 = 14;
const ROOM_SPAN: usize = (2 * ROOM_RADIUS + 1) as usize;
/// Upper bound on how long a cached room is trusted. Every block, cover,
/// microblock and fluid edit invalidates rooms in its chunk column directly;
/// this only bounds the effect of a change made through some other path.
const ROOM_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(10);
const ROOMS_PER_CHUNK: usize = 32;

/// A detected room plus the cells it contains (vanilla `Room.PosInRoom`).
struct CachedRoom {
    info: RoomInfo,
    base: (i32, i32, i32),
    cells: Box<[u64]>,
    edit_seq: u64,
    created: std::time::Instant,
}

impl CachedRoom {
    fn cell_index(base: (i32, i32, i32), pos: (i32, i32, i32)) -> Option<usize> {
        let (dx, dy, dz) = (pos.0 - base.0, pos.1 - base.1, pos.2 - base.2);
        let span = ROOM_SPAN as i32;
        if !(0..span).contains(&dx) || !(0..span).contains(&dy) || !(0..span).contains(&dz) {
            return None;
        }
        Some(((dx * span + dy) * span + dz) as usize)
    }

    /// `Room.Contains`.
    fn contains(&self, pos: (i32, i32, i32)) -> bool {
        Self::cell_index(self.base, pos)
            .is_some_and(|index| self.cells[index / 64] & (1u64 << (index % 64)) != 0)
    }

    fn fresh(&self, world: &crate::world::World) -> bool {
        if self.created.elapsed() > ROOM_CACHE_TTL {
            return false;
        }
        // Walls one block outside the room bounds count too.
        let min = (
            (self.info.min.0 - 1).div_euclid(32),
            (self.info.min.2 - 1).div_euclid(32),
        );
        let max = (
            (self.info.max.0 + 1).div_euclid(32),
            (self.info.max.2 + 1).div_euclid(32),
        );
        world.columns_unchanged_since(min, max, self.edit_seq)
    }
}

impl Default for WorldSim {
    fn default() -> Self {
        Self::new()
    }
}

impl WorldSim {
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(TickQueue::default()),
            cave_in_layers: Mutex::new(Vec::new()),
            current_tick: AtomicU64::new(0),
            next_seq: AtomicU64::new(1),
            random_state: AtomicU64::new(0x9e37_79b9_7f4a_7c15),
            last_chunk_count: AtomicU64::new(0),
            last_game_seconds: std::sync::atomic::AtomicI64::new(0),
            transient_due: Mutex::new(HashMap::new()),
            block_data: Mutex::new(HashMap::new()),
            farmland: Mutex::new(HashMap::new()),
            farmland_positions: Mutex::new(HashSet::new()),
            scanned_chunks: Mutex::new(HashSet::new()),
            dead_crops: Mutex::new(HashMap::new()),
            pumpkins: Mutex::new(HashMap::new()),
            calendar: OnceLock::new(),
            rooms: Mutex::new(rustc_hash::FxHashMap::default()),
        }
    }

    fn calendar(&self, state: &ServerState) -> &CalendarConfig {
        self.calendar.get_or_init(|| {
            let mut config = CalendarConfig::default();
            let Some(official) = state.world.official() else {
                return config;
            };
            config.hours_per_day = official.info().hours_per_day.max(1.0) as f64;
            let Ok((tree, _)) = treeattr::decode(official.world_config()) else {
                return config;
            };
            if let Some(value) = tree_i32(&tree, "daysPerMonth") {
                if value > 0 {
                    config.days_per_month = value as f64;
                }
            }
            if let Some(value) = tree_f64(&tree, "cropGrowthRateMul") {
                if value > 0.0 {
                    config.growth_rate_mul = value;
                }
            }
            if let Some(value) = tree_f32(&tree, "fertilityRecoverySpeed") {
                if value >= 0.0 {
                    config.fertility_recovery_speed = value;
                }
            }
            config.allow_underground_farming =
                tree_bool(&tree, "allowUndergroundFarming").unwrap_or(false);
            config.process_crops = tree_bool(&tree, "processCrops").unwrap_or(true);
            config.allow_crop_death = tree_bool(&tree, "allowCropDeath").unwrap_or(true);
            if let Some(value) = tree_i32(&tree, "seaLevel") {
                config.sea_level = value;
            }
            config
        })
    }

    fn next_rand(&self) -> u64 {
        let mut value = self.random_state.load(Ordering::Relaxed);
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.random_state.store(value, Ordering::Relaxed);
        value
    }

    fn rand_f64(&self) -> f64 {
        (self.next_rand() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    pub fn schedule(&self, pos: (i32, i32, i32), kind: TickKind, delay_ticks: u64) {
        let due = self.current_tick.load(Ordering::Relaxed) + delay_ticks.max(1);
        let key = TickKey { pos, kind };
        let mut queue = self.queue.lock().expect("worldsim queue lock");
        if !queue.pending.insert(key) {
            return;
        }
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        queue.heap.push(Reverse(Scheduled { due, seq, key }));
    }

    /// Vanilla `BlockEntityFarmland.OnCropBlockBroken`: clear damage flags and
    /// accumulators when a crop block is broken normally.
    pub fn on_crop_removed(&self, farmland_pos: (i32, i32, i32)) {
        let mut farmland = self.farmland.lock().expect("farmland lock");
        if let Some(entry) = farmland.get_mut(&farmland_pos) {
            entry.damage_accum = [0.0; 5];
            entry.ripe_cold_damaged = false;
            entry.unripe_cold_damaged = false;
            entry.unripe_heat_damaged = false;
        }
    }

    pub fn on_crop_planted(
        &self,
        state: &ServerState,
        farmland_pos: (i32, i32, i32),
        crop_pos: (i32, i32, i32),
    ) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        self.farmland_tick(state, assets, farmland_pos);
        let Some(crop) = assets.block(effective_block_id(state, crop_pos)) else {
            return;
        };
        if crop_properties(crop).is_none() {
            return;
        }
        let now_hours = state.world.total_seconds() as f64 / 3600.0;
        let calendar = self.calendar(state).clone();
        self.dead_crops
            .lock()
            .expect("dead crops lock")
            .remove(&crop_pos);
        let pumpkin_quantity = crop
            .code
            .as_deref()
            .is_some_and(|code| code.starts_with("crop-pumpkin-"))
            .then(|| {
                let a = self.rand_f64() as f32;
                let b = self.rand_f64() as f32;
                2.0 + a * b * 3.0
            });
        let mut farmland = self.farmland.lock().expect("farmland lock");
        if let Some(entry) = farmland.get_mut(&farmland_pos) {
            if let Some(quantity) = pumpkin_quantity {
                entry.vine_growth_quantity = quantity;
            }
            entry.total_hours_next_stage = now_hours
                + crop_hours_for_next_stage(assets, crop, entry, self.rand_f64(), &calendar);
            entry.damage_accum = [0.0; 5];
            entry.ripe_cold_damaged = false;
            entry.unripe_cold_damaged = false;
            entry.unripe_heat_damaged = false;
        }
    }

    /// Vanilla `BlockEntityFarmland.ConsumeOnePortion`: an animal eats the
    /// crop and leaves a DeadCrop block entity with `deathReason = Eaten`.
    pub fn consume_crop_portion(&self, state: &ServerState, crop_pos: (i32, i32, i32)) -> bool {
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        let Some(crop) = assets.block(effective_block_id(state, crop_pos)) else {
            return false;
        };
        if crop.blockclass.as_deref() != Some("BlockCrop") {
            return false;
        }
        let Some(dead) = assets
            .block_by_code("deadcrop")
            .and_then(|block| block.block_id)
        else {
            return false;
        };
        self.dead_crops.lock().expect("dead crops lock").insert(
            crop_pos,
            DeadCropState {
                crop_block_id: crop.block_id.unwrap_or(0),
                death_reason: 3,
            },
        );
        self.set_block(state, crop_pos, dead);
        if let Some(entity) = self.dead_crop_block_entity(state, crop_pos) {
            state
                .world
                .broadcast(&packets::block_entities(vec![entity]), None);
        }
        true
    }

    /// Vanilla `BlockEntitySoilNutrition.WaterFarmland` used by watering cans
    /// and water splashes. Immediate horizontal neighbours receive one third
    /// of the amount and do not propagate further.
    pub fn water_farmland(&self, state: &ServerState, pos: (i32, i32, i32), dt: f32) {
        if dt <= 0.0 {
            return;
        }
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        if assets
            .block(effective_block_id(state, pos))
            .and_then(|block| block.blockclass.as_deref())
            != Some("BlockFarmland")
        {
            return;
        }
        self.initialize_farmland(state, assets, pos);
        let calendar = self.calendar(state).clone();
        self.water_farmland_inner(state, assets, pos, dt, &calendar);
        for (_, dx, dz, _) in HORIZONTALS {
            let neighbor = (pos.0 + dx, pos.1, pos.2 + dz);
            if assets
                .block(effective_block_id(state, neighbor))
                .and_then(|block| block.blockclass.as_deref())
                == Some("BlockFarmland")
            {
                self.initialize_farmland(state, assets, neighbor);
                self.water_farmland_inner(state, assets, neighbor, dt / 3.0, &calendar);
            }
        }
    }

    fn water_farmland_inner(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        dt: f32,
        calendar: &CalendarConfig,
    ) {
        let now_hours = state.world.total_seconds() as f64 / 3600.0;
        let now_days = now_hours / calendar.hours_per_day.max(1.0);
        let sky_exposed = farmland_sky_exposed(
            state,
            pos,
            assets
                .block(effective_block_id(state, (pos.0, pos.1 + 1, pos.2)))
                .and_then(|block| block.blockclass.as_deref())
                == Some("BlockCrop"),
        );
        let (before, after) = {
            let mut farmland = self.farmland.lock().expect("farmland lock");
            let Some(entry) = farmland.get_mut(&pos) else {
                return;
            };
            let before = entry.moisture;
            entry.moisture = (entry.moisture + dt / 2.0).min(1.0);
            update_farmland_moisture(
                state,
                pos,
                entry,
                now_days,
                entry.last_water_distance,
                sky_exposed,
                calendar,
                state.world.total_seconds(),
            );
            (before, entry.moisture)
        };
        {
            let farmland = self.farmland.lock().expect("farmland lock");
            if let Some(entry) = farmland.get(&pos) {
                update_farmland_block(state, assets, pos, entry);
            }
        }
        if after - before > 0.05 {
            if let Some(entity) = self.farmland_block_entity(state, pos) {
                let frame: Arc<[u8]> = packets::frame(
                    &packets::block_entities(vec![entity]),
                    state.config.compress_packets(),
                )
                .into();
                state.world.broadcast_around(center(pos), 64.0, frame, None);
            }
        }
    }

    /// Vanilla BlockEntityFarmland.GetDrops multiplier for crop damage.
    pub fn crop_drop_multiplier(&self, state: &ServerState, crop_pos: (i32, i32, i32)) -> f32 {
        if !state.config.harsh_winters {
            return 1.0;
        }
        let below = (crop_pos.0, crop_pos.1 - 1, crop_pos.2);
        let farmland = self.farmland.lock().expect("farmland lock");
        let Some(entry) = farmland.get(&below) else {
            return 1.0;
        };
        if !entry.ripe_cold_damaged && !entry.unripe_cold_damaged && !entry.unripe_heat_damaged {
            return 1.0;
        }
        let Some(assets) = state.assets.as_deref() else {
            return 1.0;
        };
        let Some(props) = assets
            .block(effective_block_id(state, crop_pos))
            .and_then(crop_properties)
        else {
            return 1.0;
        };
        let mut mul = 1.0;
        if entry.ripe_cold_damaged {
            mul = props.cold_damage_ripe_mul;
        }
        if entry.unripe_heat_damaged || entry.unripe_cold_damaged {
            mul = props.damage_growth_stunt_mul;
        }
        mul
    }

    /// Crop drops for a dead-crop block entity. Returns `None` when the
    /// block has no `DeadCrop` block entity (vanilla then drops nothing).
    pub(crate) fn dead_crop_drops(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
    ) -> Option<(Vec<proto::ItemStack>, f32)> {
        let dead = self
            .dead_crops
            .lock()
            .expect("dead crops lock")
            .get(&pos)
            .cloned()?;
        let assets = state.assets.as_deref()?;
        let mut drops = crate::session::block_drop_stacks(state, dead.crop_block_id);
        let seed_present = drops.iter().any(|stack| {
            stack.item_class == Some(1)
                && assets
                    .item(stack.item_id.unwrap_or(0))
                    .and_then(|item| item.item_class.as_deref())
                    == Some("ItemPlantableSeed")
        });
        if !seed_present {
            if let Some(seed) = assets.block(dead.crop_block_id).and_then(|block| {
                block.drops.iter().find_map(|drop| {
                    let data = drop.dropped_stack.as_deref()?;
                    let mut reader = crate::binary::BinaryReader::new(data);
                    let stack = reader.item_stack().ok()?;
                    (stack.item_class == Some(1)
                        && assets
                            .item(stack.item_id.unwrap_or(0))
                            .and_then(|item| item.item_class.as_deref())
                            == Some("ItemPlantableSeed"))
                    .then_some(stack)
                })
            }) {
                drops.push(seed);
            }
        }
        let mut mul = 1.0;
        if state.config.harsh_winters {
            let props = assets.block(dead.crop_block_id).and_then(crop_properties);
            if let Some(props) = props {
                mul = if dead.death_reason == 3 {
                    0.0
                } else {
                    props
                        .cold_damage_ripe_mul
                        .max(props.damage_growth_stunt_mul)
                };
            }
        }
        Some((drops, mul))
    }

    /// Apply vanilla fertilizer item properties to a farmland block.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_fertilizer(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        n: f32,
        p: f32,
        k: f32,
        perma_boost: Option<(String, i32, i32, i32)>,
        texture_code: Option<String>,
    ) -> bool {
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        if assets
            .block(effective_block_id(state, pos))
            .and_then(|block| block.blockclass.as_deref())
            != Some("BlockFarmland")
        {
            return false;
        }
        self.farmland_tick(state, assets, pos);
        let now_hours = state.world.total_seconds() as f64 / 3600.0;
        let now = std::time::Instant::now();
        let mut farmland = self.farmland.lock().expect("farmland lock");
        let entry = farmland.entry(pos).or_insert_with(|| FarmlandState {
            nutrients: [25.0; 3],
            slow_release: [0.0; 3],
            original_fertility: [25; 3],
            moisture: 0.0,
            last_water_distance: 99.0,
            last_water_searched_hours: now_hours,
            last_moisture_days: now_hours / 24.0,
            total_hours_last_update: now_hours,
            total_hours_next_stage: 0.0,
            ripe_cold_damaged: false,
            unripe_cold_damaged: false,
            unripe_heat_damaged: false,
            damage_accum: [0.0; 5],
            roomness: 0,
            last_roomness_check_hours: 0.0,
            perma_boosts: HashSet::new(),
            fertilizer_overlay: HashMap::new(),
            vine_growth_quantity: 0.0,
            last_tick: Some(now),
        });
        let n_add = n.min((150.0 - entry.slow_release[0]).max(0.0));
        let p_add = p.min((150.0 - entry.slow_release[1]).max(0.0));
        let k_add = k.min((150.0 - entry.slow_release[2]).max(0.0));
        entry.slow_release[0] += n_add;
        entry.slow_release[1] += p_add;
        entry.slow_release[2] += k_add;
        if let Some((code, pn, pp, pk)) = perma_boost {
            if entry.perma_boosts.insert(code) {
                entry.original_fertility[0] += pn;
                entry.original_fertility[1] += pp;
                entry.original_fertility[2] += pk;
            }
        }
        if let Some(code) = texture_code {
            let strength = n_add.max(p_add).max(k_add);
            *entry.fertilizer_overlay.entry(code).or_insert(0.0) += strength;
        }
        update_farmland_block(state, assets, pos, entry);
        true
    }

    /// Create/refresh state from an official-save `Farmland` block entity.
    pub fn adopt_official_farmland(&self, state: &ServerState, pos: (i32, i32, i32)) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        if assets
            .block(effective_block_id(state, pos))
            .and_then(|block| block.blockclass.as_deref())
            == Some("BlockFarmland")
        {
            self.farmland_positions
                .lock()
                .expect("farmland positions lock")
                .insert(pos);
            self.farmland_tick(state, assets, pos);
        }
    }

    pub fn pumpkin_vine_block_entity(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
    ) -> Option<proto::BlockEntity> {
        let pumpkin = self
            .pumpkins
            .lock()
            .expect("pumpkin lock")
            .get(&pos)
            .cloned()?;
        let assets = state.assets.as_deref()?;
        let code = effective_code(state, assets, pos);
        if !code.starts_with("pumpkin-vine") {
            return None;
        }
        let mut tree = vec![
            ("posx".to_string(), Attr::Int(pos.0)),
            ("posy".to_string(), Attr::Int(pos.1)),
            ("posz".to_string(), Attr::Int(pos.2)),
            ("blockCode".to_string(), Attr::Str(code)),
            (
                "totalHoursForNextStage".to_string(),
                Attr::Double(pumpkin.total_hours_next_stage),
            ),
            (
                "canBloom".to_string(),
                Attr::Int(i32::from(pumpkin.can_bloom)),
            ),
            ("north".to_string(), Attr::Double(pumpkin.pumpkin_hours[0])),
            ("east".to_string(), Attr::Double(pumpkin.pumpkin_hours[1])),
            ("south".to_string(), Attr::Double(pumpkin.pumpkin_hours[2])),
            ("west".to_string(), Attr::Double(pumpkin.pumpkin_hours[3])),
            (
                "pumpkinGrowthTries".to_string(),
                Attr::Int(pumpkin.pumpkin_growth_tries),
            ),
            ("parentPlantPosX".to_string(), Attr::Int(pumpkin.parent.0)),
            ("parentPlantPosY".to_string(), Attr::Int(pumpkin.parent.1)),
            ("parentPlantPosZ".to_string(), Attr::Int(pumpkin.parent.2)),
            (
                "preferredGrowthDir".to_string(),
                Attr::Int(pumpkin.preferred_dir as i32),
            ),
            (
                "internalStage".to_string(),
                Attr::Int(pumpkin.internal_stage),
            ),
        ];
        tree.sort_by(|a, b| a.0.cmp(&b.0));
        Some(proto::BlockEntity {
            classname: Some("PumpkinVine".to_string()),
            pos_x: Some(pos.0),
            pos_y: Some(pos.1),
            pos_z: Some(pos.2),
            data: Some(treeattr::encode(&tree)),
        })
    }

    pub fn pumpkin_vine_block_entities(&self, state: &ServerState) -> Vec<proto::BlockEntity> {
        let positions: Vec<(i32, i32, i32)> = self
            .pumpkins
            .lock()
            .expect("pumpkin lock")
            .keys()
            .copied()
            .collect();
        positions
            .into_iter()
            .filter_map(|pos| self.pumpkin_vine_block_entity(state, pos))
            .collect()
    }

    pub fn pumpkin_vine_block_entities_in_chunks(
        &self,
        state: &ServerState,
        chunks: &HashSet<(i32, i32, i32)>,
    ) -> Vec<proto::BlockEntity> {
        let positions: Vec<(i32, i32, i32)> = self
            .pumpkins
            .lock()
            .expect("pumpkin lock")
            .keys()
            .copied()
            .filter(|pos| {
                chunks.contains(&(
                    pos.0.div_euclid(32),
                    pos.1.div_euclid(32),
                    pos.2.div_euclid(32),
                ))
            })
            .collect();
        positions
            .into_iter()
            .filter_map(|pos| self.pumpkin_vine_block_entity(state, pos))
            .collect()
    }

    pub fn pumpkin_vine_snapshot(
        &self,
    ) -> Vec<(
        i32,
        i32,
        i32,
        f64,
        bool,
        [f64; 4],
        i32,
        i32,
        i32,
        i32,
        i32,
        i32,
    )> {
        self.pumpkins
            .lock()
            .expect("pumpkin lock")
            .iter()
            .map(|(pos, pumpkin)| {
                (
                    pos.0,
                    pos.1,
                    pos.2,
                    pumpkin.total_hours_next_stage,
                    pumpkin.can_bloom,
                    pumpkin.pumpkin_hours,
                    pumpkin.pumpkin_growth_tries,
                    pumpkin.parent.0,
                    pumpkin.parent.1,
                    pumpkin.parent.2,
                    pumpkin.preferred_dir as i32,
                    pumpkin.internal_stage,
                )
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn restore_pumpkin_vines(
        &self,
        saved: &[(
            i32,
            i32,
            i32,
            f64,
            bool,
            [f64; 4],
            i32,
            i32,
            i32,
            i32,
            i32,
            i32,
        )],
    ) {
        let mut pumpkins = self.pumpkins.lock().expect("pumpkin lock");
        for (
            x,
            y,
            z,
            total_hours_next_stage,
            can_bloom,
            pumpkin_hours,
            pumpkin_growth_tries,
            parent_x,
            parent_y,
            parent_z,
            preferred_dir,
            internal_stage,
        ) in saved
        {
            pumpkins.insert(
                (*x, *y, *z),
                PumpkinVineState {
                    total_hours_next_stage: *total_hours_next_stage,
                    can_bloom: *can_bloom,
                    pumpkin_hours: *pumpkin_hours,
                    pumpkin_growth_tries: *pumpkin_growth_tries,
                    parent: (*parent_x, *parent_y, *parent_z),
                    preferred_dir: (*preferred_dir).clamp(0, 3) as usize,
                    internal_stage: *internal_stage,
                    last_tick: None,
                },
            );
        }
    }

    pub fn dead_crop_block_entity(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
    ) -> Option<proto::BlockEntity> {
        let dead = self
            .dead_crops
            .lock()
            .expect("dead crops lock")
            .get(&pos)
            .cloned()?;
        let crop = proto::ItemStack {
            item_class: Some(0),
            item_id: Some(dead.crop_block_id),
            stack_size: Some(1),
            attributes: None,
        };
        let inventory = vec![
            ("qslots".to_string(), Attr::Int(1)),
            (
                "slots".to_string(),
                Attr::Tree(vec![(
                    "0".to_string(),
                    Attr::ItemStack(Some(treeattr::ItemStackAttr::from_proto(&crop))),
                )]),
            ),
        ];
        let mut tree = vec![
            ("posx".to_string(), Attr::Int(pos.0)),
            ("posy".to_string(), Attr::Int(pos.1)),
            ("posz".to_string(), Attr::Int(pos.2)),
            ("blockCode".to_string(), Attr::Str("deadcrop".to_string())),
            ("deathReason".to_string(), Attr::Int(dead.death_reason)),
            ("inventory".to_string(), Attr::Tree(inventory)),
        ];
        tree.sort_by(|a, b| a.0.cmp(&b.0));
        let _ = state;
        Some(proto::BlockEntity {
            classname: Some("DeadCrop".to_string()),
            pos_x: Some(pos.0),
            pos_y: Some(pos.1),
            pos_z: Some(pos.2),
            data: Some(treeattr::encode(&tree)),
        })
    }

    pub fn dead_crop_block_entities(&self, state: &ServerState) -> Vec<proto::BlockEntity> {
        let positions: Vec<(i32, i32, i32)> = self
            .dead_crops
            .lock()
            .expect("dead crops lock")
            .keys()
            .copied()
            .collect();
        positions
            .into_iter()
            .filter_map(|pos| self.dead_crop_block_entity(state, pos))
            .collect()
    }

    pub fn dead_crop_block_entities_in_chunks(
        &self,
        state: &ServerState,
        chunks: &HashSet<(i32, i32, i32)>,
    ) -> Vec<proto::BlockEntity> {
        let positions: Vec<(i32, i32, i32)> = self
            .dead_crops
            .lock()
            .expect("dead crops lock")
            .keys()
            .copied()
            .filter(|pos| {
                chunks.contains(&(
                    pos.0.div_euclid(32),
                    pos.1.div_euclid(32),
                    pos.2.div_euclid(32),
                ))
            })
            .collect();
        positions
            .into_iter()
            .filter_map(|pos| self.dead_crop_block_entity(state, pos))
            .collect()
    }

    pub fn dead_crop_snapshot(&self) -> Vec<(i32, i32, i32, i32, i32)> {
        self.dead_crops
            .lock()
            .expect("dead crops lock")
            .iter()
            .map(|(pos, dead)| (pos.0, pos.1, pos.2, dead.crop_block_id, dead.death_reason))
            .collect()
    }

    pub fn restore_dead_crops(&self, saved: &[(i32, i32, i32, i32, i32)]) {
        let mut dead_crops = self.dead_crops.lock().expect("dead crops lock");
        for (x, y, z, crop_block_id, death_reason) in saved {
            dead_crops.insert(
                (*x, *y, *z),
                DeadCropState {
                    crop_block_id: *crop_block_id,
                    death_reason: *death_reason,
                },
            );
        }
    }

    pub fn farmland_block_entity(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
    ) -> Option<proto::BlockEntity> {
        let assets = state.assets.as_deref()?;
        let block = assets.block(effective_block_id(state, pos))?;
        if block.blockclass.as_deref() != Some("BlockFarmland") {
            return None;
        }
        let code = block.code.clone()?;
        let farmland = self.farmland.lock().expect("farmland lock");
        let entry = farmland.get(&pos)?;
        let mut tree: Tree = vec![
            ("posx".to_string(), Attr::Int(pos.0)),
            ("posy".to_string(), Attr::Int(pos.1)),
            ("posz".to_string(), Attr::Int(pos.2)),
            ("blockCode".to_string(), Attr::Str(code)),
            (
                "totalHoursForNextStage".to_string(),
                Attr::Double(entry.total_hours_next_stage),
            ),
            (
                "ripeCropExposedToFrost".to_string(),
                Attr::Bool(entry.ripe_cold_damaged),
            ),
            (
                "unripeCropExposedToFrost".to_string(),
                Attr::Bool(entry.unripe_cold_damaged),
            ),
            (
                "unripeHeatDamaged".to_string(),
                Attr::Bool(entry.unripe_heat_damaged),
            ),
            (
                "cropAttrs".to_string(),
                Attr::Tree(if entry.vine_growth_quantity > 0.0 {
                    vec![(
                        "vineGrowthQuantity".to_string(),
                        Attr::Float(entry.vine_growth_quantity),
                    )]
                } else {
                    Vec::new()
                }),
            ),
            ("n".to_string(), Attr::Float(entry.nutrients[0])),
            ("p".to_string(), Attr::Float(entry.nutrients[1])),
            ("k".to_string(), Attr::Float(entry.nutrients[2])),
            ("slowN".to_string(), Attr::Float(entry.slow_release[0])),
            ("slowP".to_string(), Attr::Float(entry.slow_release[1])),
            ("slowK".to_string(), Attr::Float(entry.slow_release[2])),
            ("moistureLevel".to_string(), Attr::Float(entry.moisture)),
            (
                "lastWaterSearchedTotalHours".to_string(),
                Attr::Double(entry.last_water_searched_hours),
            ),
            (
                "originalFertilityN".to_string(),
                Attr::Int(entry.original_fertility[0]),
            ),
            (
                "originalFertilityP".to_string(),
                Attr::Int(entry.original_fertility[1]),
            ),
            (
                "originalFertilityK".to_string(),
                Attr::Int(entry.original_fertility[2]),
            ),
            (
                "lastMoistureLevelUpdateTotalDays".to_string(),
                Attr::Double(entry.last_moisture_days),
            ),
            (
                "lastWaterDistance".to_string(),
                Attr::Float(entry.last_water_distance),
            ),
            (
                "permaBoosts".to_string(),
                Attr::StringArray(entry.perma_boosts.iter().cloned().collect()),
            ),
            (
                "fertilizerOverlayStrength".to_string(),
                Attr::Tree(
                    entry
                        .fertilizer_overlay
                        .iter()
                        .map(|(key, value)| (key.clone(), Attr::Float(*value)))
                        .collect(),
                ),
            ),
            (
                "totalHoursFertilityCheck".to_string(),
                Attr::Double(entry.total_hours_last_update),
            ),
            ("roomness".to_string(), Attr::Int(entry.roomness)),
            (
                "saltExposed".to_string(),
                Attr::Bool(entry.damage_accum[4] > 1.0),
            ),
        ];
        tree.sort_by(|a, b| a.0.cmp(&b.0));
        Some(proto::BlockEntity {
            classname: Some("Farmland".to_string()),
            pos_x: Some(pos.0),
            pos_y: Some(pos.1),
            pos_z: Some(pos.2),
            data: Some(treeattr::encode(&tree)),
        })
    }

    pub fn farmland_block_entities(&self, state: &ServerState) -> Vec<proto::BlockEntity> {
        let positions: Vec<(i32, i32, i32)> = self
            .farmland
            .lock()
            .expect("farmland lock")
            .keys()
            .copied()
            .collect();
        positions
            .into_iter()
            .filter_map(|pos| self.farmland_block_entity(state, pos))
            .collect()
    }

    pub fn farmland_block_entities_in_chunks(
        &self,
        state: &ServerState,
        chunks: &HashSet<(i32, i32, i32)>,
    ) -> Vec<proto::BlockEntity> {
        let positions: Vec<(i32, i32, i32)> = self
            .farmland
            .lock()
            .expect("farmland lock")
            .keys()
            .copied()
            .filter(|pos| {
                chunks.contains(&(
                    pos.0.div_euclid(32),
                    pos.1.div_euclid(32),
                    pos.2.div_euclid(32),
                ))
            })
            .collect();
        positions
            .into_iter()
            .filter_map(|pos| self.farmland_block_entity(state, pos))
            .collect()
    }

    /// Farmland positions within `range` blocks (POI registry stand-in for
    /// `BlockEntityFarmland : IAnimalFoodSource`).
    pub fn farmland_positions_near(
        &self,
        center: (i32, i32, i32),
        range: i32,
    ) -> Vec<(i32, i32, i32)> {
        let r2 = (range as i64) * (range as i64);
        self.farmland
            .lock()
            .expect("farmland lock")
            .keys()
            .filter(|p| {
                let dx = (p.0 - center.0) as i64;
                let dy = (p.1 - center.1) as i64;
                let dz = (p.2 - center.2) as i64;
                dx * dx + dy * dy + dz * dz <= r2
            })
            .copied()
            .collect()
    }

    pub fn farmland_snapshot(&self) -> Vec<SavedFarmland> {
        self.farmland
            .lock()
            .expect("farmland lock")
            .iter()
            .map(|(pos, state)| SavedFarmland {
                x: pos.0,
                y: pos.1,
                z: pos.2,
                nutrients: state.nutrients,
                slow_release: state.slow_release,
                original_fertility: state.original_fertility,
                moisture: state.moisture,
                last_water_distance: state.last_water_distance,
                last_water_searched_hours: state.last_water_searched_hours,
                last_moisture_days: state.last_moisture_days,
                total_hours_last_update: state.total_hours_last_update,
                total_hours_next_stage: state.total_hours_next_stage,
                ripe_cold_damaged: state.ripe_cold_damaged,
                unripe_cold_damaged: state.unripe_cold_damaged,
                unripe_heat_damaged: state.unripe_heat_damaged,
                damage_accum: state.damage_accum,
                roomness: state.roomness,
                perma_boosts: state.perma_boosts.iter().cloned().collect(),
                fertilizer_overlay: state.fertilizer_overlay.clone(),
                vine_growth_quantity: state.vine_growth_quantity,
            })
            .collect()
    }

    pub fn restore_farmland(&self, saved: &[SavedFarmland]) {
        let mut farmland = self.farmland.lock().expect("farmland lock");
        let mut positions = self
            .farmland_positions
            .lock()
            .expect("farmland positions lock");
        for entry in saved {
            let pos = (entry.x, entry.y, entry.z);
            positions.insert(pos);
            farmland.insert(
                pos,
                FarmlandState {
                    nutrients: entry.nutrients,
                    slow_release: entry.slow_release,
                    original_fertility: entry.original_fertility,
                    moisture: entry.moisture,
                    last_water_distance: entry.last_water_distance,
                    last_water_searched_hours: entry.last_water_searched_hours,
                    last_moisture_days: entry.last_moisture_days,
                    total_hours_last_update: entry.total_hours_last_update,
                    total_hours_next_stage: entry.total_hours_next_stage,
                    ripe_cold_damaged: entry.ripe_cold_damaged,
                    unripe_cold_damaged: entry.unripe_cold_damaged,
                    unripe_heat_damaged: entry.unripe_heat_damaged,
                    damage_accum: entry.damage_accum,
                    roomness: entry.roomness,
                    last_roomness_check_hours: 0.0,
                    perma_boosts: entry.perma_boosts.iter().cloned().collect(),
                    fertilizer_overlay: entry.fertilizer_overlay.clone(),
                    vine_growth_quantity: entry.vine_growth_quantity,
                    last_tick: None,
                },
            );
        }
        if !saved.is_empty() {
            tracing::info!("restored {} farmland block(s)", saved.len());
        }
    }

    /// Queue support, fluid and gravity checks after a block at `pos` changed.
    pub fn on_block_change(&self, state: &ServerState, pos: (i32, i32, i32)) {
        if self
            .dead_crops
            .lock()
            .expect("dead crops lock")
            .contains_key(&pos)
        {
            let still_dead = state
                .assets
                .as_deref()
                .and_then(|assets| assets.block(effective_block_id(state, pos)))
                .and_then(|block| block.blockclass.as_deref())
                == Some("BlockDeadCrop");
            if !still_dead {
                self.dead_crops
                    .lock()
                    .expect("dead crops lock")
                    .remove(&pos);
            }
        }
        if self
            .pumpkins
            .lock()
            .expect("pumpkin lock")
            .contains_key(&pos)
        {
            if let Some(assets) = state.assets.as_deref() {
                if !effective_code(state, assets, pos).starts_with("pumpkin-vine") {
                    self.pumpkins.lock().expect("pumpkin lock").remove(&pos);
                }
            }
        }
        self.register_transient(state, pos);
        if let Some(assets) = state.assets.as_deref() {
            // Use the solid layer only: `effective_block_id` falls back to the
            // fluid layer for water/lake ice and would wrongly displace the
            // fluid block we just placed.
            let solid = self.solid_id_at(state, pos);
            if solid != 0 && self.displaces_liquids(assets, solid) {
                let liquid = self.liquid_id_at(state, pos);
                if liquid != 0 {
                    state.world.set_liquid_block(pos, 0);
                    state.world.broadcast_fluid_edit(pos, 0, None);
                }
            }
        }
        if let Some(assets) = state.assets.as_deref() {
            if assets
                .block(effective_block_id(state, pos))
                .and_then(|block| block.blockclass.as_deref())
                == Some("BlockFarmland")
            {
                self.farmland_positions
                    .lock()
                    .expect("farmland positions lock")
                    .insert(pos);
                self.initialize_farmland(state, assets, pos);
            }
        }
        self.schedule(pos, TickKind::Support, 1);
        self.schedule(pos, TickKind::Falling, 1);
        let here = self.liquid_id_at(state, pos);
        if here != 0 {
            self.schedule(pos, TickKind::Fluid, self.spread_delay_ticks(state, here));
        }
        let above = (pos.0, pos.1 + 1, pos.2);
        self.schedule(above, TickKind::Support, 1);
        self.schedule(above, TickKind::Falling, 1);
        for (dx, dy, dz) in [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ] {
            let neighbor = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
            let neighbor_fluid = self.liquid_id_at(state, neighbor);
            if neighbor_fluid != 0 {
                self.schedule(
                    neighbor,
                    TickKind::Fluid,
                    self.spread_delay_ticks(state, neighbor_fluid),
                );
            }
            if is_falling_block(state, neighbor) {
                self.schedule(neighbor, TickKind::Falling, 1);
            }
            // `OnNeighbourBlockChange` reaches every face; coal piles react
            // to side and top changes (extinguishing liquids) as well.
            if state.world.coal_pile_layers(neighbor) > 0 {
                self.schedule(neighbor, TickKind::Support, 1);
            }
        }
        // `BlockMicroBlock.OnNeighbourBlockChange` only reacts to the block
        // directly above or below.
        for dy in [1, -1] {
            microblock_snow_neighbour_change(state, (pos.0, pos.1 + dy, pos.2), pos);
        }
    }

    /// Advance scheduled work. Call at 10 Hz.
    pub fn tick(&self, state: &ServerState, _dt: f32) {
        let now = self.current_tick.fetch_add(1, Ordering::Relaxed) + 1;
        let mut due = Vec::new();
        {
            let mut queue = self.queue.lock().expect("worldsim queue lock");
            while let Some(Reverse(entry)) = queue.heap.peek().copied() {
                if entry.due > now {
                    break;
                }
                queue.heap.pop();
                queue.pending.remove(&entry.key);
                due.push(entry.key);
            }
        }
        // A hard cap prevents an accidental fluid flood from stalling the
        // whole async runtime. Leftover entries are requeued for the next tick.
        let cap = state.config.max_main_thread_block_ticks.max(1);
        let overflow: Vec<_> = due.drain(cap.min(due.len())..).collect();
        for key in due {
            // Vanilla never ticks blocks in unloaded chunks. Our terrain
            // columns are dropped away from players, and a lookup there reads
            // air: a firewood pile would fall through the whole column and
            // write air edits on the way. Wait until the columns are back.
            if !neighbourhood_loaded(state, key.pos) {
                self.schedule(key.pos, key.kind, UNLOADED_RETRY_TICKS);
                continue;
            }
            match key.kind {
                TickKind::Fluid => self.tick_fluid(state, key.pos),
                TickKind::Falling => self.tick_falling(state, key.pos),
                TickKind::Support => self.tick_support(state, key.pos),
                TickKind::Fire => self.tick_fire(state, key.pos),
            }
        }
        for key in overflow {
            self.schedule(key.pos, key.kind, 1);
        }
        self.tick_cave_in_layers(state);
        self.tick_pumpkins(state);
        let interval_ticks = (state.config.block_tick_interval_ms.max(100) / 100) as u64;
        if interval_ticks > 0 && now % interval_ticks == 0 {
            self.random_tick(state);
        }
    }

    fn random_tick(&self, state: &ServerState) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let mut chunks = HashSet::new();
        for player in state.world.players() {
            if !player.is_ready() {
                continue;
            }
            let position = player.position();
            let cx = (position.x.floor() as i32).div_euclid(32);
            let cy = (position.y.floor() as i32).div_euclid(32);
            let cz = (position.z.floor() as i32).div_euclid(32);
            let radius = state.config.block_tick_chunk_range.clamp(0, 8);
            for dx in -radius..=radius {
                for dy in -radius..=radius {
                    for dz in -radius..=radius {
                        chunks.insert((cx + dx, cy + dy, cz + dz));
                    }
                }
            }
        }
        if chunks.is_empty() {
            return;
        }
        let chunk_set = chunks.clone();
        let chunks: Vec<_> = chunks.into_iter().collect();
        for chunk in &chunks {
            self.discover_chunk_farmland(state, *chunk);
        }
        self.last_chunk_count
            .store(chunks.len() as u64, Ordering::Relaxed);
        let total = state.world.total_seconds();
        let previous = self.last_game_seconds.swap(total, Ordering::Relaxed);
        let delta_seconds = if previous > 0 {
            (total - previous).clamp(0, 3600) as f64
        } else {
            1.0
        };
        // Vanilla `tickChunk`: `samples = RandomBlockTicksPerChunk *
        // Calendar.SpeedOfTime / 60`, with the fractional part rolled once per
        // chunk. `time_scale` is in-game seconds per real second; 30 matches
        // the vanilla default SpeedOfTime of 60 with calendar speed 0.5.
        let time_scale = state
            .world
            .effective_time_scale(state.config.time_scale)
            .max(0) as f32;
        let samples =
            (state.config.random_block_ticks_per_chunk as f32 * time_scale / 30.0).max(0.0);
        let base_samples = samples.floor() as u32;
        let fraction = samples - base_samples as f32;
        for chunk in chunks {
            let roll = (self.next_rand() >> 11) as f64 / (1u64 << 53) as f64;
            let extra = u32::from(roll < f64::from(fraction));
            for _ in 0..base_samples + extra {
                let x = chunk.0 * 32 + (self.next_rand() % 32) as i32;
                let y = chunk.1 * 32 + (self.next_rand() % 32) as i32;
                let z = chunk.2 * 32 + (self.next_rand() % 32) as i32;
                let id = effective_block_id(state, (x, y, z));
                if id <= 0 {
                    continue;
                }
                self.random_tick_block(state, assets, (x, y, z), id, delta_seconds);
            }
        }
        let farmland_positions: Vec<(i32, i32, i32)> = self
            .farmland_positions
            .lock()
            .expect("farmland positions lock")
            .iter()
            .copied()
            .filter(|pos| {
                chunk_set.contains(&(
                    pos.0.div_euclid(32),
                    pos.1.div_euclid(32),
                    pos.2.div_euclid(32),
                ))
            })
            .collect();
        for pos in farmland_positions {
            self.farmland_tick(state, assets, pos);
        }
        // Player-placed crops, saplings and fire are rare blocks but need
        // reliable timers. Process those edits in active chunks every second
        // instead of relying on the sparse random sample.
        for (pos, id) in state.world.blocks_in_chunks(&chunk_set) {
            let Some(block) = assets.block(id) else {
                continue;
            };
            if block
                .attributes
                .as_deref()
                .is_some_and(|attributes| attributes.contains("transientProps"))
            {
                self.tick_transient(state, pos);
            }
            match block.blockclass.as_deref().unwrap_or("") {
                "BlockCrop" => self.tick_crop(state, assets, pos, id, delta_seconds),
                "BlockSapling" => self.tick_sapling(state, assets, pos, id, delta_seconds),
                "BlockFarmland" => {
                    if let Some(code) = block.code.as_deref() {
                        let _ = code;
                        self.farmland_tick(state, assets, pos);
                    }
                }
                "BlockLeaves" => {
                    if self.rand_f64() < 0.05 && !self.near_log(state, assets, pos) {
                        self.set_block(state, pos, 0);
                    }
                }
                "BlockSnow" | "BlockSnowLayer" | "BlockLakeIce" | "BlockIce" => {
                    self.melt_tick(state, assets, pos, id);
                }
                "BlockWater" | "BlockWaterflowing" | "BlockWaterfall" | "BlockLava"
                | "BlockLavaflowing" => {
                    self.schedule(pos, TickKind::Fluid, 2);
                }
                _ => {}
            }
            if has_behavior(block, "UnstableFalling") {
                self.schedule(pos, TickKind::Falling, 2);
            }
        }
    }

    fn random_tick_block(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        id: i32,
        delta_seconds: f64,
    ) {
        let Some(block) = assets.block(id) else {
            return;
        };
        let class = block.blockclass.as_deref().unwrap_or("");
        let code = block.code.as_deref().unwrap_or("");
        if block
            .attributes
            .as_deref()
            .is_some_and(|attributes| attributes.contains("transientProps"))
        {
            self.tick_transient(state, pos);
        }
        if class == "BlockCrop" {
            self.tick_crop(state, assets, pos, id, delta_seconds);
            return;
        }
        if class == "BlockSapling" {
            self.tick_sapling(state, assets, pos, id, delta_seconds);
            return;
        }
        if class == "BlockFarmland" {
            self.farmland_tick(state, assets, pos);
            return;
        }
        if code == "fire" {
            self.schedule(pos, TickKind::Fire, 1);
            return;
        }
        if is_snow_or_ice(assets, id) {
            self.melt_tick(state, assets, pos, id);
            return;
        }
        if crate::snow::is_microblock_class(class) {
            microblock_melt_tick(state, assets, pos, id);
            return;
        }
        // `BlockWater.ShouldReceiveServerGameTicks` / `OnServerGameTick`.
        if class == "BlockWater" && code.ends_with("-still-7") {
            self.freeze_tick(state, assets, pos, block);
            return;
        }
        if is_combustible(block) && self.adjacent_to_fire(state, pos) && self.rand_f64() < 0.08 {
            if let Some(fire) = assets
                .block_by_code("fire")
                .and_then(|block| block.block_id)
            {
                self.set_block(state, pos, fire);
                self.schedule(pos, TickKind::Fire, 1);
            }
            return;
        }
        if class == "BlockLeaves" && self.rand_f64() < 0.002 && !self.near_log(state, assets, pos) {
            self.set_block(state, pos, 0);
            return;
        }
        // Falling blocks in saved worlds can be unsupported from the start.
        if has_behavior(block, "UnstableFalling") {
            self.schedule(pos, TickKind::Falling, 1);
        }
    }

    fn register_transient(&self, state: &ServerState, pos: (i32, i32, i32)) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let id = effective_block_id(state, pos);
        let Some(block) = assets.block(id) else {
            self.transient_due
                .lock()
                .expect("transient lock")
                .remove(&pos);
            return;
        };
        let Some(attributes) = block.attributes.as_deref() else {
            return;
        };
        if !attributes.contains("transientProps") {
            return;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(attributes) else {
            return;
        };
        let Some(props) = value.get("transientProps") else {
            return;
        };
        let Some(convert_to) = props.get("convertTo").and_then(|value| value.as_str()) else {
            return;
        };
        let code = block.code.as_deref().unwrap_or("");
        if let Some(from) = props.get("convertFrom").and_then(|value| value.as_str()) {
            let prefix = from.split('*').next().unwrap_or(from);
            if !code.starts_with(prefix) {
                return;
            }
        }
        let hours = props
            .get("inGameHours")
            .and_then(|value| value.as_f64())
            .or_else(|| {
                props
                    .get("inGameDays")
                    .and_then(|value| value.as_f64())
                    .map(|days| days * 24.0)
            })
            .or_else(|| {
                props
                    .get("inRealHours")
                    .and_then(|value| value.as_f64())
                    .map(|hours| {
                        hours
                            * state
                                .world
                                .effective_time_scale(state.config.time_scale)
                                .max(1) as f64
                    })
            })
            .unwrap_or(48.0);
        let due = state.world.total_seconds() + (hours * 3600.0) as i64;
        self.transient_due
            .lock()
            .expect("transient lock")
            .entry(pos)
            .or_insert_with(|| (due, convert_to.to_string()));
    }

    pub(crate) fn tick_transient(&self, state: &ServerState, pos: (i32, i32, i32)) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let id = effective_block_id(state, pos);
        let Some(block) = assets.block(id) else {
            self.transient_due
                .lock()
                .expect("transient lock")
                .remove(&pos);
            return;
        };
        let code = block.code.as_deref().unwrap_or("");
        let due = {
            let map = self.transient_due.lock().expect("transient lock");
            match map.get(&pos).cloned() {
                Some(entry) => entry,
                None => {
                    drop(map);
                    self.register_transient(state, pos);
                    return;
                }
            }
        };
        if state.world.total_seconds() < due.0 {
            return;
        }
        let next_code = transient_code(&due.1, code);
        if let Some(next) = assets
            .block_by_code(&next_code)
            .and_then(|block| block.block_id)
        {
            self.transient_due
                .lock()
                .expect("transient lock")
                .remove(&pos);
            self.set_block(state, pos, next);
        }
    }

    fn tick_crop(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        id: i32,
        _delta_seconds: f64,
    ) {
        let Some(block) = assets.block(id) else {
            return;
        };
        if block.blockclass.as_deref() != Some("BlockCrop") {
            return;
        }
        let below_pos = (pos.0, pos.1 - 1, pos.2);
        let below = effective_block_id(state, below_pos);
        let below_class = assets
            .block(below)
            .and_then(|block| block.blockclass.clone())
            .unwrap_or_default();
        if below_class != "BlockFarmland" {
            // Wild crops use vanilla BlockCrop random growth instead of the
            // farmland block-entity timer.
            if self.rand_f64() < 0.8 {
                if let Some(next) = next_crop_id(assets, block.code.as_deref().unwrap_or("")) {
                    self.set_block(state, pos, next);
                }
            }
            return;
        }
        // Farmland crops are advanced by `farmland_tick`, which owns the
        // block-entity nutrient/moisture/temperature state.
    }

    fn tick_sapling(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        id: i32,
        delta_seconds: f64,
    ) {
        let Some(block) = assets.block(id) else {
            return;
        };
        if block.blockclass.as_deref() != Some("BlockSapling") {
            return;
        }
        let below = effective_block_id(state, (pos.0, pos.1 - 1, pos.2));
        let below_class = assets
            .block(below)
            .and_then(|block| block.blockclass.clone())
            .unwrap_or_default();
        if below_class != "BlockSoil" && below_class != "BlockFarmland" && below_class != "Block" {
            self.set_block(state, pos, 0);
            return;
        }
        let sprout_seconds = sapling_sprout_seconds(block);
        if sprout_seconds <= 0.0 || self.rand_f64() >= delta_seconds / sprout_seconds {
            return;
        }
        self.grow_tree(state, assets, pos, block);
    }

    fn grow_tree(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        sapling: &proto::BlockType,
    ) {
        let code = sapling.code.as_deref().unwrap_or("");
        let wood = sapling
            .variant
            .iter()
            .find(|part| part.code.as_deref() == Some("wood"))
            .and_then(|part| part.value.clone())
            .or_else(|| code.split('-').nth(1).map(str::to_string));
        let Some(wood) = wood else {
            return;
        };
        let trunk = assets
            .block_by_code(&format!("log-grown-{wood}-ud"))
            .and_then(|block| block.block_id);
        let leaves = assets
            .block_by_code(&format!("leavesbranchy-grown-{wood}"))
            .and_then(|block| block.block_id);
        let (Some(trunk), Some(leaves)) = (trunk, leaves) else {
            // Bamboo and unusual modded saplings keep their sapling block.
            return;
        };
        let height = 4 + (self.next_rand() % 3) as i32;
        for y in 1..height {
            let target = (pos.0, pos.1 + y, pos.2);
            if !is_replaceable(state, assets, effective_block_id(state, target)) {
                return;
            }
        }
        // Clear the sapling and build a simple broadleaf canopy. This mirrors
        // the vanilla trunk/leaf blocks while staying deterministic.
        self.set_block(state, pos, trunk);
        for y in 1..height {
            self.set_block(state, (pos.0, pos.1 + y, pos.2), trunk);
        }
        let top = pos.1 + height;
        for layer in 0..3 {
            let radius: i32 = if layer == 2 { 2 } else { 1 };
            let y = top - layer;
            for dx in -radius..=radius {
                for dz in -radius..=radius {
                    if radius == 2 && dx.abs() == 2 && dz.abs() == 2 {
                        continue;
                    }
                    let target = (pos.0 + dx, y, pos.2 + dz);
                    let current = effective_block_id(state, target);
                    if current == trunk || !is_replaceable(state, assets, current) {
                        continue;
                    }
                    self.set_block(state, target, leaves);
                }
            }
        }
        self.set_block(state, (pos.0, top, pos.2), leaves);
    }

    fn near_log(&self, state: &ServerState, assets: &AssetRegistry, pos: (i32, i32, i32)) -> bool {
        for dx in -3..=3 {
            for dy in -2..=3 {
                for dz in -3..=3 {
                    let id = effective_block_id(state, (pos.0 + dx, pos.1 + dy, pos.2 + dz));
                    if assets
                        .block(id)
                        .and_then(|block| block.code.as_deref())
                        .is_some_and(|code| code.starts_with("log-"))
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn farmland_water_distance(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        _calendar: &CalendarConfig,
        _hours_passed: f32,
    ) -> (f32, bool, bool) {
        let Some(assets) = state.assets.as_deref() else {
            return (99.0, false, false);
        };
        let mut distance = 99f32;
        let mut salt = false;
        let mut deferred = false;
        for dx in -4..=4 {
            for dz in -4..=4 {
                let target = (pos.0 + dx, pos.1, pos.2 + dz);
                if state.world.official().is_some()
                    && state.world.official_solid_block(target).is_none()
                {
                    deferred = true;
                    continue;
                }
                let id = self.liquid_id_at(state, target);
                if id <= 0 {
                    continue;
                }
                let Some(liquid) = self.block_sim(assets, id).liquid.clone() else {
                    continue;
                };
                match liquid.liquid_code.as_str() {
                    "water" => {
                        distance = distance.min(dx.abs().max(dz.abs()) as f32);
                    }
                    "saltwater" => salt = true,
                    _ => {}
                }
            }
        }
        if deferred {
            return (99.0, salt, true);
        }
        if distance < 4.0 {
            (distance, salt, false)
        } else {
            (99.0, salt, false)
        }
    }

    /// Port of the parts of `RoomRegistry` used by greenhouse detection.
    /// Returns 1 when a fully enclosed room has more skylit than non-skylit
    /// columns and no exits.
    ///
    /// Like `RoomRegistry.GetRoomForPosition`, a room detected earlier is
    /// reused for any position it contains (enclosed rooms first) until a
    /// block in its chunk columns changes.
    pub(crate) fn room_info_at(
        &self,
        state: &ServerState,
        farmland_pos: (i32, i32, i32),
        has_crop: bool,
    ) -> RoomInfo {
        if state.assets.is_none() {
            return RoomInfo::default();
        }
        let start = (
            farmland_pos.0,
            farmland_pos.1 + if has_crop { 1 } else { 0 },
            farmland_pos.2,
        );
        let chunk = (
            start.0.div_euclid(32),
            start.1.div_euclid(32),
            start.2.div_euclid(32),
        );
        {
            let mut rooms = self.rooms.lock().expect("room cache lock");
            if let Some(list) = rooms.get_mut(&chunk) {
                list.retain(|room| room.fresh(&state.world));
                let enclosed = list
                    .iter()
                    .find(|room| room.info.exit_count == 0 && room.contains(start));
                let found = enclosed.or_else(|| {
                    list.iter()
                        .find(|room| room.info.exit_count > 0 && room.contains(start))
                });
                if let Some(room) = found {
                    return room.info;
                }
            }
        }
        let edit_seq = state.world.edit_seq();
        let Some((info, base, cells)) = self.find_room(state, start) else {
            return RoomInfo::default();
        };
        if info.fully_loaded {
            let mut rooms = self.rooms.lock().expect("room cache lock");
            if rooms.len() > 4096 {
                rooms.retain(|_, list| {
                    list.retain(|room| room.fresh(&state.world));
                    !list.is_empty()
                });
            }
            let list = rooms.entry(chunk).or_default();
            if list.len() >= ROOMS_PER_CHUNK {
                list.remove(0);
            }
            list.push(CachedRoom {
                info,
                base,
                cells,
                edit_seq,
                created: std::time::Instant::now(),
            });
        }
        info
    }

    /// `RoomRegistry.FindRoomForPosition`: flood fill from `start`.
    fn find_room(
        &self,
        state: &ServerState,
        start: (i32, i32, i32),
    ) -> Option<(RoomInfo, (i32, i32, i32), Box<[u64]>)> {
        let assets = state.assets.as_deref()?;
        let base = (
            start.0 - ROOM_RADIUS,
            start.1 - ROOM_RADIUS,
            start.2 - ROOM_RADIUS,
        );
        let mut queue = VecDeque::new();
        let mut visited: rustc_hash::FxHashSet<(i32, i32, i32)> = rustc_hash::FxHashSet::default();
        let mut sky_columns: rustc_hash::FxHashMap<(i32, i32), bool> =
            rustc_hash::FxHashMap::default();
        let mut min = (14i32, 14i32, 14i32);
        let mut max = (14i32, 14i32, 14i32);
        let mut exit_count = 0;
        let mut skylight_count = 0;
        let mut non_skylight_count = 0;
        let mut cooling_wall_count = 0;
        let mut non_cooling_wall_count = 0;
        let mut fully_loaded = true;
        queue.push_back(start);
        visited.insert(start);
        while let Some(cell) = queue.pop_front() {
            let (dx, dy, dz) = (cell.0 - base.0, cell.1 - base.1, cell.2 - base.2);
            min.0 = min.0.min(dx);
            min.1 = min.1.min(dy);
            min.2 = min.2.min(dz);
            max.0 = max.0.max(dx);
            max.1 = max.1.max(dy);
            max.2 = max.2.max(dz);
            let block = assets.block(effective_block_id(state, cell));
            for (face, (_, fx, fy, fz)) in ALL_FACES.iter().enumerate() {
                let wall = block
                    .as_ref()
                    .and_then(|block| block.side_solid_flags.get(face))
                    .copied()
                    .unwrap_or(0)
                    != 0;
                if wall {
                    add_room_wall_retention(
                        state,
                        cell,
                        block,
                        face,
                        &mut cooling_wall_count,
                        &mut non_cooling_wall_count,
                    );
                    continue;
                }
                let neighbor = (cell.0 + fx, cell.1 + fy, cell.2 + fz);
                if state.world.official().is_some()
                    && state.world.official_solid_block(neighbor).is_none()
                {
                    fully_loaded = false;
                    non_cooling_wall_count += 1;
                    continue;
                }
                let neighbor_block = assets.block(effective_block_id(state, neighbor));
                let opposite = OPPOSITE_FACE[face];
                let neighbor_wall = neighbor_block
                    .as_ref()
                    .and_then(|block| block.side_solid_flags.get(opposite))
                    .copied()
                    .unwrap_or(0)
                    != 0;
                if neighbor_wall {
                    add_room_wall_retention(
                        state,
                        neighbor,
                        neighbor_block,
                        OPPOSITE_FACE[face],
                        &mut cooling_wall_count,
                        &mut non_cooling_wall_count,
                    );
                    continue;
                }
                let (ndx, ndy, ndz) = (
                    neighbor.0 - base.0,
                    neighbor.1 - base.1,
                    neighbor.2 - base.2,
                );
                let outside = match face {
                    0 => ndz < min.2 && (ndz < 0 || max.2 - min.2 + 1 >= 14),
                    1 => ndx > max.0 && (ndx > 28 || max.0 - min.0 + 1 >= 14),
                    2 => ndz > max.2 && (ndz > 28 || max.2 - min.2 + 1 >= 14),
                    3 => ndx < min.0 && (ndx < 0 || max.0 - min.0 + 1 >= 14),
                    4 => ndy > max.1 && (ndy > 28 || max.1 - min.1 + 1 >= 14),
                    _ => ndy < min.1 && (ndy < 0 || max.1 - min.1 + 1 >= 14),
                };
                if outside {
                    exit_count += 1;
                    continue;
                }
                if !visited.insert(neighbor) {
                    continue;
                }
                let column = (neighbor.0, neighbor.2);
                let skylit = *sky_columns.entry(column).or_insert_with(|| {
                    let top = state
                        .world
                        .rain_height_at(neighbor.0, neighbor.2)
                        .unwrap_or(255);
                    let limit = top.max(neighbor.1).min(255);
                    for y in (neighbor.1 + 1)..=limit {
                        let id = effective_block_id(state, (neighbor.0, y, neighbor.2));
                        if assets
                            .block(id)
                            .map(|block| block.light_absorption.unwrap_or(0) > 0)
                            .unwrap_or(false)
                        {
                            return false;
                        }
                    }
                    true
                });
                if skylit {
                    skylight_count += 1;
                } else {
                    non_skylight_count += 1;
                }
                queue.push_back(neighbor);
            }
        }
        let sizex = max.0 - min.0 + 1;
        let sizey = max.1 - min.1 + 1;
        let sizez = max.2 - min.2 + 1;
        let volume = visited.len() as i32;
        let mut is_cellar = sizex <= 7 && sizey <= 7 && sizez <= 7;
        if !is_cellar && volume <= 150 {
            is_cellar = (sizex <= 9 && sizey <= 7 && sizez <= 7)
                || (sizex <= 7 && sizey <= 9 && sizez <= 7)
                || (sizex <= 7 && sizey <= 7 && sizez <= 9);
        }
        let mut cells = vec![0u64; (ROOM_SPAN * ROOM_SPAN * ROOM_SPAN).div_ceil(64)];
        for &pos in &visited {
            if let Some(index) = CachedRoom::cell_index(base, pos) {
                cells[index / 64] |= 1u64 << (index % 64);
            }
        }
        let info = RoomInfo {
            exit_count,
            skylight_count,
            non_skylight_count,
            cooling_wall_count,
            non_cooling_wall_count,
            is_small_room: is_cellar && exit_count == 0,
            fully_loaded,
            min: (base.0 + min.0, base.1 + min.1, base.2 + min.2),
            max: (base.0 + max.0, base.1 + max.1, base.2 + max.2),
        };
        Some((info, base, cells.into_boxed_slice()))
    }

    /// `RoomRegistry.GetRoomForPosition` for an arbitrary block position.
    pub(crate) fn room_for_position(&self, state: &ServerState, pos: (i32, i32, i32)) -> RoomInfo {
        self.room_info_at(state, pos, false)
    }

    fn roomness_at(
        &self,
        state: &ServerState,
        farmland_pos: (i32, i32, i32),
        has_crop: bool,
    ) -> i32 {
        let info = self.room_info_at(state, farmland_pos, has_crop);
        if !info.fully_loaded || info.exit_count != 0 {
            return 0;
        }
        i32::from(info.skylight_count > info.non_skylight_count)
    }

    fn tick_pumpkins(&self, state: &ServerState) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let positions: Vec<(i32, i32, i32)> = self
            .pumpkins
            .lock()
            .expect("pumpkin lock")
            .keys()
            .copied()
            .collect();
        let now_hours = state.world.total_seconds() as f64 / 3600.0;
        for pos in positions {
            let mut pumpkin = {
                let pumpkins = self.pumpkins.lock().expect("pumpkin lock");
                let Some(pumpkin) = pumpkins.get(&pos) else {
                    continue;
                };
                pumpkin.clone()
            };
            if state
                .world
                .official()
                .is_some_and(|_| state.world.official_solid_block(pos).is_none())
            {
                continue;
            }
            let wall_now = std::time::Instant::now();
            if pumpkin
                .last_tick
                .is_some_and(|last| wall_now.duration_since(last).as_secs_f32() < 1.9)
            {
                continue;
            }
            pumpkin.last_tick = Some(wall_now);
            let code = effective_code(state, assets, pos);
            if !code.starts_with("pumpkin-vine") {
                self.pumpkins.lock().expect("pumpkin lock").remove(&pos);
                continue;
            }
            if self.pumpkin_parent_dead(state, &pumpkin) {
                self.set_block(state, pos, 0);
                self.pumpkins.lock().expect("pumpkin lock").remove(&pos);
                continue;
            }
            let mut guard = 0;
            while now_hours > pumpkin.total_hours_next_stage && guard < 64 {
                self.grow_pumpkin_vine(state, assets, pos, &mut pumpkin);
                pumpkin.total_hours_next_stage += 12.0;
                guard += 1;
            }
            self.grow_pumpkins(state, assets, pos, &mut pumpkin, now_hours);
            self.pumpkins
                .lock()
                .expect("pumpkin lock")
                .insert(pos, pumpkin);
        }
    }

    fn pumpkin_parent_dead(&self, state: &ServerState, pumpkin: &PumpkinVineState) -> bool {
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        // Do not kill a vine while its parent chunk is unloaded.
        if state.world.official().is_some()
            && state.world.official_solid_block(pumpkin.parent).is_none()
        {
            return false;
        }
        let code = effective_code(state, assets, pumpkin.parent);
        if code.starts_with("crop-pumpkin") || code.starts_with("pumpkin-vine") {
            return false;
        }
        true
    }

    fn grow_pumpkin_vine(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        pumpkin: &mut PumpkinVineState,
    ) {
        pumpkin.internal_stage += 1;
        let code = effective_code(state, assets, pos);
        let current_stage = code
            .rsplit('-')
            .nth(1)
            .and_then(|stage| stage.parse::<i32>().ok())
            .unwrap_or(1);
        let blooming = code.ends_with("-blooming");
        if pumpkin.internal_stage > 6 {
            self.set_pumpkin_vine_stage(state, assets, pos, current_stage + 1);
        }
        if blooming {
            if pumpkin.pumpkin_growth_tries >= 3 || self.rand_f64() < 0.5 {
                pumpkin.pumpkin_growth_tries = 0;
                self.set_pumpkin_vine_stage(state, assets, pos, 3);
            } else {
                pumpkin.pumpkin_growth_tries += 1;
                self.try_spawn_pumpkin(
                    state,
                    assets,
                    pos,
                    pumpkin,
                    pumpkin.total_hours_next_stage - 12.0,
                );
            }
        }
        if current_stage == 3 {
            if pumpkin.can_bloom && self.rand_f64() < 0.5 {
                self.set_pumpkin_blooming(state, assets, pos);
            }
            pumpkin.can_bloom = false;
        }
        if current_stage == 2 {
            if self.rand_f64() < 0.5 {
                self.try_spawn_new_pumpkin_vine(state, assets, pos, pumpkin);
            }
            pumpkin.total_hours_next_stage += 6.0;
            pumpkin.can_bloom = true;
            self.set_pumpkin_vine_stage(state, assets, pos, current_stage + 1);
        }
        if current_stage < 2 {
            self.set_pumpkin_vine_stage(state, assets, pos, current_stage + 1);
        }
    }

    fn set_pumpkin_vine_stage(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        stage: i32,
    ) {
        let stage = stage.max(1).min(4);
        let variant = if stage >= 4 { "withered" } else { "normal" };
        let code = format!("pumpkin-vine-{stage}-{variant}");
        if let Some(id) = assets.block_by_code(&code).and_then(|block| block.block_id) {
            self.set_block(state, pos, id);
        }
    }

    fn set_pumpkin_blooming(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
    ) {
        if let Some(id) = assets
            .block_by_code("pumpkin-vine-3-blooming")
            .and_then(|block| block.block_id)
        {
            self.set_block(state, pos, id);
        }
    }

    fn try_spawn_pumpkin(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        pumpkin: &mut PumpkinVineState,
        current_total_hours: f64,
    ) {
        let Some(fruit) = assets
            .block_by_code("pumpkin-fruit-1")
            .and_then(|block| block.block_id)
        else {
            return;
        };
        for (index, (_, dx, dz, _)) in HORIZONTALS.iter().enumerate() {
            let candidate = (pos.0 + dx, pos.1, pos.2 + dz);
            let id = effective_block_id(state, candidate);
            let block = assets.block(id);
            let replaceable = block.and_then(|block| block.replacable).unwrap_or(9999);
            let contains_pumpkin = block
                .and_then(|block| block.code.as_deref())
                .is_some_and(|code| code.contains("pumpkin"));
            if replaceable < 6000 || contains_pumpkin {
                continue;
            }
            let below = (candidate.0, candidate.1 - 1, candidate.2);
            if self.liquid_id_at(state, below) != 0 {
                continue;
            }
            let support = self.solid_id_at(state, below);
            let replacable = assets
                .block(support)
                .and_then(|block| block.replacable)
                .unwrap_or(9999);
            if replacable > 5000 {
                continue;
            }
            self.set_block(state, candidate, fruit);
            pumpkin.pumpkin_hours[index] = current_total_hours + 12.0;
            break;
        }
    }

    fn grow_pumpkins(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        pumpkin: &mut PumpkinVineState,
        now_hours: f64,
    ) {
        for (index, (_, dx, dz, _)) in HORIZONTALS.iter().enumerate() {
            let mut total = pumpkin.pumpkin_hours[index];
            let target = (pos.0 + dx, pos.1, pos.2 + dz);
            while total > 0.0 && now_hours > total {
                let code = effective_code(state, assets, target);
                if !code.starts_with("pumpkin-fruit") {
                    total = 0.0;
                    break;
                }
                let stage = code
                    .rsplit('-')
                    .next()
                    .and_then(|stage| stage.parse::<i32>().ok())
                    .unwrap_or(4);
                if stage == 4 {
                    total = 0.0;
                } else {
                    let next = format!("pumpkin-fruit-{}", stage + 1);
                    if let Some(id) = assets.block_by_code(&next).and_then(|block| block.block_id) {
                        self.set_block(state, target, id);
                    }
                    total += 12.0;
                }
            }
            pumpkin.pumpkin_hours[index] = total;
        }
    }

    fn try_spawn_new_pumpkin_vine(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        pumpkin: &PumpkinVineState,
    ) {
        let dir = if self.rand_f64() < 0.75 {
            pumpkin.preferred_dir
        } else if pumpkin.preferred_dir < 2 {
            // North/south parents sprout east/west.
            if self.rand_f64() < 0.5 {
                1
            } else {
                3
            }
        } else if self.rand_f64() < 0.5 {
            0
        } else {
            2
        };
        let (_, dx, dz, _) = HORIZONTALS[dir];
        let new_pos = (pos.0 + dx, pos.1, pos.2 + dz);
        let id = effective_block_id(state, new_pos);
        let replaceable = assets
            .block(id)
            .and_then(|block| block.replacable)
            .unwrap_or(9999);
        if replaceable < 6000 {
            return;
        }
        let below = (new_pos.0, new_pos.1 - 1, new_pos.2);
        let below_id = self.solid_id_at(state, below);
        let Some(below_block) = assets.block(below_id) else {
            return;
        };
        if below_block.side_solid_flags.get(4).copied().unwrap_or(0) == 0 {
            return;
        }
        let Some(vine) = assets
            .block_by_code("pumpkin-vine-1-normal")
            .and_then(|block| block.block_id)
        else {
            return;
        };
        self.set_block(state, new_pos, vine);
        self.pumpkins.lock().expect("pumpkin lock").insert(
            new_pos,
            PumpkinVineState {
                total_hours_next_stage: pumpkin.total_hours_next_stage,
                can_bloom: false,
                pumpkin_hours: [0.0; 4],
                pumpkin_growth_tries: 0,
                parent: pos,
                preferred_dir: dir,
                internal_stage: 0,
                last_tick: None,
            },
        );
    }

    pub fn adopt_official_pumpkin_vine(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        data: &[u8],
    ) {
        if self
            .pumpkins
            .lock()
            .expect("pumpkin lock")
            .contains_key(&pos)
        {
            return;
        }
        let Ok((tree, _)) = treeattr::decode(data) else {
            return;
        };
        let total_hours_next_stage = tree_f64(&tree, "totalHoursForNextStage").unwrap_or(0.0);
        let can_bloom = tree_i32(&tree, "canBloom").unwrap_or(0) > 0;
        let pumpkin_hours = [
            tree_f64(&tree, "north").unwrap_or(0.0),
            tree_f64(&tree, "east").unwrap_or(0.0),
            tree_f64(&tree, "south").unwrap_or(0.0),
            tree_f64(&tree, "west").unwrap_or(0.0),
        ];
        let pumpkin_growth_tries = tree_i32(&tree, "pumpkinGrowthTries").unwrap_or(0);
        let parent = (
            tree_i32(&tree, "parentPlantPosX").unwrap_or(pos.0),
            tree_i32(&tree, "parentPlantPosY").unwrap_or(pos.1),
            tree_i32(&tree, "parentPlantPosZ").unwrap_or(pos.2),
        );
        let preferred_dir = tree_i32(&tree, "preferredGrowthDir")
            .unwrap_or(0)
            .clamp(0, 3) as usize;
        let internal_stage = tree_i32(&tree, "internalStage").unwrap_or(0);
        let _ = state;
        self.pumpkins.lock().expect("pumpkin lock").insert(
            pos,
            PumpkinVineState {
                total_hours_next_stage,
                can_bloom,
                pumpkin_hours,
                pumpkin_growth_tries,
                parent,
                preferred_dir,
                internal_stage,
                last_tick: None,
            },
        );
    }

    fn discover_chunk_farmland(&self, state: &ServerState, chunk: (i32, i32, i32)) {
        if !self
            .scanned_chunks
            .lock()
            .expect("scanned chunks lock")
            .insert(chunk)
        {
            return;
        }
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let Some(blocks) = state.world.official_chunk_blocks(chunk) else {
            return;
        };
        let base = (chunk.0 * 32, chunk.1 * 32, chunk.2 * 32);
        let mut positions = Vec::new();
        let mut vines = Vec::new();
        for y in 0..32 {
            for z in 0..32 {
                for x in 0..32 {
                    let index = (x + z * 32 + y * 32 * 32) as usize;
                    let Some(id) = blocks.get(index).copied() else {
                        continue;
                    };
                    if assets
                        .block(id)
                        .and_then(|block| block.blockclass.as_deref())
                        == Some("BlockFarmland")
                    {
                        positions.push((base.0 + x, base.1 + y, base.2 + z));
                    }
                    if assets
                        .block(id)
                        .and_then(|block| block.code.as_deref())
                        .is_some_and(|code| code.starts_with("pumpkin-vine"))
                    {
                        vines.push((base.0 + x, base.1 + y, base.2 + z));
                    }
                }
            }
        }
        if !positions.is_empty() {
            self.farmland_positions
                .lock()
                .expect("farmland positions lock")
                .extend(positions);
        }
        for pos in vines {
            if self
                .pumpkins
                .lock()
                .expect("pumpkin lock")
                .contains_key(&pos)
            {
                continue;
            }
            if let Some(data) = state.world.official_block_entity_data(pos) {
                self.adopt_official_pumpkin_vine(state, pos, &data);
            }
        }
    }

    /// Vanilla `BlockEntitySoilNutrition.OnCreatedFromSoil`: initialize
    /// nutrients and search for nearby water immediately on creation.
    fn initialize_farmland(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
    ) {
        if self
            .farmland
            .lock()
            .expect("farmland lock")
            .contains_key(&pos)
        {
            return;
        }
        let Some(block) = assets.block(effective_block_id(state, pos)) else {
            return;
        };
        let calendar = self.calendar(state).clone();
        let (distance, _salt, deferred) = self.farmland_water_distance(state, pos, &calendar, 0.0);
        let now_hours = state.world.total_seconds() as f64 / 3600.0;
        let now_days = now_hours / calendar.hours_per_day.max(1.0);
        let fertility = block.fertility.unwrap_or(25) as i32;
        let mut entry =
            farmland_state_from_official(state, pos, now_hours).unwrap_or(FarmlandState {
                nutrients: [fertility as f32; 3],
                slow_release: [0.0; 3],
                original_fertility: [fertility; 3],
                moisture: 0.0,
                last_water_distance: 99.0,
                last_water_searched_hours: now_hours,
                last_moisture_days: now_days,
                total_hours_last_update: now_hours,
                total_hours_next_stage: 0.0,
                ripe_cold_damaged: false,
                unripe_cold_damaged: false,
                unripe_heat_damaged: false,
                damage_accum: [0.0; 5],
                roomness: 0,
                last_roomness_check_hours: 0.0,
                perma_boosts: HashSet::new(),
                fertilizer_overlay: HashMap::new(),
                vine_growth_quantity: 0.0,
                last_tick: Some(std::time::Instant::now()),
            });
        if !deferred {
            entry.last_water_distance = distance;
            entry.last_water_searched_hours = now_hours;
            entry.moisture = (1.0 - distance / 4.0).clamp(0.0, 1.0);
        }
        entry.last_tick = Some(std::time::Instant::now());
        self.farmland
            .lock()
            .expect("farmland lock")
            .insert(pos, entry);
        {
            let farmland = self.farmland.lock().expect("farmland lock");
            if let Some(entry) = farmland.get(&pos) {
                update_farmland_block(state, assets, pos, entry);
            }
        }
        // Farmland state is initialized lazily around online players. Send
        // the fresh block entity so the client tooltip does not fall back to
        // zeroed moisture/nutrient defaults.
        if let Some(entity) = self.farmland_block_entity(state, pos) {
            let frame: Arc<[u8]> = packets::frame(
                &packets::block_entities(vec![entity]),
                state.config.compress_packets(),
            )
            .into();
            state.world.broadcast_around(center(pos), 64.0, frame, None);
        }
    }

    fn farmland_tick(&self, state: &ServerState, assets: &AssetRegistry, pos: (i32, i32, i32)) {
        let block_id = effective_block_id(state, pos);
        let Some(block) = assets.block(block_id) else {
            self.farmland.lock().expect("farmland lock").remove(&pos);
            self.farmland_positions
                .lock()
                .expect("farmland positions lock")
                .remove(&pos);
            return;
        };
        if block.blockclass.as_deref() != Some("BlockFarmland") {
            self.farmland.lock().expect("farmland lock").remove(&pos);
            self.farmland_positions
                .lock()
                .expect("farmland positions lock")
                .remove(&pos);
            return;
        }
        let calendar = self.calendar(state).clone();
        if !calendar.process_crops {
            return;
        }
        let hours_per_day = calendar.hours_per_day.max(1.0);
        let now_hours = state.world.total_seconds() as f64 / 3600.0;
        let now_days = now_hours / hours_per_day;
        let mut farmland = self.farmland.lock().expect("farmland lock");
        let state_entry = farmland.entry(pos).or_insert_with(|| {
            farmland_state_from_official(state, pos, now_hours).unwrap_or_else(|| {
                let fertility = block.fertility.unwrap_or(25) as i32;
                FarmlandState {
                    nutrients: [fertility as f32; 3],
                    slow_release: [0.0; 3],
                    original_fertility: [fertility; 3],
                    moisture: 0.0,
                    last_water_distance: 99.0,
                    last_water_searched_hours: now_hours,
                    last_moisture_days: now_days,
                    total_hours_last_update: now_hours,
                    total_hours_next_stage: 0.0,
                    ripe_cold_damaged: false,
                    unripe_cold_damaged: false,
                    unripe_heat_damaged: false,
                    damage_accum: [0.0; 5],
                    roomness: 0,
                    last_roomness_check_hours: 0.0,
                    perma_boosts: HashSet::new(),
                    fertilizer_overlay: HashMap::new(),
                    vine_growth_quantity: 0.0,
                    last_tick: None,
                }
            })
        });
        // Vanilla registers a 4500 ms tick listener with a random initial
        // delay. The simulation batch runs more often than that; gate by wall
        // time so one batch does not fast-forward multiple times.
        let wall_now = std::time::Instant::now();
        if state_entry
            .last_tick
            .is_some_and(|last| wall_now.duration_since(last).as_secs_f32() < 4.4)
        {
            return;
        }
        state_entry.last_tick = Some(wall_now);

        let crop_pos = (pos.0, pos.1 + 1, pos.2);
        let mut crop_block = assets
            .block(effective_block_id(state, crop_pos))
            .filter(|block| {
                block.blockclass.as_deref() == Some("BlockCrop") && crop_properties(block).is_some()
            });
        let crop_props = crop_block.and_then(crop_properties);
        if crop_block.is_none() {
            state_entry.damage_accum = [0.0; 5];
            state_entry.ripe_cold_damaged = false;
            state_entry.unripe_cold_damaged = false;
            state_entry.unripe_heat_damaged = false;
        }
        let sky_exposed = farmland_sky_exposed(state, pos, crop_block.is_some());
        let mut hours_since = now_hours - state_entry.total_hours_last_update;
        if hours_since < 0.0 {
            // `onRollback`: shift the persisted timers back with the world
            // clock instead of fast-forwarding them.
            state_entry.last_moisture_days -= hours_since / hours_per_day;
            state_entry.last_water_searched_hours -= hours_since;
            state_entry.total_hours_next_stage -= hours_since;
            state_entry.total_hours_last_update = now_hours;
            return;
        }
        let mut interval = 3.0 + self.rand_f64();
        if hours_since < interval {
            // `ShortUpdate`: keep moisture in sync with the last water
            // search without doing another expensive 9x9 water scan.
            let old_moisture = state_entry.moisture;
            let changed = update_farmland_moisture(
                state,
                pos,
                state_entry,
                now_days,
                state_entry.last_water_distance,
                sky_exposed,
                &calendar,
                state.world.total_seconds(),
            );
            if changed && (state_entry.moisture - old_moisture).abs() > 0.0001 {
                update_farmland_block(state, assets, pos, state_entry);
            }
            return;
        }

        // Vanilla recomputes roomness when the farmland is not sky exposed,
        // at most once per 12 in-game hours.
        if sky_exposed {
            state_entry.roomness = 0;
            state_entry.last_roomness_check_hours = now_hours;
        } else if state_entry.last_roomness_check_hours <= 0.0
            || now_hours - state_entry.last_roomness_check_hours >= 12.0
        {
            state_entry.roomness = self.roomness_at(state, pos, crop_block.is_some());
            state_entry.last_roomness_check_hours = now_hours;
        }
        let one_year = 12.0 * calendar.days_per_month * hours_per_day;
        if hours_since > one_year {
            state_entry.total_hours_last_update += hours_since - one_year;
            hours_since = one_year;
        }
        let sunlight =
            if sky_exposed && is_daytime((state_entry.total_hours_last_update * 3600.0) as i64) {
                15
            } else {
                0
            };
        let light_penalty = if calendar.allow_underground_farming {
            0
        } else {
            (calendar.sea_level - pos.1).max(0)
        };
        let light_growth_factor =
            (1.0 - (19.0 - (sunlight - light_penalty) as f64) * 0.1).clamp(0.0, 1.0);

        let initial_crop_air = crop_block.is_none();
        let mut nearby_water_tested = false;
        let mut water_distance = 99.0f32;
        let mut grow_tall_grass = false;
        let consumed_nutrient = crop_props
            .as_ref()
            .map(|props| props.required_nutrient.clamp(0, 2) as usize);
        let mut hours_next_stage = crop_block
            .as_deref()
            .map(|crop| {
                crop_hours_for_next_stage(assets, crop, state_entry, self.rand_f64(), &calendar)
            })
            .unwrap_or(99_999_999.0);

        while hours_since > interval {
            hours_since -= interval;
            state_entry.total_hours_last_update += interval;
            let previous_interval = interval;
            interval = 3.0 + self.rand_f64();

            // `BlockEntityFastForwardGrowth.Update` obtains climate for the
            // historical timestamp and adds the greenhouse bonus.
            let mut temperature = state
                .climate()
                .sample_at_days(
                    state,
                    center(pos),
                    state_entry.total_hours_last_update / calendar.hours_per_day,
                )
                .temperature;
            if state_entry.roomness > 0 {
                temperature += 5.0;
            }
            let growth_chance = 1.0 + (temperature - 10.0) * 0.1;
            let growth_paused = self.rand_f64() > growth_chance as f64;

            if !nearby_water_tested {
                let (distance, salt_water, deferred) =
                    self.farmland_water_distance(state, pos, &calendar, interval as f32);
                // Vanilla adds salt damage inside GetNearbyWaterDistance even
                // when the chunk-edge search is deferred.
                if salt_water {
                    state_entry.damage_accum[4] += interval as f32;
                }
                if deferred {
                    continue;
                }
                nearby_water_tested = true;
                water_distance = distance;
                state_entry.last_water_distance = distance;
                state_entry.last_water_searched_hours = state_entry.total_hours_last_update;
            }
            let interval_seconds = (state_entry.total_hours_last_update * 3600.0) as i64;
            update_farmland_moisture(
                state,
                pos,
                state_entry,
                state_entry.total_hours_last_update / hours_per_day,
                water_distance,
                sky_exposed,
                &calendar,
                interval_seconds,
            );
            if !growth_paused {
                let recover = match crop_block.as_ref() {
                    Some(crop) => crop_properties(crop)
                        .map(|props| crop_stage(crop) < props.growth_stages)
                        .unwrap_or(true),
                    None => true,
                };
                update_farmland_nutrients(state_entry, consumed_nutrient, recover, &calendar);
            }
            grow_tall_grass |= self.rand_f64() < 0.006;
            state_entry.total_hours_next_stage += interval * (1.0 - light_growth_factor);
            if let Some(crop) = crop_block.clone() {
                let still_has_crop = self.damage_crop(
                    state,
                    crop_pos,
                    &crop,
                    state_entry,
                    interval,
                    temperature,
                    &calendar,
                );
                if !still_has_crop {
                    crop_block = None;
                }
            }
            if growth_paused {
                state_entry.total_hours_next_stage += previous_interval;
            } else if state_entry.moisture >= 0.1
                && state_entry.total_hours_last_update >= state_entry.total_hours_next_stage
            {
                if let Some(crop) = crop_block.clone() {
                    self.try_grow_crop(
                        state,
                        assets,
                        crop_pos,
                        &crop,
                        state_entry,
                        &calendar,
                        state_entry.total_hours_next_stage,
                    );
                    crop_block =
                        assets
                            .block(effective_block_id(state, crop_pos))
                            .filter(|block| {
                                block.blockclass.as_deref() == Some("BlockCrop")
                                    && crop_properties(block).is_some()
                            });
                }
                state_entry.total_hours_next_stage += hours_next_stage;
                hours_next_stage = crop_block
                    .as_deref()
                    .map(|crop| {
                        crop_hours_for_next_stage(
                            assets,
                            crop,
                            state_entry,
                            self.rand_f64(),
                            &calendar,
                        )
                    })
                    .unwrap_or(99_999_999.0);
            }
        }

        if grow_tall_grass && initial_crop_air {
            let mut roll = self.rand_f64() * 4.2;
            for (code, chance) in [
                ("tallgrass-veryshort-free", 1.0),
                ("tallgrass-short-free", 1.0),
                ("tallgrass-mediumshort-free", 1.0),
                ("tallgrass-medium-free", 1.0),
                ("flower-horsetail-free", 0.2),
            ] {
                roll -= chance;
                if roll <= 0.0 {
                    if let Some(id) = assets.block_by_code(code).and_then(|block| block.block_id) {
                        self.set_block(state, crop_pos, id);
                    }
                    break;
                }
            }
        }
        update_farmland_block(state, assets, pos, state_entry);
    }

    fn try_spawn_pumpkin_vine(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        crop_pos: (i32, i32, i32),
        current_total_hours: f64,
    ) -> bool {
        let Some(vine) = assets
            .block_by_code("pumpkin-vine-1-normal")
            .and_then(|block| block.block_id)
        else {
            return false;
        };
        for (index, (_, dx, dz, _)) in HORIZONTALS.iter().enumerate() {
            let candidate = (crop_pos.0 + dx, crop_pos.1, crop_pos.2 + dz);
            let id = effective_block_id(state, candidate);
            let block = assets.block(id);
            let replaceable = block.and_then(|block| block.replacable).unwrap_or(9999);
            let contains_pumpkin = block
                .and_then(|block| block.code.as_deref())
                .is_some_and(|code| code.contains("pumpkin"));
            if replaceable < 6000 || contains_pumpkin {
                continue;
            }
            let below = (candidate.0, candidate.1 - 1, candidate.2);
            if self.liquid_id_at(state, below) != 0 {
                continue;
            }
            let support = self.solid_id_at(state, below);
            let support_replacable = assets
                .block(support)
                .and_then(|block| block.replacable)
                .unwrap_or(9999);
            if support_replacable > 5000 {
                continue;
            }
            self.set_block(state, candidate, vine);
            self.pumpkins.lock().expect("pumpkin lock").insert(
                candidate,
                PumpkinVineState {
                    total_hours_next_stage: current_total_hours + 12.0,
                    can_bloom: false,
                    pumpkin_hours: [0.0; 4],
                    pumpkin_growth_tries: 0,
                    parent: crop_pos,
                    preferred_dir: index,
                    internal_stage: 0,
                    last_tick: None,
                },
            );
            return true;
        }
        false
    }

    fn try_grow_crop(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        crop_pos: (i32, i32, i32),
        crop: &proto::BlockType,
        farmland: &mut FarmlandState,
        _calendar: &CalendarConfig,
        current_total_hours: f64,
    ) -> bool {
        let Some(props) = crop_properties(crop) else {
            return false;
        };
        let current_stage = crop_stage(crop);
        if current_stage >= props.growth_stages {
            return false;
        }
        let Some(next) = next_crop_id(assets, crop.code.as_deref().unwrap_or("")) else {
            return false;
        };
        // `PumpkinCropBehavior.TryGrowCrop`. Only pumpkin crops carry a crop
        // behavior in vanilla 1.22.7.
        if crop
            .code
            .as_deref()
            .is_some_and(|code| code.starts_with("crop-pumpkin-"))
        {
            if farmland.vine_growth_quantity <= 0.0 {
                let a = self.rand_f64() as f32;
                let b = self.rand_f64() as f32;
                farmland.vine_growth_quantity = 2.0 + a * b * 3.0;
            }
            let new_stage = current_stage + 1;
            if new_stage >= 3 {
                if new_stage == 8 {
                    let mut all_withered = true;
                    for (_, dx, dz, _) in HORIZONTALS {
                        let target = (crop_pos.0 + dx, crop_pos.1, crop_pos.2 + dz);
                        let code = effective_code(state, assets, target);
                        if code.starts_with("pumpkin-vine") {
                            all_withered &= code.ends_with("-withered");
                        }
                    }
                    if !all_withered {
                        return false;
                    }
                } else if (self.rand_f64() as f32) < farmland.vine_growth_quantity
                    && self.try_spawn_pumpkin_vine(state, assets, crop_pos, current_total_hours)
                {
                    // Vanilla keeps PassThrough handling and still grows the
                    // mother plant after spawning a vine.
                }
            }
        }
        self.set_block(state, crop_pos, next);
        let loss = props.nutrient_consumption / (props.growth_stages.max(1) as f32 - 1.0).max(1.0);
        let nutrient = props.required_nutrient.clamp(0, 2) as usize;
        farmland.nutrients[nutrient] = (farmland.nutrients[nutrient] - loss).max(0.0);
        true
    }

    fn damage_crop(
        &self,
        state: &ServerState,
        crop_pos: (i32, i32, i32),
        crop: &proto::BlockType,
        farmland: &mut FarmlandState,
        hours: f64,
        temperature: f32,
        calendar: &CalendarConfig,
    ) -> bool {
        let Some(props) = crop_properties(crop) else {
            return false;
        };
        let ripe = crop_stage(crop) >= props.growth_stages;
        if temperature < props.cold_damage_below {
            if ripe {
                farmland.ripe_cold_damaged = true;
            } else {
                farmland.unripe_cold_damaged = true;
                farmland.damage_accum[2] += hours as f32;
            }
        } else {
            farmland.damage_accum[2] = (farmland.damage_accum[2] - hours as f32 / 10.0).max(0.0);
        }
        if temperature > props.heat_damage_above {
            farmland.unripe_heat_damaged = true;
            farmland.damage_accum[1] += hours as f32;
        } else {
            farmland.damage_accum[1] = (farmland.damage_accum[1] - hours as f32 / 10.0).max(0.0);
        }
        for index in 0..farmland.damage_accum.len() {
            let mut damage = farmland.damage_accum[index];
            if !calendar.allow_crop_death {
                damage = 0.0;
                farmland.damage_accum[index] = 0.0;
            }
            if damage > 48.0 {
                let Some(assets) = state.assets.as_deref() else {
                    return true;
                };
                let Some(dead) = assets
                    .block_by_code("deadcrop")
                    .and_then(|block| block.block_id)
                else {
                    return true;
                };
                self.dead_crops.lock().expect("dead crops lock").insert(
                    crop_pos,
                    DeadCropState {
                        crop_block_id: crop.block_id.unwrap_or(0),
                        death_reason: index as i32,
                    },
                );
                self.set_block(state, crop_pos, dead);
                farmland.damage_accum = [0.0; 5];
                return false;
            }
        }
        true
    }

    fn freeze_tick(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        block: &proto::BlockType,
    ) {
        if self.rand_f64() >= 0.6 {
            return;
        }
        let attrs = block
            .attributes
            .as_deref()
            .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok());
        if attrs
            .as_ref()
            .and_then(|attrs| attrs.get("freezable"))
            .and_then(|value| value.as_bool())
            == Some(false)
        {
            return;
        }
        if state
            .world
            .rain_height_at(pos.0, pos.2)
            .is_some_and(|height| height > pos.1)
        {
            return;
        }
        let freezing_point = attrs
            .as_ref()
            .and_then(|attrs| attrs.get("freezingPoint"))
            .and_then(|value| value.as_f64())
            .unwrap_or(-4.0) as f32;
        let temperature = state.climate().sample(state, center(pos)).temperature;
        if temperature > freezing_point {
            return;
        }
        let mut should_freeze = false;
        for (_, dx, dz, _) in HORIZONTALS {
            let neighbor = (pos.0 + dx, pos.1, pos.2 + dz);
            let fluid = self.liquid_id_at(state, neighbor);
            let fluid_class = assets
                .block(fluid)
                .and_then(|block| block.blockclass.clone())
                .unwrap_or_default();
            let solid = self.solid_id_at(state, neighbor);
            let solid_replaceable = assets
                .block(solid)
                .and_then(|block| block.replacable)
                .unwrap_or(9999);
            if fluid_class == "BlockLakeIce" || solid_replaceable < 6000 {
                should_freeze = true;
                break;
            }
        }
        if !should_freeze {
            return;
        }
        let ice_code = attrs
            .as_ref()
            .and_then(|attrs| attrs.get("iceBlockCode"))
            .and_then(|value| value.as_str())
            .unwrap_or("lakeice");
        if let Some(ice) = assets
            .block_by_code(ice_code)
            .and_then(|block| block.block_id)
        {
            self.set_block(state, pos, ice);
        }
    }

    fn melt_tick(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        id: i32,
    ) {
        let sample = state.climate().sample(state, center(pos));
        let (temperature, rainfall) = (sample.temperature, sample.rainfall);
        let code = assets
            .block(id)
            .and_then(|block| block.code.clone())
            .unwrap_or_default();
        if let Some(level) = snow_layer_level(&code) {
            // BlockSnowLayer.OnLoaded: the snowAccum world option gates melting.
            if !state.climate().snow_accum {
                return;
            }
            // BlockSnowLayer.ShouldReceiveServerGameTicks.
            let chance = snow_melt_chance(temperature, rainfall);
            if self.rand_f64() > chance as f64 {
                return;
            }
            if level > 1 {
                if let Some(next) = assets
                    .block_by_code(&format!("snowlayer-{}", level - 1))
                    .and_then(|block| block.block_id)
                {
                    self.set_block(state, pos, next);
                }
            } else {
                self.set_block(state, pos, 0);
            }
        } else if code.starts_with("ice-") || code == "lakeice" {
            // BlockLakeIce.ShouldReceiveServerGameTicks.
            let chance = ice_melt_chance(temperature);
            if self.rand_f64() > chance as f64 {
                return;
            }
            if let Some(water) = assets
                .block_by_code("water-still-7")
                .and_then(|block| block.block_id)
            {
                self.set_block(state, pos, water);
                self.schedule(pos, TickKind::Fluid, 2);
            }
        }
        // BlockSnow (snowblock) has no random melt tick in vanilla.
    }

    fn tick_fire(&self, state: &ServerState, pos: (i32, i32, i32)) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let id = effective_block_id(state, pos);
        let code = assets
            .block(id)
            .and_then(|block| block.code.clone())
            .unwrap_or_default();
        if code != "fire" {
            return;
        }
        // Water extinguishes fire immediately; otherwise it burns out and can
        // ignite adjacent combustible blocks.
        if self.adjacent_fluid(state, assets, pos) {
            self.set_block(state, pos, 0);
            return;
        }
        if self.rand_f64() < 0.08 {
            self.set_block(state, pos, 0);
            return;
        }
        if !state.config.allow_fire_spread {
            self.schedule(pos, TickKind::Fire, 2);
            return;
        }
        // `BEBehaviorBurning.SpreadTo` ignites an idle neighbouring pile
        // (`BlockEntityGroundStorage.TryIgnite`) instead of placing fire.
        let hours = state.world.total_seconds() as f64 / 3600.0;
        for (dx, dy, dz) in [
            (0, 0, -1),
            (1, 0, 0),
            (0, 0, 1),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
        ] {
            let target = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
            if self.rand_f64() < 0.05 {
                state
                    .stations
                    .try_ignite_ground_storage(assets, target, hours);
            }
        }
        for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let target = (pos.0 + dx, pos.1, pos.2 + dz);
            let target_id = effective_block_id(state, target);
            let Some(block) = assets.block(target_id) else {
                continue;
            };
            if is_combustible(block) && self.rand_f64() < 0.05 {
                if let Some(fire) = assets
                    .block_by_code("fire")
                    .and_then(|block| block.block_id)
                {
                    self.set_block(state, target, fire);
                    self.schedule(target, TickKind::Fire, 1);
                }
            }
        }
        self.schedule(pos, TickKind::Fire, 2);
    }

    fn adjacent_to_fire(&self, state: &ServerState, pos: (i32, i32, i32)) -> bool {
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        for (dx, dy, dz) in [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ] {
            let id = effective_block_id(state, (pos.0 + dx, pos.1 + dy, pos.2 + dz));
            if assets.block(id).and_then(|block| block.code.as_deref()) == Some("fire") {
                return true;
            }
        }
        false
    }

    fn adjacent_fluid(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
    ) -> bool {
        for (dx, dy, dz) in [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ] {
            let id = effective_block_id(state, (pos.0 + dx, pos.1 + dy, pos.2 + dz));
            if is_fluid_family(assets, id, "water") {
                return true;
            }
        }
        false
    }

    fn tick_support(&self, state: &ServerState, pos: (i32, i32, i32)) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let id = effective_block_id(state, pos);
        if id <= 0 {
            return;
        }
        let Some(block) = assets.block(id) else {
            return;
        };
        let class = block.blockclass.as_deref().unwrap_or("");
        let code = block.code.as_deref().unwrap_or("");
        let below_id = effective_block_id(state, (pos.0, pos.1 - 1, pos.2));
        let below_class = assets
            .block(below_id)
            .and_then(|block| block.blockclass.clone())
            .unwrap_or_default();
        // Vanilla attachment tests `Block.SideSolid[face]`, not the
        // `replaceable` property. Soil is replaceable (plants can grow on
        // it) but still has a solid top face, so using replaceability here
        // removed torches and plants placed on ordinary soil.
        let below_solid = side_solid(assets, below_id, 4);
        if class == "BlockCrop" && below_class != "BlockFarmland" {
            self.set_block(state, pos, 0);
            return;
        }
        if matches!(
            class,
            "BlockPlant"
                | "BlockMushroom"
                | "BlockSapling"
                | "BlockFlower"
                | "BlockWaterLily"
                | "BlockBerryBush"
        ) {
            if !below_solid && below_class != "BlockFarmland" {
                self.set_block(state, pos, 0);
            }
            return;
        }
        if class == "BlockCoalPile" {
            self.tick_coal_pile_neighbours(state, assets, pos);
            return;
        }
        if class == "BlockSnowLayer" && !below_solid {
            self.set_block(state, pos, 0);
            return;
        }
        if class == "BlockTorch" {
            if code.ends_with("-up") {
                if !below_solid {
                    self.set_block(state, pos, 0);
                }
            } else {
                // Wall torches attach to the block opposite their
                // orientation and require that block's matching side to be
                // solid. A replaceable soil/gravel wall can still support a
                // torch in vanilla.
                let face = if code.ends_with("-north") {
                    Some(0)
                } else if code.ends_with("-east") {
                    Some(1)
                } else if code.ends_with("-south") {
                    Some(2)
                } else if code.ends_with("-west") {
                    Some(3)
                } else {
                    None
                };
                let supported = face.is_some_and(|face| {
                    let (dx, dz) = match face {
                        0 => (0, 1),
                        1 => (-1, 0),
                        2 => (0, -1),
                        _ => (1, 0),
                    };
                    let support_id = effective_block_id(state, (pos.0 + dx, pos.1, pos.2 + dz));
                    side_solid(assets, support_id, face as usize)
                });
                if !supported {
                    self.set_block(state, pos, 0);
                }
            }
            return;
        }
        if has_behavior(block, "UnstableFalling") {
            self.schedule(pos, TickKind::Falling, 1);
        }
    }

    /// `BlockCoalPile.OnNeighbourBlockChange`: break the pile when the block
    /// below can no longer hold it (a burning pile drops nothing), and
    /// extinguish it beside a `smothersFire` block or liquid.
    fn tick_coal_pile_neighbours(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
    ) {
        if !crate::session::coal_pile_can_rest_on(state, (pos.0, pos.1 - 1, pos.2)) {
            let burning = state.stations.station(pos).is_some_and(|station| {
                let data = station.data();
                data.kind == crate::stations::StationKind::CoalPile && data.gs_burning
            });
            if burning {
                state.stations.remove(pos);
            }
            self.set_block(state, pos, 0);
            return;
        }
        let smothers = |id: i32| {
            assets
                .block(id)
                .and_then(|block| block.attributes.as_deref())
                .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
                .and_then(|attrs| attrs.get("smothersFire").and_then(|v| v.as_bool()))
                .unwrap_or(false)
        };
        let smothered = [
            (0, 0, -1),
            (1, 0, 0),
            (0, 0, 1),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
        ]
        .into_iter()
        .map(|(dx, dy, dz)| (pos.0 + dx, pos.1 + dy, pos.2 + dz))
        .any(|npos| {
            smothers(self.solid_id_at(state, npos)) || smothers(self.liquid_id_at(state, npos))
        });
        if smothered && state.stations.extinguish_coal_pile(pos) {
            crate::session::broadcast_station(state, pos, None);
        }
    }

    /// Moves a coal pile's block entity with its falling block, as vanilla
    /// `EntityBlockFalling` carries the block entity tree. Returns false when
    /// the block is not a coal pile.
    fn fall_coal_pile(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        below: (i32, i32, i32),
        id: i32,
    ) -> bool {
        let Some(station) = state.stations.station(pos) else {
            return false;
        };
        let (inventory, burning, start, cokable) = {
            let data = station.data();
            if data.kind != crate::stations::StationKind::CoalPile {
                return false;
            }
            (
                data.inventory.clone(),
                data.gs_burning,
                data.gs_burn_start_hours,
                data.pile_cokable,
            )
        };
        state.stations.remove(pos);
        self.set_block(state, below, id);
        self.set_block(state, pos, 0);
        crate::session::ensure_station_for_block(state, below);
        if let Some(moved) = state.stations.station(below) {
            let mut data = moved.data();
            data.inventory = inventory;
            data.gs_burning = burning;
            data.gs_burn_start_hours = start;
            data.pile_cokable = cokable;
            data.dirty = true;
        }
        crate::session::refresh_coal_pile(state, below);
        true
    }

    /// Moves any other block entity with its falling block, as vanilla
    /// `EntityBlockFalling` carries the block entity tree: a falling ground
    /// storage pile keeps its stacks instead of spilling them. Returns false
    /// when there is no block entity at `pos`.
    fn fall_station(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        below: (i32, i32, i32),
        id: i32,
    ) -> bool {
        let Some(station) = state.stations.station(pos) else {
            return false;
        };
        let carried = station.data().clone();
        drop(station);
        // Removing first keeps the stacks from spilling when the block changes.
        state.stations.remove(pos);
        self.set_block(state, below, id);
        self.set_block(state, pos, 0);
        crate::session::ensure_station_for_block(state, below);
        if let Some(moved) = state.stations.station(below) {
            let mut data = moved.data();
            *data = carried;
            data.dirty = true;
        }
        true
    }

    fn tick_falling(&self, state: &ServerState, pos: (i32, i32, i32)) {
        if !state.config.allow_falling_blocks {
            return;
        }
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let id = effective_block_id(state, pos);
        let Some(block) = assets.block(id) else {
            return;
        };
        if !has_behavior(block, "UnstableFalling") {
            return;
        }
        let below = (pos.0, pos.1 - 1, pos.2);
        let below_id = effective_block_id(state, below);
        // Snow layers fall through water and plants but settle on solid
        // terrain. Note that `replacable` is a placement flag (soil is
        // replaceable by plants), not an air/fall-through flag.
        if below.1 < -64 {
            self.set_block(state, pos, 0);
            return;
        }
        if !can_fall_into(state, assets, below_id) {
            return;
        }
        if !self.fall_coal_pile(state, pos, below, id) && !self.fall_station(state, pos, below, id)
        {
            self.set_block(state, below, id);
            self.set_block(state, pos, 0);
        }
        self.schedule(below, TickKind::Falling, 1);
        self.schedule(below, TickKind::Support, 2);
    }

    fn block_sim(&self, assets: &AssetRegistry, id: i32) -> Arc<BlockSimData> {
        if let Some(cached) = self
            .block_data
            .lock()
            .expect("block sim cache")
            .get(&id)
            .cloned()
        {
            return cached;
        }
        let data = if id <= 0 {
            BlockSimData::air()
        } else if let Some(block) = assets.block(id) {
            let attrs = block
                .attributes
                .as_deref()
                .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok());
            let mut barrier = [0f32; 6];
            for (index, flag) in block.side_solid_flags.iter().take(6).enumerate() {
                barrier[index] = if *flag != 0 { 1.0 } else { 0.0 };
            }
            if let Some(values) = attrs
                .as_ref()
                .and_then(|attrs| attrs.get("liquidBarrierOnSides"))
                .and_then(|value| value.as_array())
            {
                for index in 0..6 {
                    if let Some(value) = values.get(index).and_then(|value| value.as_f64()) {
                        barrier[index] = value as f32;
                    }
                }
            }
            let code = block.code.as_deref().unwrap_or("");
            let family_code = code_without_parts(code, 2);
            let flow_part = code.rsplitn(3, '-').nth(1).unwrap_or("still");
            let flow = block
                .variant
                .iter()
                .find(|part| part.code.as_deref() == Some("flow"))
                .and_then(|part| part.value.clone())
                .unwrap_or_else(|| flow_part.to_string());
            let level = block.liquid_level.unwrap_or(0);
            let liquid_code = block
                .liquid_code
                .clone()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| family_code.clone());
            let liquid = if (1..=7).contains(&level) && !liquid_code.is_empty() {
                let behavior = block
                    .behaviors
                    .iter()
                    .find(|behavior| behavior.code.as_deref() == Some("FiniteSpreadingLiquid"))
                    .and_then(|behavior| {
                        behavior
                            .attributes
                            .as_deref()
                            .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
                    });
                let flow_speed = attrs
                    .as_ref()
                    .and_then(|attrs| attrs.get("flowSpeed"))
                    .and_then(|value| value.as_f64())
                    .unwrap_or(1.0) as f32;
                let base_length = match flow.as_str() {
                    "ne" | "nw" | "se" | "sw" => std::f32::consts::SQRT_2,
                    "n" | "e" | "s" | "w" | "d" => 1.0,
                    _ => 0.0,
                };
                let length = base_length * flow_speed;
                let flow_rate = if length < 2.0 {
                    1.0
                } else if length < 3.0 {
                    2.0
                } else {
                    length
                };
                let behavior_value = behavior.as_ref();
                Some(LiquidSim {
                    block_id: id,
                    replaceable: block.replacable.unwrap_or(0),
                    code: code.to_string(),
                    liquid_code,
                    family_code,
                    flow,
                    variant_type: block
                        .variant
                        .iter()
                        .find(|part| part.code.as_deref() == Some("type"))
                        .and_then(|part| part.value.clone()),
                    carver: behavior_value
                        .and_then(|value| value.get("carver"))
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false),
                    level,
                    flow_rate,
                    spread_delay_ms: behavior_value
                        .and_then(|value| value.get("spreadDelay"))
                        .and_then(|value| value.as_u64())
                        .unwrap_or(150),
                    collides_with: behavior_value
                        .and_then(|value| value.get("collidesWith"))
                        .and_then(|value| value.as_str())
                        .map(str::to_string),
                    source_replacement: behavior_value
                        .and_then(|value| value.get("sourceReplacementCode"))
                        .and_then(|value| value.as_str())
                        .map(str::to_string),
                    flowing_replacement: behavior_value
                        .and_then(|value| value.get("flowingReplacementCode"))
                        .and_then(|value| value.as_str())
                        .map(str::to_string),
                    multiply_spread: behavior_value
                        .and_then(|value| value.get("multiplySpread"))
                        .and_then(|value| value.as_bool())
                        .unwrap_or(true),
                })
            } else {
                None
            };
            BlockSimData {
                replaceable: block.replacable.unwrap_or(0),
                barrier,
                liquid,
            }
        } else {
            BlockSimData::air()
        };
        let data = Arc::new(data);
        self.block_data
            .lock()
            .expect("block sim cache")
            .insert(id, Arc::clone(&data));
        data
    }

    fn liquid_id_at(&self, state: &ServerState, pos: (i32, i32, i32)) -> i32 {
        let Some(assets) = state.assets.as_deref() else {
            return 0;
        };
        // Explicit fluid-layer edits win, including `Some(0)` which clears a
        // fluid that still exists in the loaded official chunk.
        if let Some(id) = state.world.liquid_edit(pos) {
            return id;
        }
        if state.world.official_solid_block(pos).is_some() {
            return state.world.official_fluid_block(pos).unwrap_or(0);
        }
        let id = effective_block_id(state, pos);
        if self.block_sim(assets, id).liquid.is_some() {
            id
        } else {
            0
        }
    }

    fn solid_id_at(&self, state: &ServerState, pos: (i32, i32, i32)) -> i32 {
        let Some(assets) = state.assets.as_deref() else {
            return 0;
        };
        if let Some(id) = state.world.edited_block(pos) {
            return if id != 0
                && assets
                    .block(id)
                    .is_some_and(crate::blocks::is_fluid_layer_block)
            {
                0
            } else {
                id
            };
        }
        if let Some(id) = state.world.official_solid_block(pos) {
            return id;
        }
        let id = effective_block_id(state, pos);
        if assets
            .block(id)
            .is_some_and(crate::blocks::is_fluid_layer_block)
        {
            0
        } else {
            id
        }
    }

    fn displaces_liquids(&self, assets: &AssetRegistry, id: i32) -> bool {
        let Some(block) = assets.block(id) else {
            return false;
        };
        let flags = &block.side_solid_flags;
        flags.len() >= 6 && [0usize, 1, 2, 3, 5].iter().all(|index| flags[*index] != 0)
    }

    fn liquid_data(&self, state: &ServerState, pos: (i32, i32, i32)) -> Option<LiquidSim> {
        let assets = state.assets.as_deref()?;
        let id = self.liquid_id_at(state, pos);
        if id <= 0 {
            return None;
        }
        self.block_sim(assets, id).liquid.clone()
    }

    fn barrier_height(&self, state: &ServerState, id: i32, face: usize) -> f32 {
        let Some(assets) = state.assets.as_deref() else {
            return 0.0;
        };
        if id <= 0 {
            return 0.0;
        }
        self.block_sim(assets, id).barrier[face.min(5)]
    }

    fn spread_delay_ticks(&self, state: &ServerState, id: i32) -> u64 {
        let Some(assets) = state.assets.as_deref() else {
            return 1;
        };
        let delay = self
            .block_sim(assets, id)
            .liquid
            .as_ref()
            .map(|liquid| liquid.spread_delay_ms)
            .unwrap_or(100);
        delay.div_ceil(100).max(1)
    }

    fn is_liquid_source_id(&self, state: &ServerState, id: i32) -> bool {
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        id > 0
            && self
                .block_sim(assets, id)
                .liquid
                .as_ref()
                .is_some_and(|liquid| liquid.level == 7)
    }

    fn collides_with(&self, state: &ServerState, a: i32, b: i32) -> bool {
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        if a <= 0 || b <= 0 {
            return false;
        }
        let da = self.block_sim(assets, a);
        let db = self.block_sim(assets, b);
        match (da.liquid.as_ref(), db.liquid.as_ref()) {
            (Some(a), Some(b)) => a.collides_with.as_deref() == Some(b.liquid_code.as_str()),
            _ => false,
        }
    }

    fn code_with_parts(
        &self,
        state: &ServerState,
        block: &LiquidSim,
        flow: &str,
        level: i32,
    ) -> Option<i32> {
        if level < 1 {
            return None;
        }
        let assets = state.assets.as_deref()?;
        assets
            .block_by_code(&format!("{}-{}-{}", block.family_code, flow, level))
            .and_then(|block| block.block_id)
    }

    fn get_liquid_block_id(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: &LiquidSim,
        liquid_level: i32,
    ) -> Option<i32> {
        if liquid_level < 1 {
            return None;
        }
        let mut dir = (0i32, 0i32);
        let mut any_side_free = false;
        for (code, dx, dz, diagonal) in CARDINALS {
            let npos = (pos.0 + dx, pos.1, pos.2 + dz);
            let nid = self.liquid_id_at(state, npos);
            let Some(assets) = state.assets.as_deref() else {
                continue;
            };
            let nblock = self.block_sim(assets, nid);
            let Some(nliquid) = nblock.liquid.as_ref() else {
                continue;
            };
            if nliquid.level != liquid_level && nblock.replaceable >= 6000 {
                let normal = if nliquid.level < liquid_level {
                    (dx, dz)
                } else {
                    (-dx, -dz)
                };
                if !diagonal {
                    let (own_face, opposite_face) = cardinal_faces(code);
                    any_side_free |=
                        self.barrier_height(state, self.solid_id_at(state, npos), opposite_face)
                            != 1.0;
                    any_side_free |=
                        self.barrier_height(state, self.solid_id_at(state, pos), own_face) != 1.0;
                }
                dir.0 += normal.0;
                dir.1 += normal.1;
            }
        }
        if dir.0.abs() > dir.1.abs() {
            dir.1 = 0;
        } else if dir.1.abs() > dir.0.abs() {
            dir.0 = 0;
        }
        dir.0 = dir.0.signum();
        dir.1 = dir.1.signum();
        let flow_dir = CARDINALS
            .iter()
            .find(|(_, dx, dz, _)| *dx == dir.0 && *dz == dir.1)
            .map(|(code, _, _, _)| *code);
        if let Some(flow) = flow_dir {
            return self.code_with_parts(state, block, flow, liquid_level);
        }
        let down = self.liquid_data(state, (pos.0, pos.1 - 1, pos.2));
        let up = self.liquid_data(state, (pos.0, pos.1 + 1, pos.2));
        let down_flowing = down
            .as_ref()
            .is_some_and(|data| data.flow == "d" && data.liquid_code == block.liquid_code);
        let up_flowing = up
            .as_ref()
            .is_some_and(|data| data.flow == "d" && data.liquid_code == block.liquid_code);
        if down_flowing || up_flowing || any_side_free {
            self.code_with_parts(state, block, "d", liquid_level)
        } else {
            self.code_with_parts(state, block, "still", liquid_level)
        }
    }

    fn set_liquid(&self, state: &ServerState, pos: (i32, i32, i32), id: i32) {
        if self.liquid_id_at(state, pos) == id {
            return;
        }
        state.world.set_liquid_block(pos, id);
        state.world.broadcast_fluid_edit(pos, id, None);
    }

    fn update_own_flow_dir(&self, state: &ServerState, pos: (i32, i32, i32)) {
        let Some(block) = self.liquid_data(state, pos) else {
            return;
        };
        let current = self.liquid_id_at(state, pos);
        let Some(target) = self.get_liquid_block_id(state, pos, &block, block.level) else {
            return;
        };
        if target != current {
            self.set_liquid(state, pos, target);
        }
    }

    fn tick_fluid(&self, state: &ServerState, pos: (i32, i32, i32)) {
        if let Some(block) = self.liquid_data(state, pos) {
            if block.carver {
                self.carve_rivulet_entry(state, pos);
                return;
            }
        }
        self.spread_and_update_liquid_levels(state, pos);
        let mut positions = vec![pos];
        for (_, dx, dz, _) in HORIZONTALS {
            positions.push((pos.0 + dx, pos.1, pos.2 + dz));
        }
        for position in positions {
            if self.liquid_id_at(state, position) != 0 {
                self.update_own_flow_dir(state, position);
            }
        }
    }

    fn spread_and_update_liquid_levels(&self, state: &ServerState, pos: (i32, i32, i32)) {
        let Some(our_block) = self.liquid_data(state, pos) else {
            return;
        };
        if our_block.level <= 0 || self.try_lowering_liquid_level(state, pos, &our_block) {
            return;
        }
        let down_pos = (pos.0, pos.1 - 1, pos.2);
        let below_solid = self.solid_id_at(state, down_pos);
        let our_solid = self.solid_id_at(state, pos);
        if (self.barrier_height(state, below_solid, 4) != 1.0
            && self.barrier_height(state, our_solid, 5) != 1.0
            && self.try_spread_downwards(state, pos, &our_block, our_solid))
            || our_block.level <= 1
        {
            return;
        }
        if !our_block.multiply_spread {
            let flow = our_block.flow.as_bytes();
            if self.other_liquid_on_side(
                state,
                pos,
                &our_block,
                flow.first().copied().unwrap_or(b's'),
            ) || (flow.len() > 1 && self.other_liquid_on_side(state, pos, &our_block, flow[1]))
            {
                return;
            }
        }
        let paths = self.find_downward_paths(state, pos, &our_block);
        if !paths.is_empty() {
            self.flow_toward_downward_paths(state, pos, &our_block, our_solid, paths);
            return;
        }
        self.try_spread_horizontal(state, pos, &our_block, our_solid);
        if our_block.level == 7 {
            return;
        }
        let nearby = self.count_nearby_source_blocks(state, pos, &our_block);
        if nearby < 3
            && (nearby != 2 || self.count_nearby_diagonal_sources(state, pos, &our_block) < 3)
        {
            return;
        }
        if let Some(more) =
            self.get_liquid_block_id(state, pos, &our_block, (our_block.level + 1).min(7))
        {
            self.set_liquid(state, pos, more);
            for (_, dx, dz, _) in CARDINALS {
                let npos = (pos.0 + dx, pos.1, pos.2 + dz);
                if self.liquid_id_at(state, npos) != 0 {
                    self.update_own_flow_dir(state, npos);
                }
            }
        }
    }

    fn other_liquid_on_side(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: &LiquidSim,
        dir: u8,
    ) -> bool {
        let index = match dir {
            b'n' => 0,
            b'e' => 1,
            b's' => 2,
            b'w' => 3,
            _ => return false,
        };
        let (_, dx, dz, _) = CARDINALS[index];
        let npos = (pos.0 + dx, pos.1, pos.2 + dz);
        let Some(other) = self.liquid_data(state, npos) else {
            return false;
        };
        other.liquid_code != block.liquid_code
    }

    fn count_nearby_source_blocks(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: &LiquidSim,
    ) -> i32 {
        let mut count = 0;
        for (_, dx, dz, _) in HORIZONTALS {
            let npos = (pos.0 + dx, pos.1, pos.2 + dz);
            let Some(other) = self.liquid_data(state, npos) else {
                continue;
            };
            if other.liquid_code == block.liquid_code && other.level == 7 {
                count += 1;
            }
        }
        count
    }

    fn count_nearby_diagonal_sources(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: &LiquidSim,
    ) -> i32 {
        let mut count = 0;
        for (_, dx, dz, diagonal) in CARDINALS {
            if !diagonal {
                continue;
            }
            let npos = (pos.0 + dx, pos.1, pos.2 + dz);
            let Some(other) = self.liquid_data(state, npos) else {
                continue;
            };
            if other.liquid_code == block.liquid_code && other.level == 7 {
                count += 1;
            }
        }
        count
    }

    fn try_lowering_liquid_level(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: &LiquidSim,
    ) -> bool {
        if block.level == 7 {
            return false;
        }
        let (max_level, fed_by_one) = self.get_max_neighbour_liquid_level(state, pos, block);
        if max_level <= block.level || !fed_by_one {
            self.lower_liquid_level(state, pos, block);
            return true;
        }
        if !block.multiply_spread && block.flow != "d" {
            for (index, (_, dx, dz, _)) in HORIZONTALS.iter().enumerate() {
                let npos = (pos.0 + dx, pos.1, pos.2 + dz);
                if self.has_better_flow_direction(state, npos, pos, block)
                    && self.has_one_feed(state, pos, block, OPPOSITE_FACE[index])
                {
                    self.lower_liquid_level(state, pos, block);
                    return true;
                }
            }
        }
        false
    }

    fn get_max_neighbour_liquid_level(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: &LiquidSim,
    ) -> (i32, bool) {
        let our_solid = self.solid_id_at(state, pos);
        let up = (pos.0, pos.1 + 1, pos.2);
        let up_liquid = self.liquid_data(state, up);
        if up_liquid
            .as_ref()
            .is_some_and(|other| other.liquid_code == block.liquid_code)
            && self.barrier_height(state, our_solid, 4) == 0.0
            && self.barrier_height(state, self.solid_id_at(state, up), 5) == 0.0
        {
            return (7, true);
        }
        let mut level = 0;
        let mut fed = false;
        for (face, (_, dx, dz, _)) in HORIZONTALS.iter().enumerate() {
            let npos = (pos.0 + dx, pos.1, pos.2 + dz);
            let Some(other) = self.liquid_data(state, npos) else {
                continue;
            };
            if other.liquid_code != block.liquid_code {
                continue;
            }
            if other.level == block.level + 1 {
                fed = true;
            }
            if self.barrier_height(state, our_solid, face) < other.level as f32 / 7.0
                && self.barrier_height(state, self.solid_id_at(state, npos), OPPOSITE_FACE[face])
                    < other.level as f32 / 7.0
            {
                level = level.max(other.level);
            }
        }
        (level, fed)
    }

    fn lower_liquid_level(&self, state: &ServerState, pos: (i32, i32, i32), block: &LiquidSim) {
        if let Some(less) = self.get_liquid_block_id(state, pos, block, block.level - 1) {
            self.spread_liquid(state, pos, less);
        } else {
            self.set_liquid(state, pos, 0);
        }
        for (_, dx, dy, dz) in [(0, 0, 0, 0), (0, 0, 0, 0)] {
            let _ = (dx, dy, dz);
        }
        for (_, dx, dy, dz) in ALL_FACES {
            let npos = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
            if self.liquid_id_at(state, npos) != 0 {
                self.schedule(
                    npos,
                    TickKind::Fluid,
                    self.spread_delay_ticks(state, self.liquid_id_at(state, npos)),
                );
            }
        }
    }

    fn has_better_flow_direction(
        &self,
        state: &ServerState,
        our_pos: (i32, i32, i32),
        _npos: (i32, i32, i32),
        block: &LiquidSim,
    ) -> bool {
        let Some(neighbor) = self.liquid_data(state, our_pos) else {
            return false;
        };
        if neighbor.liquid_code != block.liquid_code {
            return false;
        }
        if neighbor.flow != "d" && neighbor.level < 6 {
            return false;
        }
        let flag = self.barrier_height(
            state,
            self.solid_id_at(state, (our_pos.0, our_pos.1 - 1, our_pos.2)),
            4,
        ) < neighbor.level as f32 / 7.0;
        if flag {
            return true;
        }
        // Vanilla mutates the position upward before this check.
        let above = (our_pos.0, our_pos.1 + 1, our_pos.2);
        let our_solid = self.solid_id_at(state, above);
        self.can_spread_into_block(
            state,
            above,
            our_solid,
            &neighbor,
            (above.0, above.1 - 1, above.2),
            5,
        )
    }

    fn has_one_feed(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: &LiquidSim,
        skip_direction: usize,
    ) -> bool {
        let mut feeds = 0;
        for (index, (_, dx, dz, _)) in HORIZONTALS.iter().enumerate() {
            let npos = if index == skip_direction {
                (pos.0, pos.1 + 1, pos.2)
            } else {
                (pos.0 + dx, pos.1, pos.2 + dz)
            };
            let Some(other) = self.liquid_data(state, npos) else {
                continue;
            };
            if other.liquid_code == block.liquid_code && other.level > block.level {
                feeds += 1;
            }
        }
        feeds == 1
    }

    fn try_spread_downwards(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: &LiquidSim,
        our_solid: i32,
    ) -> bool {
        let npos = (pos.0, pos.1 - 1, pos.2);
        let below_liquid = self.liquid_id_at(state, npos);
        if self.can_spread_into_block(state, pos, our_solid, block, npos, 5) {
            if self.collides_with(state, block.block_id, below_liquid) {
                let replacement = self.replacement_liquid_block(state, below_liquid);
                if let Some(replacement) = replacement {
                    self.replace_liquid_block(
                        state,
                        below_liquid,
                        npos,
                        replacement,
                        self.spread_delay_ticks(state, block.block_id),
                    );
                    self.try_find_source_and_spread(state, npos, block);
                }
            } else {
                let mut fill_with_source = false;
                if block.level == 7 {
                    if self.count_nearby_source_blocks(state, npos, block) > 1 {
                        fill_with_source = true;
                    } else {
                        let below = (npos.0, npos.1 - 1, npos.2);
                        if self.barrier_height(state, self.solid_id_at(state, below), 4) == 1.0
                            || self.barrier_height(state, our_solid, 5) == 1.0
                            || self.is_liquid_source_id(state, self.liquid_id_at(state, below))
                        {
                            fill_with_source =
                                self.count_nearby_source_blocks(state, pos, block) >= 2;
                        }
                    }
                }
                let target = if fill_with_source {
                    block.block_id
                } else {
                    self.code_with_parts(state, block, "d", 6).unwrap_or(0)
                };
                self.spread_liquid(state, npos, target);
                if !block.multiply_spread {
                    self.remove_other_lower_neighbours(state, pos, 5, block);
                }
            }
            return true;
        }
        if block.level == 7 {
            return !self.is_liquid_source_id(state, below_liquid);
        }
        true
    }

    fn try_spread_horizontal(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: &LiquidSim,
        our_solid: i32,
    ) {
        if !block.multiply_spread {
            let index = murmur_hash3_mod(pos.0, pos.1, pos.2, SHUFFLE_TABLE.len() as i32) as usize;
            let shuffled = SHUFFLE_TABLE[index];
            let mut found_face = None;
            for i in 0..4 {
                let face = ((shuffled >> (i * 2)) & 3) as usize;
                let (_, dx, dz, _) = HORIZONTALS[face];
                if self.try_spread_into_block(
                    state,
                    pos,
                    our_solid,
                    block,
                    (pos.0 + dx, pos.1, pos.2 + dz),
                    FACE_INDEX[face],
                ) {
                    found_face = Some(FACE_INDEX[face]);
                    break;
                }
            }
            if let Some(face) = found_face {
                self.remove_other_lower_neighbours(state, pos, face, block);
            }
        } else {
            for (face, (_, dx, dz, _)) in HORIZONTALS.iter().enumerate() {
                self.try_spread_into_block(
                    state,
                    pos,
                    our_solid,
                    block,
                    (pos.0 + dx, pos.1, pos.2 + dz),
                    face,
                );
            }
        }
    }

    fn remove_other_lower_neighbours(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        path_face: usize,
        block: &LiquidSim,
    ) {
        for (face, (_, dx, dz, _)) in HORIZONTALS.iter().enumerate() {
            if face == path_face {
                continue;
            }
            let npos = (pos.0 + dx, pos.1, pos.2 + dz);
            let Some(neighbor) = self.liquid_data(state, npos) else {
                continue;
            };
            if neighbor.liquid_code == block.liquid_code
                && (neighbor.level < block.level
                    || (path_face == 5 && neighbor.level == block.level))
            {
                self.set_liquid(state, npos, 0);
            }
        }
    }

    fn try_spread_into_block(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        our_solid: i32,
        block: &LiquidSim,
        npos: (i32, i32, i32),
        facing: usize,
    ) -> bool {
        let can = self.can_spread_into_block(state, pos, our_solid, block, npos, facing);
        if !can {
            return false;
        }
        let neighbor_liquid = self.liquid_id_at(state, npos);
        if self.collides_with(state, block.block_id, neighbor_liquid) {
            if let Some(replacement) = self.replacement_liquid_block(state, neighbor_liquid) {
                self.replace_liquid_block(
                    state,
                    neighbor_liquid,
                    npos,
                    replacement,
                    self.spread_delay_ticks(state, block.block_id),
                );
            }
        } else {
            let less = self
                .get_liquid_block_id(state, npos, block, block.level - 1)
                .unwrap_or(0);
            self.spread_liquid(state, npos, less);
        }
        true
    }

    fn can_spread_into_block(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        our_solid: i32,
        block: &LiquidSim,
        npos: (i32, i32, i32),
        facing: usize,
    ) -> bool {
        if self.barrier_height(state, our_solid, facing) >= block.level as f32 / 7.0 {
            return false;
        }
        if self.barrier_height(state, self.solid_id_at(state, npos), OPPOSITE_FACE[facing])
            >= block.level as f32 / 7.0
        {
            return false;
        }
        let neighbor_liquid_id = self.liquid_id_at(state, npos);
        let neighbor_solid_id = self.solid_id_at(state, npos);
        let neighbor_solid = {
            let assets = state.assets.as_deref().unwrap();
            self.block_sim(assets, neighbor_solid_id)
        };
        if neighbor_liquid_id != 0 {
            let Some(assets) = state.assets.as_deref() else {
                return false;
            };
            let neighbor_liquid = self.block_sim(assets, neighbor_liquid_id);
            let Some(neighbor) = neighbor_liquid.liquid.as_ref() else {
                return false;
            };
            if neighbor.liquid_code == block.liquid_code {
                if block.level != 7 && block.flow_rate != neighbor.flow_rate {
                    if block.flow_rate < neighbor.flow_rate {
                        if neighbor.level <= block.level {
                            return true;
                        }
                        if npos.1 < pos.1 {
                            return true;
                        }
                    }
                    return false;
                }
                if block.level == 7 {
                    return neighbor.level < block.level;
                }
                if neighbor.level >= block.level {
                    if facing == 5 {
                        return neighbor.flow != "d";
                    }
                    return false;
                }
                return true;
            }
            if neighbor.level == 7 && !self.collides_with(state, block.block_id, neighbor_liquid_id)
            {
                return false;
            }
            if neighbor_liquid_id != 0 {
                return neighbor_liquid.replaceable >= block.replaceable;
            }
        }
        if neighbor_solid_id != 0 {
            return neighbor_solid.replaceable >= block.replaceable;
        }
        block.level > 1 || facing == 5
    }

    fn carve_rivulet_entry(&self, state: &ServerState, pos: (i32, i32, i32)) {
        let Some(block) = self.liquid_data(state, pos) else {
            return;
        };
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let Some(variant) = block.variant_type.as_deref() else {
            return;
        };
        let code = format!("{variant}-still-7");
        let Some(water) = assets.block_by_code(&code).and_then(|block| block.block_id) else {
            return;
        };
        self.set_liquid(state, pos, water);
        let Some(water_block) = self.liquid_data(state, pos) else {
            return;
        };
        self.carve_rivulet(state, pos, &water_block);
    }

    fn carve_rivulet(&self, state: &ServerState, start: (i32, i32, i32), block: &LiquidSim) {
        if block.level == 0 {
            return;
        }
        let Some(path) = self.find_carve_path(state, start, block) else {
            return;
        };
        let mut lblock = block.clone();
        let mut recurse_from = start;
        for index in 1..path.len() {
            let mut pos = path[index];
            if index == 1 && !self.place_river(state, pos, Some(&lblock)) {
                return;
            }
            // `BlockPos.Down()` mutates: walk down through non-solid blocks,
            // filling each cell with falling water level 6.
            pos.1 -= 1;
            let mut below = self.solid_id_at(state, pos);
            while pos.1 > 0 && !self.side_solid_any(state, below) {
                self.set_liquid(state, pos, 0);
                let falling = self.code_with_parts(state, &lblock, "d", 6).unwrap_or(0);
                self.set_liquid(state, pos, falling);
                pos.1 -= 1;
                below = self.solid_id_at(state, pos);
            }
            lblock = self
                .get_liquid_block_id(state, pos, &lblock, 6)
                .and_then(|id| {
                    let assets = state.assets.as_deref()?;
                    self.block_sim(assets, id).liquid.clone()
                })
                .unwrap_or_else(|| LiquidSim {
                    block_id: 0,
                    replaceable: 0,
                    code: String::new(),
                    liquid_code: String::new(),
                    family_code: String::new(),
                    flow: String::new(),
                    variant_type: None,
                    carver: false,
                    level: 0,
                    flow_rate: 1.0,
                    spread_delay_ms: 150,
                    collides_with: None,
                    source_replacement: None,
                    flowing_replacement: None,
                    multiply_spread: true,
                });
            if !self.place_river(state, pos, Some(&lblock)) {
                return;
            }
            recurse_from = pos;
        }
        self.carve_rivulet(state, recurse_from, &lblock);
    }

    fn side_solid_any(&self, state: &ServerState, id: i32) -> bool {
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        if id <= 0 {
            return false;
        }
        self.block_sim(assets, id)
            .barrier
            .iter()
            .any(|value| *value != 0.0)
    }

    fn place_river(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: Option<&LiquidSim>,
    ) -> bool {
        self.set_block(state, pos, 0);
        self.set_block(state, (pos.0, pos.1 + 1, pos.2), 0);
        let mut below_pos = (pos.0, pos.1 - 1, pos.2);
        let mut below = self.solid_id_at(state, below_pos);
        while below_pos.1 > 0 && !self.side_solid_any(state, below) {
            below_pos.1 -= 1;
            below = self.solid_id_at(state, below_pos);
        }
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        let Some(muddy) = assets
            .block_by_code("muddygravel")
            .and_then(|block| block.block_id)
        else {
            return false;
        };
        self.set_block(state, below_pos, muddy);
        let Some(block) = block else {
            return false;
        };
        if block.level <= 0 {
            return false;
        }
        let Some(less) = self.get_liquid_block_id(state, pos, block, block.level - 1) else {
            return false;
        };
        self.set_liquid(state, pos, less);
        true
    }

    fn find_carve_path(
        &self,
        state: &ServerState,
        start: (i32, i32, i32),
        block: &LiquidSim,
    ) -> Option<Vec<(i32, i32, i32)>> {
        let mut queue: VecDeque<(i32, i32, i32)> = VecDeque::new();
        let mut parents: HashMap<(i32, i32, i32), (i32, i32, i32)> = HashMap::new();
        let mut checked: HashSet<(i32, i32, i32)> = HashSet::new();
        queue.push_back(start);
        parents.insert(start, start);
        let max_dist = 7;
        while let Some(pos) = queue.pop_front() {
            checked.insert(pos);
            let dist = manhattan(pos, start);
            if dist > max_dist {
                continue;
            }
            for (face, (_, dx, dz, _)) in HORIZONTALS.iter().enumerate() {
                let npos = (pos.0 + dx, pos.1, pos.2 + dz);
                if self.barrier_height(state, self.solid_id_at(state, npos), OPPOSITE_FACE[face])
                    >= (block.level - dist) as f32 / 7.0
                {
                    continue;
                }
                if dist <= 0
                    || !self.side_solid_any(
                        state,
                        self.solid_id_at(state, (npos.0, npos.1 + 1, npos.2)),
                    )
                {
                    if !self.side_solid_any(
                        state,
                        self.solid_id_at(state, (npos.0, npos.1 - 1, npos.2)),
                    ) {
                        let mut path = vec![npos];
                        let mut cursor = pos;
                        while cursor != start {
                            path.push(cursor);
                            cursor = *parents.get(&cursor).unwrap_or(&start);
                        }
                        path.push(start);
                        path.reverse();
                        return Some(path);
                    }
                    if !checked.contains(&npos) {
                        parents.entry(npos).or_insert(pos);
                        queue.push_back(npos);
                    }
                }
            }
        }
        None
    }

    fn find_downward_paths(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: &LiquidSim,
    ) -> Vec<((i32, i32, i32), i32)> {
        let mut paths: Vec<((i32, i32, i32), i32)> = Vec::new();
        let mut shortest = 99;
        let mut queue = VecDeque::new();
        for (dx, dz) in down_paths() {
            let below = (pos.0 + dx, pos.1 - 1, pos.2 + dz);
            let below_solid = self.solid_id_at(state, below);
            let above_pos = (pos.0 + dx, pos.1, pos.2 + dz);
            let above_liquid = self.liquid_id_at(state, above_pos);
            let above_solid = self.solid_id_at(state, above_pos);
            let Some(assets) = state.assets.as_deref() else {
                continue;
            };
            let below_block = self.block_sim(assets, below_solid);
            let above_block = self.block_sim(assets, above_solid);
            if self
                .liquid_data(state, above_pos)
                .map(|liquid| liquid.level >= block.level)
                .unwrap_or(false)
                || below_block.replaceable < 5000
                || above_block.replaceable < 5000
                || (block.code.starts_with("rapidwater-")
                    && above_liquid != 0
                    && self
                        .block_sim(assets, above_liquid)
                        .liquid
                        .as_ref()
                        .is_some_and(|liquid| liquid.code.starts_with("water-")))
            {
                continue;
            }
            queue.push_back(above_pos);
            if let Some(found) = self.bfs_search_path(state, &mut queue, pos, block) {
                let dist = manhattan(found, above_pos);
                if dist == 1 && block.level < 7 {
                    return vec![(found, dist)];
                }
                paths.push((found, dist));
                shortest = shortest.min(dist);
            }
        }
        paths.retain(|(_, dist)| *dist <= shortest);
        paths
    }

    fn bfs_search_path(
        &self,
        state: &ServerState,
        queue: &mut VecDeque<(i32, i32, i32)>,
        origin: (i32, i32, i32),
        block: &LiquidSim,
    ) -> Option<(i32, i32, i32)> {
        let mut seen = HashSet::new();
        while let Some(pos) = queue.pop_front() {
            if !seen.insert(pos) {
                continue;
            }
            let cur_dist = manhattan(pos, origin);
            let cur_solid = self.solid_id_at(state, pos);
            for (face, (_, dx, dz, _)) in HORIZONTALS.iter().enumerate() {
                let npos = (pos.0 + dx, pos.1, pos.2 + dz);
                let dist = manhattan(npos, origin);
                if dist <= cur_dist
                    && self.barrier_height(state, cur_solid, face)
                        < (block.level - cur_dist) as f32 / 7.0
                    && self.barrier_height(
                        state,
                        self.solid_id_at(state, npos),
                        OPPOSITE_FACE[face],
                    ) < (block.level - cur_dist) as f32 / 7.0
                {
                    if dist == 0 {
                        return Some(pos);
                    }
                    queue.push_back(npos);
                }
            }
        }
        None
    }

    fn flow_toward_downward_paths(
        &self,
        state: &ServerState,
        pos: (i32, i32, i32),
        block: &LiquidSim,
        our_solid: i32,
        mut paths: Vec<((i32, i32, i32), i32)>,
    ) {
        if !block.multiply_spread {
            for index in (1..paths.len()).rev() {
                let swap = (self.next_rand() as usize) % (index + 1);
                paths.swap(index, swap);
            }
        }
        for (target, _) in paths {
            let facing = facing_from(target, pos);
            if let Some(face) = facing {
                if !self.can_spread_into_block(state, pos, our_solid, block, target, face) {
                    continue;
                }
                let neighbor = self.liquid_id_at(state, target);
                if self.collides_with(state, block.block_id, neighbor) {
                    if let Some(replacement) = self.replacement_liquid_block(state, neighbor) {
                        self.replace_liquid_block(
                            state,
                            neighbor,
                            target,
                            replacement,
                            self.spread_delay_ticks(state, block.block_id),
                        );
                    }
                } else {
                    let less = self
                        .get_liquid_block_id(state, target, block, block.level - 1)
                        .unwrap_or(0);
                    self.spread_liquid(state, target, less);
                }
            }
            if !block.multiply_spread {
                self.remove_other_lower_neighbours(state, pos, facing.unwrap_or(5), block);
                break;
            }
        }
    }

    fn spread_liquid(&self, state: &ServerState, pos: (i32, i32, i32), id: i32) {
        if id == 0 {
            self.set_liquid(state, pos, 0);
            return;
        }
        self.set_liquid(state, pos, id);
        let delay = self.spread_delay_ticks(state, id);
        self.schedule(pos, TickKind::Fluid, delay);
        // Vanilla `SpreadLiquid` calls `TryReplaceNearbyLiquidBlocks` with the
        // liquid that was just placed. The replacement code is therefore
        // selected from the placed liquid, not from the colliding neighbour.
        for (_, dx, dz, _) in HORIZONTALS {
            let npos = (pos.0 + dx, pos.1, pos.2 + dz);
            let neighbor = self.liquid_id_at(state, npos);
            if self.collides_with(state, id, neighbor) {
                if let Some(replacement) = self.replacement_liquid_block(state, id) {
                    self.replace_liquid_block(state, id, npos, replacement, delay);
                }
            }
        }
    }

    fn replacement_liquid_block(&self, state: &ServerState, id: i32) -> Option<i32> {
        let assets = state.assets.as_deref()?;
        let data = self.block_sim(assets, id);
        let liquid = data.liquid.as_ref()?;
        let code = if liquid.level == 7 {
            liquid.source_replacement.as_deref()
        } else {
            liquid.flowing_replacement.as_deref()
        }?;
        assets.block_by_code(code).and_then(|block| block.block_id)
    }

    fn replace_liquid_block(
        &self,
        state: &ServerState,
        _liquid_id: i32,
        pos: (i32, i32, i32),
        replacement: i32,
        delay: u64,
    ) {
        // `RemoveOtherLowerNeighbours` may have already cleared the liquid.
        self.set_liquid(state, pos, 0);
        self.set_block(state, pos, replacement);
        // `UpdateNeighbouringLiquids(pos, world, null, null)`: down, up and
        // all eight horizontal cardinals get another delayed update.
        self.schedule((pos.0, pos.1 - 1, pos.2), TickKind::Fluid, delay);
        self.schedule((pos.0, pos.1 + 1, pos.2), TickKind::Fluid, delay);
        for (_, dx, dz, _) in CARDINALS {
            let npos = (pos.0 + dx, pos.1, pos.2 + dz);
            if self.liquid_id_at(state, npos) != 0 {
                self.schedule(npos, TickKind::Fluid, delay);
            }
        }
        self.steam_particles(state, pos);
        let packet = packets::sound(
            "sounds/sizzle",
            pos.0 as f64 + 0.5,
            pos.1 as f64 + 0.5,
            pos.2 as f64 + 0.5,
            1.0,
            16.0,
            1.0,
            0,
        );
        let frame: Arc<[u8]> = packets::frame(&packet, state.config.compress_packets()).into();
        state.world.broadcast_around(center(pos), 16.0, frame, None);
    }

    fn steam_particles(&self, state: &ServerState, pos: (i32, i32, i32)) {
        let data = steam_particle_data(pos);
        let packet = packets::spawn_particles("simple", data);
        let frame: Arc<[u8]> = packets::frame(&packet, state.config.compress_packets()).into();
        state.world.broadcast_around(center(pos), 32.0, frame, None);
    }

    fn try_find_source_and_spread(
        &self,
        state: &ServerState,
        start: (i32, i32, i32),
        block: &LiquidSim,
    ) -> bool {
        let mut pos = (start.0, start.1 + 1, start.2);
        while self.liquid_id_at(state, pos) != 0 {
            let Some(data) = self.liquid_data(state, pos) else {
                return false;
            };
            if data.level == 7 {
                let solid = self.solid_id_at(state, pos);
                self.try_spread_horizontal(state, pos, &data, solid);
                return true;
            }
            pos.1 += 1;
        }
        let _ = block;
        false
    }
    pub(crate) fn set_block(&self, state: &ServerState, pos: (i32, i32, i32), id: i32) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        // Fluid blocks always live in the fluid layer, matching
        // `BlockAccessorBase.SetBlockInternal` for `ForFluidsLayer` blocks.
        if assets
            .block(id)
            .is_some_and(crate::blocks::is_fluid_layer_block)
        {
            self.set_liquid(state, pos, id);
            // `BlockAccessor.SetBlock` triggers neighbour updates for placed
            // fluids, which is what starts `FiniteSpreadingLiquid`. Command
            // and bucket paths both go through here, so scheduling must not
            // depend on the caller.
            self.on_block_change(state, pos);
            return;
        }
        let old = effective_block_id(state, pos);
        if old == id {
            return;
        }
        self.transient_due
            .lock()
            .expect("transient lock")
            .remove(&pos);
        if old != 0 && state.stations.station(pos).is_some() {
            // Fluids/fire can destroy a chest or barrel. Drop its contents
            // instead of silently deleting the station inventory.
            let drops = state.stations.remove(pos);
            let base = center(pos);
            for stack in drops {
                let count = stack.stack_size.unwrap_or(0).max(1);
                for _ in 0..count {
                    let mut piece = stack.clone();
                    piece.stack_size = Some(1);
                    let outcome = state
                        .entities
                        .spawn_item_unmerged(piece, base, (0.0, 0.1, 0.0));
                    if let Some(frame) = outcome.spawn_frame {
                        state
                            .world
                            .broadcast_around(outcome.position, 64.0, frame, None);
                    } else if let Some(frame) = outcome.update_frame {
                        state
                            .world
                            .broadcast_around(outcome.position, 64.0, frame, None);
                    }
                }
            }
        }
        state.world.set_block(pos, id);
        state.world.broadcast_block_edit(pos, id, None);
        // Vanilla `Block.DisplacesLiquids` clears the fluid layer when a
        // fully solid block is placed into water.
        if id != 0 && self.displaces_liquids(assets, id) {
            let liquid = self.liquid_id_at(state, pos);
            if liquid != 0 {
                state.world.set_liquid_block(pos, 0);
                state.world.broadcast_fluid_edit(pos, 0, None);
            }
        }
        self.schedule(pos, TickKind::Support, 1);
        self.schedule(pos, TickKind::Falling, 1);
        self.schedule(pos, TickKind::Fluid, 1);
        let above = (pos.0, pos.1 + 1, pos.2);
        self.schedule(above, TickKind::Support, 1);
        self.schedule(above, TickKind::Falling, 1);
        for (dx, dy, dz) in [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ] {
            let neighbor = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
            let neighbor_fluid = self.liquid_id_at(state, neighbor);
            if neighbor_fluid != 0 {
                self.schedule(
                    neighbor,
                    TickKind::Fluid,
                    self.spread_delay_ticks(state, neighbor_fluid),
                );
            }
            if is_falling_block(state, neighbor) {
                self.schedule(neighbor, TickKind::Falling, 1);
            }
            // `OnNeighbourBlockChange` reaches every face; coal piles react
            // to side and top changes (extinguishing liquids) as well.
            if state.world.coal_pile_layers(neighbor) > 0 {
                self.schedule(neighbor, TickKind::Support, 1);
            }
        }
    }
    /// Vanilla `BlockBehaviorUnstableRock.OnBlockBroken`: only unstable rock
    /// (and unstable ore) triggers a neighbour collapse check.
    pub fn on_block_broken(&self, state: &ServerState, pos: (i32, i32, i32), broken_id: i32) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        if assets
            .block(broken_id)
            .is_none_or(|block| unstable_rock_props(block).is_none())
        {
            return;
        }
        self.check_cave_in(state, pos);
    }

    /// Vanilla `BlockBehaviorUnstableRock.checkCollapsibleNeighbours`: check up
    /// to three random neighbours after a block is broken.
    pub fn check_cave_in(&self, state: &ServerState, pos: (i32, i32, i32)) {
        if !state.config.cave_ins || !state.config.allow_falling_blocks {
            return;
        }
        let mut faces = [
            (0, 0, -1),
            (1, 0, 0),
            (0, 0, 1),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
        ];
        for index in (1..faces.len()).rev() {
            let swap = (self.rand_f64() * (index + 1) as f64) as usize;
            faces.swap(index, swap.min(index));
        }
        for (dx, dy, dz) in faces.into_iter().take(3) {
            if self.check_collapsible(state, (pos.0 + dx, pos.1 + dy, pos.2 + dz)) {
                break;
            }
        }
    }

    /// Stable-most support beam distance, exactly the 3D point-to-segment
    /// distance used by `ModSystemSupportBeamPlacer`.
    fn beam_support_distance(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
    ) -> f64 {
        let point = [pos.0 as f64, pos.1 as f64, pos.2 as f64];
        let mut nearest = 99999.0f64;
        for ((bx, by, bz), beams) in state.world.all_support_beams() {
            for beam in beams {
                let start = [
                    bx as f64 + f64::from(beam.start[0]),
                    by as f64 + f64::from(beam.start[1]),
                    bz as f64 + f64::from(beam.start[2]),
                ];
                let end = [
                    bx as f64 + f64::from(beam.end[0]),
                    by as f64 + f64::from(beam.end[1]),
                    bz as f64 + f64::from(beam.end[2]),
                ];
                let dy = (end[1] - start[1]).abs();
                let length =
                    ((end[0] - start[0]).powi(2) + dy.powi(2) + (end[2] - start[2]).powi(2)).sqrt();
                // Vanilla accepts a beam when at least one endpoint is
                // vertically supported. Steep/vertical beams only need one
                // stable end; shallow beams need both.
                let stable = if length * 1.5 < dy {
                    self.beam_endpoint_stable(state, assets, start)
                        || self.beam_endpoint_stable(state, assets, end)
                } else {
                    self.beam_endpoint_stable(state, assets, start)
                        && self.beam_endpoint_stable(state, assets, end)
                };
                if !stable {
                    continue;
                }
                nearest = nearest.min(distance_to_segment(point, start, end));
            }
        }
        nearest
    }

    fn beam_endpoint_stable(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        point: [f64; 3],
    ) -> bool {
        let at = |x: f64, y: f64, z: f64| (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let block = at(point[0], point[1], point[2]);
        if self.vertical_support_strength(state, assets, block) > 0 {
            return true;
        }
        let low = at(point[0] - 0.0625, point[1], point[2] - 0.0625);
        if self.vertical_support_strength(state, assets, low) > 0 {
            return true;
        }
        let high = at(point[0] + 0.0625, point[1], point[2] + 0.0625);
        self.vertical_support_strength(state, assets, high) > 0
    }

    fn check_collapsible(&self, state: &ServerState, pos: (i32, i32, i32)) -> bool {
        if !state.config.cave_ins || !state.config.allow_falling_blocks {
            return false;
        }
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        let id = effective_block_id(state, pos);
        let Some(block) = assets.block(id) else {
            return false;
        };
        let Some(props) = unstable_rock_props(block) else {
            return false;
        };
        let (supports, unconnected, instability) =
            self.search_collapsible(state, assets, pos, props.max_support_distance);
        if !unconnected {
            if self.rand_f64() + 0.001 > f64::from(instability) {
                return false;
            }
            if self.rand_f64() > f64::from(props.collapse_chance) {
                return false;
            }
        }
        self.collapse_unstable_rock(state, assets, pos, &supports);
        true
    }

    fn search_collapsible(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        max_support_distance: f32,
    ) -> (Vec<((i32, i32, i32), i32)>, bool, f32) {
        let (supports, unconnected) = self.get_nearest_vertical_supports(state, assets, pos);
        let mut nearest = 9999.0f32;
        for ((sx, _, sz), width) in &supports {
            let dx = (*sx - pos.0) as f32;
            let dz = (*sz - pos.2) as f32;
            let dist = (dx * dx + dz * dz - (*width - 1).max(0) as f32)
                .max(0.0)
                .sqrt();
            nearest = nearest.min(dist);
        }
        // Vanilla `ModSystemSupportBeamPlacer.GetStableMostBeam`.
        nearest = nearest.min(self.beam_support_distance(state, assets, pos) as f32);
        let instability = (nearest / max_support_distance.max(0.01)).clamp(0.0, 99.0);
        (supports, unconnected, instability)
    }

    fn vertical_support_strength(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
    ) -> i32 {
        for i in 1..=4 {
            let y = (pos.1 - i).max(0);
            let id = effective_block_id(state, (pos.0, y, pos.2));
            let Some(block) = assets.block(id) else {
                return 0;
            };
            let stabilization = block
                .attributes
                .as_deref()
                .and_then(|attributes| serde_json::from_str::<serde_json::Value>(attributes).ok())
                .and_then(|value| value.get("unstableRockStabilization")?.as_i64())
                .unwrap_or(0) as i32;
            if stabilization > 0 {
                return stabilization;
            }
            if !side_solid(assets, id, 4) || !side_solid(assets, id, 5) {
                return 0;
            }
        }
        1
    }

    fn get_nearest_vertical_supports(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        start: (i32, i32, i32),
    ) -> (Vec<((i32, i32, i32), i32)>, bool) {
        let mut supports = Vec::new();
        let strength = self.vertical_support_strength(state, assets, start);
        if strength > 0 {
            supports.push((start, strength));
            return (supports, false);
        }
        let mut unconnected = true;
        let mut queue = VecDeque::from([start]);
        let mut visited = HashSet::new();
        while let Some(pos) = queue.pop_front() {
            if !visited.insert(pos) {
                continue;
            }
            for face in 0..4usize {
                let offset = [(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0)][face];
                let next = (pos.0 + offset.0, pos.1, pos.2 + offset.2);
                let dist_sq = ((next.0 - start.0).pow(2) + (next.2 - start.2).pow(2)) as f32;
                let id = effective_block_id(state, next);
                if assets.block(id).is_none() {
                    continue;
                }
                let opposite = (face + 2) % 4;
                if !side_solid(assets, id, face) || !side_solid(assets, id, opposite) {
                    continue;
                }
                if dist_sq > 36.0 {
                    unconnected = !side_solid(assets, id, 5);
                } else {
                    let strength = self.vertical_support_strength(state, assets, next);
                    if strength > 0 {
                        unconnected = false;
                        supports.push((next, strength));
                    } else {
                        queue.push_back(next);
                    }
                }
            }
        }
        (supports, unconnected)
    }

    fn nearest_support_distance(supports: &[((i32, i32, i32), i32)], pos: (i32, i32, i32)) -> f32 {
        if supports.is_empty() {
            return 99.0;
        }
        let mut nearest = 99.0f32;
        for ((sx, _, sz), width) in supports {
            let dx = (*sx - pos.0) as f32;
            let dz = (*sz - pos.2) as f32;
            nearest = nearest.min(
                (dx * dx + dz * dz - (*width - 1).max(0) as f32)
                    .max(0.0)
                    .sqrt(),
            );
        }
        nearest
    }

    fn get_nearest_unstable_blocks(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        supports: &[((i32, i32, i32), i32)],
        start: (i32, i32, i32),
    ) -> Vec<(i32, i32, i32)> {
        let blocks_to_collapse = 2
            + (self.rand_f64() * 30.0) as usize
            + (self.rand_f64() * 11.0) as usize * (self.rand_f64() * 11.0) as usize;
        let max_y = 1 + (self.rand_f64() * 3.0) as i32;
        let offsets = [
            (0, 0, -1),
            (1, 0, 0),
            (0, 0, 1),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
        ];
        let mut queue = VecDeque::from([start]);
        let mut visited = HashSet::new();
        let mut unstable = Vec::new();
        while let Some(pos) = queue.pop_front() {
            if !visited.insert(pos) {
                continue;
            }
            for (dx, dy, dz) in offsets {
                let next = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                let hdist = ((next.0 - start.0).pow(2) + (next.2 - start.2).pow(2)) as f32;
                if hdist > 144.0
                    || next.1 - start.1 >= max_y
                    || Self::nearest_support_distance(supports, next) <= 0.0
                {
                    continue;
                }
                let id = effective_block_id(state, next);
                let Some(block) = assets.block(id) else {
                    continue;
                };
                if unstable_rock_props(block).is_none() {
                    continue;
                }
                unstable.push(next);
                // Vanilla checks the support of `npos` here, not of each
                // block below it.
                if self.vertical_support_strength(state, assets, next) == 0 {
                    for depth in 1..4 {
                        let below = (next.0, next.1 - depth, next.2);
                        let below_id = effective_block_id(state, below);
                        let Some(below_block) = assets.block(below_id) else {
                            continue;
                        };
                        if unstable_rock_props(below_block).is_some() {
                            unstable.push(below);
                        }
                    }
                }
                if unstable.len() > blocks_to_collapse {
                    return unstable;
                }
                queue.push_back(next);
            }
        }
        unstable
    }

    fn collapse_unstable_rock(
        &self,
        state: &ServerState,
        assets: &AssetRegistry,
        start: (i32, i32, i32),
        supports: &[((i32, i32, i32), i32)],
    ) {
        let mut unstable = self.get_nearest_unstable_blocks(state, assets, supports, start);
        if unstable.is_empty() {
            return;
        }
        unstable.sort_by_key(|pos| pos.1);
        let y = unstable[0].1;
        self.collapse_layer(state, unstable, start, y);
    }

    fn collapse_layer(
        &self,
        state: &ServerState,
        positions: Vec<(i32, i32, i32)>,
        start: (i32, i32, i32),
        y: i32,
    ) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        for &pos in &positions {
            if pos.1 < y {
                continue;
            }
            if pos.1 > y {
                // Vanilla collapses one Y layer every 200 ms.
                let next_y = pos.1;
                let due = self.current_tick.load(Ordering::Relaxed) + 2;
                self.cave_in_layers
                    .lock()
                    .expect("cave-in layers lock")
                    .push(CaveInLayer {
                        due,
                        positions: positions.clone(),
                        start,
                        y: next_y,
                    });
                return;
            }
            if state.generic.falling_at(pos) {
                continue;
            }
            let current = effective_block_id(state, pos);
            let Some(block) = assets.block(current) else {
                continue;
            };
            let Some(props) = unstable_rock_props(block) else {
                continue;
            };
            let source_code = block.code.clone().unwrap_or_default();
            let collapsed = props
                .collapsed_block
                .as_deref()
                .map(|code| {
                    code.replace(
                        "{rock}",
                        source_code
                            .strip_prefix("rock-")
                            .unwrap_or(&source_code)
                            .split('-')
                            .next()
                            .unwrap_or(""),
                    )
                })
                .filter(|code| !code.is_empty())
                .unwrap_or_else(|| source_code.clone());
            if assets
                .block_by_code(&collapsed)
                .and_then(|block| block.block_id)
                .is_none_or(|id| id <= 0)
            {
                continue;
            }
            let spawn = state.generic.spawn_with_options(
                "blockfalling",
                Position {
                    x: pos.0 as f64 + 0.5,
                    y: pos.1 as f64,
                    z: pos.2 as f64 + 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                Some(&collapsed),
                props.impact_damage_mul,
                true,
            );
            if spawn.is_none() {
                continue;
            }
            self.set_block(state, pos, 0);
            if let Some(spawn) = spawn {
                state
                    .world
                    .broadcast_around(spawn.position, 96.0, spawn.spawn_frame, None);
            }
        }
        // Vanilla re-checks three random neighbours of the layer's first
        // position, which can start a follow-up collapse.
        if let Some(&first) = positions.first() {
            for _ in 0..3 {
                let dx = (self.rand_f64() * 17.0) as i32 - 8;
                let dz = (self.rand_f64() * 17.0) as i32 - 8;
                self.check_cave_in(state, (first.0 + dx, first.1, first.2 + dz));
            }
        }
    }

    fn tick_cave_in_layers(&self, state: &ServerState) {
        let now = self.current_tick.load(Ordering::Relaxed);
        let due: Vec<CaveInLayer> = {
            let mut layers = self.cave_in_layers.lock().expect("cave-in layers lock");
            let mut due = Vec::new();
            let mut index = 0;
            while index < layers.len() {
                if layers[index].due <= now {
                    due.push(layers.remove(index));
                } else {
                    index += 1;
                }
            }
            due
        };
        for layer in due {
            self.collapse_layer(state, layer.positions, layer.start, layer.y);
        }
    }
}

fn center(pos: (i32, i32, i32)) -> Position {
    Position {
        x: pos.0 as f64 + 0.5,
        y: pos.1 as f64 + 0.5,
        z: pos.2 as f64 + 0.5,
        yaw: 0.0,
        pitch: 0.0,
    }
}

/// Expand the placeholders used by vanilla `TransientProperties.ConvertTo`.
fn transient_code(template: &str, current_code: &str) -> String {
    let short = current_code.rsplit(':').next().unwrap_or(current_code);
    let parts: Vec<&str> = short.split('-').collect();
    let cover = parts.last().copied().unwrap_or("free");
    let mut out = template
        .replace("{cover}", cover)
        .replace("{state}", parts.get(3).copied().unwrap_or(""))
        .replace("{habitat}", parts.get(2).copied().unwrap_or(""))
        .replace("{type}", parts.get(1).copied().unwrap_or(""));
    if out.contains('*') {
        out = out.replace('*', cover);
    }
    out
}

fn has_behavior(block: &proto::BlockType, code: &str) -> bool {
    block
        .behaviors
        .iter()
        .any(|behavior| behavior.code.as_deref() == Some(code))
}

fn is_combustible(block: &proto::BlockType) -> bool {
    block
        .combustible_props
        .as_ref()
        .and_then(|props| props.burn_temperature)
        .unwrap_or(0)
        > 0
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct CropProperties {
    #[prost(int32, tag = "1")]
    pub(crate) required_nutrient: i32,
    #[prost(float, tag = "2")]
    pub(crate) nutrient_consumption: f32,
    #[prost(int32, tag = "3")]
    pub(crate) growth_stages: i32,
    #[prost(float, tag = "4")]
    pub(crate) total_growth_days: f32,
    #[prost(bool, tag = "5")]
    pub(crate) multiple_harvests: bool,
    #[prost(int32, tag = "6")]
    pub(crate) harvest_growth_stage_loss: i32,
    #[prost(float, tag = "7")]
    pub(crate) cold_damage_below: f32,
    #[prost(float, tag = "8")]
    pub(crate) damage_growth_stunt_mul: f32,
    #[prost(float, tag = "9")]
    pub(crate) cold_damage_ripe_mul: f32,
    #[prost(float, tag = "10")]
    pub(crate) heat_damage_above: f32,
    #[prost(float, tag = "11")]
    pub(crate) total_growth_months: f32,
}

pub(crate) fn crop_properties(block: &proto::BlockType) -> Option<CropProperties> {
    CropProperties::decode(block.crop_props.as_deref()?).ok()
}

#[allow(dead_code)]
fn crop_stage_seconds(block: &proto::BlockType) -> Option<f64> {
    let properties = crop_properties(block)?;
    let stages = properties.growth_stages.max(2) as f64 - 1.0;
    let days = if properties.total_growth_days > 0.0 {
        properties.total_growth_days as f64
    } else if properties.total_growth_months > 0.0 {
        // Vintage Story's default calendar: 9 days per month.
        properties.total_growth_months as f64 * 9.0
    } else {
        return None;
    };
    Some((days * 86_400.0 / stages).max(1.0))
}

fn sapling_sprout_seconds(block: &proto::BlockType) -> f64 {
    let Some(attributes) = block.attributes.as_deref() else {
        return 3.0 * 86_400.0;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(attributes) else {
        return 3.0 * 86_400.0;
    };
    value
        .get("sproutDays")
        .and_then(|sprout| sprout.get("avg"))
        .and_then(|avg| avg.as_f64())
        .unwrap_or(3.0)
        * 86_400.0
}

fn snow_melt_chance(temperature: f32, rainfall: f32) -> f32 {
    ((temperature - 0.5) / (15.0 - 10.0 * rainfall)).clamp(0.0, 1.0)
}

fn ice_melt_chance(temperature: f32) -> f32 {
    ((temperature - 2.0) / 20.0).clamp(0.0, 1.0)
}

fn snow_layer_level(code: &str) -> Option<i32> {
    let rest = code.strip_prefix("snowlayer-")?;
    rest.parse().ok()
}

fn is_snow_coverable(block: &proto::BlockType) -> bool {
    let class = block.blockclass.as_deref().unwrap_or("");
    if block.code.as_deref() == Some("fire") {
        return false;
    }
    if matches!(
        class,
        "BlockPlant"
            | "BlockMushroom"
            | "BlockFlower"
            | "BlockLeaves"
            | "BlockSnow"
            | "BlockSnowLayer"
            | "BlockWater"
            | "BlockWaterflowing"
            | "BlockLava"
            | "BlockFarmland"
    ) {
        return false;
    }
    block.matter_state != Some(1)
}

/// Send the chiseled block entity tree to nearby players.
pub(crate) fn broadcast_microblock(state: &ServerState, pos: (i32, i32, i32)) {
    let Some(assets) = state.assets.as_deref() else {
        return;
    };
    let id = effective_block_id(state, pos);
    let Some(classname) = assets
        .block(id)
        .and_then(|block| block.entity_class.clone())
    else {
        return;
    };
    let Some(micro) = state.world.microblock_at(pos) else {
        return;
    };
    let entity = crate::microblock::block_entity(pos, &classname, &micro);
    let frame: Arc<[u8]> = packets::frame(
        &packets::block_entities(vec![entity]),
        state.config.compress_packets(),
    )
    .into();
    state.world.broadcast_around(center(pos), 64.0, frame, None);
}

/// `IBlockAccessor.ExchangeBlock` for a chiseled block: keep the shape,
/// change the id and tell clients.
pub(crate) fn exchange_microblock(state: &ServerState, pos: (i32, i32, i32), id: i32) {
    state.world.exchange_block(pos, id);
    state.world.broadcast_block_exchange(pos, id, None);
}

/// `Block.SideIsSolid` including the `BlockMicroBlock` override, which
/// reads the block entity's `sideAlmostSolid`.
fn side_solid_at(
    state: &ServerState,
    assets: &AssetRegistry,
    pos: (i32, i32, i32),
    face: usize,
) -> bool {
    let id = effective_block_id(state, pos);
    let class = assets
        .block(id)
        .and_then(|block| block.blockclass.as_deref())
        .unwrap_or("");
    if crate::snow::is_microblock_class(class) {
        return state
            .world
            .microblock_at(pos)
            .is_some_and(|micro| micro.side_almost_solid(face));
    }
    side_solid(assets, id, face)
}

/// `BlockMicroBlock.OnNeighbourBlockChange` snow handling.
pub(crate) fn microblock_snow_neighbour_change(
    state: &ServerState,
    pos: (i32, i32, i32),
    neib: (i32, i32, i32),
) {
    if pos.0 != neib.0 || pos.2 != neib.2 {
        return;
    }
    let Some(assets) = state.assets.as_deref() else {
        return;
    };
    let id = effective_block_id(state, pos);
    let class = assets
        .block(id)
        .and_then(|block| block.blockclass.as_deref())
        .unwrap_or("");
    if !crate::snow::is_microblock_class(class) {
        return;
    }
    let Some(micro) = state.world.microblock_at(pos) else {
        return;
    };
    let has = |list: &Option<Vec<u32>>| list.as_ref().is_some_and(|list| !list.is_empty());
    let mut mark_dirty = false;
    if pos.1 + 1 == neib.1 {
        let neib_id = effective_block_id(state, neib);
        let rain_permeable = neib_id == 0
            || assets
                .block(neib_id)
                .and_then(|block| block.rain_permeable)
                .unwrap_or(0)
                != 0;
        if !rain_permeable {
            let level = assets
                .block(id)
                .and_then(|block| block.code.as_deref())
                .map(crate::snow::microblock_cover_level)
                .unwrap_or(0);
            mark_dirty = level != 0 || has(&micro.snow_cuboids) || has(&micro.ground_snow_cuboids);
            if let Some(plain) = crate::snow::microblock_variant(assets, id, 0) {
                if plain != id {
                    exchange_microblock(state, pos, plain);
                    mark_dirty = true;
                }
            }
            state
                .world
                .with_microblock_mut(pos, |micro| micro.clear_snow());
        }
    } else if !micro.side_almost_solid(5) {
        if !side_solid_at(state, assets, neib, 4) {
            mark_dirty = has(&micro.ground_snow_cuboids);
            state.world.with_microblock_mut(pos, |micro| {
                micro.ground_snow_cuboids = Some(Vec::new());
            });
        } else {
            mark_dirty = true;
        }
    }
    if mark_dirty {
        broadcast_microblock(state, pos);
    }
}

/// `Block.ShouldReceiveServerGameTicks` + `BlockMicroBlock.OnServerGameTick`
/// "melt": a snow-covered chiseled block steps down one cover level once the
/// temperature is above 4 °C.
fn microblock_melt_tick(
    state: &ServerState,
    assets: &AssetRegistry,
    pos: (i32, i32, i32),
    id: i32,
) {
    if !state.climate().snow_accum {
        return;
    }
    let level = assets
        .block(id)
        .and_then(|block| block.code.as_deref())
        .map(crate::snow::microblock_cover_level)
        .unwrap_or(0);
    if level == 0 {
        return;
    }
    if state.climate().sample(state, center(pos)).temperature <= 4.0 {
        return;
    }
    let Some(next) = crate::snow::microblock_variant(assets, id, level - 1) else {
        return;
    };
    exchange_microblock(state, pos, next);
    broadcast_microblock(state, pos);
}

fn is_snow_or_ice(assets: &AssetRegistry, id: i32) -> bool {
    let Some(block) = assets.block(id) else {
        return false;
    };
    let class = block.blockclass.as_deref().unwrap_or("");
    let code = block.code.as_deref().unwrap_or("");
    class == "BlockSnow"
        || class == "BlockSnowLayer"
        || class == "BlockLakeIce"
        || class == "BlockIce"
        || code == "snowblock"
        || code.starts_with("snowlayer-")
        || code.starts_with("ice-")
        || code == "lakeice"
}

fn next_crop_id(assets: &AssetRegistry, code: &str) -> Option<i32> {
    let (prefix, stage) = code.rsplit_once('-')?;
    let stage: i32 = stage.parse().ok()?;
    // Crops have between 7 and 12 visible stages; try one step first and then
    // stop when no higher stage exists.
    assets
        .block_by_code(&format!("{prefix}-{}", stage + 1))
        .and_then(|block| block.block_id)
}

pub fn is_replaceable(_state: &ServerState, assets: &AssetRegistry, id: i32) -> bool {
    if id <= 0 {
        return true;
    }
    let Some(block) = assets.block(id) else {
        return false;
    };
    block.replacable.unwrap_or(0) > 0
}

/// Vanilla `Block.SideSolid[face]`. Face order is north, east, south, west,
/// up, down.
#[derive(Clone, Debug)]
struct UnstableRockProps {
    collapse_chance: f32,
    max_support_distance: f32,
    collapsed_block: Option<String>,
    impact_damage_mul: f32,
}

fn distance_to_segment(point: [f64; 3], start: [f64; 3], end: [f64; 3]) -> f64 {
    let segment = [end[0] - start[0], end[1] - start[1], end[2] - start[2]];
    let length_sq = segment[0] * segment[0] + segment[1] * segment[1] + segment[2] * segment[2];
    let mut t = 0.0;
    if length_sq != 0.0 {
        t = ((point[0] - start[0]) * segment[0]
            + (point[1] - start[1]) * segment[1]
            + (point[2] - start[2]) * segment[2])
            / length_sq;
        t = t.clamp(0.0, 1.0);
    }
    let nearest = [
        start[0] + segment[0] * t,
        start[1] + segment[1] * t,
        start[2] + segment[2] * t,
    ];
    ((point[0] - nearest[0]).powi(2)
        + (point[1] - nearest[1]).powi(2)
        + (point[2] - nearest[2]).powi(2))
    .sqrt()
}

fn unstable_rock_props(block: &proto::BlockType) -> Option<UnstableRockProps> {
    let behavior = block
        .behaviors
        .iter()
        .find(|behavior| behavior.code.as_deref() == Some("UnstableRock"))?;
    let attributes: serde_json::Value =
        serde_json::from_str(behavior.attributes.as_deref().unwrap_or("{}")).ok()?;
    Some(UnstableRockProps {
        collapse_chance: attributes
            .get("collapseChance")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.25) as f32,
        max_support_distance: attributes
            .get("maxSupportDistance")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(2.0) as f32,
        collapsed_block: attributes
            .get("collapsedBlock")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        impact_damage_mul: attributes
            .get("impactDamageMul")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(1.0) as f32,
    })
}

pub fn side_solid(assets: &AssetRegistry, id: i32, face: usize) -> bool {
    assets
        .block(id)
        .and_then(|block| block.side_solid_flags.get(face))
        .copied()
        .unwrap_or(0)
        != 0
}

fn can_fall_into(_state: &ServerState, assets: &AssetRegistry, id: i32) -> bool {
    if id <= 0 {
        return true;
    }
    let Some(block) = assets.block(id) else {
        return false;
    };
    if block.matter_state == Some(1) {
        return true;
    }
    block.blockclass.as_deref().is_some_and(|class| {
        matches!(
            class,
            "BlockPlant" | "BlockMushroom" | "BlockFlower" | "BlockBerryBush"
        )
    })
}

fn is_fluid_family(assets: &AssetRegistry, id: i32, family: &str) -> bool {
    assets
        .block(id)
        .and_then(|block| block.liquid_code.as_deref())
        .is_some_and(|code| code.starts_with(family))
}

fn tree_attr<'a>(tree: &'a Tree, key: &str) -> Option<&'a Attr> {
    tree.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn tree_f32(tree: &Tree, key: &str) -> Option<f32> {
    match tree_attr(tree, key)? {
        Attr::Float(value) => Some(*value),
        Attr::Double(value) => Some(*value as f32),
        Attr::Int(value) => Some(*value as f32),
        Attr::Str(value) => value.parse().ok(),
        _ => None,
    }
}

fn tree_f64(tree: &Tree, key: &str) -> Option<f64> {
    match tree_attr(tree, key)? {
        Attr::Double(value) => Some(*value),
        Attr::Float(value) => Some(*value as f64),
        Attr::Int(value) => Some(*value as f64),
        Attr::Str(value) => value.parse().ok(),
        _ => None,
    }
}

fn tree_i32(tree: &Tree, key: &str) -> Option<i32> {
    match tree_attr(tree, key)? {
        Attr::Int(value) => Some(*value),
        Attr::Float(value) => Some(*value as i32),
        Attr::Double(value) => Some(*value as i32),
        Attr::Str(value) => value.parse().ok(),
        _ => None,
    }
}

fn tree_bool(tree: &Tree, key: &str) -> Option<bool> {
    match tree_attr(tree, key)? {
        Attr::Bool(value) => Some(*value),
        Attr::Int(value) => Some(*value != 0),
        Attr::Str(value) => match value.to_ascii_lowercase().as_str() {
            "true" | "1" | "on" | "yes" => Some(true),
            "false" | "0" | "off" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn farmland_state_from_official(
    state: &ServerState,
    pos: (i32, i32, i32),
    now_hours: f64,
) -> Option<FarmlandState> {
    let data = state.world.official_block_entity_data(pos)?;
    let (tree, _) = treeattr::decode(&data).ok()?;
    if tree.is_empty() {
        return None;
    }
    let fallback = tree_i32(&tree, "originalFertility").unwrap_or(25);
    let original = [
        tree_i32(&tree, "originalFertilityN").unwrap_or(fallback),
        tree_i32(&tree, "originalFertilityP").unwrap_or(fallback),
        tree_i32(&tree, "originalFertilityK").unwrap_or(fallback),
    ];
    let total_hours_next_stage = tree_f64(&tree, "totalHoursForNextStage")
        .or_else(|| tree_f64(&tree, "totalDaysForNextStage").map(|days| days * 24.0))
        .unwrap_or(0.0);
    let total_hours_last_update = tree_f64(&tree, "totalHoursFertilityCheck")
        .or_else(|| tree_f64(&tree, "totalDaysFertilityCheck").map(|days| days * 24.0))
        .unwrap_or(now_hours);
    let perma_boosts: HashSet<String> = match tree_attr(&tree, "permaBoosts") {
        Some(Attr::StringArray(values)) => values.iter().cloned().collect(),
        _ => HashSet::new(),
    };
    let mut fertilizer_overlay = HashMap::new();
    if let Some(Attr::Tree(overlay)) = tree_attr(&tree, "fertilizerOverlayStrength") {
        for (key, value) in overlay {
            if let Attr::Float(value) = value {
                fertilizer_overlay.insert(key.clone(), *value);
            }
        }
    }
    Some(FarmlandState {
        nutrients: [
            tree_f32(&tree, "n").unwrap_or(original[0] as f32),
            tree_f32(&tree, "p").unwrap_or(original[1] as f32),
            tree_f32(&tree, "k").unwrap_or(original[2] as f32),
        ],
        slow_release: [
            tree_f32(&tree, "slowN").unwrap_or(0.0),
            tree_f32(&tree, "slowP").unwrap_or(0.0),
            tree_f32(&tree, "slowK").unwrap_or(0.0),
        ],
        original_fertility: original,
        moisture: tree_f32(&tree, "moistureLevel").unwrap_or(0.0),
        last_water_distance: tree_f32(&tree, "lastWaterDistance").unwrap_or(99.0),
        last_water_searched_hours: tree_f64(&tree, "lastWaterSearchedTotalHours")
            .unwrap_or(now_hours),
        last_moisture_days: tree_f64(&tree, "lastMoistureLevelUpdateTotalDays")
            .unwrap_or(now_hours / 24.0),
        total_hours_last_update,
        total_hours_next_stage,
        ripe_cold_damaged: tree_bool(&tree, "ripeCropExposedToFrost").unwrap_or(false),
        unripe_cold_damaged: tree_bool(&tree, "unripeCropExposedToFrost").unwrap_or(false),
        unripe_heat_damaged: tree_bool(&tree, "unripeHeatDamaged").unwrap_or(false),
        damage_accum: [0.0; 5],
        roomness: tree_i32(&tree, "roomness").unwrap_or(0),
        last_roomness_check_hours: 0.0,
        perma_boosts,
        fertilizer_overlay,
        vine_growth_quantity: tree_attr(&tree, "cropAttrs")
            .and_then(|value| match value {
                Attr::Tree(attrs) => tree_f32(attrs, "vineGrowthQuantity"),
                _ => None,
            })
            .unwrap_or(0.0),
        last_tick: None,
    })
}

fn is_daytime(total_seconds: i64) -> bool {
    let minutes = (total_seconds.rem_euclid(86_400) / 60) as i32;
    (360..1200).contains(&minutes)
}

fn crop_stage(block: &proto::BlockType) -> i32 {
    block
        .code
        .as_deref()
        .and_then(|code| code.rsplit('-').next())
        .and_then(|stage| stage.parse().ok())
        .unwrap_or(0)
}

fn farmland_sky_exposed(state: &ServerState, pos: (i32, i32, i32), has_crop: bool) -> bool {
    let offset = if has_crop { 1 } else { 0 };
    if let Some(height) = state.world.rain_height_at(pos.0, pos.2) {
        return height <= pos.1 + offset;
    }
    if state.config.flat_world {
        return pos.1 + offset >= state.config.ground_y;
    }
    let Some(assets) = state.assets.as_deref() else {
        return true;
    };
    for y in (pos.1 + 1)..=(pos.1 + 128).min(255) {
        let id = effective_block_id(state, (pos.0, y, pos.2));
        if id <= 0 {
            continue;
        }
        let Some(block) = assets.block(id) else {
            continue;
        };
        if block.liquid_level.unwrap_or(0) > 0 {
            continue;
        }
        if block.replacable.unwrap_or(0) < 5000 {
            return false;
        }
    }
    true
}

fn update_farmland_moisture(
    state: &ServerState,
    pos: (i32, i32, i32),
    entry: &mut FarmlandState,
    now_days: f64,
    water_distance: f32,
    sky_exposed: bool,
    calendar: &CalendarConfig,
    total_seconds: i64,
) -> bool {
    let min_moisture = (1.0 - water_distance / 4.0).clamp(0.0, 1.0);
    let retention = (calendar.hours_per_day * 4.0).max(1.0);
    let hours_passed =
        ((now_days - entry.last_moisture_days) * calendar.hours_per_day).min(retention);
    if hours_passed < 0.03 {
        if hours_passed < 0.0 {
            entry.last_moisture_days = now_days;
            return false;
        }
        entry.moisture = entry.moisture.max(min_moisture);
        return false;
    }
    entry.moisture = entry.moisture.max(min_moisture).max(0.0);
    entry.moisture = (entry.moisture - hours_passed as f32 / retention as f32).max(min_moisture);
    if sky_exposed {
        let (_, rainfall) = crate::survival::climate_at(state, center(pos));
        let mut remaining = hours_passed;
        while remaining > 0.0 {
            let timestamp = total_seconds - (remaining as i64) * 3600;
            let weather = crate::survival::weather_intensity(timestamp, state.config.seed);
            let precipitation = rainfall * weather;
            entry.moisture = (entry.moisture + precipitation / 3.0).clamp(0.0, 1.0);
            remaining -= 1.0;
        }
    }
    entry.last_moisture_days = now_days;
    true
}

fn growth_rate(entry: &FarmlandState, nutrient: usize) -> f32 {
    let moist_factor = ((entry.moisture * 100.0 / 70.0) - 0.143)
        .max(0.01)
        .powf(0.35);
    let value = entry.nutrients[nutrient.min(2)];
    let base = if value > 75.0 {
        1.1
    } else if value > 50.0 {
        1.0
    } else if value > 35.0 {
        0.9
    } else if value > 20.0 {
        0.6
    } else if value > 5.0 {
        0.3
    } else {
        0.1
    };
    base * moist_factor
}

fn crop_hours_for_next_stage(
    assets: &AssetRegistry,
    crop: &proto::BlockType,
    entry: &FarmlandState,
    rand: f64,
    calendar: &CalendarConfig,
) -> f64 {
    let Some(props) = crop_properties(crop) else {
        return 99_999_999.0;
    };
    let total_days = if props.total_growth_days > 0.0 {
        props.total_growth_days / 12.0 * calendar.days_per_month as f32
    } else {
        props.total_growth_months * calendar.days_per_month as f32
    };
    let required = props.required_nutrient.max(0) as usize;
    let rate = growth_rate(entry, required).max(0.01);
    let stages = props.growth_stages.max(1) as f64;
    let base = calendar.hours_per_day * total_days as f64 / (stages - 1.0).max(1.0);
    let jitter = 0.9 + 0.2 * rand;
    let _ = assets;
    base * (1.0 / rate as f64) * jitter / calendar.growth_rate_mul
}

fn update_farmland_nutrients(
    entry: &mut FarmlandState,
    consumed_nutrient: Option<usize>,
    recover: bool,
    calendar: &CalendarConfig,
) {
    let speed = calendar.fertility_recovery_speed;
    for index in 0..3 {
        let mut regain = if recover { speed } else { 0.0 };
        if consumed_nutrient == Some(index) {
            regain /= 3.0;
        }
        entry.nutrients[index] += (regain
            + (entry.original_fertility[index] as f32 - entry.nutrients[index] - regain).min(0.0))
        .max(0.0);
        if entry.slow_release[index] > 0.0 {
            let release = entry.slow_release[index].min(0.25);
            entry.nutrients[index] = (entry.nutrients[index] + release).min(100.0);
            entry.slow_release[index] = (entry.slow_release[index] - release).max(0.0);
        } else if entry.nutrients[index] > entry.original_fertility[index] as f32 {
            entry.nutrients[index] =
                (entry.nutrients[index] - 0.05).max(entry.original_fertility[index] as f32);
        }
    }
    let keys: Vec<String> = entry.fertilizer_overlay.keys().cloned().collect();
    for key in keys {
        if let Some(value) = entry.fertilizer_overlay.get_mut(&key) {
            *value -= speed;
            if *value < 0.0 {
                entry.fertilizer_overlay.remove(&key);
            }
        }
    }
}

fn update_farmland_block(
    state: &ServerState,
    assets: &AssetRegistry,
    pos: (i32, i32, i32),
    entry: &FarmlandState,
) {
    let average = (entry.original_fertility[0]
        + entry.original_fertility[1]
        + entry.original_fertility[2]) as f32
        / 3.0;
    // BlockEntitySoilNutrition.Fertilities and GetFertilityLevel.
    let fertility = if average <= 5.0 {
        "verylow"
    } else if average <= 25.0 {
        "low"
    } else if average <= 50.0 {
        "medium"
    } else if average <= 65.0 {
        "compost"
    } else {
        "high"
    };
    let moisture = if entry.moisture > 0.1 { "moist" } else { "dry" };
    let code = format!("farmland-{moisture}-{fertility}");
    let Some(target) = assets.block_by_code(&code).and_then(|block| block.block_id) else {
        return;
    };
    if effective_block_id(state, pos) != target {
        state.world.set_block(pos, target);
        state.world.broadcast_block_edit(pos, target, None);
    }
}

fn effective_code(state: &ServerState, assets: &AssetRegistry, pos: (i32, i32, i32)) -> String {
    assets
        .block(effective_block_id(state, pos))
        .and_then(|block| block.code.clone())
        .unwrap_or_default()
}

/// Ticks for blocks whose terrain is not loaded retry after this many ticks.
const UNLOADED_RETRY_TICKS: u64 = 50;

/// Whether the terrain column holding `pos` is loaded. Worlds without an
/// official save or native worldgen (flat and edit-only test worlds) have no
/// base terrain to miss.
fn column_loaded(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let world = &state.world;
    if !world.has_generated_columns() && world.official().is_none() {
        return true;
    }
    world.official_block((pos.0, 0, pos.2)).is_some()
}

/// The column of `pos` and its four horizontal neighbours, which fluid,
/// support and fire ticks read.
fn neighbourhood_loaded(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    [(0, 0), (1, 0), (-1, 0), (0, 1), (0, -1)]
        .into_iter()
        .all(|(dx, dz)| column_loaded(state, (pos.0 + dx, pos.1, pos.2 + dz)))
}

fn is_falling_block(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let Some(assets) = state.assets.as_deref() else {
        return false;
    };
    let id = effective_block_id(state, pos);
    assets
        .block(id)
        .is_some_and(|block| has_behavior(block, "UnstableFalling"))
}

const HORIZONTALS: [(&str, i32, i32, bool); 4] = [
    ("n", 0, -1, false),
    ("e", 1, 0, false),
    ("s", 0, 1, false),
    ("w", -1, 0, false),
];

const CARDINALS: [(&str, i32, i32, bool); 8] = [
    ("n", 0, -1, false),
    ("ne", 1, -1, true),
    ("e", 1, 0, false),
    ("se", 1, 1, true),
    ("s", 0, 1, false),
    ("sw", -1, 1, true),
    ("w", -1, 0, false),
    ("nw", -1, -1, true),
];

const ALL_FACES: [(&str, i32, i32, i32); 6] = [
    ("n", 0, 0, -1),
    ("e", 1, 0, 0),
    ("s", 0, 0, 1),
    ("w", -1, 0, 0),
    ("u", 0, 1, 0),
    ("d", 0, -1, 0),
];

const OPPOSITE_FACE: [usize; 6] = [2, 3, 0, 1, 5, 4];
const FACE_INDEX: [usize; 4] = [0, 1, 2, 3];

fn cardinal_faces(code: &str) -> (usize, usize) {
    // Order matches Cardinal.ALL and BlockFacing ALLFACES (N, E, S, W, U, D).
    match code {
        "n" | "ne" => (0, 2),
        "e" | "se" => (1, 3),
        "s" | "sw" => (2, 0),
        "w" | "nw" => (3, 1),
        _ => (5, 4),
    }
}

/// Port of `RegistryObject.CodeWithoutParts(componentsToRemove)`.
fn code_without_parts(code: &str, components_to_remove: usize) -> String {
    let bytes = code.as_bytes();
    let mut index = 0usize;
    let mut remaining = components_to_remove;
    let mut cursor = bytes.len();
    while cursor > 1 && remaining > 0 {
        cursor -= 1;
        if bytes[cursor] == b'-' {
            index = cursor;
            remaining -= 1;
        }
    }
    code[..index].to_string()
}

fn manhattan(a: (i32, i32, i32), b: (i32, i32, i32)) -> i32 {
    (a.0 - b.0).abs() + (a.1 - b.1).abs() + (a.2 - b.2).abs()
}

fn facing_from(this: (i32, i32, i32), other: (i32, i32, i32)) -> Option<usize> {
    let dx = other.0 - this.0;
    let dy = other.1 - this.1;
    let dz = other.2 - this.2;
    if dx * dx >= dz * dz {
        if dx * dx >= dy * dy {
            return Some(if dx <= 0 { 1 } else { 3 });
        }
    } else if dz * dz >= dy * dy {
        return Some(if dz <= 0 { 2 } else { 0 });
    }
    Some(if dy <= 0 { 4 } else { 5 })
}

fn down_paths() -> &'static [(i32, i32)] {
    static PATHS: OnceLock<Vec<(i32, i32)>> = OnceLock::new();
    PATHS.get_or_init(|| {
        let mut paths: Vec<(i32, i32)> = Vec::with_capacity(48);
        for x in -3..=3 {
            for z in -3..=3 {
                if x != 0 || z != 0 {
                    paths.push((x, z));
                }
            }
        }
        paths.sort_by_key(|(x, z)| x.abs() + z.abs());
        paths
    })
}

fn murmur_hash3_mod(x: i32, y: i32, z: i32, modulo: i32) -> i32 {
    fn rotl32(value: u32, shift: u32) -> u32 {
        value.rotate_left(shift)
    }
    fn fmix(mut value: u32) -> u32 {
        value = (value ^ (value >> 16)).wrapping_mul(2_246_822_507);
        value = (value ^ (value >> 13)).wrapping_mul(3_266_489_909);
        value ^ (value >> 16)
    }
    let mut hash = 0x90u32;
    for value in [x, y, z] {
        let mixed = rotl32((value as u32).wrapping_mul(0xcc9e2d51), 15).wrapping_mul(0x1b873593);
        hash = rotl32(hash ^ mixed, 13)
            .wrapping_mul(5)
            .wrapping_add(0xe6546b64);
    }
    let hash = fmix(hash ^ 3) as i32;
    hash.rem_euclid(modulo)
}

const SHUFFLE_TABLE: [u8; 24] = [
    228, 180, 216, 120, 156, 108, 225, 177, 201, 57, 141, 45, 210, 114, 198, 54, 78, 30, 147, 99,
    135, 39, 75, 27,
];

fn write_f32(out: &mut Vec<u8>, value: f32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_f64(out: &mut Vec<u8>, value: f64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_vec3d(out: &mut Vec<u8>, x: f64, y: f64, z: f64) {
    write_f64(out, x);
    write_f64(out, y);
    write_f64(out, z);
}

fn write_vec3f(out: &mut Vec<u8>, x: f32, y: f32, z: f32) {
    write_f32(out, x);
    write_f32(out, y);
    write_f32(out, z);
}

/// Vanilla lava/water collision steam `SimpleParticleProperties` payload.
fn steam_particle_data(pos: (i32, i32, i32)) -> Vec<u8> {
    let mut out = Vec::with_capacity(180);
    // `SimpleParticleProperties(minQuantity: 50, maxQuantity: 100)` stores
    // AddQuantity = max - min = 50 on the wire.
    write_f32(&mut out, 50.0);
    write_f32(&mut out, 50.0);
    write_vec3d(
        &mut out,
        pos.0 as f64 + 0.5,
        pos.1 as f64 + 1.1,
        pos.2 as f64 + 0.5,
    );
    write_vec3d(&mut out, 0.5, 1.0, 0.5);
    write_vec3f(&mut out, -0.25, 0.1, -0.25);
    write_vec3f(&mut out, 0.25, 0.1, 0.25);
    write_f32(&mut out, 2.0);
    write_f32(&mut out, -0.015);
    write_f32(&mut out, 0.1);
    write_f32(&mut out, 0.1);
    write_i32(&mut out, 0x64e1_e1e1u32 as i32);
    write_i32(&mut out, 0);
    write_i32(&mut out, 0);
    out.push(0);
    out.push(0);
    out.extend_from_slice(&[1, 1, 1, 1]);
    out.push(0); // SizeEvolve present
    out.push(4); // EnumTransformFunction.LINEARINCREASE
    write_f32(&mut out, 1.0);
    out.push(0);
    out.extend_from_slice(&[1, 1, 1, 1]);
    write_f32(&mut out, 0.0);
    out.push(1);
    write_i32(&mut out, 0);
    out.push(0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_heat_retention_applies_block_overrides() {
        let (state, _dir) = state_for_fluid("room-retention");
        let assets = state.assets.as_deref().unwrap();
        let farmland = assets.block_by_code("farmland-dry-high").unwrap();
        assert_eq!(heat_retention(&state, (0, 100, 0), Some(farmland), 4), 0);
        assert_eq!(heat_retention(&state, (0, 100, 0), Some(farmland), 0), 3);

        let pane_ns = assets.block_by_code("glasspane-leaded-aged-ns").unwrap();
        assert_eq!(heat_retention(&state, (0, 100, 0), Some(pane_ns), 0), 1);
        assert_eq!(heat_retention(&state, (0, 100, 0), Some(pane_ns), 1), 0);

        let window_trapdoor = assets.block_by_code("trapdoor-window-aged-1").unwrap();
        let solid_trapdoor = assets.block_by_code("trapdoor-solid-aged-1").unwrap();
        assert_eq!(
            heat_retention(&state, (0, 100, 0), Some(window_trapdoor), 0),
            0
        );
        assert_eq!(
            heat_retention(&state, (0, 100, 0), Some(solid_trapdoor), 0),
            1
        );

        let door = assets.block_by_code("door-solid-aged").unwrap();
        state.world.set_block((0, 100, 0), door.block_id.unwrap());
        state
            .world
            .set_door_state(crate::world::DoorState::new((0, 100, 0), 0, 1, 2));
        assert_eq!(heat_retention(&state, (0, 100, 0), Some(door), 0), 1);
        let mut opened = state.world.door_state((0, 100, 0)).unwrap();
        opened.opened = true;
        state.world.set_door_state(opened);
        assert_eq!(heat_retention(&state, (0, 100, 0), Some(door), 0), 3);

        let microblock = assets.block_by_code("microblock").unwrap();
        let granite = assets
            .block_by_code("rock-granite")
            .unwrap()
            .block_id
            .unwrap();
        state
            .world
            .set_block((0, 101, 0), microblock.block_id.unwrap());
        state.world.set_microblock(
            (0, 101, 0),
            crate::microblock::MicroblockState::full_cube(granite),
        );
        assert_eq!(heat_retention(&state, (0, 101, 0), Some(microblock), 0), -1);
    }

    #[test]
    fn snow_and_ice_melt_chances_match_vanilla_formulas() {
        assert_eq!(snow_melt_chance(0.5, 0.4), 0.0);
        assert!((snow_melt_chance(15.0, 0.5) - 1.0).abs() < 1e-5);
        assert!((snow_melt_chance(8.0, 0.5) - 0.75).abs() < 1e-5);
        assert_eq!(ice_melt_chance(2.0), 0.0);
        assert_eq!(ice_melt_chance(22.0), 1.0);
        assert!((ice_melt_chance(12.0) - 0.5).abs() < 1e-5);
    }

    #[test]
    fn transient_templates_expand_reed_cover_variants() {
        assert_eq!(
            transient_code(
                "tallplant-coopersreed-land-normal-{cover}",
                "tallplant-coopersreed-water-harvested-snow"
            ),
            "tallplant-coopersreed-land-normal-snow"
        );
        assert_eq!(
            transient_code(
                "tallplant-papyrus-land-normal-{cover}",
                "tallplant-papyrus-ice-harvested-free"
            ),
            "tallplant-papyrus-land-normal-free"
        );
    }

    fn registry() -> AssetRegistry {
        AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
            .or_else(|_| AssetRegistry::load(std::path::Path::new("data/serverassets.frame")))
            .expect("asset registry")
    }

    fn state_for_fluid(tag: &str) -> (Arc<ServerState>, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("vs-worldsim-fluid-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = clap::Parser::parse_from([
            "vs-server",
            "--flat-world",
            "--ground-y",
            "100",
            "--mob-spawning",
        ]);
        let state = Arc::new(ServerState::new(
            config,
            crate::fixtures::Fixtures::default(),
            Some(Arc::new(registry())),
            Arc::new(crate::world::World::load(&dir, false)),
            Arc::new(crate::metrics::Metrics::default()),
            None,
        ));
        (state, dir)
    }

    #[test]
    fn farmland_advances_crop_stage_and_consumes_nutrients() {
        let (state, dir) = state_for_fluid("farmland-growth");
        let assets = state.assets.as_ref().unwrap();
        let farmland = assets
            .block_by_code("farmland-dry-medium")
            .and_then(|block| block.block_id)
            .unwrap();
        let crop = assets
            .block_by_code("crop-flax-1")
            .and_then(|block| block.block_id)
            .unwrap();
        let pos = (0, 120, 0);
        let crop_pos = (0, 121, 0);
        // Mid-July at z=0 is warm for the default seed (positive latitude);
        // January would legitimately pause vanilla crop growth.
        state
            .world
            .set_time((54 * 24 + 6) * 3600, (54 * 24 + 6) * 3600);
        state.world.set_block(pos, farmland);
        state.world.set_block(crop_pos, crop);
        state.worldsim.farmland_tick(&state, assets, pos);
        {
            let mut farmland_state = state.worldsim.farmland.lock().unwrap();
            let entry = farmland_state.get_mut(&pos).expect("farmland state");
            let now_hours = state.world.total_seconds() as f64 / 3600.0;
            entry.total_hours_last_update = (54 * 24) as f64;
            entry.total_hours_next_stage = (54 * 24) as f64 + 0.1;
            entry.moisture = 1.0;
            entry.last_moisture_days = now_hours / 24.0;
            entry.nutrients = [80.0, 80.0, 80.0];
            entry.original_fertility = [80, 80, 80];
            entry.last_tick = None;
        }
        state.worldsim.farmland_tick(&state, assets, pos);
        let next = state.world.block_at_or(crop_pos, 0);
        let code = assets
            .block(next)
            .and_then(|block| block.code.clone())
            .unwrap_or_default();
        assert_eq!(code, "crop-flax-2", "crop should advance one stage");
        let nutrients = state
            .worldsim
            .farmland
            .lock()
            .unwrap()
            .get(&pos)
            .unwrap()
            .nutrients;
        assert!(nutrients[2] < 80.0, "flax consumes K, got {nutrients:?}");
        let entity = state
            .worldsim
            .farmland_block_entity(&state, pos)
            .expect("farmland block entity");
        assert_eq!(entity.classname.as_deref(), Some("Farmland"));
        let (tree, _) = crate::treeattr::decode(entity.data.as_deref().unwrap()).unwrap();
        assert!(tree.iter().any(|(key, _)| key == "moistureLevel"));
        assert!(tree.iter().any(|(key, _)| key == "totalHoursForNextStage"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn watering_can_moisture_spreads_to_neighbouring_farmland() {
        let (state, dir) = state_for_fluid("farmland-watering");
        let assets = state.assets.as_ref().unwrap();
        let farmland = assets
            .block_by_code("farmland-dry-medium")
            .and_then(|block| block.block_id)
            .unwrap();
        let pos = (0, 200, 0);
        let neighbour = (1, 200, 0);
        state.world.set_block(pos, farmland);
        state.world.set_block(neighbour, farmland);
        state.worldsim.initialize_farmland(&state, assets, pos);
        state
            .worldsim
            .initialize_farmland(&state, assets, neighbour);
        state.worldsim.water_farmland(&state, pos, 1.0);
        let moisture = state
            .worldsim
            .farmland
            .lock()
            .unwrap()
            .get(&pos)
            .unwrap()
            .moisture;
        let neighbour_moisture = state
            .worldsim
            .farmland
            .lock()
            .unwrap()
            .get(&neighbour)
            .unwrap()
            .moisture;
        assert!(moisture >= 0.45, "watered farmland moisture {moisture}");
        assert!(
            neighbour_moisture > 0.1,
            "neighbouring farmland should receive one third, got {neighbour_moisture}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn farmland_moisture_uses_nearby_fluid_layer_water() {
        let (state, dir) = state_for_fluid("farmland-moisture");
        let assets = state.assets.as_ref().unwrap();
        let farmland = assets
            .block_by_code("farmland-dry-medium")
            .and_then(|block| block.block_id)
            .unwrap();
        let water = assets
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .unwrap();
        let pos = (0, 120, 0);
        state.world.set_block(pos, farmland);
        state.world.set_liquid_block((2, 120, 0), water);
        state.worldsim.farmland_tick(&state, assets, pos);
        let (distance, salt, deferred) = state.worldsim.farmland_water_distance(
            &state,
            pos,
            state.worldsim.calendar(&state),
            4.0,
        );
        assert_eq!(distance, 2.0);
        assert!(!salt);
        assert!(!deferred);
        {
            let mut farmland_state = state.worldsim.farmland.lock().unwrap();
            let entry = farmland_state.get_mut(&pos).expect("farmland state");
            let now_days = state.world.total_seconds() as f64 / 3600.0 / 24.0;
            entry.last_moisture_days = now_days - 1.0;
            entry.last_water_distance = 2.0;
            entry.last_tick = None;
        }
        state.worldsim.farmland_tick(&state, assets, pos);
        let moisture = state
            .worldsim
            .farmland
            .lock()
            .unwrap()
            .get(&pos)
            .unwrap()
            .moisture;
        assert!(
            moisture >= 0.65,
            "water two blocks away should raise moisture, got {moisture}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cold_water_freezes_into_lake_ice_in_the_fluid_layer() {
        let (state, dir) = state_for_fluid("fluid-freeze");
        let assets = state.assets.as_ref().unwrap();
        let water = assets
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .unwrap();
        let stone = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .unwrap();
        let water_block = assets.block(water).unwrap();
        let pos = (0, 200, 2_000_000);
        state.world.set_liquid_block(pos, water);
        state.world.set_block((1, 200, 2_000_000), stone);
        for _ in 0..200 {
            state.worldsim.freeze_tick(&state, assets, pos, water_block);
            if state.world.liquid_edit(pos) != Some(water) {
                break;
            }
        }
        let frozen = state.world.liquid_edit(pos).expect("fluid edit");
        let code = assets
            .block(frozen)
            .and_then(|block| block.code.clone())
            .unwrap_or_default();
        assert_eq!(code, "lakeice");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn greenhouse_roomness_requires_walls_and_skylight() {
        let (state, dir) = state_for_fluid("farmland-roomness");
        let assets = state.assets.as_ref().unwrap();
        let stone = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .unwrap();
        let glass = assets
            .block_by_code("glass-green")
            .and_then(|block| block.block_id)
            .unwrap();
        state.world.set_block((0, 122, 0), stone);
        for y in [123, 124] {
            for pos in [(1, y, 0), (-1, y, 0), (0, y, 1), (0, y, -1)] {
                state.world.set_block(pos, stone);
            }
        }
        state.world.set_block((0, 125, 0), glass);
        assert_eq!(state.worldsim.roomness_at(&state, (0, 122, 0), true), 1);
        state.world.set_block((0, 125, 0), stone);
        assert_eq!(state.worldsim.roomness_at(&state, (0, 122, 0), true), 0);
        state.world.set_block((0, 125, 0), glass);
        state.world.set_block((1, 123, 0), 0);
        assert_eq!(state.worldsim.roomness_at(&state, (0, 122, 0), true), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn animal_eating_a_crop_leaves_an_eaten_dead_crop() {
        let (state, dir) = state_for_fluid("farmland-eaten");
        let assets = state.assets.as_ref().unwrap();
        let farmland = assets
            .block_by_code("farmland-dry-medium")
            .and_then(|block| block.block_id)
            .unwrap();
        let crop = assets
            .block_by_code("crop-carrot-3")
            .and_then(|block| block.block_id)
            .unwrap();
        let pos = (0, 120, 0);
        let crop_pos = (0, 121, 0);
        state.world.set_block(pos, farmland);
        state.world.set_block(crop_pos, crop);
        assert!(state.worldsim.consume_crop_portion(&state, crop_pos));
        let code = assets
            .block(crate::blocks::effective_block_id(&state, crop_pos))
            .and_then(|block| block.code.clone())
            .unwrap_or_default();
        assert_eq!(code, "deadcrop");
        let dead = state
            .worldsim
            .dead_crops
            .lock()
            .unwrap()
            .get(&crop_pos)
            .cloned()
            .expect("dead crop state");
        assert_eq!(dead.crop_block_id, crop);
        assert_eq!(dead.death_reason, 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pumpkin_crop_spawns_a_vine_with_vanilla_behavior() {
        let (state, dir) = state_for_fluid("farmland-pumpkin");
        let assets = state.assets.as_ref().unwrap();
        let farmland = assets
            .block_by_code("farmland-dry-medium")
            .and_then(|block| block.block_id)
            .unwrap();
        let crop = assets
            .block_by_code("crop-pumpkin-2")
            .and_then(|block| block.block_id)
            .unwrap();
        let ground = assets
            .block_by_code("soil-medium-normal")
            .and_then(|block| block.block_id)
            .unwrap();
        let pos = (0, 120, 0);
        let crop_pos = (0, 121, 0);
        for (x, z) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            state.world.set_block((x, 120, z), ground);
        }
        state.world.set_block(pos, farmland);
        state.world.set_block(crop_pos, crop);
        state.worldsim.farmland_tick(&state, assets, pos);
        let crop_block = assets.block(crop).unwrap();
        let mut farmland_state = state.worldsim.farmland.lock().unwrap();
        let entry = farmland_state.get_mut(&pos).unwrap();
        entry.vine_growth_quantity = 5.0;
        entry.moisture = 1.0;
        let grown = state.worldsim.try_grow_crop(
            &state,
            assets,
            crop_pos,
            crop_block,
            entry,
            state.worldsim.calendar(&state),
            100.0,
        );
        assert!(grown, "pumpkin should advance to stage 3");
        drop(farmland_state);
        assert!(
            !state.worldsim.pumpkins.lock().unwrap().is_empty(),
            "PumpkinCropBehavior should spawn a vine"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn frozen_crop_becomes_dead_crop_block_entity() {
        let (state, dir) = state_for_fluid("farmland-deadcrop");
        let assets = state.assets.as_ref().unwrap();
        let farmland = assets
            .block_by_code("farmland-dry-medium")
            .and_then(|block| block.block_id)
            .unwrap();
        let crop = assets
            .block_by_code("crop-flax-1")
            .and_then(|block| block.block_id)
            .unwrap();
        let pos = (0, 120, 0);
        let crop_pos = (0, 121, 0);
        state.world.set_block(pos, farmland);
        state.world.set_block(crop_pos, crop);
        state.worldsim.farmland_tick(&state, assets, pos);
        let crop_block = assets.block(crop).unwrap();
        let mut farmland_state = state.worldsim.farmland.lock().unwrap();
        let entry = farmland_state.get_mut(&pos).unwrap();
        for _ in 0..20 {
            let alive = state.worldsim.damage_crop(
                &state,
                crop_pos,
                crop_block,
                entry,
                3.0,
                -20.0,
                state.worldsim.calendar(&state),
            );
            if !alive {
                break;
            }
        }
        drop(farmland_state);
        let dead = state
            .worldsim
            .dead_crops
            .lock()
            .unwrap()
            .get(&crop_pos)
            .cloned();
        let dead = dead.expect("dead crop state");
        assert_eq!(dead.crop_block_id, crop);
        assert_eq!(dead.death_reason, 2);
        let entity = state
            .worldsim
            .dead_crop_block_entity(&state, crop_pos)
            .expect("dead crop block entity");
        assert_eq!(entity.classname.as_deref(), Some("DeadCrop"));
        let (tree, _) = crate::treeattr::decode(entity.data.as_deref().unwrap()).unwrap();
        assert!(tree.iter().any(|(key, _)| key == "deathReason"));
        assert!(tree.iter().any(|(key, _)| key == "inventory"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn set_block_fluid_starts_spreading_from_commands() {
        let (state, dir) = state_for_fluid("setblock-spread");
        let source = state
            .assets
            .as_ref()
            .unwrap()
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .unwrap();
        let pos = (0, 100, 0);
        state.world.set_block(
            (0, 99, 0),
            state
                .assets
                .as_ref()
                .unwrap()
                .block_by_code("rock-granite")
                .and_then(|b| b.block_id)
                .unwrap(),
        );
        state.worldsim.set_block(&state, pos, source);
        for _ in 0..40 {
            state.worldsim.tick(&state, 0.1);
        }
        let east_id = state.world.block_at_or((1, 100, 0), 0);
        let east = state
            .assets
            .as_ref()
            .unwrap()
            .block(east_id)
            .and_then(|block| block.code.clone())
            .unwrap_or_default();
        assert!(
            east.starts_with("water-"),
            "set_block water should spread, got {east:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn water_source_spreads_levels_across_flat_ground() {
        let (state, dir) = state_for_fluid("spread");
        let source = state
            .assets
            .as_ref()
            .unwrap()
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .unwrap();
        let pos = (0, 100, 0);
        state.world.set_liquid_block(pos, source);
        state.worldsim.on_block_change(&state, pos);
        for _ in 0..40 {
            state.worldsim.tick(&state, 0.1);
        }
        let east = (1, 100, 0);
        let east_id = state.world.block_at_or(east, 0);
        let east_code = state
            .assets
            .as_ref()
            .unwrap()
            .block(east_id)
            .and_then(|block| block.code.clone())
            .unwrap_or_default();
        assert!(
            east_code.starts_with("water-"),
            "expected flowing water east, got {east_code:?}"
        );
        assert_ne!(
            east_code, "water-still-7",
            "flowing water must lose a level"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn water_falls_downward_as_a_falling_column() {
        let (state, dir) = state_for_fluid("fall");
        let source = state
            .assets
            .as_ref()
            .unwrap()
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .unwrap();
        let pos = (0, 105, 0);
        state.world.set_liquid_block(pos, source);
        state.worldsim.on_block_change(&state, pos);
        for _ in 0..30 {
            state.worldsim.tick(&state, 0.1);
        }
        let below_id = state.world.block_at_or((0, 104, 0), 0);
        let code = state
            .assets
            .as_ref()
            .unwrap()
            .block(below_id)
            .and_then(|block| block.code.clone())
            .unwrap_or_default();
        assert!(
            code.starts_with("water-d-"),
            "falling water should use a d flow variant, got {code:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_water_sources_merge_into_a_higher_level() {
        let (state, dir) = state_for_fluid("merge");
        let source = state
            .assets
            .as_ref()
            .unwrap()
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .unwrap();
        for pos in [(0, 100, -1), (0, 100, 1), (1, 100, 0)] {
            state.world.set_liquid_block(pos, source);
            state.worldsim.on_block_change(&state, pos);
        }
        for _ in 0..120 {
            state.worldsim.tick(&state, 0.1);
        }
        let middle = (0, 100, 0);
        let middle_id = state.world.block_at_or(middle, 0);
        let code = state
            .assets
            .as_ref()
            .unwrap()
            .block(middle_id)
            .and_then(|block| block.code.clone())
            .unwrap_or_default();
        assert!(
            code.starts_with("water-") && code.ends_with("-7"),
            "water surrounded by three sources should reach source level, got {code:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fluid_blocks_expose_vanilla_liquid_data() {
        let assets = registry();
        let water = assets.block_by_code("water-still-7").expect("water");
        assert_eq!(water.liquid_code.as_deref(), Some("water"));
        assert_eq!(water.liquid_level, Some(7));
        assert!(water.variant.iter().any(|part| {
            part.code.as_deref() == Some("flow") && part.value.as_deref() == Some("still")
        }));
        let flowing = assets
            .block_by_code("rapidwater-n-3")
            .expect("flowing water");
        assert_eq!(flowing.liquid_code.as_deref(), Some("water"));
        assert_eq!(flowing.liquid_level, Some(3));
        assert!(flowing.variant.iter().any(|part| {
            part.code.as_deref() == Some("flow") && part.value.as_deref() == Some("n")
        }));
    }

    #[test]
    fn liquid_collision_replacement_codes_resolve() {
        let assets = registry();
        for code in ["water-still-7", "lava-still-7"] {
            let block = assets.block_by_code(code).expect("liquid");
            let behavior = block
                .behaviors
                .iter()
                .find(|behavior| behavior.code.as_deref() == Some("FiniteSpreadingLiquid"))
                .expect("behavior");
            let value: serde_json::Value =
                serde_json::from_str(behavior.attributes.as_deref().unwrap()).unwrap();
            let source = value["sourceReplacementCode"].as_str().unwrap();
            let flowing = value["flowingReplacementCode"].as_str().unwrap();
            assert!(assets.block_by_code(source).is_some());
            assert!(assets.block_by_code(flowing).is_some());
        }
    }

    #[test]
    fn crop_properties_decode_into_stage_durations() {
        let assets = registry();
        let block = assets.block_by_code("crop-flax-1").expect("flax crop");
        let properties = crop_properties(block).expect("crop properties");
        assert!(properties.growth_stages >= 2);
        assert!(properties.total_growth_days > 0.0 || properties.total_growth_months > 0.0);
        let seconds = crop_stage_seconds(block).expect("stage duration");
        assert!(seconds > 60.0);
    }

    #[test]
    fn crop_stage_progression_stops_at_the_last_stage() {
        let assets = registry();
        let first = assets
            .block_by_code("crop-flax-1")
            .expect("crop")
            .block_id
            .unwrap();
        let next = next_crop_id(&assets, "crop-flax-1").expect("stage 2");
        assert_ne!(first, next);
        let last = assets
            .assets
            .blocks
            .iter()
            .filter_map(|block| block.code.as_deref())
            .filter(|code| code.starts_with("crop-flax-"))
            .max()
            .expect("flax stages");
        assert!(next_crop_id(&assets, last).is_none());
    }
    fn state_for_cave_in(tag: &str) -> (Arc<ServerState>, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("vs-worldsim-cavein-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = clap::Parser::parse_from([
            "vs-server",
            "--flat-world",
            "--ground-y",
            "100",
            "--cave-ins",
        ]);
        let state = Arc::new(ServerState::new(
            config,
            crate::fixtures::Fixtures::default(),
            Some(Arc::new(registry())),
            Arc::new(crate::world::World::load(&dir, false)),
            Arc::new(crate::metrics::Metrics::default()),
            None,
        ));
        (state, dir)
    }

    #[test]
    fn support_beams_reduce_cave_in_instability_distance() {
        let (state, dir) = state_for_cave_in("beams");
        let assets = state.assets.as_deref().unwrap();
        let rock = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .unwrap();
        state.world.set_block((1, 110, 0), rock);
        let (_, _, without) = state
            .worldsim
            .search_collapsible(&state, assets, (1, 110, 0), 6.0);
        assert!(without >= 99.0, "unsupported rock should be fully unstable");

        state.world.set_support_beams(
            (1, 100, 0),
            vec![crate::support_beams::PlacedBeam {
                start: [0.0, 0.0, 0.0],
                end: [4.0, 0.0, 0.0],
                block_id: 4224,
                facing: 4,
            }],
        );
        let (_, _, with) = state
            .worldsim
            .search_collapsible(&state, assets, (1, 110, 0), 6.0);
        assert!(
            with > 1.0 && with < 2.0,
            "10 blocks above the beam at maxSupportDistance 6 should be ~1.67: {with}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unstable_rock_props_resolve_and_collapse_a_floating_cluster() {
        let (state, dir) = state_for_cave_in("collapse");
        let assets = state.assets.as_deref().unwrap();
        let rock = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .unwrap();
        let block = assets.block(rock).unwrap();
        let props = unstable_rock_props(block).expect("rock-granite is unstable");
        assert!(props.collapse_chance > 0.0);
        assert!(props.collapsed_block.is_some());

        for pos in [(1, 110, 0), (2, 110, 0), (1, 110, 1), (1, 111, 0)] {
            state.world.set_block(pos, rock);
        }
        assert!(
            state.worldsim.check_collapsible(&state, (1, 110, 0)),
            "floating rock cluster should collapse"
        );
        assert!(
            state.generic.count() > 0,
            "collapse should spawn falling block entities"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
