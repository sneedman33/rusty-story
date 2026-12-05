//! Ground item entities.
//!
//! Item drops are ordinary entities (`EntityType = "item"`) whose watched
//! attributes contain an `ItemstackAttribute`. The server keeps a small
//! authoritative list, simulates gravity, merges nearby identical stacks, and
//! emits `EntitySpawn` / `EntityPosition` / `EntityDespawn` packets. Pickup is
//! server-authoritative: a nearby player receives the stack into the first
//! fitting inventory slot, then the entity is removed for everyone.
//! Ground items are saved with the world (`persistence::SavedItem`) and
//! restored on startup.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::collision::{self, Collision};
use crate::config::Config;
use crate::packets;
use crate::persistence::{SavedItem, SavedStack};
use crate::treeattr::{Attr, ItemStackAttr, Tree};
use crate::world::{Position, World};

/// Official `EntityItem` uses `DefaultSimulationRange * 3/4`.
const SIMULATION_RANGE: i32 = 96;
/// `entities/item.json` hitbox: 0.5 wide, 0.25 high, with Y1 = 0. The entity
/// position is therefore the item's feet, matching the client's collision box
/// and renderer. Using a centered box made items rest 0.14 blocks above the
/// ground, so the client saw them as free-falling and kept spinning them.
const ITEM_HALF_WIDTH: f64 = 0.25;
const ITEM_HEIGHT: f64 = 0.25;

struct FluidInfo {
    density: f64,
    surface: f64,
    liquid_code: String,
    push: Option<(f64, f64, f64)>,
    /// `BlockForFluidsLayer.coolingMediumTemperature`; lava is not a cooling
    /// medium for ground items.
    cooling_temp: Option<f32>,
}

#[derive(Default)]
struct FireState {
    on_fire_since: Option<Instant>,
    damage: f32,
    accum: f32,
}
const PICKUP_RADIUS_SQ: f64 = 1.5 * 1.5;
/// `EntityBehaviorCollectEntities.itemsPerSecond`.
const ITEMS_PER_SECOND: f32 = 23.0;
/// Player-dropped items are protected from instant re-pickup, like vanilla.
const PLAYER_DROP_PICKUP_DELAY: f64 = 1.0;
const ITEM_LIFETIME_SECS: f64 = 600.0;
const MAX_STACK: i32 = 64;
/// `GlobalConstants.GravityPerSecond` (1.22.7).
const GRAVITY_PER_SECOND: f64 = 0.37;
/// `GlobalConstants.AirDragAlways`.
const AIR_DRAG: f64 = 0.983;
/// `GlobalConstants.WaterDrag`.
const WATER_DRAG: f64 = 0.92;
/// `EntityBehaviorPassivePhysics.Init`: `GroundDragValue = 0.3 * factor`.
const GROUND_DRAG: f64 = 0.3;
/// Server entity physics tick, matching vanilla's 30 Hz entity tick.
const PHYSICS_TICK: f64 = 1.0 / 30.0;
/// `Entity.SelectionBox.Y2 - Entity.SwimmingOffsetY` for the item hitbox.
const SWIM_LINE_OFFSET: f64 = 0.25 - 0.25 * 0.66;

pub struct SpawnOutcome {
    #[allow(dead_code)]
    pub entity_id: i64,
    /// Present when this spawn created a new entity.
    pub spawn_frame: Option<Arc<[u8]>>,
    /// Present when the stack merged into an existing nearby entity.
    pub update_frame: Option<Arc<[u8]>>,
    pub position: Position,
}

pub struct ItemEntity {
    pub entity_id: i64,
    stack: RwLock<proto::ItemStack>,
    position: RwLock<Position>,
    motion: RwLock<(f64, f64, f64)>,
    data: RwLock<Arc<[u8]>>,
    fire: Mutex<FireState>,
    created: Instant,
    pickup_delay: f64,
    claimed: AtomicBool,
}

impl ItemEntity {
    pub fn stack(&self) -> proto::ItemStack {
        self.stack.read().expect("item stack lock").clone()
    }

    fn data(&self) -> Vec<u8> {
        Arc::clone(&self.data.read().expect("item data lock")).to_vec()
    }

    pub fn position(&self) -> Position {
        *self.position.read().expect("item position lock")
    }

    fn rebuild_data(&self) {
        let stack = self.stack();
        let position = self.position();
        let motion = *self.motion.read().expect("item motion lock");
        let data: Arc<[u8]> = build_item_data(self.entity_id, &stack, position, motion).into();
        *self.data.write().expect("item data lock") = data;
    }

    fn attributes_frame(&self, compress: bool) -> Option<Arc<[u8]>> {
        let data = Arc::clone(&self.data.read().expect("item data lock"));
        Some(
            packets::frame(
                &packets::entity_attributes(self.entity_id, data.to_vec()),
                compress,
            )
            .into(),
        )
    }
}

pub struct StepResult {
    pub moved: Vec<(i64, Position, Position, (f64, f64, f64))>,
    pub expired: Vec<i64>,
}

pub struct EntityManager {
    world: Arc<World>,
    assets: Option<Arc<AssetRegistry>>,
    next_id: AtomicI64,
    items: RwLock<HashMap<i64, Arc<ItemEntity>>>,
    flat: bool,
    replay: bool,
    ground_y: i32,
    compress: bool,
    pickup_budget: Mutex<HashMap<i32, f32>>,
    /// Fixed-step accumulator for the vanilla 30 Hz entity physics tick.
    physics_accum: Mutex<f64>,
}

impl EntityManager {
    pub fn new(world: Arc<World>, assets: Option<Arc<AssetRegistry>>, config: &Config) -> Self {
        Self {
            world,
            assets,
            // Player entity ids are small and deterministic. Ground items use
            // a separate high range so they cannot collide with players.
            next_id: AtomicI64::new(1_000_000_000),
            items: RwLock::new(HashMap::new()),
            flat: config.flat_world,
            replay: config.replay_world,
            ground_y: config.ground_y,
            compress: config.compress_packets(),
            pickup_budget: Mutex::new(HashMap::new()),
            physics_accum: Mutex::new(0.0),
        }
    }

    pub fn item_ids(&self) -> Vec<i64> {
        let mut ids: Vec<_> = self
            .items
            .read()
            .expect("items lock")
            .keys()
            .copied()
            .collect();
        ids.sort_unstable();
        ids
    }

    pub fn item_count(&self) -> usize {
        self.items.read().expect("items lock").len()
    }

    /// Snapshot every ground item for the `.vcdbs` state.
    pub fn snapshot(&self) -> Vec<SavedItem> {
        let items: Vec<Arc<ItemEntity>> = self
            .items
            .read()
            .expect("items lock")
            .values()
            .cloned()
            .collect();
        items
            .iter()
            .map(|item| SavedItem {
                stack: SavedStack::from(&item.stack()),
                position: item.position(),
                motion: {
                    let motion = *item.motion.read().expect("item motion lock");
                    [motion.0, motion.1, motion.2]
                },
                age_seconds: item.created.elapsed().as_secs_f64(),
                pickup_delay: item.pickup_delay,
            })
            .collect()
    }

    /// Live ground items in the form needed by the vanilla save writer.
    pub fn save_entities(&self) -> Vec<(i64, proto::ItemStack, Position, (f64, f64, f64))> {
        let items: Vec<Arc<ItemEntity>> = self
            .items
            .read()
            .expect("items lock")
            .values()
            .cloned()
            .collect();
        items
            .iter()
            .map(|item| {
                (
                    item.entity_id,
                    item.stack(),
                    item.position(),
                    *item.motion.read().expect("item motion lock"),
                )
            })
            .collect()
    }

    /// Restore ground items from a previous server run. Entity ids are
    /// reassigned; no client is connected yet.
    pub fn restore(&self, saved: &[SavedItem]) {
        let now = Instant::now();
        let mut restored = 0usize;
        for item in saved {
            if item.age_seconds > ITEM_LIFETIME_SECS
                || !item.position.x.is_finite()
                || !item.position.y.is_finite()
                || !item.position.z.is_finite()
            {
                continue;
            }
            let mut stack: proto::ItemStack = (&item.stack).into();
            if stack.item_id.unwrap_or(0) <= 0 || stack.stack_size.unwrap_or(0) <= 0 {
                continue;
            }
            let entity_id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let finite_or_zero = |value: f64| {
                if value.is_finite() {
                    value.clamp(-64.0, 64.0)
                } else {
                    0.0
                }
            };
            let motion = (
                finite_or_zero(item.motion[0]),
                finite_or_zero(item.motion[1]),
                finite_or_zero(item.motion[2]),
            );
            stack.stack_size = Some(stack.stack_size.unwrap_or(0).max(1));
            let age = if item.age_seconds.is_finite() {
                item.age_seconds.max(0.0)
            } else {
                0.0
            };
            let created = now.checked_sub(Duration::from_secs_f64(age)).unwrap_or(now);
            let entity = Arc::new(ItemEntity {
                entity_id,
                stack: RwLock::new(stack.clone()),
                position: RwLock::new(item.position),
                motion: RwLock::new(motion),
                data: RwLock::new(build_item_data(entity_id, &stack, item.position, motion).into()),
                fire: Mutex::new(FireState::default()),
                created,
                pickup_delay: item.pickup_delay.max(0.0),
                claimed: AtomicBool::new(false),
            });
            self.items
                .write()
                .expect("items lock")
                .insert(entity_id, entity);
            restored += 1;
        }
        if restored > 0 {
            tracing::info!("restored {restored} ground item entit(ies)");
        }
    }

    /// Spawn frame for restored items near a joining player.
    pub fn nearby_spawn_frame(&self, position: Position, radius: f64) -> Option<Arc<[u8]>> {
        let radius_sq = radius * radius;
        let entities: Vec<proto::Entity> = self
            .items
            .read()
            .expect("items lock")
            .values()
            .filter_map(|item| {
                let p = item.position();
                let dx = p.x - position.x;
                let dy = p.y - position.y;
                let dz = p.z - position.z;
                (dx * dx + dy * dy + dz * dz <= radius_sq).then(|| proto::Entity {
                    entity_type: Some("item".to_string()),
                    entity_id: Some(item.entity_id),
                    simulation_range: Some(SIMULATION_RANGE),
                    data: Some(item.data.read().expect("item data lock").to_vec()),
                })
            })
            .collect();
        if entities.is_empty() {
            return None;
        }
        Some(packets::frame(&packets::entity_spawn(entities), self.compress).into())
    }
    /// Current non-player entity snapshots for per-observer tracking.
    pub fn network_snapshots(&self) -> Vec<crate::positions::EntitySnapshot> {
        self.items
            .read()
            .expect("items lock")
            .values()
            .map(|item| crate::positions::EntitySnapshot {
                entity_id: item.entity_id,
                position: item.position(),
                range: crate::positions::TRACKING_RANGE,
                kind: crate::positions::EntityKind::Item,
                spawn_already_broadcast: false,
            })
            .collect()
    }

    /// One `EntitySpawn` frame for an entity that a client is starting to track.
    pub fn spawn_frame(&self, entity_id: i64) -> Option<Arc<[u8]>> {
        let item = self
            .items
            .read()
            .expect("items lock")
            .get(&entity_id)
            .cloned()?;
        let entity = proto::Entity {
            entity_type: Some("item".to_string()),
            entity_id: Some(item.entity_id),
            simulation_range: Some(SIMULATION_RANGE),
            data: Some(item.data.read().expect("item data lock").to_vec()),
        };
        Some(packets::frame(&packets::entity_spawn(vec![entity]), self.compress).into())
    }

    /// Spawn a stack, merging into a nearby identical stack when possible.
    pub fn spawn_item(
        &self,
        mut stack: proto::ItemStack,
        position: Position,
        motion: (f64, f64, f64),
    ) -> SpawnOutcome {
        let size = stack.stack_size.unwrap_or(0).max(1);
        stack.stack_size = Some(size);
        let max_stack = self.max_stack(&stack);
        if let Some(existing) = self.find_merge_target(&stack, position) {
            let mut merged = false;
            if let Ok(mut held) = existing.stack.write() {
                let held_size = held.stack_size.unwrap_or(0);
                if held_size + size <= max_stack {
                    held.stack_size = Some(held_size + size);
                    merged = true;
                }
            }
            if merged {
                existing.rebuild_data();
                let position = existing.position();
                return SpawnOutcome {
                    entity_id: existing.entity_id,
                    spawn_frame: None,
                    update_frame: existing.attributes_frame(self.compress),
                    position,
                };
            }
        }

        self.spawn_new(stack, position, motion, PLAYER_DROP_PICKUP_DELAY)
    }

    /// Spawn a stack without merging, for vanilla-style block drops where
    /// every dropped item is its own entity and can be collected immediately.
    pub fn spawn_item_unmerged(
        &self,
        stack: proto::ItemStack,
        position: Position,
        motion: (f64, f64, f64),
    ) -> SpawnOutcome {
        self.spawn_new(stack, position, motion, 0.0)
    }

    fn spawn_new(
        &self,
        mut stack: proto::ItemStack,
        position: Position,
        motion: (f64, f64, f64),
        pickup_delay: f64,
    ) -> SpawnOutcome {
        let size = stack.stack_size.unwrap_or(0).max(1);
        stack.stack_size = Some(size);
        let entity_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let item = Arc::new(ItemEntity {
            entity_id,
            stack: RwLock::new(stack.clone()),
            position: RwLock::new(position),
            motion: RwLock::new(motion),
            data: RwLock::new(build_item_data(entity_id, &stack, position, motion).into()),
            fire: Mutex::new(FireState::default()),
            created: Instant::now(),
            pickup_delay,
            claimed: AtomicBool::new(false),
        });
        let spawn_frame: Arc<[u8]> = packets::frame(
            &packets::entity_spawn(vec![proto::Entity {
                entity_type: Some("item".to_string()),
                entity_id: Some(entity_id),
                simulation_range: Some(SIMULATION_RANGE),
                data: Some(item.data.read().expect("item data lock").to_vec()),
            }]),
            self.compress,
        )
        .into();
        self.items
            .write()
            .expect("items lock")
            .insert(entity_id, item);
        SpawnOutcome {
            entity_id,
            spawn_frame: Some(spawn_frame),
            update_frame: None,
            position,
        }
    }

    fn max_stack(&self, stack: &proto::ItemStack) -> i32 {
        let id = stack.item_id.unwrap_or(0);
        let size = match stack.item_class.unwrap_or(1) {
            0 => self
                .assets
                .as_ref()
                .and_then(|assets| assets.block(id))
                .and_then(|block| block.max_stack_size),
            _ => self
                .assets
                .as_ref()
                .and_then(|assets| assets.item(id))
                .and_then(|item| item.max_stack_size),
        };
        size.unwrap_or(MAX_STACK).max(1)
    }

    fn find_merge_target(
        &self,
        stack: &proto::ItemStack,
        position: Position,
    ) -> Option<Arc<ItemEntity>> {
        if stack.item_id.unwrap_or(0) <= 0 {
            return None;
        }
        self.items
            .read()
            .expect("items lock")
            .values()
            .find(|item| {
                if item.claimed.load(Ordering::Relaxed) {
                    return false;
                }
                let held = item.stack();
                held.item_class == stack.item_class
                    && held.item_id == stack.item_id
                    && held.attributes == stack.attributes
                    && {
                        let item_pos = item.position();
                        let dx = item_pos.x - position.x;
                        let dy = item_pos.y - position.y;
                        let dz = item_pos.z - position.z;
                        dx * dx + dy * dy + dz * dz <= 1.5 * 1.5
                    }
            })
            .cloned()
    }

    /// Advance perishable stacks on the ground. Returns `(updated frames,
    /// expired items)` so the caller can broadcast attribute updates or
    /// despawns.
    pub fn tick_perishables(
        &self,
        assets: &AssetRegistry,
        elapsed_hours: f64,
        total_hours: f64,
    ) -> (Vec<(Position, Arc<[u8]>)>, Vec<(i64, Position)>) {
        let items: Vec<Arc<ItemEntity>> = self
            .items
            .read()
            .expect("items lock")
            .values()
            .cloned()
            .collect();
        let mut updated = Vec::new();
        let mut expired = Vec::new();
        for item in items {
            let stack = item.stack();
            match crate::spoilage::advance_stack_deep(assets, &stack, elapsed_hours, total_hours) {
                crate::spoilage::Advance::Unchanged => {}
                crate::spoilage::Advance::Changed(next) => {
                    *item.stack.write().expect("item stack lock") = next;
                    item.rebuild_data();
                    if let Some(frame) = item.attributes_frame(self.compress) {
                        updated.push((item.position(), frame));
                    }
                }
                crate::spoilage::Advance::Removed => {
                    let position = item.position();
                    self.items
                        .write()
                        .expect("items lock")
                        .remove(&item.entity_id);
                    expired.push((item.entity_id, position));
                }
            }
        }
        (updated, expired)
    }

    /// Loose items that could be eaten by an animal. The returned stacks are
    /// clones; callers consume through `consume_one`.
    pub fn nearby_items(
        &self,
        position: Position,
        radius: f64,
    ) -> Vec<(i64, proto::ItemStack, Position)> {
        let radius_sq = radius * radius;
        self.items
            .read()
            .expect("items lock")
            .values()
            .filter_map(|item| {
                let p = item.position();
                let dx = p.x - position.x;
                let dy = p.y - position.y;
                let dz = p.z - position.z;
                (dx * dx + dy * dy + dz * dz <= radius_sq)
                    .then(|| (item.entity_id, item.stack(), p))
            })
            .collect()
    }

    /// Remove one item from a stack. Returns the remaining stack data or
    /// `None` when the entity was removed.
    pub fn consume_one(&self, entity_id: i64) -> Option<(Position, Option<Vec<u8>>)> {
        let item = self
            .items
            .read()
            .expect("items lock")
            .get(&entity_id)
            .cloned()?;
        let position = item.position();
        let mut stack = item.stack();
        let size = stack.stack_size.unwrap_or(0);
        if size <= 1 {
            self.items.write().expect("items lock").remove(&entity_id);
            return Some((position, None));
        }
        stack.stack_size = Some(size - 1);
        *item.stack.write().expect("item stack lock") = stack;
        item.rebuild_data();
        Some((position, Some(item.data())))
    }

    pub fn remove_item(&self, entity_id: i64) -> Option<Arc<ItemEntity>> {
        self.items.write().expect("items lock").remove(&entity_id)
    }

    pub fn item_position(&self, entity_id: i64) -> Option<Position> {
        self.items
            .read()
            .expect("items lock")
            .get(&entity_id)
            .map(|item| item.position())
    }

    pub fn release_claim(&self, entity_id: i64) {
        if let Some(item) = self.items.read().expect("items lock").get(&entity_id) {
            item.claimed.store(false, Ordering::Release);
        }
    }

    fn stack_density(&self, stack: &proto::ItemStack) -> f64 {
        let Some(assets) = self.assets.as_deref() else {
            return 2000.0;
        };
        match stack.item_class.unwrap_or(1) {
            0 => assets
                .block(stack.item_id.unwrap_or(0))
                .and_then(|block| block.material_density),
            _ => assets
                .item(stack.item_id.unwrap_or(0))
                .and_then(|item| item.material_density),
        }
        .map(|density| density.max(1) as f64)
        .unwrap_or(2000.0)
    }

    fn fluid_layer_block(&self, pos: (i32, i32, i32)) -> Option<i32> {
        self.world
            .liquid_edit(pos)
            .filter(|id| *id != 0)
            .or_else(|| self.world.official_fluid_block(pos))
            .filter(|id| *id != 0)
    }

    fn fluid_at(&self, x: f64, y: f64, z: f64) -> Option<FluidInfo> {
        let assets = self.assets.as_deref()?;
        let pos = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        // Vanilla checks `BlockLayersAccess.Fluid` for swimming, not the most
        // solid block. A reed/lily/plant occupying the solid layer must not
        // hide the water in the fluid layer, otherwise drops spawned inside
        // cattails fall through the water.
        let id = self.fluid_layer_block(pos)?;
        let block = assets.block(id)?;
        let level = block.liquid_level.unwrap_or(0);
        if level <= 0 || block.liquid_code.is_none() {
            return None;
        }
        let above_liquid = self
            .fluid_layer_block((pos.0, pos.1 + 1, pos.2))
            .and_then(|id| assets.block(id))
            .map(|block| block.liquid_level.unwrap_or(0) > 0)
            .unwrap_or(false);
        let surface = pos.1 as f64 + level as f64 / 8.0 + if above_liquid { 1.125 } else { 0.0 };
        let push = block
            .attributes
            .as_deref()
            .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
            .and_then(|value| {
                let push = value.get("pushVector")?;
                Some((
                    push.get("x")?.as_f64()?,
                    push.get("y")?.as_f64()?,
                    push.get("z")?.as_f64()?,
                ))
            });
        let cooling_temp = (block.liquid_code.as_deref() != Some("lava")).then(|| {
            block
                .attributes
                .as_deref()
                .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
                .and_then(|value| {
                    value
                        .get("coolingMediumTemperature")
                        .and_then(serde_json::Value::as_f64)
                })
                .unwrap_or(20.0) as f32
        });
        Some(FluidInfo {
            density: block.material_density.unwrap_or(1000) as f64,
            surface,
            liquid_code: block.liquid_code.clone().unwrap_or_default(),
            push,
            cooling_temp,
        })
    }

    pub fn step(&self, dt: f64) -> StepResult {
        let mut result = StepResult {
            moved: Vec::new(),
            expired: Vec::new(),
        };
        // Vanilla entity physics runs on a fixed 30 Hz tick; callers may step
        // at any cadence, so carry the remainder between calls.
        let ticks = {
            let mut accum = self.physics_accum.lock().expect("physics accum lock");
            *accum += dt.max(0.0);
            let ticks = (*accum / PHYSICS_TICK).floor() as usize;
            *accum -= ticks as f64 * PHYSICS_TICK;
            ticks
        };
        if ticks == 0 {
            return result;
        }
        let collision = Collision::from_parts(
            &self.world,
            self.assets.as_deref(),
            self.flat,
            self.replay,
            self.ground_y,
            collision::surface_block(self.assets.as_deref()),
        );
        let items: Vec<Arc<ItemEntity>> = self
            .items
            .read()
            .expect("items lock")
            .values()
            .cloned()
            .collect();
        for item in items {
            let age = item.created.elapsed().as_secs_f64();
            if age > ITEM_LIFETIME_SECS {
                result.expired.push(item.entity_id);
                continue;
            }
            let previous = item.position();
            let (mut mx, mut my, mut mz) = *item.motion.read().expect("item motion lock");
            let old_motion = (mx, my, mz);
            let fluid = self.fluid_at(previous.x, previous.y, previous.z);
            // `EntityItem.OnGameTick`: lava ignites, water extinguishes, and
            // burning items take 0.5 fire damage per second. `EntityItem`
            // overrides ShouldReceiveDamage and dies after more than 4 fire
            // damage (nine damage ticks).
            let in_lava = fluid
                .as_ref()
                .is_some_and(|fluid| fluid.liquid_code == "lava");
            let mut burned_up = false;
            {
                let mut fire = item.fire.lock().expect("item fire lock");
                if in_lava && fire.on_fire_since.is_none() {
                    fire.on_fire_since = Some(Instant::now());
                }
                if let Some(started) = fire.on_fire_since {
                    let water = fluid.as_ref().is_some_and(|fluid| {
                        !fluid.liquid_code.is_empty() && fluid.liquid_code != "lava"
                    });
                    if (water || started.elapsed() > Duration::from_secs(12)) && !in_lava {
                        fire.on_fire_since = None;
                        fire.accum = 0.0;
                    } else {
                        fire.accum += dt as f32;
                        if fire.accum > 1.0 {
                            fire.accum = 0.0;
                            fire.damage += 0.5;
                        }
                        if fire.damage > 4.0 {
                            burned_up = true;
                        }
                    }
                }
            }
            if burned_up {
                result.expired.push(item.entity_id);
                continue;
            }
            let grounded = collision.supported(
                previous.x,
                previous.y,
                previous.z,
                ITEM_HALF_WIDTH,
                0.0,
                ITEM_HEIGHT,
            ) || collision.collides_box(
                previous.x,
                previous.y - 0.06,
                previous.z,
                ITEM_HALF_WIDTH,
                0.0,
                ITEM_HEIGHT,
            );
            // Cooling liquid contact (`EntityItem.OnGameTick`).
            if let Some(fluid) = fluid.as_ref() {
                if let Some(target_temp) = fluid.cooling_temp {
                    let hours = self.world.total_seconds() as f64 / 3600.0;
                    let mut stack = item.stack();
                    let temperature = crate::heating::stack_temperature(&stack, hours);
                    if temperature > target_temp {
                        let next = (temperature - 200.0 * dt as f32).max(target_temp);
                        crate::heating::set_stack_temperature(&mut stack, next, hours, false);
                        *item.stack.write().expect("item stack lock") = stack;
                    }
                }
            }
            // Vanilla `EntityBehaviorPassivePhysics.MotionAndCollision` on the
            // fixed 30 Hz entity tick; `dtFactor = 60 * dt`.
            let density = self.stack_density(&item.stack());
            let mut pos = previous;
            for _ in 0..ticks {
                let tick = PHYSICS_TICK;
                let dt_factor = 60.0 * tick;
                let fluid = self.fluid_at(pos.x, pos.y, pos.z);
                let feet_in_liquid = fluid.is_some();
                let on_ground = grounded
                    || collision.supported(
                        pos.x,
                        pos.y,
                        pos.z,
                        ITEM_HALF_WIDTH,
                        0.0,
                        ITEM_HEIGHT,
                    );
                if on_ground {
                    if (mx * mx + mz * mz).sqrt() < 1e-5 {
                        mx = 0.0;
                        mz = 0.0;
                    } else if !feet_in_liquid {
                        // `friction = 1 - GroundDragValue * belowBlock.DragMultiplier`
                        let friction = 1.0 - GROUND_DRAG;
                        mx *= friction;
                        mz *= friction;
                    }
                }
                if let Some(fluid) = fluid.as_ref() {
                    let drag = WATER_DRAG.powf(tick * 33.0);
                    mx *= drag;
                    my *= drag;
                    mz *= drag;
                    if let Some((px, py, pz)) = fluid.push {
                        let strength = 300.0
                            / density.clamp(750.0, 2500.0)
                            * (dt_factor);
                        mx += px * strength;
                        my += py * strength;
                        mz += pz * strength;
                    }
                    if age > 0.25 {
                        let boyancy = (1.0 - density / fluid.density).clamp(-1.0, 1.0);
                        let submerged =
                            (fluid.surface - pos.y - SWIM_LINE_OFFSET).clamp(0.0, 1.0);
                        let boyancy_strength =
                            (60.0 * boyancy * submerged).clamp(-0.5, 1.5) - 1.0;
                        let water_drag = (10.0
                            * ((mx * mx + my * my + mz * mz).sqrt() * (dt_factor)).abs()
                            - 0.019_999_999_552_965_164)
                            .clamp(1.0, 1.25);
                        my += GRAVITY_PER_SECOND / 60.0 * (dt_factor) * boyancy_strength;
                        mx /= water_drag;
                        my /= water_drag;
                        mz /= water_drag;
                    }
                } else {
                    let drag = AIR_DRAG.powf(tick * 33.0);
                    mx *= drag;
                    my *= drag;
                    mz *= drag;
                    if age > 0.25 {
                        my -= GRAVITY_PER_SECOND / 60.0 * (dt_factor);
                    }
                }
                let desired = Position {
                    x: pos.x + mx * (dt_factor),
                    y: pos.y + my * (dt_factor),
                    z: pos.z + mz * (dt_factor),
                    yaw: pos.yaw,
                    pitch: pos.pitch,
                };
                let (next, corrected) = collision.resolve_box(
                    pos,
                    desired,
                    ITEM_HALF_WIDTH,
                    0.0,
                    ITEM_HEIGHT,
                );
                if (next.x - desired.x).abs() > 1e-4 {
                    mx = 0.0;
                }
                if (next.y - desired.y).abs() > 1e-4 {
                    my = 0.0;
                }
                if (next.z - desired.z).abs() > 1e-4 {
                    mz = 0.0;
                }
                pos = next;
                let _ = corrected;
            }
            let next = pos;
            *item.motion.write().expect("item motion lock") = (mx, my, mz);
            let moved = (next.x - previous.x).abs() > 1e-4
                || (next.y - previous.y).abs() > 1e-4
                || (next.z - previous.z).abs() > 1e-4;
            let motion_changed = (mx - old_motion.0).abs() > 1e-6
                || (my - old_motion.1).abs() > 1e-6
                || (mz - old_motion.2).abs() > 1e-6;
            if moved {
                *item.position.write().expect("item position lock") = next;
                result
                    .moved
                    .push((item.entity_id, previous, next, (mx, my, mz)));
            } else if motion_changed {
                // The client extrapolates item positions from the last
                // position packet's motion. Send a final packet when the
                // motion drops to zero even if the position did not change,
                // otherwise the client keeps sliding the item forever.
                result
                    .moved
                    .push((item.entity_id, previous, previous, (mx, my, mz)));
            }
        }
        result
    }

    /// Choose at most one item per player. Claims are released by the caller
    /// when delivery fails.
    pub fn pickup_candidates(&self, dt: f32) -> Vec<(i64, i32, proto::ItemStack)> {
        let players = self.world.players();
        let ready: std::collections::HashSet<i32> = players
            .iter()
            .filter(|player| player.is_ready() && player.alive.load(Ordering::Acquire))
            .map(|player| player.client_id)
            .collect();
        let mut budgets = self.pickup_budget.lock().expect("pickup budget lock");
        budgets.retain(|client_id, _| ready.contains(client_id));
        for player in &players {
            if !player.is_ready() || !player.alive.load(Ordering::Acquire) {
                continue;
            }
            if player.item_collect_mode() == 1 && !player.sneak() {
                continue;
            }
            if player.collect_blocked() {
                continue;
            }
            *budgets.entry(player.client_id).or_insert(0.0) += ITEMS_PER_SECOND * dt;
        }
        let mut out = Vec::new();
        let items: Vec<Arc<ItemEntity>> = self
            .items
            .read()
            .expect("items lock")
            .values()
            .cloned()
            .collect();
        for item in items {
            if item.created.elapsed().as_secs_f64() < item.pickup_delay {
                continue;
            }
            if item.claimed.swap(true, Ordering::AcqRel) {
                continue;
            }
            let item_pos = item.position();
            let mut best: Option<(f64, i32)> = None;
            for player in &players {
                if !player.is_ready() || !player.alive.load(Ordering::Acquire) {
                    continue;
                }
                if player.item_collect_mode() == 1 && !player.sneak() {
                    continue;
                }
                if player.collect_blocked() {
                    continue;
                }
                let p = player.position();
                let dx = p.x - item_pos.x;
                // EntityBehaviorCollectEntities samples the player selection
                // box centre, which is about 0.9 blocks above the feet, with
                // separate horizontal and vertical ranges of 1.5 blocks.
                let dy = p.y + 0.9 - item_pos.y;
                let dz = p.z - item_pos.z;
                let horizontal_sq = dx * dx + dz * dz;
                let distance_sq = horizontal_sq + dy * dy;
                if horizontal_sq <= PICKUP_RADIUS_SQ
                    && dy.abs() <= 1.5
                    && best.map_or(true, |(best_distance, _)| distance_sq < best_distance)
                {
                    best = Some((distance_sq, player.client_id));
                }
            }
            match best {
                Some((_, client_id)) => {
                    let budget = budgets.entry(client_id).or_insert(0.0);
                    if *budget < 1.0 {
                        item.claimed.store(false, Ordering::Release);
                        continue;
                    }
                    *budget -= 1.0;
                    out.push((item.entity_id, client_id, item.stack()));
                }
                None => item.claimed.store(false, Ordering::Release),
            }
        }
        out
    }

    pub fn position_payload(&self, entity_id: i64, tick: i32) -> Option<Arc<[u8]>> {
        let item = self
            .items
            .read()
            .expect("items lock")
            .get(&entity_id)
            .cloned()?;
        let position = item.position();
        let motion = *item.motion.read().expect("item motion lock");
        const SCALE: f64 = 16_384.0;
        let extra = packets::PositionExtra {
            motion_x: (motion.0 * SCALE) as i64,
            motion_y: (motion.1 * SCALE) as i64,
            motion_z: (motion.2 * SCALE) as i64,
            ..Default::default()
        };
        let payload = packets::position_entry_payload(
            entity_id,
            (position.x * SCALE) as i64,
            (position.y * SCALE) as i64,
            (position.z * SCALE) as i64,
            0,
            0,
            tick,
            0,
            &extra,
        );
        Some(payload.into())
    }
}

fn build_item_data(
    entity_id: i64,
    stack: &proto::ItemStack,
    position: Position,
    motion: (f64, f64, f64),
) -> Vec<u8> {
    let mut tree = Tree::new();
    tree.push((
        "itemstack".to_string(),
        Attr::ItemStack(Some(ItemStackAttr::from_proto(stack))),
    ));
    tree.push(("entityDead".to_string(), Attr::Int(0)));
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(&entity_id.to_le_bytes());
    out.extend_from_slice(&crate::treeattr::encode(&tree));
    // EntityPos.ToBytes
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    out.extend_from_slice(&0f32.to_le_bytes()); // roll
    out.extend_from_slice(&position.yaw.to_le_bytes());
    out.extend_from_slice(&position.pitch.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes()); // stance
    out.extend_from_slice(&motion.0.to_le_bytes());
    out.extend_from_slice(&motion.1.to_le_bytes());
    out.extend_from_slice(&motion.2.to_le_bytes());
    // PositionBeforeFalling
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    crate::treeattr::write_dotnet_string(&mut out, "item");
    // Empty animation tree.
    out.push(0);
    // TagSetFast (4 x u64) + controlling controls.
    out.extend_from_slice(&[0u8; 32]);
    out.extend_from_slice(&0i32.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn lava_burns_ground_items_and_water_extinguishes_them() {
        let dir = std::env::temp_dir().join(format!("vs-item-fire-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let registry =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .unwrap();
        let assets = Arc::new(registry);
        let world = Arc::new(World::load(&dir, false));
        let lava = assets
            .block_by_code("lava-still-7")
            .and_then(|block| block.block_id)
            .unwrap();
        let water = assets
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .unwrap();
        let manager = EntityManager::new(Arc::clone(&world), Some(assets.clone()), &config);
        let stick = assets
            .item_by_code("stick")
            .and_then(|item| item.item_id)
            .unwrap();
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(stick),
            stack_size: Some(1),
            attributes: None,
        };
        world.set_liquid_block((0, 101, 0), lava);
        let burning = manager.spawn_item_unmerged(
            stack.clone(),
            Position {
                x: 0.5,
                y: 101.5,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            (0.0, 0.0, 0.0),
        );
        let mut expired = false;
        for _ in 0..140 {
            let step = manager.step(0.1);
            if step.expired.contains(&burning.entity_id) {
                expired = true;
                break;
            }
        }
        assert!(expired, "an item immersed in lava must burn up");

        world.set_liquid_block((0, 101, 0), 0);
        world.set_liquid_block((0, 101, 1), water);
        let safe = manager.spawn_item_unmerged(
            stack,
            Position {
                x: 0.5,
                y: 101.5,
                z: 1.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            (0.0, 0.0, 0.0),
        );
        for _ in 0..140 {
            let step = manager.step(0.1);
            assert!(
                !step.expired.contains(&safe.entity_id),
                "a normal item must not be destroyed by water"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn item_floats_on_the_liquid_surface() {
        let dir = std::env::temp_dir().join(format!("vs-item-fluid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let registry =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .unwrap();
        let assets = Arc::new(registry);
        let world = Arc::new(World::load(&dir, false));
        let water = assets
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_liquid_block((0, 101, 0), water);
        let manager = EntityManager::new(Arc::clone(&world), Some(assets.clone()), &config);
        let stick = assets
            .item_by_code("stick")
            .and_then(|item| item.item_id)
            .unwrap();
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(stick),
            stack_size: Some(1),
            attributes: None,
        };
        let position = Position {
            x: 0.5,
            y: 102.5,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        manager.spawn_item_unmerged(stack, position, (0.0, 0.0, 0.0));
        std::thread::sleep(std::time::Duration::from_millis(300));
        for _ in 0..200 {
            manager.step(0.05);
        }
        let id = manager.item_ids()[0];
        let y = manager.item_position(id).unwrap().y;
        assert!(
            (101.4..102.2).contains(&y),
            "item should rest near the water surface, got y={y}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cattail_tops_float_on_water() {
        let dir = std::env::temp_dir().join(format!("vs-item-cattail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let registry =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .unwrap();
        let assets = Arc::new(registry);
        let world = Arc::new(World::load(&dir, false));
        let water = assets
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_liquid_block((0, 101, 0), water);
        let reed = assets
            .block_by_code("tallplant-coopersreed-water-normal-free")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_block((0, 101, 0), reed);
        let manager = EntityManager::new(Arc::clone(&world), Some(assets.clone()), &config);
        let tops = assets
            .item_by_code("cattailtops")
            .and_then(|item| item.item_id)
            .unwrap();
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(tops),
            stack_size: Some(1),
            attributes: None,
        };
        let position = Position {
            x: 0.5,
            y: 101.2,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        manager.spawn_item_unmerged(stack, position, (0.0, 0.0, 0.0));
        std::thread::sleep(std::time::Duration::from_millis(300));
        for _ in 0..400 {
            manager.step(0.05);
        }
        let id = manager.item_ids()[0];
        let y = manager.item_position(id).unwrap().y;
        assert!(
            (101.4..102.2).contains(&y),
            "cattail tops should rest near the water surface, got y={y}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn item_rests_on_solid_flat_ground() {
        let dir = std::env::temp_dir().join(format!("vs-item-ground-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let world = Arc::new(World::load(&dir, false));
        let manager = EntityManager::new(Arc::clone(&world), None, &config);
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(77),
            stack_size: Some(1),
            attributes: None,
        };
        let position = Position {
            x: 0.5,
            y: 102.5,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        manager.spawn_item_unmerged(stack, position, (0.0, 0.0, 0.0));
        std::thread::sleep(std::time::Duration::from_millis(300));
        for _ in 0..200 {
            manager.step(0.05);
        }
        let id = manager.item_ids()[0];
        let y = manager.item_position(id).unwrap().y;
        assert!(
            (100.0..101.0).contains(&y),
            "item should rest on the ground, got y={y}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn item_rests_on_generated_worldgen_ground() {
        use crate::world::GeneratedChunkData;
        let dir = std::env::temp_dir().join(format!("vs-item-gen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--ground-y", "100"]);
        let registry =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .unwrap();
        let rock = registry
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .unwrap();
        let assets = Arc::new(registry);
        let world = Arc::new(World::load(&dir, false));
        let mut solid = Vec::new();
        let mut fluid = Vec::new();
        for section in 0..8 {
            let mut solid_layer = vec![0i32; 32 * 32 * 32];
            let mut fluid_layer = vec![0i32; 32 * 32 * 32];
            for y in 0..32 {
                if section * 32 + y < 100 {
                    for z in 0..32 {
                        for x in 0..32 {
                            solid_layer[(y * 32 + z) * 32 + x] = rock;
                        }
                    }
                }
            }
            solid.push(Arc::from(solid_layer));
            fluid.push(Arc::from(fluid_layer));
        }
        world.set_generated_column(
            0,
            0,
            GeneratedChunkData {
                solid,
                fluid,
                rain_height: vec![100; 32 * 32],
                terrain_height: vec![100; 32 * 32],
                block_entities: std::collections::HashMap::new(),
            },
        );
        let manager = EntityManager::new(Arc::clone(&world), Some(assets), &config);
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(77),
            stack_size: Some(1),
            attributes: None,
        };
        let position = Position {
            x: 0.5,
            y: 102.5,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        manager.spawn_item_unmerged(stack, position, (0.0, 0.0, 0.0));
        std::thread::sleep(std::time::Duration::from_millis(300));
        for _ in 0..200 {
            manager.step(0.05);
        }
        let id = manager.item_ids()[0];
        let y = manager.item_position(id).unwrap().y;
        assert!(
            (100.0..100.05).contains(&y),
            "item should rest with its feet on generated worldgen terrain, got y={y}"
        );

        // A tossed item falls much faster than the 10 Hz support probe can
        // see. Before the first block edit exists, collision must still use
        // the generated column so the item cannot tunnel through the ground.
        let falling = manager.spawn_item_unmerged(
            proto::ItemStack {
                item_class: Some(1),
                item_id: Some(77),
                stack_size: Some(1),
                attributes: None,
            },
            Position {
                x: 0.5,
                y: 110.5,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            (0.0, -20.0, 0.0),
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
        for _ in 0..50 {
            manager.step(0.1);
        }
        let y = manager
            .item_position(falling.entity_id)
            .expect("falling item still exists")
            .y;
        assert!(
            (100.0..100.05).contains(&y),
            "fast-falling item tunneled through generated terrain, got y={y}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn item_with_horizontal_velocity_stops_on_flat_ground() {
        let dir = std::env::temp_dir().join(format!("vs-item-slide-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let world = Arc::new(World::load(&dir, false));
        let manager = EntityManager::new(Arc::clone(&world), None, &config);
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(77),
            stack_size: Some(1),
            attributes: None,
        };
        let position = Position {
            x: 0.5,
            y: 101.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        // Vanilla item velocities are blocks per 1/60 s tick; 0.05 is a
        // typical player-drop toss (3 blocks/s).
        manager.spawn_item_unmerged(stack, position, (0.05, 0.0, 0.0));
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut trace = Vec::new();
        let mut last_motion = None;
        for _ in 0..200 {
            let step = manager.step(0.05);
            for (_, _, _, motion) in &step.moved {
                last_motion = Some(*motion);
            }
            let id = manager.item_ids()[0];
            let p = manager.item_position(id).unwrap();
            trace.push((p.x, p.y));
        }
        assert_eq!(
            last_motion,
            Some((0.0, 0.0, 0.0)),
            "the last position update must carry zero motion so the client stops extrapolating"
        );
        let (x, y) = *trace.last().unwrap();
        eprintln!("slide end x={x:.3} y={y:.3} trace_start={:?}", &trace[..10]);
        assert!(
            x < 4.0,
            "item should stop after a short slide, got x={x} y={y}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn item_snapshot_restores_stack_position_and_motion() {
        let dir = std::env::temp_dir().join(format!("vs-item-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let world = Arc::new(World::load(&dir, false));
        let manager = EntityManager::new(Arc::clone(&world), None, &config);
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(77),
            stack_size: Some(4),
            attributes: None,
        };
        let position = Position {
            x: 3.5,
            y: 100.5,
            z: -2.5,
            yaw: 0.4,
            pitch: 0.1,
        };
        manager.spawn_item_unmerged(stack.clone(), position, (0.2, 0.1, -0.1));
        assert!(manager
            .nearby_spawn_frame(position, 8.0)
            .is_some_and(|frame| !frame.is_empty()));
        let saved = manager.snapshot();
        assert_eq!(saved.len(), 1);

        let restored = EntityManager::new(world, None, &config);
        restored.restore(&saved);
        assert_eq!(restored.item_count(), 1);
        let id = restored.item_ids()[0];
        let item = restored
            .items
            .read()
            .expect("items lock")
            .get(&id)
            .cloned()
            .expect("restored item");
        assert_eq!(item.stack(), stack);
        assert_eq!(item.position(), position);
        let motion = *item.motion.read().expect("item motion lock");
        assert!((motion.0 - 0.2).abs() < 1e-9);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn item_entity_blob_has_itemstack_and_sync_suffix() {
        let stack = proto::ItemStack {
            item_class: Some(0),
            item_id: Some(12),
            stack_size: Some(3),
            attributes: None,
        };
        let position = Position {
            x: 1.0,
            y: 100.0,
            z: 2.0,
            yaw: 0.0,
            pitch: 0.0,
        };
        let data = build_item_data(99, &stack, position, (0.0, 0.0, 0.0));
        let (entity_id, tree, suffix) = crate::treeattr::split_entity_data(&data).unwrap();
        assert_eq!(entity_id, 99);
        let found = tree
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("itemstack", Attr::ItemStack(Some(stack))) => Some(stack),
                _ => None,
            });
        let found = found.expect("itemstack attribute");
        assert_eq!(found.id, 12);
        assert_eq!(found.size, 3);
        assert!(suffix.len() > 100);
    }
}
