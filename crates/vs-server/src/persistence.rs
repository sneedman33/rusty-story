//! Durable state for live entities and runtime managers.
//!
//! The writable `.vcdbs` is the only canonical save. Player inventories,
//! spawns, positions and survival live in its `playerdata` rows; terrain and
//! vanilla entities live in its chunk tables. Mobs, ground items, projectiles,
//! generic entities, knapping surfaces, stations, groups and player fallback
//! state are encoded into `SaveGame.StoreData` (`vsEntityState`). Weather,
//! snow, rain, rifts, storms and player rows use their native save fields.
//! Unsupported or dead entity classes are kept as opaque original blobs so no
//! entity is lost when it moves between official chunk data and the snapshot.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::warn;
use vs_proto as proto;

use crate::official::ImportedEntity;
use crate::session::ServerState;
use crate::stations::SavedStation;
use crate::survival::SurvivalState;
use crate::treeattr;
use crate::world::Position;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedStack {
    #[serde(default = "default_item_class")]
    pub item_class: i32,
    #[serde(default)]
    pub item_id: i32,
    #[serde(default)]
    pub stack_size: i32,
    #[serde(default)]
    pub attributes: Option<Vec<u8>>,
}

fn default_item_class() -> i32 {
    -1
}

impl From<&proto::ItemStack> for SavedStack {
    fn from(stack: &proto::ItemStack) -> Self {
        Self {
            item_class: stack.item_class.unwrap_or(-1),
            item_id: stack.item_id.unwrap_or(0),
            stack_size: stack.stack_size.unwrap_or(0),
            attributes: stack.attributes.clone(),
        }
    }
}

impl From<&SavedStack> for proto::ItemStack {
    fn from(stack: &SavedStack) -> Self {
        Self {
            item_class: Some(stack.item_class),
            item_id: Some(stack.item_id),
            stack_size: Some(stack.stack_size),
            attributes: stack.attributes.clone(),
        }
    }
}

/// One resolved entry of a trader's buy/sell slots (`ResolvedTradeItem`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedTradeItem {
    /// A single trade batch (`TradeItem.Stack`).
    pub stack: SavedStack,
    /// Comma-separated attribute keys ignored while the trader buys this item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attributes_to_ignore: Option<String>,
    pub price: i32,
    pub stock: i32,
    #[serde(default = "default_restock_hours")]
    pub restock_hour_delay: f32,
    #[serde(default = "default_restock_quantity")]
    pub restock_quantity: f32,
    #[serde(default = "default_supply_change")]
    pub supply_demand_price_change_per_day: f32,
    #[serde(default = "default_supply_change")]
    pub supply_demand_price_change_per_purchase: f32,
}

fn default_restock_hours() -> f32 {
    24.0
}

fn default_restock_quantity() -> f32 {
    1.0
}

fn default_supply_change() -> f32 {
    0.1
}

/// Persistent `InventoryTrader` state. Slots use the vanilla layout:
/// 0..15 selling, 16..19 buying cart, 20..35 buying, 36..39 selling cart,
/// 40 money.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedTraderInventory {
    #[serde(default)]
    pub slots: Vec<Option<SavedStack>>,
    #[serde(default)]
    pub trade_items: Vec<Option<SavedTradeItem>>,
}

impl SavedTraderInventory {
    pub const SLOTS: usize = 41;

    pub fn new_empty() -> Self {
        Self {
            slots: vec![None; Self::SLOTS],
            trade_items: vec![None; Self::SLOTS],
        }
    }

    pub fn normalize(&mut self) {
        self.slots.resize(Self::SLOTS, None);
        self.slots.truncate(Self::SLOTS);
        self.trade_items.resize(Self::SLOTS, None);
        self.trade_items.truncate(Self::SLOTS);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedMob {
    pub code: String,
    pub position: Position,
    #[serde(default)]
    pub motion: [f64; 3],
    pub health: f32,
    pub alive: bool,
    /// Seconds since the mob spawned. Used for natural despawn timing.
    #[serde(default)]
    pub age_seconds: f64,
    /// Seconds since death. Used to preserve the carcass countdown.
    #[serde(default)]
    pub dead_seconds: f64,
    #[serde(default)]
    pub harvested: bool,
    /// Loot generated onto a harvested carcass, in slot order.
    #[serde(default)]
    pub inventory: Vec<SavedStack>,
    /// Live entity behavior state (generation, pregnancy, oxygen, ownership,
    /// riding/leash state and similar watched attributes).
    #[serde(default)]
    pub behavior: SavedMobBehavior,
}

/// Serializable subset of an entity's behavior state. Field names mirror the
/// official watched-attribute paths so imported vanilla saves can populate it
/// directly.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedMobBehavior {
    #[serde(default)]
    pub generation: i32,
    #[serde(default)]
    pub saturation: f32,
    #[serde(default)]
    pub spawn_total_hours: f64,
    #[serde(default)]
    pub pregnancy_start_days: f64,
    #[serde(default)]
    pub last_birth_days: f64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pregnant: bool,
    #[serde(default)]
    pub multiply_cooldown_days: f64,
    #[serde(default)]
    pub last_milked_hours: f64,
    /// `EntityBehaviorHarvestable.AnimalWeight` (`animalWeight`); `None`
    /// reads as the vanilla default 1.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub animal_weight: Option<f32>,
    /// `lastWeightUpdateTotalHours` (vanilla default 1.0 when missing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_weight_update_hours: Option<f64>,
    /// `lastMealEatenTotalHours` (vanilla default -9999 when missing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_meal_hours: Option<f64>,
    /// `Entity.Attributes.lastActivity`: code of the last finished activity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<String>,
    /// `Entity.Attributes.origin` (`devastation`, `bellalarm`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// `WatchedAttributes.noSpawnAnim`: set by `ItemCreature` so a placed
    /// creature skips its `spawnAnimation`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_spawn_anim: bool,
    /// `WatchedAttributes.variables` (`VariablesModSystem` entity scope).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub variables: std::collections::BTreeMap<String, String>,
    /// `MountBlockAction`: the block position the entity is lying/sitting on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mounted_block: Option<(i32, i32, i32)>,
    /// `deathReason` (`EnumDamageSource`) recorded on death.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub death_reason: Option<i32>,
    /// `deathDamageType` (`EnumDamageType`) recorded on death.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub death_damage_type: Option<i32>,
    /// `deathByEntity`: code of the creature that killed this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub death_by_entity: Option<String>,
    /// `deathByPlayer`: name of the player who dealt the killing blow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub death_by_player: Option<String>,
    #[serde(default)]
    pub stress_level: f32,
    #[serde(default)]
    pub dead_total_hours: f64,
    #[serde(default)]
    pub despawn_total_days: f64,
    /// `ignoreDaylightFlee` attribute used by temporal-storm mobs.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignore_daylight_flee: bool,
    #[serde(default)]
    pub oxygen: f32,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub has_air: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_uid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_holder: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mounted_by: Option<i32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub sitting: bool,
    #[serde(default)]
    pub health_state: i32,
    #[serde(default)]
    pub mortally_wounded_hours: f64,
    /// `Entity.ReceiveDamage` watched attributes: `onHurtCounter`,
    /// `onHurt`, `onHurtDir` and `kbdirX/Y/Z`.
    #[serde(default)]
    pub hurt_counter: i32,
    #[serde(default)]
    pub on_hurt: f32,
    #[serde(default)]
    pub on_hurt_dir: f32,
    #[serde(default)]
    pub kb_dir: [f64; 3],
    #[serde(default)]
    pub health_healed: f64,
    #[serde(default)]
    pub health_damaged: f64,
    #[serde(default)]
    pub remaining_saddle_breaks: i32,
    #[serde(default)]
    pub last_saddle_break_days: f64,
    #[serde(default)]
    pub last_dismount_hours: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guarded_player_uid: Option<String>,
    #[serde(default)]
    pub guarded_entity_id: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub command_sit: bool,
    #[serde(default)]
    pub herd_id: i64,
    #[serde(default)]
    pub intent_kind: String,
    #[serde(default)]
    pub intent_target_id: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub intent_target_player: bool,
    #[serde(default)]
    pub active_task: i32,
    #[serde(default)]
    pub intent_remaining_seconds: f64,
    #[serde(default)]
    pub intent_x: f64,
    #[serde(default)]
    pub intent_y: f64,
    #[serde(default)]
    pub intent_z: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emotion_code: Option<String>,
    #[serde(default)]
    pub emotion_seconds: f64,
    /// `EntityErel.Annoyed` / `LastAnnoyedTotalDays`.
    #[serde(default)]
    pub annoyed: bool,
    #[serde(default)]
    pub last_annoyed_days: f64,
    /// `EntityBehaviorBoss.ShowHealthBar` watched attribute.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub show_healthbar: bool,
    /// Last `toggleBossFightModeNearTower` state.
    #[serde(default)]
    pub erel_at_boss_area: bool,
    /// The dormant eidolon has woken and must not restart `inactive`.
    #[serde(default)]
    pub eidolon_awake: bool,
    /// Wearable/attachment slots from `rideableaccessories`/`attachable`.
    #[serde(default)]
    pub wearables: Vec<Option<SavedStack>>,
    /// Left-hand item used by `useinventory` and item-carrying mobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_hand: Option<SavedStack>,
    /// Right-hand item used by villagers/guards and activity equipment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_hand: Option<SavedStack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antler: Option<SavedStack>,
    #[serde(default)]
    pub antler_birth_days: f64,
    #[serde(default)]
    pub antler_last_shed_days: f64,
    #[serde(default)]
    pub antler_max_growth: i32,
    /// `EntityActivitySystem.ActivityOffset` from schematic placement.
    #[serde(default)]
    pub import_offset_x: i32,
    #[serde(default)]
    pub import_offset_y: i32,
    #[serde(default)]
    pub import_offset_z: i32,
    /// Calendar hour at which a `reviveondeath` entity reappears.
    #[serde(default)]
    pub revive_total_hours: f64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub does_eat: bool,
    /// `EntityTradingHumanoid.Inventory` (`traderInventory` watched tree).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trader_inventory: Option<SavedTraderInventory>,
    /// `lastRefreshTotalDays`; buy/sell lists restock every seven game days.
    #[serde(default)]
    pub trader_last_refresh_days: f64,
    /// `personality`, used by the client's trader voice/animation manager.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personality: Option<String>,
    /// Server-generated `EntityDressedHumanoid` outfit. `outfit_generated`
    /// distinguishes a deliberately empty outfit from a save written before
    /// outfit synchronisation existed.
    #[serde(default)]
    pub outfit_generated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outfit_slots: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outfit_codes: Vec<String>,
    #[serde(default)]
    pub outfit_version: i32,
    /// `tradingPlayerUID` while a player has the trade window open. Vanilla
    /// removes it when the entity loads, so it is never written to disk.
    #[serde(default, skip_serializing)]
    pub trading_player_uid: Option<String>,
    /// `EntityAnimalBot` command list, loop flag and `currentCommand`.
    #[serde(default, skip_serializing_if = "npc_saved_is_empty")]
    pub npc: crate::npc::NpcSaved,
    /// `EntityBehaviorExtraSkinnable` `skinConfig/appliedParts`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skin_parts: Vec<(String, String)>,
    /// Watched `voicetype`/`voicepitch` set by voice skin parts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_pitch: Option<String>,
}

fn npc_saved_is_empty(value: &crate::npc::NpcSaved) -> bool {
    *value == crate::npc::NpcSaved::default()
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_true(value: &bool) -> bool {
    *value
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedFarmland {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub nutrients: [f32; 3],
    pub slow_release: [f32; 3],
    pub original_fertility: [i32; 3],
    pub moisture: f32,
    pub last_water_distance: f32,
    #[serde(default)]
    pub last_water_searched_hours: f64,
    pub last_moisture_days: f64,
    pub total_hours_last_update: f64,
    pub total_hours_next_stage: f64,
    #[serde(default)]
    pub ripe_cold_damaged: bool,
    #[serde(default)]
    pub unripe_cold_damaged: bool,
    #[serde(default)]
    pub unripe_heat_damaged: bool,
    #[serde(default)]
    pub damage_accum: [f32; 5],
    #[serde(default)]
    pub roomness: i32,
    #[serde(default)]
    pub perma_boosts: Vec<String>,
    #[serde(default)]
    pub fertilizer_overlay: HashMap<String, f32>,
    #[serde(default)]
    pub vine_growth_quantity: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedPumpkinVine {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub total_hours_next_stage: f64,
    pub can_bloom: bool,
    pub pumpkin_hours: [f64; 4],
    pub pumpkin_growth_tries: i32,
    pub parent: (i32, i32, i32),
    pub preferred_dir: i32,
    pub internal_stage: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedDeadCrop {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub crop_block_id: i32,
    pub death_reason: i32,
}

fn default_impact_damage_mul() -> f32 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedGenericEntity {
    pub code: String,
    /// Entity class for classes the server does not simulate.
    #[serde(default)]
    pub class_name: Option<String>,
    /// Original save entity id, used by opaque/raw entities.
    #[serde(default)]
    pub entity_id: Option<i64>,
    pub position: Position,
    #[serde(default)]
    pub motion: [f64; 3],
    /// Encoded watched-attribute tree, preserving class-specific state.
    #[serde(default)]
    pub attributes: Option<Vec<u8>>,
    /// Falling-block source block.
    #[serde(default)]
    pub block_code: Option<String>,
    #[serde(default)]
    pub initial_pos: Option<(i32, i32, i32)>,
    /// Cave-in rock `impactDamageMul` carried by falling-block entities.
    #[serde(default = "default_impact_damage_mul")]
    pub impact_damage_mul: f32,
    /// Cave-in blocks use vanilla `canFallSideways`.
    #[serde(default)]
    pub can_fall_sideways: bool,
    /// Complete original entity blob for unsupported/dead classes.
    #[serde(default)]
    pub raw: Option<Vec<u8>>,
    /// Watched-tree byte range inside `raw`; the tree is stored remapped in
    /// `attributes` so clients receive ServerAssets ids.
    #[serde(default)]
    pub tree_offset: Option<usize>,
    #[serde(default)]
    pub tree_len: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedItem {
    pub stack: SavedStack,
    pub position: Position,
    pub motion: [f64; 3],
    /// Seconds since the item entity was created.
    #[serde(default)]
    pub age_seconds: f64,
    #[serde(default)]
    pub pickup_delay: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedProjectile {
    pub entity_type: String,
    pub stack: SavedStack,
    pub position: Position,
    pub motion: [f64; 3],
    pub damage: f32,
    #[serde(default)]
    pub damage_tier: i32,
    #[serde(default)]
    pub owner_client_id: i32,
    #[serde(default)]
    pub owner_entity_id: i64,
    #[serde(default)]
    pub drop_on_impact: bool,
    #[serde(default)]
    pub age_seconds: f64,
    /// Motion is in vanilla blocks per 1/60 s (older snapshots used
    /// blocks per second).
    #[serde(default)]
    pub vanilla_motion: bool,
    #[serde(default)]
    pub stuck: bool,
    #[serde(default)]
    pub drop_on_impact_chance: Option<f32>,
    #[serde(default)]
    pub damage_stack_on_impact: bool,
    #[serde(default)]
    pub collectible: Option<bool>,
    #[serde(default)]
    pub ignore_inv_frames: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedKnappingSurface {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub base_material: Option<SavedStack>,
    /// 32-byte 16x16 bit grid, indexed `x + z * 16`.
    #[serde(default)]
    pub voxels: Vec<u8>,
    #[serde(default)]
    pub selected_recipe: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedNest {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    #[serde(default)]
    pub eggs: Vec<SavedStack>,
    #[serde(default)]
    pub incubation_days: f64,
    #[serde(default)]
    pub last_day: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedEntities {
    #[serde(default)]
    pub mobs: Vec<SavedMob>,
    #[serde(default)]
    pub items: Vec<SavedItem>,
    #[serde(default)]
    pub projectiles: Vec<SavedProjectile>,
    #[serde(default)]
    pub generic: Vec<SavedGenericEntity>,
    #[serde(default)]
    pub nests: Vec<SavedNest>,
    #[serde(default)]
    pub farmland: Vec<SavedFarmland>,
    #[serde(default)]
    pub dead_crops: Vec<SavedDeadCrop>,
    #[serde(default)]
    pub pumpkin_vines: Vec<SavedPumpkinVine>,
    #[serde(default)]
    pub knapping_surfaces: Vec<SavedKnappingSurface>,
    /// Latest player positions. The vanilla save is canonical when available;
    /// this crash snapshot is written every interval and merged on startup.
    #[serde(default)]
    pub positions: HashMap<String, Position>,
    /// Full survival state (hunger, temperature, wetness, stability and
    /// current health) for known players, captured every save interval.
    #[serde(default)]
    pub player_survival: HashMap<String, SurvivalState>,
    /// Crafting station inventories, anvil work and processing state.
    #[serde(default)]
    pub stations: Vec<SavedStation>,
    /// Region weather pattern/transition/RNG state.
    #[serde(default)]
    pub weather: Vec<crate::weather::WeatherRegion>,
    /// Player groups and group chat history.
    #[serde(default)]
    pub groups: crate::groups::SavedGroups,
    /// Auction listings and debt for flat/replay worlds that have no official
    /// `auctionsData` StoreData entry.
    #[serde(default)]
    pub auctions: Option<crate::auction::AuctionData>,
    /// One-time migration marker: opaque official-save entities have been
    /// merged into this snapshot.
    #[serde(default)]
    pub raw_entities_imported: bool,
    /// `ModSystemDevastationEffects` `erelEntity`: the erel, which is
    /// unloaded instead of stored with its chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erel_entity: Option<SavedMob>,
}

/// Load the live-entity snapshot from the official save, falling back to the
/// legacy `entities.json` once during migration.
pub fn load_from_world_dir(dir: &std::path::Path) -> Result<Option<SavedEntities>> {
    let store = crate::server_store::path_for_world(dir);
    load_from_store(&store, Some(dir))
}

/// Load a snapshot from an explicit store. `legacy_dir` is `None` for
/// `--new-world`, which must not import another world's `entities.json`.
pub fn load_from_store(
    store: &std::path::Path,
    legacy_dir: Option<&std::path::Path>,
) -> Result<Option<SavedEntities>> {
    match crate::server_store::read(store, crate::server_store::ENTITIES_KEY) {
        Ok(Some(bytes)) => {
            let snapshot = crate::server_store::decode_state(&bytes)
                .with_context(|| format!("parse entity state in {}", store.display()))?;
            return Ok(Some(snapshot));
        }
        Ok(None) => {}
        Err(err) => {
            warn!(
                "could not read entity state from {} ({err:#}); checking legacy entities.json",
                store.display()
            );
        }
    }
    let Some(dir) = legacy_dir else {
        return Ok(None);
    };
    let legacy = dir.join("entities.json");
    if !legacy.is_file() {
        return Ok(None);
    }
    SavedEntities::load_legacy(&legacy).map(Some)
}

/// Collect the current live state from every manager.
pub fn snapshot(state: &ServerState) -> SavedEntities {
    // Weather lives in mapregion moddata and player position/survival live in
    // playerdata once an official save is attached. Do not duplicate them in
    // the runtime snapshot.
    let native = state.world.official().is_some();
    SavedEntities {
        mobs: state.mobs.snapshot(),
        erel_entity: state.devastation.saved_erel(state),
        items: state.entities.snapshot(),
        projectiles: state.projectiles.snapshot(),
        generic: state.generic.snapshot(),
        nests: state.mobs.nest_snapshot(),
        farmland: state.worldsim.farmland_snapshot(),
        pumpkin_vines: state
            .worldsim
            .pumpkin_vine_snapshot()
            .into_iter()
            .map(
                |(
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
                )| SavedPumpkinVine {
                    x,
                    y,
                    z,
                    total_hours_next_stage,
                    can_bloom,
                    pumpkin_hours,
                    pumpkin_growth_tries,
                    parent: (parent_x, parent_y, parent_z),
                    preferred_dir,
                    internal_stage,
                },
            )
            .collect(),
        dead_crops: state
            .worldsim
            .dead_crop_snapshot()
            .into_iter()
            .map(|(x, y, z, crop_block_id, death_reason)| SavedDeadCrop {
                x,
                y,
                z,
                crop_block_id,
                death_reason,
            })
            .collect(),
        knapping_surfaces: state.snapshot_knapping_surfaces(),
        positions: if native {
            HashMap::new()
        } else {
            state.world.all_last_positions()
        },
        player_survival: if native {
            HashMap::new()
        } else {
            // Start from the canonical per-player values so offline players
            // survive a crash between disconnect and the next world save,
            // then overlay the live state of connected players.
            let mut survival = state.world.all_survival_states();
            for player in state.world.players() {
                let mut current = player.survival_state();
                current.health = if player.alive.load(std::sync::atomic::Ordering::Acquire) {
                    let health = player.health_value();
                    (health.is_finite() && health > 0.0).then_some(health)
                } else {
                    None
                };
                survival.insert(player.uid.clone(), current);
            }
            survival
        },
        stations: if native {
            Vec::new()
        } else {
            state.stations.snapshot()
        },
        weather: if native {
            Vec::new()
        } else {
            state.weather.snapshot_regions()
        },
        groups: state.groups.snapshot(),
        auctions: Some(state.auctions.data_clone()),
        // Importing opaque entities happens at startup, before autosave.
        raw_entities_imported: true,
    }
}

/// Snapshot and write the live entity state. Intended for blocking tasks.
pub fn save_state(state: &ServerState) -> Result<()> {
    // Official saves carry entities in `vsEntityState` gamedata and snow in
    // native mapchunk rows; `VanillaSave` writes both atomically. Keep the
    // development-store path for flat/replay/new worlds.
    if state.world.official().is_some() {
        return Ok(());
    }
    let legacy = (!state.config.new_world).then_some(state.config.world_dir.as_path());
    snapshot(state).save_to_store(state.world.path(), legacy)?;
    state.snow.save()
}

/// Encode the current entity snapshot for `SaveGame.StoreData`.
pub fn encode_state(state: &ServerState) -> Result<Vec<u8>> {
    crate::server_store::encode_state(&snapshot(state))
}

/// Decode an entity snapshot stored in `SaveGame.StoreData`.
pub fn decode_state(bytes: &[u8]) -> Result<SavedEntities> {
    crate::server_store::decode_state(bytes)
}

/// Build an opaque generic entry for an entity class the server does not
/// simulate. The original blob is preserved byte-for-byte for save writes.
fn raw_generic(entity: &ImportedEntity) -> SavedGenericEntity {
    SavedGenericEntity {
        code: entity.code.clone(),
        class_name: Some(entity.class_name.clone()),
        entity_id: Some(entity.entity_id),
        position: entity.position,
        motion: [entity.motion.0, entity.motion.1, entity.motion.2],
        attributes: entity.attributes.clone(),
        block_code: None,
        initial_pos: None,
        impact_damage_mul: 1.0,
        can_fall_sideways: false,
        raw: Some(entity.raw.clone()),
        tree_offset: Some(entity.tree_offset),
        tree_len: Some(entity.tree_len),
    }
}

fn is_supported_boat(entity: &ImportedEntity) -> bool {
    matches!(
        entity.class_name.as_str(),
        "EntityBoat" | "EntityBoatConstruction" | "EntityElevator"
    )
}

fn projectile_has_stack(entity: &ImportedEntity) -> bool {
    entity
        .projectile_stack
        .as_ref()
        .is_some_and(|stack| stack.item_id.unwrap_or(0) > 0 && stack.stack_size.unwrap_or(0) > 0)
}

fn item_has_stack(entity: &ImportedEntity) -> bool {
    entity
        .stack
        .as_ref()
        .is_some_and(|stack| stack.item_id.unwrap_or(0) > 0 && stack.stack_size.unwrap_or(0) > 0)
}

fn saved_block_pos(tree: &treeattr::Tree, key: &str) -> Option<(i32, i32, i32)> {
    let component = |suffix: &str| {
        let expected = format!("{key}{suffix}");
        tree.iter().find_map(|(name, value)| match value {
            treeattr::Attr::Int(value) if name == &expected => Some(*value),
            _ => None,
        })
    };
    Some((component("X")?, component("Y")?, component("Z")?))
}

fn saved_stack_from_attr(value: &treeattr::Attr) -> Option<SavedStack> {
    let treeattr::Attr::ItemStack(Some(stack)) = value else {
        return None;
    };
    if stack.id <= 0 || stack.size <= 0 {
        return None;
    }
    Some(SavedStack {
        item_class: stack.class,
        item_id: stack.id,
        stack_size: stack.size,
        attributes: if stack.attributes.is_empty() {
            None
        } else {
            Some(treeattr::encode(&stack.attributes))
        },
    })
}

fn saved_inventory_slot(
    tree: &treeattr::Tree,
    inventory_key: &str,
    slot: &str,
) -> Option<SavedStack> {
    let (_, inventory) = tree.iter().find(|(key, _)| key == inventory_key)?;
    let treeattr::Attr::Tree(inventory) = inventory else {
        return None;
    };
    let (_, slots) = inventory.iter().find(|(key, _)| key == "slots")?;
    let treeattr::Attr::Tree(slots) = slots else {
        return None;
    };
    slots
        .iter()
        .find(|(key, _)| key == slot)
        .and_then(|(_, value)| saved_stack_from_attr(value))
}

fn find_tree<'a>(tree: &'a treeattr::Tree, key: &str) -> Option<&'a treeattr::Tree> {
    match tree.iter().find(|(k, _)| k == key).map(|(_, v)| v) {
        Some(treeattr::Attr::Tree(inner)) => Some(inner),
        _ => None,
    }
}

/// `EntityAnimalBot.FromBytes`: `commandQueue/commands/cmdN` and `loop`.
fn saved_npc(tree: &treeattr::Tree) -> crate::npc::NpcSaved {
    let commands = find_tree(tree, "commandQueue")
        .and_then(|queue| find_tree(queue, "commands"))
        .map(|commands| {
            commands
                .iter()
                .filter_map(|(_, value)| match value {
                    treeattr::Attr::Tree(cmd) => crate::npc::NpcCommand::from_tree(cmd),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    crate::npc::NpcSaved {
        commands,
        loop_commands: matches!(
            tree.iter().find(|(k, _)| k == "loop").map(|(_, v)| v),
            Some(treeattr::Attr::Bool(true))
        ),
        current_command: treeattr::get_string_path(tree, "currentCommand").unwrap_or_default(),
    }
}

fn saved_wearables(tree: &treeattr::Tree) -> Vec<Option<SavedStack>> {
    let Some((_, inventory)) = tree.iter().find(|(key, _)| key == "wearablesInv") else {
        return Vec::new();
    };
    let treeattr::Attr::Tree(inventory) = inventory else {
        return Vec::new();
    };
    let count = inventory
        .iter()
        .find(|(key, _)| key == "qslots")
        .and_then(|(_, value)| match value {
            treeattr::Attr::Int(value) => Some((*value).max(0) as usize),
            _ => None,
        })
        .unwrap_or(0);
    let Some((_, slots)) = inventory.iter().find(|(key, _)| key == "slots") else {
        return vec![None; count];
    };
    let treeattr::Attr::Tree(slots) = slots else {
        return vec![None; count];
    };
    let mut out = vec![None; count];
    for (key, value) in slots {
        if let Ok(index) = key.parse::<usize>() {
            if index < out.len() {
                out[index] = saved_stack_from_attr(value);
            }
        }
    }
    out
}

fn saved_trade_item(tree: &treeattr::Tree) -> Option<SavedTradeItem> {
    let stack = tree
        .iter()
        .find(|(key, _)| key == "stack")
        .and_then(|(_, value)| saved_stack_from_attr(value))?;
    let float = |key: &str, default: f32| {
        treeattr::get_float_path(tree, key).unwrap_or(default)
    };
    Some(SavedTradeItem {
        stack,
        attributes_to_ignore: treeattr::get_string_path(tree, "attributesToIgnore"),
        price: treeattr::get_float_path(tree, "price").unwrap_or(0.0) as i32,
        stock: treeattr::get_float_path(tree, "stock").unwrap_or(0.0) as i32,
        restock_hour_delay: float("restockHourDelay", 24.0),
        restock_quantity: float("restockQuantity", 1.0),
        supply_demand_price_change_per_day: float("supplyDemandPriceChangePerDay", 0.1),
        supply_demand_price_change_per_purchase: float(
            "supplyDemandPriceChangePerPurchase",
            0.1,
        ),
    })
}

fn saved_trader_inventory(tree: &treeattr::Tree) -> Option<SavedTraderInventory> {
    let (_, inventory) = tree.iter().find(|(key, _)| key == "traderInventory")?;
    let treeattr::Attr::Tree(inventory) = inventory else {
        return None;
    };
    let mut out = SavedTraderInventory::new_empty();
    if let Some((_, treeattr::Attr::Tree(slots))) =
        inventory.iter().find(|(key, _)| key == "slots")
    {
        for (key, value) in slots {
            if let Ok(index) = key.parse::<usize>() {
                if index < out.slots.len() {
                    out.slots[index] = saved_stack_from_attr(value);
                }
            }
        }
    }
    if let Some((_, treeattr::Attr::Tree(trade_items))) =
        inventory.iter().find(|(key, _)| key == "tradeItems")
    {
        for (key, value) in trade_items {
            if let Ok(index) = key.parse::<usize>() {
                if index < out.trade_items.len() {
                    if let treeattr::Attr::Tree(trade_item) = value {
                        out.trade_items[index] = saved_trade_item(trade_item);
                    }
                }
            }
        }
    }
    Some(out)
}

fn string_array_path(tree: &treeattr::Tree, path: &str) -> Option<Vec<String>> {
    let mut current = tree;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        let (_, value) = current.iter().find(|(key, _)| key == part)?;
        if parts.peek().is_none() {
            return match value {
                treeattr::Attr::StringArray(values) => Some(values.clone()),
                _ => None,
            };
        }
        let treeattr::Attr::Tree(next) = value else {
            return None;
        };
        current = next;
    }
    None
}

pub(crate) fn saved_behavior_from_official(entity: &ImportedEntity) -> SavedMobBehavior {
    let Some(data) = entity.attributes.as_deref() else {
        return SavedMobBehavior::default();
    };
    let Ok((tree, _)) = treeattr::decode(data) else {
        return SavedMobBehavior::default();
    };
    let double_attr = |key: &str| -> Option<f64> {
        tree.iter()
            .find(|(name, _)| name == key)
            .and_then(|(_, value)| match value {
                treeattr::Attr::Double(value) => Some(*value),
                treeattr::Attr::Float(value) => Some(f64::from(*value)),
                treeattr::Attr::Int(value) => Some(f64::from(*value)),
                _ => None,
            })
    };
    let bool_path = |path: &str| -> Option<bool> {
        let mut parts = path.split('/').peekable();
        let mut current = &tree;
        while let Some(part) = parts.next() {
            let (_, value) = current.iter().find(|(key, _)| key == part)?;
            if parts.peek().is_none() {
                return match value {
                    treeattr::Attr::Bool(value) => Some(*value),
                    treeattr::Attr::Int(value) => Some(*value != 0),
                    _ => None,
                };
            }
            let treeattr::Attr::Tree(next) = value else {
                return None;
            };
            current = next;
        }
        None
    };
    SavedMobBehavior {
        hurt_counter: treeattr::get_float_path(&tree, "onHurtCounter").unwrap_or(0.0) as i32,
        on_hurt: treeattr::get_float_path(&tree, "onHurt").unwrap_or(0.0),
        on_hurt_dir: treeattr::get_float_path(&tree, "onHurtDir").unwrap_or(0.0),
        kb_dir: [
            treeattr::get_float_path(&tree, "kbdirX").unwrap_or(0.0) as f64,
            treeattr::get_float_path(&tree, "kbdirY").unwrap_or(0.0) as f64,
            treeattr::get_float_path(&tree, "kbdirZ").unwrap_or(0.0) as f64,
        ],
        generation: treeattr::get_float_path(&tree, "generation")
            .unwrap_or(0.0)
            .max(0.0) as i32,
        saturation: treeattr::get_float_path(&tree, "hunger/saturation").unwrap_or(0.0),
        spawn_total_hours: treeattr::get_float_path(&tree, "grow/timeSpawned").unwrap_or(0.0)
            as f64,
        pregnancy_start_days: treeattr::get_float_path(&tree, "multiply/totalDaysPregnancyStart")
            .unwrap_or(0.0) as f64,
        last_birth_days: treeattr::get_float_path(&tree, "multiply/totalDaysLastBirth")
            .unwrap_or(-9999.0) as f64,
        pregnant: bool_path("multiply/isPregnant").unwrap_or(false),
        multiply_cooldown_days: treeattr::get_float_path(&tree, "multiply/totalDaysCooldownUntil")
            .unwrap_or(0.0) as f64,
        last_milked_hours: treeattr::get_float_path(&tree, "lastMilkedTotalHours").unwrap_or(0.0)
            as f64,
        animal_weight: treeattr::get_float_path(&tree, "animalWeight"),
        last_weight_update_hours: double_attr("lastWeightUpdateTotalHours"),
        last_meal_hours: double_attr("lastMealEatenTotalHours"),
        death_reason: treeattr::get_float_path(&tree, "deathReason").map(|v| v as i32),
        death_damage_type: treeattr::get_float_path(&tree, "deathDamageType").map(|v| v as i32),
        death_by_entity: treeattr::get_string_path(&tree, "deathByEntity"),
        death_by_player: treeattr::get_string_path(&tree, "deathByPlayer"),
        stress_level: treeattr::get_float_path(&tree, "stressLevel").unwrap_or(0.0),
        dead_total_hours: treeattr::get_float_path(&tree, "decay/totalHoursDead").unwrap_or(0.0)
            as f64,
        despawn_total_days: treeattr::get_float_path(&tree, "despawnTotalDays").unwrap_or(0.0)
            as f64,
        ignore_daylight_flee: bool_path("ignoreDaylightFlee").unwrap_or(false),
        oxygen: treeattr::get_float_path(&tree, "oxygen/currentoxygen").unwrap_or(40_000.0),
        has_air: bool_path("oxygen/hasair").unwrap_or(true),
        name: treeattr::get_string_path(&tree, "nametag/name").filter(|name| !name.is_empty()),
        owner_uid: treeattr::get_string_path(&tree, "ownedby/uid"),
        owner_name: treeattr::get_string_path(&tree, "ownedby/name"),
        lead_holder: None,
        mounted_by: None,
        sitting: false,
        health_state: treeattr::get_float_path(&tree, "healthState").unwrap_or(0.0) as i32,
        mortally_wounded_hours: treeattr::get_float_path(&tree, "mortallyWoundedTotalHours")
            .unwrap_or(0.0) as f64,
        health_healed: treeattr::get_float_path(&tree, "healthHealed").unwrap_or(0.0) as f64,
        health_damaged: treeattr::get_float_path(&tree, "healthDamaged").unwrap_or(0.0) as f64,
        remaining_saddle_breaks: treeattr::get_float_path(&tree, "remainingSaddleBreaksRequired")
            .unwrap_or(0.0) as i32,
        last_saddle_break_days: treeattr::get_float_path(&tree, "lastSaddlebreakTotalDays")
            .unwrap_or(0.0) as f64,
        last_dismount_hours: treeattr::get_float_path(&tree, "lastDismountTotalHours")
            .unwrap_or(0.0) as f64,
        guarded_player_uid: treeattr::get_string_path(&tree, "guardedPlayerUid"),
        guarded_entity_id: treeattr::get_float_path(&tree, "guardedEntityId").unwrap_or(0.0) as i64,
        command_sit: bool_path("commandSit").unwrap_or(false),
        herd_id: 0,
        intent_kind: String::new(),
        intent_target_id: 0,
        intent_target_player: false,
        active_task: -1,
        intent_remaining_seconds: 0.0,
        intent_x: 0.0,
        intent_y: 0.0,
        intent_z: 0.0,
        emotion_code: None,
        emotion_seconds: 0.0,
        wearables: saved_wearables(&tree),
        left_hand: saved_inventory_slot(&tree, "mouthInv", "0")
            .or_else(|| saved_inventory_slot(&tree, "villagerinv", "1")),
        right_hand: saved_inventory_slot(&tree, "villagerinv", "0"),
        antler: saved_inventory_slot(&tree, "antlerinv", "0"),
        antler_birth_days: treeattr::get_float_path(&tree, "birthTotalDays").unwrap_or(0.0) as f64,
        antler_last_shed_days: treeattr::get_float_path(&tree, "lastShedTotalDays").unwrap_or(-1.0)
            as f64,
        antler_max_growth: treeattr::get_float_path(&tree, "maxGrowth").unwrap_or(0.0) as i32,
        import_offset_x: saved_block_pos(&tree, "importOffset")
            .map(|offset| offset.0)
            .unwrap_or(0),
        import_offset_y: saved_block_pos(&tree, "importOffset")
            .map(|offset| offset.1)
            .unwrap_or(0),
        import_offset_z: saved_block_pos(&tree, "importOffset")
            .map(|offset| offset.2)
            .unwrap_or(0),
        revive_total_hours: 0.0,
        does_eat: bool_path("doesEat").unwrap_or(false),
        trader_inventory: saved_trader_inventory(&tree),
        trader_last_refresh_days: treeattr::get_float_path(&tree, "lastRefreshTotalDays")
            .unwrap_or(0.0) as f64,
        personality: treeattr::get_string_path(&tree, "personality"),
        outfit_codes: string_array_path(&tree, "outfitcodes").unwrap_or_default(),
        outfit_slots: string_array_path(&tree, "outfitslots").unwrap_or_default(),
        outfit_version: treeattr::get_float_path(&tree, "outfitversion").unwrap_or(0.0) as i32,
        outfit_generated: string_array_path(&tree, "outfitcodes").is_some()
            && string_array_path(&tree, "outfitslots").is_some(),
        // Vanilla removes `tradingPlayerUID` in `OnEntityLoaded`.
        trading_player_uid: None,
        variables: match tree.iter().find(|(key, _)| key == "variables").map(|(_, v)| v) {
            Some(treeattr::Attr::Tree(vars)) => vars
                .iter()
                .filter_map(|(name, value)| match value {
                    treeattr::Attr::Str(value) => Some((name.clone(), value.clone())),
                    _ => None,
                })
                .collect(),
            _ => Default::default(),
        },
        mounted_block: match tree.iter().find(|(key, _)| key == "mountedOn").map(|(_, v)| v) {
            Some(treeattr::Attr::Tree(mount)) => {
                let int = |name: &str| {
                    mount.iter().find(|(key, _)| key == name).and_then(|(_, value)| match value {
                        treeattr::Attr::Int(value) => Some(*value),
                        _ => None,
                    })
                };
                let class = mount.iter().find(|(key, _)| key == "className");
                match class {
                    Some((_, treeattr::Attr::Str(class))) if class == "bed" => {
                        int("posx").zip(int("posy")).zip(int("posz")).map(|((x, y), z)| (x, y, z))
                    }
                    _ => None,
                }
            }
            _ => None,
        },
        npc: saved_npc(&tree),
        skin_parts: match find_tree(&tree, "skinConfig").and_then(|t| find_tree(t, "appliedParts")) {
            Some(parts) => parts
                .iter()
                .filter_map(|(part, value)| match value {
                    treeattr::Attr::Str(variant) => Some((part.clone(), variant.clone())),
                    _ => None,
                })
                .collect(),
            None => Vec::new(),
        },
        voice_type: treeattr::get_string_path(&tree, "voicetype"),
        voice_pitch: treeattr::get_string_path(&tree, "voicepitch"),
        ..SavedMobBehavior::default()
    }
}

/// True when `from_official` cannot represent the entity as a live mob, item,
/// projectile or simulated generic entity.
fn needs_raw_preservation(entity: &ImportedEntity, is_known_mob: &dyn Fn(&str) -> bool) -> bool {
    if matches!(
        entity.class_name.as_str(),
        "EntityProjectile" | "EntityThrownItem"
    ) {
        return !projectile_has_stack(entity);
    }
    if entity.code == "item" {
        return !item_has_stack(entity);
    }
    if is_supported_boat(entity) {
        return false;
    }
    !(entity.alive
        && entity.health.is_finite()
        && entity.health > 0.0
        && is_known_mob(&entity.code))
}

/// Convert entities decoded from an official `.vcdbs` into a snapshot.
///
/// Every entry is retained: supported live entities go to their live manager,
/// while dead corpses, armor stands, mechanical entities, butterflies,
/// stack-less projectiles and unknown classes are kept as opaque blobs that
/// are written back unchanged.
pub fn from_official(
    entities: &[ImportedEntity],
    is_known_mob: impl Fn(&str) -> bool,
) -> SavedEntities {
    let is_known_mob = &is_known_mob;
    let mut snapshot = SavedEntities::default();
    for entity in entities {
        if matches!(
            entity.class_name.as_str(),
            "EntityProjectile" | "EntityThrownItem"
        ) {
            if projectile_has_stack(entity) {
                let stack = entity.projectile_stack.as_ref().unwrap();
                snapshot.projectiles.push(SavedProjectile {
                    entity_type: entity.code.clone(),
                    stack: SavedStack::from(stack),
                    position: entity.position,
                    motion: [entity.motion.0, entity.motion.1, entity.motion.2],
                    damage: 0.0,
                    damage_tier: 0,
                    owner_client_id: 0,
                    owner_entity_id: 0,
                    drop_on_impact: true,
                    age_seconds: 0.0,
                    vanilla_motion: true,
                    stuck: entity.motion.0 == 0.0
                        && entity.motion.1 == 0.0
                        && entity.motion.2 == 0.0,
                    drop_on_impact_chance: None,
                    damage_stack_on_impact: false,
                    collectible: None,
                    ignore_inv_frames: false,
                });
            } else {
                snapshot.generic.push(raw_generic(entity));
            }
            continue;
        }
        if entity.code == "item" {
            if item_has_stack(entity) {
                let stack = entity.stack.as_ref().unwrap();
                snapshot.items.push(SavedItem {
                    stack: SavedStack::from(stack),
                    position: entity.position,
                    motion: [entity.motion.0, entity.motion.1, entity.motion.2],
                    age_seconds: 0.0,
                    pickup_delay: 0.0,
                });
            } else {
                snapshot.generic.push(raw_generic(entity));
            }
            continue;
        }
        if is_supported_boat(entity) {
            snapshot.generic.push(SavedGenericEntity {
                code: entity.code.clone(),
                class_name: Some(entity.class_name.clone()),
                entity_id: Some(entity.entity_id),
                position: entity.position,
                motion: [entity.motion.0, entity.motion.1, entity.motion.2],
                attributes: entity.attributes.clone(),
                block_code: None,
                initial_pos: None,
                impact_damage_mul: 1.0,
                can_fall_sideways: false,
                raw: None,
                tree_offset: None,
                tree_len: None,
            });
            continue;
        }
        if entity.alive
            && entity.health.is_finite()
            && entity.health > 0.0
            && is_known_mob(&entity.code)
        {
            snapshot.mobs.push(SavedMob {
                code: entity.code.clone(),
                position: entity.position,
                motion: [entity.motion.0, entity.motion.1, entity.motion.2],
                health: entity.health,
                alive: true,
                age_seconds: entity.age_seconds,
                dead_seconds: 0.0,
                harvested: false,
                inventory: Vec::new(),
                behavior: saved_behavior_from_official(entity),
            });
            continue;
        }
        snapshot.generic.push(raw_generic(entity));
    }
    snapshot.raw_entities_imported = true;
    snapshot
}

/// Opaque entries needed when upgrading an existing snapshot. This only
/// returns entities that the first import could not represent, so it cannot
/// duplicate already-live mobs/items/projectiles/boats.
pub fn from_official_raw(
    entities: &[ImportedEntity],
    is_known_mob: impl Fn(&str) -> bool,
) -> Vec<SavedGenericEntity> {
    let is_known_mob = &is_known_mob;
    entities
        .iter()
        .filter(|entity| {
            // Existing snapshots already carry dead known mobs through the
            // mob manager. Re-importing them as opaque blobs would duplicate
            // every live corpse after the upgrade.
            if !entity.alive && is_known_mob(&entity.code) {
                return false;
            }
            needs_raw_preservation(entity, is_known_mob)
        })
        .map(raw_generic)
        .collect()
}

impl SavedEntities {
    /// Read the legacy `entities.json` snapshot for one-time migration. A
    /// missing file is a valid empty snapshot.
    pub fn load_legacy(path: &Path) -> Result<Self> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
        };
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
    }

    /// Write the snapshot into the official save. The legacy JSON file is
    /// removed only after the compressed blob is committed.
    pub fn save_to_world_dir(&self, dir: &Path) -> Result<()> {
        let store = crate::server_store::path_for_world(dir);
        self.save_to_store(&store, Some(dir))
    }

    /// Write into an explicit store. `legacy_dir` is `None` for
    /// `--new-world`, which must leave another world's `entities.json` alone.
    pub fn save_to_store(&self, store: &Path, legacy_dir: Option<&Path>) -> Result<()> {
        let bytes = crate::server_store::encode_state(self)?;
        crate::server_store::write(store, &[(crate::server_store::ENTITIES_KEY, &bytes)])?;
        let Some(dir) = legacy_dir else {
            return Ok(());
        };
        let legacy = dir.join("entities.json");
        if legacy.exists() {
            if let Err(err) = std::fs::remove_file(&legacy) {
                warn!("could not remove migrated {}: {err}", legacy.display());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_offset_uses_vanilla_block_pos_keys() {
        let tree: treeattr::Tree = vec![
            ("importOffsetX".to_string(), treeattr::Attr::Int(512000)),
            ("importOffsetY".to_string(), treeattr::Attr::Int(21)),
            ("importOffsetZ".to_string(), treeattr::Attr::Int(511700)),
        ];
        assert_eq!(
            saved_block_pos(&tree, "importOffset"),
            Some((512000, 21, 511700))
        );
        assert_eq!(saved_block_pos(&tree, "missing"), None);
    }

    #[test]
    fn official_entities_convert_only_live_mobs_and_real_items() {
        let position = Position {
            x: 4.5,
            y: 100.0,
            z: -1.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(149),
            stack_size: Some(3),
            attributes: None,
        };
        let entities = vec![
            ImportedEntity {
                entity_id: 0,
                raw: Vec::new(),
                tree_offset: 0,
                tree_len: 0,
                code: "chicken-hen".to_string(),
                class_name: "EntityAgent".to_string(),
                position,
                motion: (0.1, 0.0, -0.2),
                health: 2.5,
                alive: true,
                stack: None,
                projectile_stack: None,
                attributes: None,
                age_seconds: 0.0,
            },
            ImportedEntity {
                entity_id: 0,
                raw: Vec::new(),
                tree_offset: 0,
                tree_len: 0,
                code: "item".to_string(),
                class_name: "EntityItem".to_string(),
                position,
                motion: (0.0, -0.3, 0.0),
                health: 0.0,
                alive: true,
                stack: Some(stack.clone()),
                projectile_stack: None,
                attributes: None,
                age_seconds: 0.0,
            },
            ImportedEntity {
                entity_id: 0,
                raw: Vec::new(),
                tree_offset: 0,
                tree_len: 0,
                code: "armorstand-aged".to_string(),
                class_name: "EntityArmorStand".to_string(),
                position,
                motion: (0.0, 0.0, 0.0),
                health: 0.0,
                alive: true,
                stack: None,
                projectile_stack: None,
                attributes: None,
                age_seconds: 0.0,
            },
            ImportedEntity {
                entity_id: 0,
                raw: Vec::new(),
                tree_offset: 0,
                tree_len: 0,
                code: "drifter-deep".to_string(),
                class_name: "EntityDrifter".to_string(),
                position,
                motion: (0.0, 0.0, 0.0),
                health: 0.0,
                alive: false,
                stack: None,
                projectile_stack: None,
                attributes: None,
                age_seconds: 0.0,
            },
            ImportedEntity {
                entity_id: 0,
                raw: Vec::new(),
                tree_offset: 0,
                tree_len: 0,
                code: "boat-sailed-oak".to_string(),
                class_name: "EntityBoat".to_string(),
                position,
                motion: (0.0, 0.0, 0.0),
                health: 0.0,
                alive: true,
                stack: None,
                projectile_stack: None,
                attributes: None,
                age_seconds: 0.0,
            },
            ImportedEntity {
                entity_id: 0,
                raw: Vec::new(),
                tree_offset: 0,
                tree_len: 0,
                code: "arrow-flint".to_string(),
                class_name: "EntityProjectile".to_string(),
                position,
                motion: (1.0, 0.0, 0.0),
                health: 0.0,
                alive: true,
                stack: None,
                projectile_stack: Some(stack.clone()),
                attributes: None,
                age_seconds: 0.0,
            },
        ];
        let snapshot = from_official(&entities, |code| code == "chicken-hen");
        assert_eq!(snapshot.mobs.len(), 1);
        assert_eq!(snapshot.mobs[0].code, "chicken-hen");
        assert_eq!(snapshot.mobs[0].health, 2.5);
        assert_eq!(snapshot.items.len(), 1);
        assert_eq!(snapshot.items[0].stack.item_id, 149);
        assert_eq!(snapshot.items[0].stack.stack_size, 3);
        assert_eq!(snapshot.projectiles.len(), 1);
        assert_eq!(snapshot.projectiles[0].entity_type, "arrow-flint");
        assert_eq!(snapshot.projectiles[0].stack.item_id, 149);
        assert_eq!(snapshot.generic.len(), 3);
        assert!(snapshot
            .generic
            .iter()
            .any(|entity| entity.code == "boat-sailed-oak" && entity.raw.is_none()));
        assert!(snapshot
            .generic
            .iter()
            .any(|entity| entity.code == "armorstand-aged" && entity.raw.is_some()));
        assert!(snapshot
            .generic
            .iter()
            .any(|entity| entity.code == "drifter-deep" && entity.raw.is_some()));
        assert!(snapshot.raw_entities_imported);
        assert!(snapshot.knapping_surfaces.is_empty());
    }

    #[test]
    fn entity_snapshot_round_trips_through_the_save() {
        let dir = std::env::temp_dir().join(format!("vs-entities-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let position = Position {
            x: 1.5,
            y: 100.0,
            z: -2.5,
            yaw: 0.3,
            pitch: 0.1,
        };
        let stack = SavedStack {
            item_class: 1,
            item_id: 42,
            stack_size: 3,
            attributes: None,
        };
        let snapshot = SavedEntities {
            mobs: vec![SavedMob {
                code: "pig-eurasian-adult-male".to_string(),
                position,
                motion: [0.1, 0.2, 0.3],
                health: 12.0,
                alive: true,
                age_seconds: 15.0,
                dead_seconds: 0.0,
                harvested: false,
                inventory: Vec::new(),
                behavior: SavedMobBehavior::default(),
            }],
            items: vec![SavedItem {
                stack: stack.clone(),
                position,
                motion: [0.0, -0.1, 0.0],
                age_seconds: 4.0,
                pickup_delay: 1.0,
            }],
            projectiles: vec![SavedProjectile {
                entity_type: "spear-generic-copper".to_string(),
                stack: stack.clone(),
                position,
                motion: [4.0, 0.0, 0.0],
                damage: 5.0,
                damage_tier: 0,
                owner_client_id: 1,
                owner_entity_id: 11,
                drop_on_impact: true,
                age_seconds: 1.0,
                vanilla_motion: true,
                stuck: false,
                drop_on_impact_chance: Some(1.1),
                damage_stack_on_impact: true,
                collectible: Some(true),
                ignore_inv_frames: false,
            }],
            generic: Vec::new(),
            farmland: Vec::new(),
            dead_crops: Vec::new(),
            pumpkin_vines: Vec::new(),
            knapping_surfaces: vec![SavedKnappingSurface {
                x: 4,
                y: 100,
                z: 2,
                base_material: Some(stack),
                voxels: vec![0xff; 32],
                selected_recipe: Some(7),
            }],
            nests: Vec::new(),
            positions: HashMap::from([("player-uid".to_string(), position)]),
            player_survival: {
                let mut survival = SurvivalState::default();
                survival.health = Some(12.5);
                HashMap::from([("player-uid".to_string(), survival)])
            },
            stations: Vec::new(),
            weather: Vec::new(),
            groups: crate::groups::SavedGroups::default(),
            auctions: None,
            raw_entities_imported: true,
            erel_entity: None,
        };
        snapshot.save_to_world_dir(&dir).unwrap();
        assert!(
            !dir.join("entities.json").exists(),
            "the legacy JSON snapshot must not be written"
        );
        let loaded = load_from_world_dir(&dir)
            .unwrap()
            .expect("stored entity snapshot");
        assert_eq!(loaded.mobs.len(), 1);
        assert_eq!(loaded.mobs[0].code, "pig-eurasian-adult-male");
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].stack.item_id, 42);
        assert_eq!(loaded.projectiles.len(), 1);
        assert_eq!(loaded.projectiles[0].owner_entity_id, 11);
        assert_eq!(loaded.knapping_surfaces.len(), 1);
        assert_eq!(loaded.knapping_surfaces[0].selected_recipe, Some(7));
        assert_eq!(loaded.positions.get("player-uid").copied(), Some(position));
        assert_eq!(
            loaded
                .player_survival
                .get("player-uid")
                .and_then(|state| state.health),
            Some(12.5)
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
