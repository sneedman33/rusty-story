//! Living entity (mob) simulation and vanilla-style task AI.
//!
//! Entity types and rendering data come from the official `ServerAssets`
//! frame; this module reads a generated catalog of the source entity JSON
//! (`data/entity-ai.json`) for health, drops, spawn rules and AI task
//! configurations. Movement is server-authoritative and uses the same voxel
//! collision resolver as players and ground items.

use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Deserialize;
use tracing::{debug, info, warn};
use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::collision::{self, Collision};
use crate::config::Config;
use crate::item_entities::EntityManager as ItemEntityManager;
use crate::mob_activities::{
    Action as ActivityAction, ActivityCollection, Condition as ActivityCondition,
};
use crate::packets;
use crate::persistence::{SavedMob, SavedMobBehavior, SavedNest, SavedStack, SavedTraderInventory};
use crate::treeattr::{self, Attr, Tree};
use crate::world::{Position, World};

const MOB_SIMULATION_RANGE: i32 = 128;

/// `EntityErel.SimulationRange` is 1024 and `AlwaysActive` is true.
fn simulation_range(def: &MobDefinition) -> i32 {
    if def.class == "EntityErel" {
        1024
    } else {
        MOB_SIMULATION_RANGE
    }
}
const GRAVITY: f64 = 18.0;
const TERMINAL_VELOCITY: f64 = 50.0;
/// Initial upward speed for a one-block step at the 10 Hz mob step. Discrete
/// integration reaches 1.02 blocks before gravity turns the velocity around.
const JUMP_VELOCITY: f64 = 5.2;
const MAX_LIFETIME_SECS: f64 = 60.0 * 30.0;
/// Catalog task speeds are `rawMovespeed * 20` (see tools/gen_entity_ai.js).
/// Vanilla's PathTraverser writes that raw value into `controls.WalkVector`
/// once per 20 Hz tick, while PModuleOnGround integrates 60 Hz substeps with a
/// 0.7 ground drag. The steady-state conversion is roughly
/// `raw * 60 * 0.7 / (1 - 0.7) = raw * 140`, so the catalog value needs an
/// additional factor of 7 to become blocks per second.
const MOB_TASK_SPEED_SCALE: f64 = 7.0;
/// Vanilla only ticks entities in loaded/active chunks around players.
/// Imported or natural mobs outside this range stay dormant and consume no
/// pathfinding/AI CPU until a player comes back.
const MOB_ACTIVE_RANGE: f64 = 192.0;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathfinderSettings {
    #[serde(default = "default_min_turn_angle_per_sec")]
    pub min_turn_angle_per_sec: f32,
    #[serde(default = "default_max_turn_angle_per_sec")]
    pub max_turn_angle_per_sec: f32,
}

impl Default for PathfinderSettings {
    fn default() -> Self {
        Self {
            min_turn_angle_per_sec: default_min_turn_angle_per_sec(),
            max_turn_angle_per_sec: default_max_turn_angle_per_sec(),
        }
    }
}

fn default_min_turn_angle_per_sec() -> f32 {
    250.0
}

fn default_max_turn_angle_per_sec() -> f32 {
    450.0
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct MobDefinition {
    pub code: String,
    pub class: String,
    #[serde(default)]
    pub variants: HashMap<String, String>,
    pub health: f32,
    pub max_health: f32,
    #[serde(default)]
    pub weight: f32,
    #[serde(default)]
    pub habitat: i32,
    #[serde(default)]
    pub can_climb: bool,
    /// Official `EntityProperties.Server.Attributes.pathfinder`.
    #[serde(default)]
    pub pathfinder: PathfinderSettings,
    /// Official `EntityProperties.FallDamageMultiplier`; 0 disables fall
    /// damage entirely.
    #[serde(default = "default_fall_damage")]
    pub fall_damage_multiplier: f32,
    #[serde(default)]
    pub knockback_resistance: f32,
    pub hitbox_x: f64,
    pub hitbox_y: f64,
    #[serde(default)]
    pub dead_hitbox_y: f64,
    #[serde(default)]
    pub eye_height: f64,
    #[serde(default)]
    pub flying: bool,
    #[serde(default)]
    pub aquatic: bool,
    #[serde(default)]
    pub hostile: bool,
    #[serde(default)]
    pub speed: f64,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub diet: Option<MobDiet>,
    /// Official entity attributes (creature diet, egg types, trappability...).
    #[serde(default, deserialize_with = "interned")]
    pub attributes: Arc<serde_json::Value>,
    #[serde(default, deserialize_with = "interned")]
    pub tasks: Arc<Vec<AiTask>>,
    /// Server entity behaviors keyed by their registry code. Values are the
    /// fully resolved official behavior configuration (per-variant
    /// `...ByType` fields already collapsed).
    #[serde(default, deserialize_with = "interned")]
    pub behaviors: Arc<HashMap<String, serde_json::Value>>,
    #[serde(default)]
    pub drops: Vec<MobDrop>,
    #[serde(default)]
    pub despawn: Option<DespawnRule>,
    #[serde(default)]
    pub emotions: Vec<EmotionRule>,
    #[serde(default)]
    pub natural: bool,
    #[serde(default)]
    pub spawn_group: Option<String>,
    #[serde(default)]
    pub spawn: Option<SpawnRule>,
    #[serde(default)]
    pub sounds: MobSounds,
    #[serde(default = "default_idle_sound_chance")]
    pub idle_sound_chance: f32,
    /// Animation metadata speeds by lower-case animation code.
    #[serde(default)]
    pub animation_speeds: HashMap<String, f32>,
    /// `EntityBehaviorHarvestable` base hold duration.
    #[serde(default = "default_harvest_seconds")]
    pub harvest_duration: f32,
    /// Raw `EntityType` properties with vanilla defaults (habitat, box
    /// sizes, climb, fall damage, knockback resistance...).
    #[serde(default, deserialize_with = "interned")]
    pub props: Arc<serde_json::Value>,
    /// `EntityProperties.Server.Attributes`.
    #[serde(default, deserialize_with = "interned")]
    pub server_attributes: Arc<serde_json::Value>,
    /// `EntityProperties.Client.Animations` metadata.
    #[serde(default, deserialize_with = "interned")]
    pub client_animations: Arc<Vec<serde_json::Value>>,
    /// Shape animation timing by animation code (`QuantityFrames`,
    /// `OnAnimationEnd`, `OnActivityStopped`).
    #[serde(default, deserialize_with = "interned")]
    pub shape_animations: Arc<HashMap<String, serde_json::Value>>,
    /// Raw resolved `server.spawnconditions` (`runtime`, `worldgen`, `climate`).
    #[serde(default, deserialize_with = "interned")]
    pub spawn_conditions: Arc<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobDiet {
    #[serde(default)]
    pub food_categories: Vec<String>,
    #[serde(default)]
    pub weighted_food_tags: Vec<WeightedFoodTag>,
    #[serde(default)]
    pub skip_food_tags: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeightedFoodTag {
    pub code: String,
    #[serde(default = "default_food_tag_weight")]
    pub weight: f32,
}

fn default_food_tag_weight() -> f32 {
    1.0
}

fn default_harvest_seconds() -> f32 {
    5.0
}

fn default_fall_damage() -> f32 {
    1.0
}

fn default_idle_sound_chance() -> f32 {
    0.3
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MobSounds {
    #[serde(default)]
    pub hurt: Option<MobSound>,
    #[serde(default)]
    pub death: Option<MobSound>,
    #[serde(default)]
    pub idle: Option<MobSound>,
    #[serde(default)]
    pub attack: Option<MobSound>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobSound {
    pub path: String,
    #[serde(default = "default_sound_pitch")]
    pub pitch_avg: f32,
    #[serde(default)]
    pub pitch_var: f32,
    #[serde(default = "default_sound_volume")]
    pub volume_avg: f32,
    #[serde(default)]
    pub volume_var: f32,
    #[serde(default = "default_sound_range")]
    pub range: f32,
}

fn default_sound_range() -> f32 {
    32.0
}

fn default_sound_pitch() -> f32 {
    1.0
}

fn default_sound_volume() -> f32 {
    1.0
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct AiTask {
    pub code: String,
    #[serde(default)]
    pub id: String,
    /// Parallel task slot (`AiTaskBase.Slot`). Tasks sharing a slot replace
    /// each other; different slots run concurrently.
    #[serde(default)]
    pub slot: i32,
    #[serde(default)]
    pub priority: f64,
    #[serde(default)]
    pub priority_for_cancel: f64,
    #[serde(default)]
    pub movespeed: f64,
    #[serde(default)]
    pub seeking_range: f64,
    #[serde(default)]
    pub fleeing_distance: f64,
    #[serde(default)]
    pub execution_chance: f64,
    #[serde(default)]
    pub min_cooldown: i64,
    #[serde(default)]
    pub max_cooldown: i64,
    #[serde(default)]
    pub min_cooldown_hours: f64,
    #[serde(default)]
    pub max_cooldown_hours: f64,
    #[serde(default)]
    pub damage: f32,
    #[serde(default)]
    pub damage_tier: i32,
    #[serde(default)]
    pub damage_type: String,
    #[serde(default)]
    pub entity_codes: Vec<String>,
    #[serde(default)]
    pub when_in_emotion_state: Option<String>,
    #[serde(default)]
    pub when_not_in_emotion_state: Option<String>,
    #[serde(default)]
    pub min_day_light: Option<f32>,
    #[serde(default)]
    pub attack_range: f64,
    #[serde(default)]
    pub animation: Option<String>,
    #[serde(default)]
    pub animation_speed: f32,
    #[serde(default)]
    pub projectile_code: Option<String>,
    #[serde(default)]
    pub projectile_damage: f32,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub release_at_ms: i64,
    #[serde(default)]
    pub min_duration: i64,
    #[serde(default)]
    pub max_duration: i64,
    /// Complete resolved task object, including parameters that do not have a
    /// dedicated typed field (nest types, egg codes, flight arcs, ...).
    #[serde(default)]
    pub params: serde_json::Value,
}

impl AiTask {
    pub fn param(&self, key: &str) -> Option<&serde_json::Value> {
        let object = self.params.as_object()?;
        if let Some(value) = object.get(key) {
            return Some(value);
        }
        object
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value)
    }

    pub fn param_f64(&self, key: &str) -> Option<f64> {
        self.param(key).and_then(|value| {
            value
                .as_f64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
    }

    pub fn param_i64(&self, key: &str) -> Option<i64> {
        self.param(key).and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_f64().map(|value| value as i64))
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
    }

    pub fn param_bool(&self, key: &str) -> Option<bool> {
        self.param(key).and_then(|value| {
            value
                .as_bool()
                .or_else(|| value.as_i64().map(|value| value != 0))
        })
    }

    pub fn param_str(&self, key: &str) -> Option<&str> {
        self.param(key).and_then(|value| value.as_str())
    }

    pub fn param_strings(&self, key: &str) -> Vec<String> {
        self.param(key)
            .and_then(|value| value.as_array())
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| {
                        value.as_str().map(str::to_string).or_else(|| {
                            value
                                .get("code")
                                .and_then(|code| code.as_str())
                                .map(str::to_string)
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn param_objects(&self, key: &str) -> Vec<serde_json::Value> {
        self.param(key)
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default()
    }
}

impl MobDefinition {
    /// `deaddecay.decayedBlock` (e.g. `carcass-medium`).
    pub fn decayed_block(&self) -> Option<String> {
        self.behavior("deaddecay")
            .and_then(|config| behavior_string(config, "decayedBlock"))
            .filter(|code| !code.is_empty())
    }

    pub fn behavior(&self, code: &str) -> Option<&serde_json::Value> {
        self.behaviors.get(code).or_else(|| {
            self.behaviors
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(code))
                .map(|(_, value)| value)
        })
    }

    pub fn has_behavior(&self, code: &str) -> bool {
        self.behavior(code).is_some()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobDrop {
    #[serde(rename = "type")]
    pub item_class: i32,
    pub code: String,
    #[serde(default)]
    pub avg: f32,
    #[serde(default)]
    pub var: f32,
}

/// Player-side inputs to `EntityBehaviorHarvestable.GenerateDrops`.
pub struct HarvestContext<'a> {
    /// `byPlayer.Entity.Stats.GetBlended(name)`.
    pub stat: &'a dyn Fn(&str) -> f32,
    /// `byPlayer.InventoryManager.ActiveTool` (`EnumTool` ordinal).
    pub active_tool: Option<i32>,
    /// Whether the stack, or its smelted output, carries nutrition.
    pub has_nutrition: &'a dyn Fn(&proto::ItemStack) -> bool,
    pub max_stack_size: &'a dyn Fn(&proto::ItemStack) -> i32,
}

/// One `BlockDropItemStack` of a harvestable behavior.
struct HarvestDrop {
    item_class: i32,
    code: String,
    quantity: crate::ai::NatFloat,
    tool: Option<i32>,
    drop_mod_by_stat: Option<String>,
    last_drop: bool,
}

/// `EnumTool` names in ordinal order.
const ENUM_TOOL_NAMES: [&str; 33] = [
    "knife",
    "pickaxe",
    "axe",
    "sword",
    "shovel",
    "hammer",
    "spear",
    "bow",
    "shears",
    "sickle",
    "hoe",
    "saw",
    "chisel",
    "scythe",
    "sling",
    "wrench",
    "probe",
    "meter",
    "drill",
    "firearm",
    "crossbow",
    "javelin",
    "pike",
    "shield",
    "club",
    "mace",
    "warhammer",
    "poleaxe",
    "halberd",
    "polearm",
    "staff",
    "tongs",
    "crowbar",
];

impl HarvestDrop {
    fn from_json(value: &serde_json::Value) -> Option<Self> {
        let item_class = match value.get("type").and_then(serde_json::Value::as_str) {
            Some(kind) if kind.eq_ignore_ascii_case("block") => 0,
            _ => 1,
        };
        let tool = match value.get("tool") {
            Some(serde_json::Value::String(name)) => ENUM_TOOL_NAMES
                .iter()
                .position(|tool| tool.eq_ignore_ascii_case(name))
                .map(|index| index as i32),
            Some(serde_json::Value::Number(n)) => n.as_i64().map(|n| n as i32),
            _ => None,
        };
        Some(Self {
            item_class,
            code: value.get("code")?.as_str()?.to_string(),
            quantity: crate::ai::NatFloat::from_json(value.get("quantity"), 1.0, 0.0),
            tool,
            drop_mod_by_stat: value
                .get("dropModbyStat")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            last_drop: value.get("lastDrop").and_then(serde_json::Value::as_bool) == Some(true),
        })
    }

    fn from_mob_drop(drop: &MobDrop) -> Self {
        Self {
            item_class: drop.item_class,
            code: drop.code.clone(),
            quantity: crate::ai::NatFloat::new(
                drop.avg,
                drop.var,
                crate::ai::Distribution::Uniform,
            ),
            tool: None,
            drop_mod_by_stat: None,
            last_drop: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct DespawnRule {
    #[serde(default)]
    pub min_player_distance: f64,
    #[serde(default)]
    pub min_seconds: f64,
    #[serde(default)]
    pub below_light_level: i32,
    /// Calendar days after which the entity expires even while a player is
    /// nearby (`EntityBehaviorDespawn.afterDays`).
    #[serde(default)]
    pub after_days: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmotionRule {
    pub code: String,
    #[serde(default)]
    pub duration: i64,
    #[serde(default)]
    pub chance: f32,
    #[serde(default)]
    pub priority: f64,
    #[serde(default)]
    pub slot: i32,
    #[serde(default = "default_emotion_accum")]
    pub accum_type: String,
    #[serde(default)]
    pub when_health_rel_below: Option<f32>,
    #[serde(default)]
    pub entity_codes: Vec<String>,
}

fn default_emotion_accum() -> String {
    "max".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct SpawnRule {
    #[serde(default = "default_spawn_chance")]
    pub chance: f32,
    #[serde(default = "default_spawn_max_quantity")]
    pub max_quantity: i32,
    #[serde(default)]
    pub max_group_code: Option<String>,
    #[serde(default = "default_spawn_cap_scaling")]
    pub spawn_cap_player_scaling: f32,
    #[serde(default = "default_spawn_min_distance")]
    pub min_distance: i32,
    #[serde(default)]
    pub min_light: i32,
    #[serde(default = "default_spawn_max_light")]
    pub max_light: i32,
    #[serde(default)]
    pub light_level_type: String,
    #[serde(default)]
    pub min_y: f32,
    #[serde(default = "default_spawn_max_y")]
    pub max_y: f32,
    #[serde(default = "default_true_spawn")]
    pub require_solid_ground: bool,
    #[serde(default = "default_spawn_habitat")]
    pub habitat_size: i32,
    #[serde(default)]
    pub climate_value_mode: String,
    #[serde(default)]
    pub group_avg: f32,
    #[serde(default)]
    pub group_var: f32,
    #[serde(default)]
    pub inside: Vec<String>,
    #[serde(default)]
    pub surface: bool,
    #[serde(default)]
    pub companions: Vec<String>,
    #[serde(default)]
    pub worldgen: bool,
    #[serde(default = "default_spawn_min_temp")]
    pub min_temp: f32,
    #[serde(default = "default_spawn_max_temp")]
    pub max_temp: f32,
    #[serde(default)]
    pub min_rain: f32,
    #[serde(default = "default_spawn_max_rain")]
    pub max_rain: f32,
    #[serde(default)]
    pub min_forest: f32,
    #[serde(default = "default_spawn_max_forest")]
    pub max_forest: f32,
    #[serde(default)]
    pub min_shrubs: f32,
    #[serde(default = "default_spawn_max_shrub")]
    pub max_shrubs: f32,
    #[serde(default)]
    pub min_forest_or_shrubs: f32,
}

fn default_spawn_cap_scaling() -> f32 {
    1.0
}
fn default_spawn_chance() -> f32 {
    1.0
}
fn default_spawn_max_quantity() -> i32 {
    20
}
fn default_spawn_min_distance() -> i32 {
    18
}
fn default_spawn_max_light() -> i32 {
    32
}
fn default_spawn_habitat() -> i32 {
    2
}
fn default_spawn_max_y() -> f32 {
    2.0
}
fn default_true_spawn() -> bool {
    true
}
fn default_spawn_min_temp() -> f32 {
    -40.0
}
fn default_spawn_max_temp() -> f32 {
    40.0
}
fn default_spawn_max_rain() -> f32 {
    1.0
}
fn default_spawn_max_forest() -> f32 {
    1.0
}
fn default_spawn_max_shrub() -> f32 {
    1.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetRef {
    Player(i32),
    Mob(i64),
}

#[derive(Debug, Clone)]
enum Intent {
    Idle,
    Wander(Position),
    Seek(TargetRef),
    Flee(TargetRef),
    Attack(TargetRef, f32, i64, i64),
    Ranged(TargetRef, f32, f64, f64, f64),
    Look(TargetRef),
    Eat(Position),
    /// Eat one loose ground item entity.
    EatItem(i64, Position),
    /// Follow a player (owner or lead holder) while staying within range.
    Follow(i32),
    /// Stay near a specific entity, e.g. herd companion or mother.
    StayClose(TargetRef, f64),
    /// Keep a target between the configured minimum and maximum range.
    KeepRange(TargetRef, f64, f64),
    /// Walk to a nest/ground position and lay an egg.
    Lay(Position),
    /// One-shot vanilla `AiTaskLookAround` yaw change.
    LookAround,
    /// Consume/use an item held in the mouth inventory.
    UseInventory,
}

struct MobPath {
    waypoints: Vec<Position>,
    index: usize,
    target: Position,
    expires: Instant,
}

#[derive(Debug, Clone)]
struct ActiveActivity {
    index: usize,
    action: usize,
    action_started: Instant,
    /// The current action's `Start` already ran.
    started: bool,
}

struct ActivityState {
    collection: Option<Arc<ActivityCollection>>,
    load_attempted: bool,
    active: HashMap<i32, ActiveActivity>,
    next_select: Instant,
}

impl Default for ActivityState {
    fn default() -> Self {
        Self {
            collection: None,
            load_attempted: false,
            active: HashMap::new(),
            next_select: Instant::now(),
        }
    }
}

struct MobRuntime {
    health: f32,
    alive: bool,
    intent: Intent,
    intent_until: Instant,
    next_ai: Instant,
    /// Simulation-time AI scheduler. Unlike `Instant`, this advances with the
    /// server's fixed 10 Hz step and is therefore deterministic under load.
    ai_seconds: f32,
    next_ai_seconds: f32,
    next_attack: Instant,
    path: Option<MobPath>,
    next_path: Instant,
    /// Per-entity vanilla pathfinder turn rate in degrees per second, chosen
    /// once like `PathTraverserBase.BeginGo`.
    turn_deg_per_sec: f32,
    /// Persistent vertical speed. Jumps and gravity must accumulate across
    /// 10 Hz simulation steps; restarting from zero each step limits a jump to
    /// a single 0.52-block hop and makes full-block steps impossible.
    vertical_velocity: f64,
    /// Horizontal knockback velocity (blocks/s) for creatures without the
    /// vanilla AI port; decays with vanilla ground/air drag.
    knockback_velocity: (f64, f64),
    attack_anim_until: Instant,
    attack_anim_code: Option<String>,
    attack_anim_speed: i32,
    hurt_anim_until: Instant,
    last_animation: Vec<(u32, i32)>,
    emotion: Option<(String, Instant)>,
    last_attacker: Option<TargetRef>,
    active_task: Option<(usize, f64)>,
    task_cooldowns: HashMap<usize, Instant>,
    death_at: Option<Instant>,
    /// Set once a player skinning/harvest interaction has claimed the body.
    harvested: bool,
    /// Loot generated by skinning, stored on the carcass until taken.
    harvest_inv: Vec<Option<proto::ItemStack>>,
    /// Clients that currently have the carcass inventory open.
    harvest_open: HashSet<i32>,
    spawned: Instant,
    last_despawn_check: Instant,
    home: Position,
    last_eat: Option<Instant>,
    eat_anim_until: Option<Instant>,
    behavior: SavedMobBehavior,
    next_behavior_check: Instant,
    /// Time accumulated while outside all spawn conditions for despawn.
    despawn_seconds: f32,
    /// Last airborne feet Y, used for vanilla fall damage.
    fall_start_y: Option<f64>,
    /// Calendar-hour cooldowns for tasks with min/maxCooldownHours.
    task_hour_cooldowns: HashMap<usize, f64>,
    /// When the mob last received damage (for stopOnHurt/idle interruption).
    last_hurt: Instant,
    /// `SetActivityRunning("invulnerable", 500)` after a hit above 0.05.
    invulnerable_until: Option<Instant>,
    /// Vanilla `EntityEidolon.hurtByPlayerUids`, used to duplicate drops.
    hurt_by_player_uids: HashSet<String>,
    /// Set when the active seek-block-and-lay task reaches its nest.
    laying: Option<(Position, Instant)>,
    breath_damage_accum: f32,
    /// `EntityBehaviorBreathe.breathAccum`: air is re-checked once a second.
    breath_accum: f32,
    fire_damage_accum: f32,
    /// Watched attributes changed and need a full client resync.
    behavior_dirty: bool,
    /// `EntityBehaviorHarvestable.accum` (1.5 s weight update cadence).
    weight_accum: f32,
    mounted_at: Option<Instant>,
    activities: ActivityState,
    /// Vanilla AI/physics state (`EntityBehaviorTaskAI` + controlled
    /// physics), created lazily on the first simulated frame.
    ai: Option<Box<vanilla::VanillaAi>>,
    /// The mob was created by a spawn this session (`OnEntitySpawn`) rather
    /// than restored from a save (`OnEntityLoaded`).
    ai_fresh_spawn: bool,
    /// `EntityBehaviorDespawn.accumSeconds`.
    despawn_accum: f32,
    /// `EntityAnimalBot` executing command queue.
    npc: crate::npc::NpcRuntime,
}

#[derive(Clone)]
struct NestState {
    eggs: Vec<SavedStack>,
    incubation_days: f64,
    last_day: f64,
    occupied: bool,
}

pub struct Mob {
    pub entity_id: i64,
    pub def: Arc<MobDefinition>,
    position: RwLock<Position>,
    motion: RwLock<(f64, f64, f64)>,
    data: RwLock<Arc<[u8]>>,
    runtime: Mutex<MobRuntime>,
    /// `EntityControls.ToInt()` of vanilla-AI mobs for position packets;
    /// -1 for the legacy engine.
    controls: std::sync::atomic::AtomicI32,
    /// `Packet_EntityPosition.MountControls` of the riding client.
    mount_controls: std::sync::atomic::AtomicI32,
    /// Per-entity position packet counter (`Attributes["tick"]`, starting at
    /// 2). The client interpolates over `min(tick - lastTick, 5) / 15` s, so
    /// consecutive packets of one entity must differ by 1.
    pos_tick: std::sync::atomic::AtomicI32,
}

impl Mob {
    pub fn position(&self) -> Position {
        *self.position.read().expect("mob position lock")
    }

    fn motion(&self) -> (f64, f64, f64) {
        *self.motion.read().expect("mob motion lock")
    }

    fn set_motion(&self, motion: (f64, f64, f64)) {
        *self.motion.write().expect("mob motion lock") = motion;
    }

    fn set_position(&self, position: Position) {
        *self.position.write().expect("mob position lock") = position;
    }

    fn data(&self) -> Arc<[u8]> {
        Arc::clone(&self.data.read().expect("mob data lock"))
    }

    fn rebuild_data(&self, now_hours: f64) {
        let position = self.position();
        let motion = self.motion();
        let runtime = self.runtime.lock().expect("mob runtime lock");
        let data: Arc<[u8]> = build_mob_data(
            self.entity_id,
            &self.def,
            position,
            motion,
            runtime.health,
            runtime.alive,
            runtime.harvested,
            &runtime.harvest_inv,
            &runtime.behavior,
            now_hours,
        )
        .into();
        *self.data.write().expect("mob data lock") = data;
    }

    fn is_alive(&self) -> bool {
        self.runtime.lock().expect("mob runtime lock").alive
    }
}

pub struct MobAttack {
    pub mob_code: String,
    pub target_client_id: i32,
    pub damage: f32,
    /// `DamageSource.GetSourcePosition()` (the attacking creature).
    pub source_pos: Option<Position>,
    /// `DamageSource.KnockbackStrength` (`AiTaskMeleeAttack`
    /// `knockbackStrength`, default `sqrt(damage / 4)`).
    pub knockback_strength: f32,
    /// `DamageSource.IgnoreInvFrames` (`AiTaskMeleeAttackConfig` default true).
    pub ignore_inv_frames: bool,
}

#[derive(Default)]
pub struct MobStep {
    pub moved: Vec<(i64, Position, Position, (f64, f64, f64))>,
    pub attacks: Vec<MobAttack>,
    pub loot: Vec<(proto::ItemStack, Position)>,
    pub despawned: Vec<(i64, Position)>,
    pub died: Vec<(i64, Position)>,
    pub animations: Vec<MobAnimation>,
    /// Corpse decay particles: (entity id, position, hitbox x, hitbox y).
    pub particles: Vec<(i64, Position, f64, f64)>,
    /// Crop blocks eaten by animals this step: (entity id, position).
    pub eaten: Vec<(i64, (i32, i32, i32))>,
    /// Loose ground items eaten this step: (animal id, item entity id).
    pub eaten_items: Vec<(i64, i64)>,
    /// World blocks produced by behavior updates (carcasses, nests, ...).
    pub block_changes: Vec<((i32, i32, i32), String)>,
    /// Offspring/adult transformations to spawn after the live list is updated.
    pub spawned: Vec<(String, Position, SavedMobBehavior)>,
    /// Projectiles fired by AI tasks this step.
    pub projectiles: Vec<MobProjectile>,
    /// Full entity attribute updates for changed behavior state.
    pub attributes: Vec<(i64, Position, Vec<u8>)>,
    /// Trade windows closed because the player left range or died.
    /// `(trader entity id, client id)`.
    pub trade_closed: Vec<(i64, i32)>,
    /// Block contact damage on players (`OnEntityCollide`/`OnEntityInside`):
    /// (client id, block code, damage).
    pub player_contacts: Vec<(i32, String, crate::ai::collide::ContactDamage)>,
}

impl MobStep {
    /// Move another step's entries onto the end of this one.
    pub fn append(&mut self, other: &mut MobStep) {
        self.moved.append(&mut other.moved);
        self.attacks.append(&mut other.attacks);
        self.loot.append(&mut other.loot);
        self.despawned.append(&mut other.despawned);
        self.died.append(&mut other.died);
        self.animations.append(&mut other.animations);
        self.particles.append(&mut other.particles);
        self.eaten.append(&mut other.eaten);
        self.eaten_items.append(&mut other.eaten_items);
        self.block_changes.append(&mut other.block_changes);
        self.spawned.append(&mut other.spawned);
        self.projectiles.append(&mut other.projectiles);
        self.attributes.append(&mut other.attributes);
        self.trade_closed.append(&mut other.trade_closed);
        self.player_contacts.append(&mut other.player_contacts);
    }
}

/// A positioned hit on a mob (`DamageSource` fields used by
/// `Entity.ReceiveDamage`).
#[derive(Clone, Copy, Debug)]
pub struct EntityHit {
    pub damage: f32,
    /// `EnumDamageType` name, e.g. `PiercingAttack` or `BluntAttack`.
    pub damage_type: &'static str,
    pub damage_tier: i32,
    /// `GetSourcePosition()`: the projectile (`SourceEntity`) position.
    pub source_pos: Option<Position>,
    pub knockback_strength: f32,
    pub y_dir_knockback_div: f32,
    pub ignore_inv_frames: bool,
    /// Vanilla `EntityEidolon.ReceiveDamage`: `thrownboulder` projectiles are
    /// ignored entirely.
    pub thrown_boulder: bool,
}

/// `EntityProperties.KnockbackResistance`.
pub(crate) fn knockback_resistance(def: &MobDefinition) -> f32 {
    crate::ai::task::json_get(&def.props, "knockbackResistance")
        .and_then(|v| v.as_f64())
        .unwrap_or(def.knockback_resistance as f64) as f32
}

/// Knockback of `Entity.ReceiveDamage`: returns `kbdir` (direction times
/// factor) and `onHurtDir`.
pub(crate) fn vanilla_knockback(
    target: (f64, f64, f64),
    source: (f64, f64, f64),
    strength: f32,
    y_dir_div: f32,
    resistance: f32,
) -> ([f64; 3], f32) {
    let (dx, dy, dz) = (
        target.0 - source.0,
        target.1 - source.1,
        target.2 - source.2,
    );
    // `GetAttackAngle` (source - target), |pitch| only.
    let pitch = ((-dy).atan2((dx * dx + dz * dz).sqrt() as f32 as f64) as f32 as f64).abs();
    let vertical = pitch > 1.3962633609771729 || pitch < 0.1745329201221466;
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    let (mut x, mut y, mut z) = if len > 0.0 {
        (dx / len, dy / len, dz / len)
    } else {
        (0.0, 0.0, 0.0)
    };
    if vertical {
        y = 0.05000000074505806;
        let len = (x * x + y * y + z * z).sqrt();
        if len > 0.0 {
            x /= len;
            y /= len;
            z /= len;
        }
    } else {
        y = 0.699999988079071;
    }
    y /= y_dir_div as f64;
    let factor = (strength * ((1.0 - resistance) / 10.0).clamp(0.0, 1.0)) as f64;
    ([x * factor, y * factor, z * factor], x.atan2(z) as f32)
}

pub struct MobProjectile {
    pub owner_entity_id: i64,
    pub entity_type: String,
    pub position: Position,
    pub direction: (f64, f64, f64),
    pub damage: f32,
    /// Vanilla units: blocks per 1/60 s.
    pub speed: f64,
}

pub struct MobAnimation {
    pub entity_id: i64,
    pub position: Position,
    pub codes: Vec<(u32, i32)>,
}

pub struct MobSpawn {
    pub entity_id: i64,
    pub position: Position,
}

/// One `trySpawnMobsForPlayer` call: the player position and the variant
/// groups still under their cap, already shuffled.
pub struct DevastationSpawn {
    pub player: (f64, f64, f64),
    pub groups: Vec<Vec<String>>,
}

#[derive(PartialEq, Eq)]
struct OpenNode {
    f: i64,
    key: (i32, i32, i32),
}

impl Ord for OpenNode {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other.f.cmp(&self.f).then_with(|| other.key.cmp(&self.key))
    }
}

impl PartialOrd for OpenNode {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// `(pos, opened, closeAfterMs, entityId)` queued by `ActivateBlockAction`.
pub type BlockActivation = ((i32, i32, i32), Option<bool>, Option<i64>, i64);

pub struct MobManager {
    world: Arc<World>,
    assets: Option<Arc<AssetRegistry>>,
    definitions: HashMap<String, Arc<MobDefinition>>,
    light: OnceLock<Arc<crate::light::BlockLightMap>>,
    /// World config `harshWinters` (animal weight loss in winter).
    harsh_winters: std::sync::atomic::AtomicBool,
    /// `GetClimateAt(pos, ForSuppliedDate_TemperatureOnly, totalDays)`.
    temperature_at_days: OnceLock<Arc<dyn Fn(Position, f64) -> f32 + Send + Sync>>,
    natural: Vec<Arc<MobDefinition>>,
    mobs: RwLock<HashMap<i64, Arc<Mob>>>,
    next_id: AtomicI64,
    compress: bool,
    flat: bool,
    replay: bool,
    ground_y: i32,
    sea_level: i32,
    spawning: bool,
    cap: usize,
    per_player: usize,
    /// Vanilla `SpawnCapPlayerScaling`.
    spawn_cap_player_scaling: f32,
    rng: Mutex<u64>,
    /// `ModSystemDevastationEffects.trySpawnMobsForPlayer` requests, run in
    /// the next step where the collision world is available.
    devastation_spawns: Mutex<Vec<DevastationSpawn>>,
    /// Independent vanilla-`Random` stream for trader stock/prices so trade
    /// generation does not perturb the AI/spawn RNG sequence.
    trader_rng: Mutex<crate::ai::Rng>,
    item_entities: RwLock<Option<Arc<ItemEntityManager>>>,
    /// Generic entities (sailed boats) whose `ellipsoidalrepulseagents`
    /// behavior pushes mobs away.
    generic_entities: RwLock<Option<Arc<crate::generic_entities::GenericEntityManager>>>,
    nests: Mutex<HashMap<(i32, i32, i32), NestState>>,
    ropes: Mutex<HashMap<i32, (i64, i32)>>,
    next_rope_id: AtomicI64,
    last_natural_spawn: Mutex<Instant>,
    last_trader_tick: Mutex<Instant>,
    /// `ModSystemStructureLocator` `consumedStrucLocPos` map-region moddata,
    /// for every region whose list was read or changed this run.
    consumed_structure_locations: Mutex<HashMap<(i32, i32), Vec<(i32, i32, i32)>>>,
    /// `NpcControl.currentEntityIdByPlayerUid`.
    npc_selection: Mutex<HashMap<String, i64>>,
    player_attack_cooldowns: Mutex<HashMap<(i32, i64), Instant>>,
    activity_cache: Mutex<HashMap<String, Option<Arc<ActivityCollection>>>>,
    pending_alarms: Mutex<Vec<(i64, Intent, Instant)>>,
    /// Vanilla AI shared state.
    pub(crate) vanilla: vanilla::VanillaShared,
    /// `ServerConfig.EntityDebugMode`, toggled by `/entity debug`.
    entity_debug_mode: std::sync::atomic::AtomicBool,
    /// `SystemTemporalStability.StormStrength` (f32 bits).
    storm_strength: std::sync::atomic::AtomicU32,
    /// Vanilla `VariablesModSystem`.
    variables: OnceLock<Arc<crate::variables::VariablesSystem>>,
    block_activations: Mutex<Vec<BlockActivation>>,
    /// `BlockEntityBed.MountedBy`, keyed by bed head position.
    bed_mounts: Mutex<HashMap<(i32, i32, i32), i64>>,
}

mod vanilla;
pub use vanilla::ClimateAt;

/// A carcass removed by `EntityBehaviorDeadDecay.DecayNow`.
#[derive(Clone, Debug)]
pub struct DecayedCorpse {
    pub position: Position,
    /// Width and dead-collision height for the decay particles.
    pub decay_box: (f64, f64),
    /// `deaddecay.decayedBlock`.
    pub decayed_block: Option<String>,
}

impl MobManager {
    pub fn new(world: Arc<World>, assets: Option<Arc<AssetRegistry>>, config: &Config) -> Self {
        let assets_for_vanilla = assets.clone();
        let definitions = match load_catalog(&config.entity_ai_file) {
            Ok(defs) => defs,
            Err(err) => {
                warn!(
                    "mob catalog {} could not be loaded ({err:#}); mobs disabled",
                    config.entity_ai_file.display()
                );
                HashMap::new()
            }
        };
        let natural: Vec<Arc<MobDefinition>> = definitions
            .values()
            .filter(|definition| definition.natural && definition.spawn.is_some())
            .cloned()
            .collect();
        if !definitions.is_empty() {
            info!(
                "mob catalog: {} definitions, {} natural spawners, {} hostile",
                definitions.len(),
                natural.len(),
                definitions
                    .values()
                    .filter(|definition| definition.hostile)
                    .count()
            );
        }
        Self {
            world,
            assets,
            definitions,
            light: OnceLock::new(),
            harsh_winters: std::sync::atomic::AtomicBool::new(config.harsh_winters),
            temperature_at_days: OnceLock::new(),
            natural,
            mobs: RwLock::new(HashMap::new()),
            next_id: AtomicI64::new(3_000_000_000),
            compress: config.compress_packets(),
            flat: config.flat_world,
            replay: config.replay_world,
            ground_y: config.ground_y,
            sea_level: config.sea_level,
            spawning: config.mob_spawning,
            cap: config.mob_cap,
            per_player: config.mobs_per_player.max(1),
            spawn_cap_player_scaling: config.spawn_cap_player_scaling,
            rng: Mutex::new(0x9e37_79b9_7f4a_7c15),
            devastation_spawns: Mutex::new(Vec::new()),
            trader_rng: Mutex::new(crate::ai::Rng::new(
                config.seed as u64 ^ 0x7472_6164_6572_5253,
            )),
            item_entities: RwLock::new(None),
            generic_entities: RwLock::new(None),
            nests: Mutex::new(HashMap::new()),
            ropes: Mutex::new(HashMap::new()),
            next_rope_id: AtomicI64::new(1),
            last_natural_spawn: Mutex::new(Instant::now()),
            last_trader_tick: Mutex::new(Instant::now()),
            consumed_structure_locations: Mutex::new(HashMap::new()),
            npc_selection: Mutex::new(HashMap::new()),
            player_attack_cooldowns: Mutex::new(HashMap::new()),
            activity_cache: Mutex::new(HashMap::new()),
            pending_alarms: Mutex::new(Vec::new()),
            vanilla: vanilla::VanillaShared::new(
                assets_for_vanilla.as_deref(),
                config.spawn_cap_player_scaling,
            ),
            entity_debug_mode: std::sync::atomic::AtomicBool::new(config.entity_debug_mode),
            storm_strength: std::sync::atomic::AtomicU32::new(0),
            variables: OnceLock::new(),
            block_activations: Mutex::new(Vec::new()),
            bed_mounts: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_light_map(&self, light: Arc<crate::light::BlockLightMap>) {
        let _ = self.light.set(light);
    }

    pub fn definition(&self, code: &str) -> Option<Arc<MobDefinition>> {
        self.definitions.get(code).cloned()
    }

    /// Whether this entity is a trader/villager with an `InventoryTrader`.
    pub fn is_trading_entity(&self, entity_id: i64) -> bool {
        let mobs = self.mobs.read().expect("mobs lock");
        let Some(mob) = mobs.get(&entity_id) else {
            return false;
        };
        crate::trading::is_trading_humanoid(&mob.def)
            || mob
                .runtime
                .lock()
                .expect("mob runtime lock")
                .behavior
                .trader_inventory
                .is_some()
    }

    pub fn trader_inventory(&self, entity_id: i64) -> Option<SavedTraderInventory> {
        let mobs = self.mobs.read().expect("mobs lock");
        let mob = mobs.get(&entity_id)?;
        let runtime = mob.runtime.lock().expect("mob runtime lock");
        runtime.behavior.trader_inventory.clone()
    }

    /// Mutate a trader's inventory and return the rebuilt watched-attribute
    /// blob so the caller can broadcast a full `EntityAttributes` update.
    pub fn update_trader_inventory<R>(
        &self,
        entity_id: i64,
        update: impl FnOnce(&mut SavedTraderInventory) -> R,
    ) -> Option<(R, Vec<u8>)> {
        let mobs = self.mobs.read().expect("mobs lock");
        let mob = mobs.get(&entity_id)?;
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        let inventory = runtime.behavior.trader_inventory.as_mut()?;
        let result = update(inventory);
        let data = build_mob_data(
            mob.entity_id,
            &mob.def,
            mob.position(),
            mob.motion(),
            runtime.health,
            runtime.alive,
            runtime.harvested,
            &runtime.harvest_inv,
            &runtime.behavior,
            self.total_hours(),
        );
        *mob.data.write().expect("mob data lock") = data.clone().into();
        Some((result, data))
    }

    /// Set `tradingPlayerUID` (or clear it) and return the new entity blob.
    pub fn set_trading_player(&self, entity_id: i64, uid: Option<String>) -> Option<Vec<u8>> {
        let mobs = self.mobs.read().expect("mobs lock");
        let mob = mobs.get(&entity_id)?;
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        runtime.behavior.trading_player_uid = uid;
        let data = build_mob_data(
            mob.entity_id,
            &mob.def,
            mob.position(),
            mob.motion(),
            runtime.health,
            runtime.alive,
            runtime.harvested,
            &runtime.harvest_inv,
            &runtime.behavior,
            self.total_hours(),
        );
        *mob.data.write().expect("mob data lock") = data.clone().into();
        Some(data)
    }

    /// `ModSystemStructureLocator.FindFreshStructureLocation`: the first
    /// generated structure within `range` of `near` whose code matches and
    /// whose location the region has not consumed yet.
    pub fn find_fresh_structure_location(
        &self,
        code: &str,
        near: Position,
        range: i32,
    ) -> Option<((i32, i32, i32), i32, i32)> {
        const REGION_SIZE: i32 = 512;
        let official = self.world.official()?;
        // `trader.Pos.AsBlockPos`.
        let (x, y, z) = (near.x as i32, near.y as i32, near.z as i32);
        let mut consumed = self
            .consumed_structure_locations
            .lock()
            .expect("structure locator lock");
        // C# integer division truncates toward zero.
        for rx in (x - range) / REGION_SIZE..=(x + range) / REGION_SIZE {
            for rz in (z - range) / REGION_SIZE..=(z + range) / REGION_SIZE {
                let Some(generation) = official.region_generation(rx, rz) else {
                    continue;
                };
                let indices = official
                    .region_moddata(rx, rz, "consumedStructureLocations")
                    .map(|data| crate::official::decode_int_array(&data));
                let positions = consumed.entry((rx, rz)).or_insert_with(|| {
                    official
                        .region_moddata(rx, rz, "consumedStrucLocPos")
                        .map(|data| crate::official::decode_vec3i_list(&data))
                        .unwrap_or_default()
                });
                for (index, structure) in generation.generated_structures.iter().enumerate() {
                    let cx = x.clamp(
                        structure.x1.min(structure.x2),
                        structure.x2.max(structure.x1),
                    );
                    let cy = y.clamp(
                        structure.y1.min(structure.y2),
                        structure.y2.max(structure.y1),
                    );
                    let cz = z.clamp(
                        structure.z1.min(structure.z2),
                        structure.z2.max(structure.z1),
                    );
                    let distance = (((x - cx) as f64).powi(2)
                        + ((y - cy) as f64).powi(2)
                        + ((z - cz) as f64).powi(2))
                    .sqrt();
                    if distance >= range as f64 {
                        continue;
                    }
                    let parts: Vec<&str> = structure.code.split('/').collect();
                    if !((parts.len() > 1 && parts[1] == code) || parts[0] == code) {
                        continue;
                    }
                    let start = (structure.x1, structure.y1, structure.z1);
                    if indices
                        .as_ref()
                        .is_some_and(|indices| indices.contains(&(index as i32)))
                        || positions.contains(&start)
                    {
                        continue;
                    }
                    return Some((start, rx, rz));
                }
            }
        }
        None
    }

    /// `ModSystemStructureLocator.ConsumeStructureLocation`: append to the
    /// region's `consumedStrucLocPos` moddata.
    pub fn consume_structure_location(
        &self,
        position: (i32, i32, i32),
        region_x: i32,
        region_z: i32,
    ) {
        let official = self.world.official();
        self.consumed_structure_locations
            .lock()
            .expect("structure locator lock")
            .entry((region_x, region_z))
            .or_insert_with(|| {
                official
                    .and_then(|official| {
                        official.region_moddata(region_x, region_z, "consumedStrucLocPos")
                    })
                    .map(|data| crate::official::decode_vec3i_list(&data))
                    .unwrap_or_default()
            })
            .push(position);
    }

    /// Encoded `consumedStrucLocPos` moddata for every region that has any.
    pub fn consumed_structure_states(&self) -> Vec<(i32, i32, Vec<u8>)> {
        self.consumed_structure_locations
            .lock()
            .expect("structure locator lock")
            .iter()
            .filter(|(_, positions)| !positions.is_empty())
            .map(|(&(rx, rz), positions)| (rx, rz, crate::official::encode_vec3i_list(positions)))
            .collect()
    }

    pub fn trading_entity_for_player(&self, uid: &str) -> Option<i64> {
        let mobs = self.mobs.read().expect("mobs lock");
        for mob in mobs.values() {
            if !crate::trading::is_trading_humanoid(&mob.def) {
                continue;
            }
            let runtime = mob.runtime.lock().expect("mob runtime lock");
            if runtime.behavior.trading_player_uid.as_deref() == Some(uid) {
                return Some(mob.entity_id);
            }
        }
        None
    }

    pub fn trading_player_uid(&self, entity_id: i64) -> Option<String> {
        let mobs = self.mobs.read().expect("mobs lock");
        let mob = mobs.get(&entity_id)?;
        let runtime = mob.runtime.lock().expect("mob runtime lock");
        runtime.behavior.trading_player_uid.clone()
    }

    pub fn trader_position(&self, entity_id: i64) -> Option<Position> {
        let mobs = self.mobs.read().expect("mobs lock");
        mobs.get(&entity_id).map(|mob| mob.position())
    }

    pub fn trader_alive(&self, entity_id: i64) -> bool {
        let mobs = self.mobs.read().expect("mobs lock");
        mobs.get(&entity_id)
            .is_some_and(|mob| mob.runtime.lock().expect("mob runtime lock").alive)
    }

    /// Install the ground-item manager after `ServerState` is constructed.
    pub fn set_generic_entities(
        &self,
        generic: Arc<crate::generic_entities::GenericEntityManager>,
    ) {
        *self
            .generic_entities
            .write()
            .expect("mob generic entities lock") = Some(generic);
    }

    pub fn set_item_entities(&self, items: Arc<ItemEntityManager>) {
        *self.item_entities.write().expect("mob item entities lock") = Some(items);
    }

    pub fn is_alive(&self, entity_id: i64) -> bool {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .is_some_and(|mob| mob.is_alive())
    }

    fn hours_per_day(&self) -> f64 {
        self.world
            .official()
            .map(|official| official.info().hours_per_day as f64)
            .filter(|hours| *hours > 0.0)
            .unwrap_or(24.0)
    }

    fn total_hours(&self) -> f64 {
        self.world.total_seconds() as f64 / 3600.0
    }

    fn total_days(&self) -> f64 {
        self.total_hours() / self.hours_per_day()
    }

    fn initial_behavior(&self, def: &MobDefinition) -> SavedMobBehavior {
        let mut behavior = SavedMobBehavior {
            spawn_total_hours: self.total_hours(),
            wearables: vec![None; wearable_slot_configs(def).len()],
            antler_birth_days: if def.has_behavior("antlergrowth") {
                self.total_days() - self.rng_unit() * 900.0
            } else {
                0.0
            },
            antler_last_shed_days: -1.0,
            // `EntityBehaviorHarvestable.AfterInitialized(onSpawn: true)`.
            animal_weight: def.behavior("harvestable").map(|config| {
                if config
                    .get("fixedweight")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
                {
                    1.0
                } else {
                    0.66 + 0.2 * self.rng_unit() as f32
                }
            }),
            last_weight_update_hours: def
                .has_behavior("harvestable")
                .then(|| (self.total_hours() - 168.0).max(1.0)),
            last_birth_days: -9999.0,
            multiply_cooldown_days: self.total_days(),
            oxygen: if def.has_behavior("breathe") {
                40_000.0
            } else {
                0.0
            },
            has_air: true,
            does_eat: def.tasks.iter().any(|task| task.code == "seekfoodandeat"),
            show_healthbar: def.class != "EntityEidolon",
            last_annoyed_days: if def.class == "EntityErel" {
                -9999999.0
            } else {
                0.0
            },
            ..SavedMobBehavior::default()
        };
        if def.class == "EntityPlayerBot" {
            behavior.wearables = self.playerbot_spawn_gear(def);
        }
        if crate::trading::is_trading_humanoid(def) {
            if let Some(assets) = self.assets.as_deref() {
                let mut rng = self.trader_rng.lock().expect("trader rng lock");
                if let Some(inventory) = crate::trading::create_initial_inventory(
                    assets,
                    def,
                    &mut rng,
                    self.world.official().is_some(),
                ) {
                    behavior.trader_inventory = Some(inventory);
                    behavior.trader_last_refresh_days = self.total_days() - rng.next_double() * 6.0;
                }
            }
        }
        if crate::outfits::is_dressed_humanoid(def) {
            let mut rng = self.rng.lock().expect("mob rng lock");
            if let Some(outfit) = crate::outfits::generate(def, || next_f64(&mut rng)) {
                behavior.outfit_generated = true;
                behavior.outfit_slots = outfit.slots;
                behavior.outfit_codes = outfit.codes;
                behavior.outfit_version = outfit.version;
            }
        }
        let multiply_config = def
            .behavior("multiply")
            .or_else(|| def.behavior("multiplybase"));
        if let Some(config) = multiply_config {
            let min = behavior_number(config, "multiplyCooldownDaysMin").unwrap_or(6.0);
            let max = behavior_number(config, "multiplyCooldownDaysMax").unwrap_or(12.0);
            let mut rng = self.rng.lock().expect("mob rng lock");
            behavior.multiply_cooldown_days =
                self.total_days() + min + next_f64(&mut rng) * (max - min).max(0.0);
        }
        if let Some(config) = def.behavior("rideable") {
            if let Some(required) = config.get("saddleBreaksRequired") {
                let avg = config_number(required, "avg").unwrap_or(0.0);
                let var = config_number(required, "var").unwrap_or(0.0);
                let mut rng = self.rng.lock().expect("mob rng lock");
                behavior.remaining_saddle_breaks =
                    (avg + (next_f64(&mut rng) - 0.5) * var).round().max(1.0) as i32;
            }
        }
        if behavior.name.is_none() {
            if let Some(config) = def.behavior("nametag") {
                let names = behavior_strings(config, "selectFromRandomName");
                if !names.is_empty() {
                    let mut rng = self.rng.lock().expect("mob rng lock");
                    behavior.name = Some(names[next_u64(&mut rng) as usize % names.len()].clone());
                }
            }
        }
        if def.has_behavior("despawn") {
            if let Some(after_days) = def
                .despawn
                .as_ref()
                .map(|rule| rule.after_days)
                .filter(|days| *days > 0.0)
            {
                behavior.despawn_total_days = self.total_days() + after_days;
            }
        }
        behavior
    }

    pub fn nest_snapshot(&self) -> Vec<SavedNest> {
        self.nests
            .lock()
            .expect("nests lock")
            .iter()
            .map(|((x, y, z), nest)| SavedNest {
                x: *x,
                y: *y,
                z: *z,
                eggs: nest.eggs.clone(),
                incubation_days: nest.incubation_days,
                last_day: nest.last_day,
            })
            .collect()
    }

    pub fn restore_nests(&self, nests: &[SavedNest]) {
        let mut out = self.nests.lock().expect("nests lock");
        for nest in nests {
            out.insert(
                (nest.x, nest.y, nest.z),
                NestState {
                    eggs: nest.eggs.clone(),
                    incubation_days: nest.incubation_days,
                    last_day: nest.last_day,
                    occupied: false,
                },
            );
        }
    }

    /// Width and dead-collision height, matching
    /// `EntityBehaviorDeadDecay.DecayNow` particle centering.
    pub fn decay_box(&self, entity_id: i64) -> Option<(f64, f64)> {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .map(|mob| {
                let height = if mob.def.dead_hitbox_y > 0.0 {
                    mob.def.dead_hitbox_y
                } else {
                    mob.def.hitbox_y
                };
                (mob.def.hitbox_x, height)
            })
    }

    pub fn definition_codes(&self) -> Vec<String> {
        let mut codes: Vec<String> = self.definitions.keys().cloned().collect();
        codes.sort();
        codes
    }

    /// Codes of live mobs within `radius` of `position`.
    pub fn nearby_codes(&self, position: Position, radius: f64) -> Vec<String> {
        let radius_sq = radius * radius;
        self.mobs
            .read()
            .expect("mobs lock")
            .values()
            .filter_map(|mob| {
                let p = mob.position();
                let dx = p.x - position.x;
                let dy = p.y - position.y;
                let dz = p.z - position.z;
                (dx * dx + dy * dy + dz * dz <= radius_sq).then(|| mob.def.code.clone())
            })
            .collect()
    }

    /// Spawn a mob belonging to a temporal storm. Storm mobs ignore daylight
    /// fleeing and expire shortly after the storm ends.
    pub fn spawn_storm_mob(
        &self,
        code: &str,
        position: Position,
        despawn_total_days: f64,
    ) -> Option<MobSpawn> {
        let def = self.definition(code)?;
        let mut behavior = self.initial_behavior(&def);
        behavior.ignore_daylight_flee = true;
        behavior.despawn_total_days = despawn_total_days;
        self.spawn_with_behavior(code, position, Some(behavior))
    }

    pub fn count(&self) -> usize {
        self.mobs.read().expect("mobs lock").len()
    }

    /// Snapshot living mobs and retained corpses for the `.vcdbs` state.
    pub fn snapshot(&self) -> Vec<SavedMob> {
        let mobs: Vec<Arc<Mob>> = self
            .mobs
            .read()
            .expect("mobs lock")
            .values()
            .cloned()
            .collect();
        mobs.iter().map(|mob| Self::saved_mob(mob)).collect()
    }

    /// One live mob in its `.vcdbs` snapshot form.
    fn saved_mob(mob: &Arc<Mob>) -> SavedMob {
        // Simulation holds the runtime lock while reading/writing the
        // position locks; take the same order here to avoid an
        // inversion during autosave.
        let runtime = mob.runtime.lock().expect("mob runtime lock");
        let health = runtime.health;
        let alive = runtime.alive;
        let age_seconds = runtime.spawned.elapsed().as_secs_f64();
        let dead_seconds = runtime
            .death_at
            .map(|at| at.elapsed().as_secs_f64())
            .unwrap_or(0.0);
        let harvested = runtime.harvested;
        let mut behavior = runtime.behavior.clone();
        let (intent_kind, target, target_player, x, y, z) = intent_state(&runtime.intent);
        behavior.intent_kind = intent_kind.to_string();
        behavior.intent_target_id = target;
        behavior.intent_target_player = target_player;
        behavior.intent_x = x;
        behavior.intent_y = y;
        behavior.intent_z = z;
        behavior.active_task = if matches!(intent_kind, "attack" | "ranged") {
            -1
        } else {
            runtime
                .active_task
                .map(|(index, _)| index as i32)
                .unwrap_or(-1)
        };
        behavior.intent_remaining_seconds = runtime
            .intent_until
            .saturating_duration_since(Instant::now())
            .as_secs_f64();
        behavior.emotion_code = runtime.emotion.as_ref().map(|(code, _)| code.clone());
        behavior.emotion_seconds = runtime
            .emotion
            .as_ref()
            .map(|(_, until)| {
                until
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64()
            })
            .unwrap_or(0.0);
        let inventory: Vec<crate::persistence::SavedStack> = runtime
            .harvest_inv
            .iter()
            .flatten()
            .map(crate::persistence::SavedStack::from)
            .collect();
        drop(runtime);
        let position = mob.position();
        let motion = mob.motion();
        SavedMob {
            code: mob.def.code.clone(),
            position,
            motion: [motion.0, motion.1, motion.2],
            health,
            alive,
            age_seconds,
            dead_seconds,
            harvested,
            inventory,
            behavior,
        }
    }

    /// `ModSystemDevastationEffects.saveErel`: the snapshot of one mob.
    pub fn snapshot_one(&self, entity_id: i64) -> Option<SavedMob> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        Some(Self::saved_mob(&mob))
    }

    /// Id of a live entity of entity class `class`.
    pub fn first_of_class(&self, class: &str) -> Option<i64> {
        self.mobs
            .read()
            .expect("mobs lock")
            .values()
            .filter(|mob| mob.def.class == class)
            .map(|mob| mob.entity_id)
            .min()
    }

    /// `EntityErel.Annoyed`.
    pub fn erel_annoyed(&self, entity_id: i64) -> Option<bool> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        let runtime = mob.runtime.lock().expect("mob runtime lock");
        Some(runtime.behavior.annoyed)
    }

    /// Live mobs in the form needed by the vanilla save writer.
    /// Live mobs as `(id, code, class, pos, motion, watched tree, Entity.Attributes tree)`.
    #[allow(clippy::type_complexity)]
    pub fn save_entities(
        &self,
    ) -> Vec<(
        i64,
        String,
        String,
        Position,
        (f64, f64, f64),
        Vec<u8>,
        Vec<u8>,
    )> {
        let mobs: Vec<Arc<Mob>> = self
            .mobs
            .read()
            .expect("mobs lock")
            .values()
            .cloned()
            .collect();
        let now_hours = self.total_hours();
        mobs.iter()
            .filter_map(|mob| {
                let runtime = mob.runtime.lock().expect("mob runtime lock");
                let data = build_mob_data(
                    mob.entity_id,
                    &mob.def,
                    mob.position(),
                    mob.motion(),
                    runtime.health,
                    runtime.alive,
                    runtime.harvested,
                    &runtime.harvest_inv,
                    &runtime.behavior,
                    now_hours,
                );
                // Server-only `Entity.Attributes`: the activity system's
                // `lastActivity` (read by `AfterActivityCondition`).
                let mut attributes = treeattr::Tree::new();
                if let Some(last) = runtime.behavior.last_activity.as_deref() {
                    treeattr::set_string_path(&mut attributes, "lastActivity", last);
                }
                if let Some(origin) = runtime.behavior.origin.as_deref() {
                    treeattr::set_string_path(&mut attributes, "origin", origin);
                }
                drop(runtime);
                let (_, tree, _) = treeattr::split_entity_data(&data)?;
                Some((
                    mob.entity_id,
                    mob.def.code.clone(),
                    mob.def.class.clone(),
                    mob.position(),
                    mob.motion(),
                    treeattr::encode(&tree),
                    treeattr::encode(&attributes),
                ))
            })
            .collect()
    }

    /// Restore mobs and carcasses from a previous server run.
    pub fn restore(&self, saved: &[SavedMob]) {
        let now = Instant::now();
        let mut restored = 0usize;
        // Older snapshots predate `importOffset` on activity-driven NPCs.
        // Recover it from the official save once, matching by entity code and
        // nearest recorded position. The next snapshot persists the value.
        let needs_offsets = saved.iter().any(|entry| {
            entry.behavior.import_offset_x == 0
                && entry.behavior.import_offset_y == 0
                && entry.behavior.import_offset_z == 0
                && self
                    .definition(&entry.code)
                    .is_some_and(|def| def.has_behavior("activitydriven"))
        });
        let mut official_offsets: HashMap<String, Vec<(Position, (i32, i32, i32))>> =
            HashMap::new();
        if needs_offsets {
            if let Some(official) = self.world.official() {
                for entity in official.saved_entities() {
                    if !self
                        .definition(&entity.code)
                        .is_some_and(|def| def.has_behavior("activitydriven"))
                    {
                        continue;
                    }
                    let behavior = crate::persistence::saved_behavior_from_official(&entity);
                    let offset = (
                        behavior.import_offset_x,
                        behavior.import_offset_y,
                        behavior.import_offset_z,
                    );
                    if offset == (0, 0, 0) {
                        continue;
                    }
                    official_offsets
                        .entry(entity.code)
                        .or_default()
                        .push((entity.position, offset));
                }
            }
        }
        for entry in saved {
            let Some(def) = self.definition(&entry.code) else {
                continue;
            };
            if !entry.position.x.is_finite()
                || !entry.position.y.is_finite()
                || !entry.position.z.is_finite()
            {
                continue;
            }
            if entry.alive {
                if entry.health <= 0.0 || entry.age_seconds > MAX_LIFETIME_SECS {
                    continue;
                }
            } else if entry.dead_seconds >= 300.0 || (entry.harvested && entry.inventory.is_empty())
            {
                // Fully looted/expired carcasses are gone; harvested corpses
                // with loot still in their inventory keep it across restarts.
                continue;
            }
            let entity_id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let position = entry.position;
            let alive = entry.alive;
            let health = if alive {
                entry.health.clamp(0.1, def.max_health.max(0.1))
            } else {
                0.0
            };
            let finite_or_zero = |value: f64| {
                if value.is_finite() {
                    value.clamp(-64.0, 64.0)
                } else {
                    0.0
                }
            };
            let motion = (
                finite_or_zero(entry.motion[0]),
                finite_or_zero(entry.motion[1]),
                finite_or_zero(entry.motion[2]),
            );
            let mut harvest_inv: Vec<Option<proto::ItemStack>> = entry
                .inventory
                .iter()
                .map(|stack| Some(stack.into()))
                .collect();
            if !harvest_inv.is_empty() {
                harvest_inv.resize(harvest_inv.len().max(4), None);
            }
            let mut behavior = entry.behavior.clone();
            if def.has_behavior("activitydriven")
                && behavior.import_offset_x == 0
                && behavior.import_offset_y == 0
                && behavior.import_offset_z == 0
            {
                if let Some(candidates) = official_offsets.get(&entry.code) {
                    if let Some((_, offset)) = candidates.iter().min_by(|(left, _), (right, _)| {
                        let left_distance = (left.x - entry.position.x).powi(2)
                            + (left.y - entry.position.y).powi(2)
                            + (left.z - entry.position.z).powi(2);
                        let right_distance = (right.x - entry.position.x).powi(2)
                            + (right.y - entry.position.y).powi(2)
                            + (right.z - entry.position.z).powi(2);
                        left_distance.total_cmp(&right_distance)
                    }) {
                        behavior.import_offset_x = offset.0;
                        behavior.import_offset_y = offset.1;
                        behavior.import_offset_z = offset.2;
                    }
                }
            }
            let defaults = self.initial_behavior(&def);
            if crate::trading::is_trading_humanoid(&def) && behavior.trader_inventory.is_none() {
                behavior.trader_inventory = defaults.trader_inventory.clone();
            }
            if behavior.trader_inventory.is_some() && behavior.trader_last_refresh_days <= 0.0 {
                behavior.trader_last_refresh_days = defaults.trader_last_refresh_days;
            }
            if crate::outfits::is_dressed_humanoid(&def) && !behavior.outfit_generated {
                behavior.outfit_generated = true;
                behavior.outfit_slots = defaults.outfit_slots.clone();
                behavior.outfit_codes = defaults.outfit_codes.clone();
                behavior.outfit_version = defaults.outfit_version;
            }
            if behavior.spawn_total_hours <= 0.0 {
                behavior.spawn_total_hours = self.total_hours() - entry.age_seconds / 3600.0;
            }
            if behavior.oxygen <= 0.0 && def.has_behavior("breathe") {
                behavior.oxygen = 40_000.0;
            }
            if behavior.multiply_cooldown_days <= 0.0 {
                behavior.multiply_cooldown_days = defaults.multiply_cooldown_days;
            }
            if behavior.last_birth_days == 0.0 {
                behavior.last_birth_days = -9999.0;
            }
            if behavior.remaining_saddle_breaks == 0 {
                behavior.remaining_saddle_breaks = defaults.remaining_saddle_breaks;
            }
            let restored_intent = intent_from_behavior(&behavior);
            let restored_until =
                now + Duration::from_secs_f64(behavior.intent_remaining_seconds.max(0.0));
            let restored_emotion = behavior.emotion_code.clone().map(|code| {
                (
                    code,
                    now + Duration::from_secs_f64(behavior.emotion_seconds.max(0.0)),
                )
            });
            let data: Arc<[u8]> = build_mob_data(
                entity_id,
                &def,
                position,
                motion,
                health,
                alive,
                entry.harvested,
                &harvest_inv,
                &behavior,
                self.total_hours(),
            )
            .into();
            let age = if entry.age_seconds.is_finite() {
                entry.age_seconds.max(0.0)
            } else {
                0.0
            };
            let dead_seconds = if entry.dead_seconds.is_finite() {
                entry.dead_seconds.max(0.0)
            } else {
                0.0
            };
            let spawned = now.checked_sub(Duration::from_secs_f64(age)).unwrap_or(now);
            let death_at = (!alive).then(|| {
                now.checked_sub(Duration::from_secs_f64(dead_seconds))
                    .unwrap_or(now)
            });
            let mob = Arc::new(Mob {
                entity_id,
                def: Arc::clone(&def),
                position: RwLock::new(position),
                motion: RwLock::new(motion),
                data: RwLock::new(data),
                runtime: Mutex::new(MobRuntime {
                    health,
                    alive,
                    intent: restored_intent,
                    intent_until: restored_until,
                    next_ai: now,
                    ai_seconds: 0.0,
                    next_ai_seconds: 0.0,
                    next_attack: now,
                    path: None,
                    next_path: now,
                    turn_deg_per_sec: turn_rate_for(entity_id, &def),
                    vertical_velocity: 0.0,
                    knockback_velocity: (0.0, 0.0),
                    attack_anim_until: now,
                    attack_anim_code: None,
                    attack_anim_speed: 1024,
                    hurt_anim_until: now,
                    last_animation: if alive {
                        Vec::new()
                    } else {
                        vec![animation_entry(&def, "die")]
                    },
                    emotion: restored_emotion,
                    last_attacker: None,
                    hurt_by_player_uids: HashSet::new(),
                    active_task: (behavior.active_task >= 0).then_some((
                        behavior.active_task as usize,
                        def.tasks
                            .get(behavior.active_task as usize)
                            .map(|task| task.priority)
                            .unwrap_or(0.0),
                    )),
                    task_cooldowns: HashMap::new(),
                    death_at,
                    harvested: entry.harvested,
                    harvest_inv,
                    harvest_open: HashSet::new(),
                    spawned,
                    last_despawn_check: now,
                    home: position,
                    last_eat: None,
                    eat_anim_until: None,
                    behavior,
                    next_behavior_check: now,
                    despawn_seconds: 0.0,
                    fall_start_y: None,
                    task_hour_cooldowns: HashMap::new(),
                    last_hurt: now,
                    invulnerable_until: None,
                    laying: None,
                    breath_damage_accum: 0.0,
                    // Check air on the first active tick.
                    breath_accum: 1.0,
                    fire_damage_accum: 0.0,
                    behavior_dirty: false,
                    weight_accum: 0.0,
                    mounted_at: None,
                    activities: ActivityState::default(),
                    ai: None,
                    ai_fresh_spawn: false,
                    despawn_accum: 0.0,
                    npc: Default::default(),
                }),
                controls: std::sync::atomic::AtomicI32::new(-1),
                mount_controls: std::sync::atomic::AtomicI32::new(0),
                pos_tick: std::sync::atomic::AtomicI32::new(2),
            });
            self.mobs.write().expect("mobs lock").insert(entity_id, mob);
            restored += 1;
        }
        if restored > 0 {
            tracing::info!("restored {restored} mob(s)");
        }
    }

    pub fn ids(&self) -> Vec<i64> {
        self.mobs
            .read()
            .expect("mobs lock")
            .keys()
            .copied()
            .collect()
    }

    /// Entity class names represented by this mob catalog.
    pub fn entity_classes(&self) -> std::collections::HashSet<String> {
        self.definitions
            .values()
            .map(|definition| definition.class.clone())
            .collect()
    }

    pub fn natural_count(&self) -> usize {
        self.natural.len()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn spawn(&self, code: &str, position: Position) -> Option<MobSpawn> {
        self.spawn_with_behavior(code, position, None)
    }

    /// Spawn a mob with a prepared behavior state (offspring, growth or an
    /// imported save entry).
    pub fn spawn_with_behavior(
        &self,
        code: &str,
        position: Position,
        prepared: Option<SavedMobBehavior>,
    ) -> Option<MobSpawn> {
        let def = self.definition(code)?;
        let entity_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let position = Position {
            yaw: position.yaw,
            pitch: 0.0,
            ..position
        };
        let motion = (0.0, 0.0, 0.0);
        let mut behavior = prepared.unwrap_or_else(|| self.initial_behavior(&def));
        if crate::outfits::is_dressed_humanoid(&def) && !behavior.outfit_generated {
            let defaults = self.initial_behavior(&def);
            behavior.outfit_generated = true;
            behavior.outfit_slots = defaults.outfit_slots;
            behavior.outfit_codes = defaults.outfit_codes;
            behavior.outfit_version = defaults.outfit_version;
        }
        if behavior.spawn_total_hours <= 0.0 {
            behavior.spawn_total_hours = self.total_hours();
        }
        if behavior.oxygen <= 0.0 && def.has_behavior("breathe") {
            behavior.oxygen = 40_000.0;
        }
        if crate::trading::is_trading_humanoid(&def) && behavior.trader_inventory.is_none() {
            let mut defaults = self.initial_behavior(&def);
            behavior.trader_inventory = defaults.trader_inventory.take();
            if behavior.trader_last_refresh_days <= 0.0 {
                behavior.trader_last_refresh_days = defaults.trader_last_refresh_days;
            }
        }
        let data: Arc<[u8]> = build_mob_data(
            entity_id,
            &def,
            position,
            motion,
            def.health,
            true,
            false,
            &[],
            &behavior,
            self.total_hours(),
        )
        .into();
        let mob = Arc::new(Mob {
            entity_id,
            def: Arc::clone(&def),
            position: RwLock::new(position),
            motion: RwLock::new(motion),
            data: RwLock::new(data.clone()),
            runtime: Mutex::new(MobRuntime {
                health: def.health,
                alive: true,
                intent: Intent::Idle,
                intent_until: Instant::now(),
                next_ai: Instant::now(),
                ai_seconds: 0.0,
                next_ai_seconds: 0.0,
                next_attack: Instant::now(),
                path: None,
                next_path: Instant::now(),
                turn_deg_per_sec: turn_rate_for(entity_id, &def),
                vertical_velocity: 0.0,
                knockback_velocity: (0.0, 0.0),
                attack_anim_until: Instant::now(),
                attack_anim_code: None,
                attack_anim_speed: 1024,
                hurt_anim_until: Instant::now(),
                last_animation: Vec::new(),
                emotion: None,
                last_attacker: None,
                active_task: None,
                hurt_by_player_uids: HashSet::new(),
                task_cooldowns: HashMap::new(),
                death_at: None,
                harvested: false,
                harvest_inv: Vec::new(),
                harvest_open: HashSet::new(),
                spawned: Instant::now(),
                last_despawn_check: Instant::now(),
                home: position,
                last_eat: None,
                eat_anim_until: None,
                behavior,
                next_behavior_check: Instant::now(),
                despawn_seconds: 0.0,
                fall_start_y: None,
                task_hour_cooldowns: HashMap::new(),
                invulnerable_until: None,
                last_hurt: Instant::now()
                    .checked_sub(Duration::from_secs(60))
                    .unwrap_or_else(Instant::now),
                laying: None,
                breath_damage_accum: 0.0,
                // Check air on the first active tick.
                breath_accum: 1.0,
                fire_damage_accum: 0.0,
                behavior_dirty: false,
                weight_accum: 0.0,
                mounted_at: None,
                activities: ActivityState::default(),
                ai: None,
                ai_fresh_spawn: true,
                despawn_accum: 0.0,
                npc: Default::default(),
            }),
            controls: std::sync::atomic::AtomicI32::new(-1),
            mount_controls: std::sync::atomic::AtomicI32::new(0),
            pos_tick: std::sync::atomic::AtomicI32::new(2),
        });
        let frame: Arc<[u8]> = packets::frame(
            &packets::entity_spawn(vec![proto::Entity {
                entity_type: Some(code.to_string()),
                entity_id: Some(entity_id),
                simulation_range: Some(simulation_range(&mob.def)),
                data: Some(data.to_vec()),
            }]),
            self.compress,
        )
        .into();
        self.world
            .broadcast_around(position, 96.0, Arc::clone(&frame), None);
        self.mobs.write().expect("mobs lock").insert(entity_id, mob);
        debug!(
            "spawned mob {code} entity {entity_id} at {:.1}/{:.1}/{:.1}",
            position.x, position.y, position.z
        );
        Some(MobSpawn {
            entity_id,
            position,
        })
    }

    /// `ItemCreature.OnHeldInteractStart`: a creature placed from its item.
    /// Vanilla sets `Attributes.origin = "playerplaced"` and
    /// `WatchedAttributes.noSpawnAnim`, and with `setGuardedEntityAttribute`
    /// makes the placing player the guarded entity.
    pub fn spawn_player_placed(
        &self,
        code: &str,
        position: Position,
        guard: Option<(i64, &str)>,
    ) -> Option<MobSpawn> {
        let def = self.definition(code)?;
        let mut behavior = self.initial_behavior(&def);
        behavior.origin = Some("playerplaced".to_string());
        behavior.no_spawn_anim = true;
        if let Some((entity_id, uid)) = guard {
            behavior.guarded_entity_id = entity_id;
            behavior.guarded_player_uid = Some(uid.to_string());
        }
        self.spawn_with_behavior(code, position, Some(behavior))
    }

    pub fn spawn_group(&self, code: &str, position: Position, count: usize) -> Vec<MobSpawn> {
        let Some(def) = self.definition(code) else {
            return Vec::new();
        };
        // Never hold the RNG lock across spawn(): initial_behavior draws its
        // own random cooldowns and would deadlock here.
        let (positions, herd_id): (Vec<Position>, i64) = {
            let mut rng = self.rng.lock().expect("mob rng lock");
            let herd_id = (next_u64(&mut rng) & 0x7fff_ffff_ffff_ffff).max(1) as i64;
            let positions = (0..count.max(1).min(16))
                .map(|index| {
                    let angle = next_f64(&mut rng) * std::f64::consts::TAU;
                    let radius = if index == 0 {
                        0.0
                    } else {
                        0.8 + next_f64(&mut rng) * 1.8
                    };
                    Position {
                        x: position.x + angle.cos() * radius,
                        y: position.y,
                        z: position.z + angle.sin() * radius,
                        yaw: (next_f64(&mut rng) * std::f64::consts::TAU) as f32,
                        pitch: 0.0,
                    }
                })
                .collect();
            (positions, herd_id)
        };
        positions
            .into_iter()
            .filter_map(|spawn| {
                let mut behavior = self.initial_behavior(&def);
                behavior.herd_id = herd_id;
                self.spawn_with_behavior(&def.code, spawn, Some(behavior))
            })
            .collect()
    }

    /// Claim a dead mob's body. Returns the rolled drops and position exactly
    /// once; subsequent calls return `None`.
    /// Skin a carcass. Vanilla `EntityBehaviorHarvestable.SetHarvested`
    /// generates loot into the corpse's own `harvestableInv`; the player then
    /// opens the corpse dialog to take the stacks. The corpse stays in the
    /// world until its inventory is emptied and closed.
    pub fn harvest(&self, entity_id: i64, ctx: &HarvestContext<'_>) -> Option<(Position, usize)> {
        let mob = {
            self.mobs
                .read()
                .expect("mobs lock")
                .get(&entity_id)
                .cloned()?
        };
        let behavior = {
            let runtime = mob.runtime.lock().expect("mob runtime lock");
            if runtime.alive || runtime.harvested {
                return None;
            }
            runtime.behavior.clone()
        };
        let mut drops: Vec<Option<proto::ItemStack>> = self
            .generate_harvest_drops(&mob.def, &behavior, ctx)
            .into_iter()
            .map(Some)
            .collect();
        if let Some(antler) = mob
            .runtime
            .lock()
            .expect("mob runtime lock")
            .behavior
            .antler
            .clone()
        {
            drops.push(Some((&antler).into()));
        }
        if mob.def.class == "EntityEidolon" {
            let hurt_players = mob
                .runtime
                .lock()
                .expect("mob runtime lock")
                .hurt_by_player_uids
                .len();
            if hurt_players > 1 {
                if let Some(first) = drops.first().cloned() {
                    for _ in 1..hurt_players {
                        drops.push(first.clone());
                    }
                }
            }
        }
        let count = drops.iter().flatten().count();
        let slots = mob
            .def
            .behavior("harvestable")
            .and_then(|config| config.get("quantitySlots"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(4) as usize;
        drops.resize(drops.len().max(slots), None);
        {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            if runtime.alive || runtime.harvested {
                return None;
            }
            runtime.harvested = true;
            runtime.harvest_inv = drops;
        }
        mob.rebuild_data(self.total_hours());
        let position = mob.position();
        let frame: Arc<[u8]> = packets::frame(
            &packets::entity_attributes(mob.entity_id, mob.data().to_vec()),
            self.compress,
        )
        .into();
        self.world.broadcast_around(position, 96.0, frame, None);
        Some((position, count))
    }

    /// Register a viewer and return the carcass inventory snapshot.
    pub fn open_harvest(
        &self,
        entity_id: i64,
        client_id: i32,
    ) -> Option<Vec<Option<proto::ItemStack>>> {
        let mob = {
            self.mobs
                .read()
                .expect("mobs lock")
                .get(&entity_id)
                .cloned()?
        };
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        if runtime.alive || !runtime.harvested {
            return None;
        }
        runtime.harvest_open.insert(client_id);
        Some(runtime.harvest_inv.clone())
    }

    /// Close a viewer. Emptying a carcass and closing it decays the body,
    /// matching vanilla `EntityBehaviorHarvestable.Inv_OnInventoryClosed`.
    pub fn close_harvest(&self, entity_id: i64, client_id: i32) -> Option<DecayedCorpse> {
        let mob = {
            self.mobs
                .read()
                .expect("mobs lock")
                .get(&entity_id)
                .cloned()?
        };
        let remove = {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            runtime.harvest_open.remove(&client_id);
            !runtime.alive && runtime.harvested && runtime.harvest_inv.iter().all(Option::is_none)
        };
        if !remove {
            return None;
        }
        let removed = self.mobs.write().expect("mobs lock").remove(&entity_id)?;
        Some(DecayedCorpse {
            position: removed.position(),
            decay_box: (
                removed.def.hitbox_x,
                if removed.def.dead_hitbox_y > 0.0 {
                    removed.def.dead_hitbox_y
                } else {
                    removed.def.hitbox_y
                },
            ),
            decayed_block: removed.def.decayed_block(),
        })
    }

    pub fn has_harvest_open(&self, entity_id: i64, client_id: i32) -> bool {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .is_some_and(|mob| {
                mob.runtime
                    .lock()
                    .expect("mob runtime lock")
                    .harvest_open
                    .contains(&client_id)
            })
    }

    pub fn harvest_openers(&self, entity_id: i64) -> Vec<i32> {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .map(|mob| {
                mob.runtime
                    .lock()
                    .expect("mob runtime lock")
                    .harvest_open
                    .iter()
                    .copied()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn harvest_slot(&self, entity_id: i64, slot: usize) -> Option<Option<proto::ItemStack>> {
        let mob = {
            self.mobs
                .read()
                .expect("mobs lock")
                .get(&entity_id)
                .cloned()?
        };
        let runtime = mob.runtime.lock().expect("mob runtime lock");
        runtime.harvest_inv.get(slot).cloned()
    }

    pub fn set_harvest_slot(
        &self,
        entity_id: i64,
        slot: usize,
        stack: Option<proto::ItemStack>,
    ) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            let Some(current) = runtime.harvest_inv.get_mut(slot) else {
                return false;
            };
            *current = stack;
        }
        // `harvestableInv` is part of the watched-attribute tree. Keep the
        // cached entity data in sync so a later spawn/attribute packet cannot
        // resurrect loot that was already taken from the corpse.
        mob.rebuild_data(self.total_hours());
        true
    }

    pub fn harvest_inventory(&self, entity_id: i64) -> Option<Vec<Option<proto::ItemStack>>> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)?
            .clone();
        let runtime = mob.runtime.lock().expect("mob runtime lock");
        (!runtime.alive && runtime.harvested).then(|| runtime.harvest_inv.clone())
    }

    pub fn remove(&self, entity_id: i64) -> Option<Position> {
        let mob = self.mobs.write().expect("mobs lock").remove(&entity_id)?;
        Some(mob.position())
    }

    pub fn position(&self, entity_id: i64) -> Option<Position> {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .map(|mob| mob.position())
    }

    pub fn daylight_strength(&self, x: f64, z: f64) -> f32 {
        self.vanilla.daylight_strength(x, z)
    }

    /// Heal a living mob without exceeding its definition maximum.
    /// `Entity.Notify("starttask"/"stoptask", id)`, queued for the next AI tick.
    /// `EntityAnimalBot` (or `EntityPlayerBot`) loaded with this id.
    pub fn is_npc(&self, entity_id: i64) -> bool {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .is_some_and(|mob| crate::npc::is_bot_class(&mob.def.class))
    }

    /// `NpcControl.Event_OnPlayerInteractEntity`.
    pub fn select_npc(&self, player_uid: &str, entity_id: i64) {
        self.npc_selection
            .lock()
            .expect("npc selection lock")
            .insert(player_uid.to_string(), entity_id);
    }

    pub fn selected_npc(&self, player_uid: &str) -> Option<i64> {
        self.npc_selection
            .lock()
            .expect("npc selection lock")
            .get(player_uid)
            .copied()
    }

    /// Every loaded `EntityAnimalBot`.
    pub fn npc_ids(&self) -> Vec<i64> {
        self.mobs
            .read()
            .expect("mobs lock")
            .iter()
            .filter(|(_, mob)| crate::npc::is_bot_class(&mob.def.class))
            .map(|(id, _)| *id)
            .collect()
    }

    /// Runs `f` on a loaded bot's command list/queue. The watched attributes
    /// are resent afterwards.
    pub fn with_npc<R>(
        &self,
        entity_id: i64,
        f: impl FnOnce(&mut SavedMobBehavior, &mut crate::npc::NpcRuntime) -> R,
    ) -> Option<R> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        if !crate::npc::is_bot_class(&mob.def.class) {
            return None;
        }
        let mut guard = mob.runtime.lock().expect("mob runtime lock");
        let runtime = &mut *guard;
        let result = f(&mut runtime.behavior, &mut runtime.npc);
        runtime.behavior_dirty = true;
        Some(result)
    }

    /// Whether a mob has `extraskinnable`.
    pub fn is_skinnable(&self, entity_id: i64) -> bool {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .is_some_and(|mob| mob.def.has_behavior("extraskinnable"))
    }

    /// `EntityPlayerBot.OnInteract`: a sneaking creative player empties the
    /// bot's hands, or its whole gear inventory when the hands are empty.
    pub fn playerbot_creative_clear(&self, entity_id: i64) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if mob.def.class != "EntityPlayerBot" {
            return false;
        }
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        let gear = &mut runtime.behavior.wearables;
        let hands = [crate::npc::GEAR_RIGHT_HAND, crate::npc::GEAR_LEFT_HAND];
        if hands
            .iter()
            .any(|&i| gear.get(i).is_some_and(|s| s.is_some()))
        {
            for i in hands {
                if let Some(slot) = gear.get_mut(i) {
                    *slot = None;
                }
            }
        } else {
            // `DiscardAll` empties the slots without dropping anything.
            for slot in gear.iter_mut() {
                *slot = None;
            }
        }
        runtime.behavior_dirty = true;
        true
    }

    pub fn notify_task(&self, entity_id: i64, start: bool, id: &str) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        let Some(ai) = runtime.ai.as_mut() else {
            return false;
        };
        ai.pending_task_notify.push((start, id.to_string()));
        true
    }

    pub fn heal(&self, entity_id: i64, amount: f32) -> bool {
        if amount <= 0.0 {
            return false;
        }
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        if !runtime.alive || runtime.health >= mob.def.max_health {
            return false;
        }
        runtime.health = (runtime.health + amount).min(mob.def.max_health);
        runtime.behavior_dirty = true;
        true
    }

    /// Vanilla `EntityBlockFalling.OnFallToGround` impact cuboid. Every mob
    /// whose feet are inside the block is damaged.
    pub fn damage_in_cuboid(&self, pos: (i32, i32, i32), damage: f32) -> usize {
        if damage <= 0.0 {
            return 0;
        }
        let mobs: Vec<Arc<Mob>> = self
            .mobs
            .read()
            .expect("mobs lock")
            .values()
            .cloned()
            .collect();
        let mut hit = 0;
        for mob in mobs {
            let p = mob.position();
            if p.x >= f64::from(pos.0)
                && p.x < f64::from(pos.0 + 1)
                && p.y >= f64::from(pos.1)
                && p.y < f64::from(pos.1 + 1)
                && p.z >= f64::from(pos.2)
                && p.z < f64::from(pos.2 + 1)
            {
                self.apply_damage_raw(&mob, damage, None);
                hit += 1;
            }
        }
        hit
    }

    /// Find the living mob whose collision box is closest to a point, within
    /// `radius`. Used to recover an attack target when the client's selection
    /// packet omits the entity id.
    pub fn nearest_to(&self, point: (f64, f64, f64), radius: f64) -> Option<i64> {
        let radius_sq = radius * radius;
        self.mobs
            .read()
            .expect("mobs lock")
            .values()
            .filter(|mob| mob.is_alive())
            .filter_map(|mob| {
                let p = mob.position();
                let half_x = mob.def.hitbox_x.max(0.3) / 2.0;
                let half_z = half_x;
                let height = mob.def.hitbox_y.max(0.5);
                let dx = ((p.x - point.0).abs() - half_x).max(0.0);
                let dz = ((p.z - point.2).abs() - half_z).max(0.0);
                let dy = if point.1 < p.y {
                    p.y - point.1
                } else if point.1 > p.y + height {
                    point.1 - (p.y + height)
                } else {
                    0.0
                };
                let distance_sq = dx * dx + dy * dy + dz * dz;
                (distance_sq <= radius_sq).then_some((mob.entity_id, distance_sq))
            })
            .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(entity_id, _)| entity_id)
    }

    /// First living mob intersecting a projectile segment. Returns the mob
    /// id, its position and the segment parameter (`0..=1`).
    /// Alive mobs within `radius` of `center` with their collision box
    /// size `(length, height)`, for projectile hit tests.
    pub fn projectile_targets(
        &self,
        center: (f64, f64, f64),
        radius: f64,
    ) -> Vec<(i64, crate::world::Position, f64, f64)> {
        let radius_sq = radius * radius;
        self.mobs
            .read()
            .expect("mobs lock")
            .values()
            .filter(|mob| mob.is_alive())
            .filter_map(|mob| {
                let p = mob.position();
                let dx = p.x - center.0;
                let dy = p.y - center.1;
                let dz = p.z - center.2;
                (dx * dx + dy * dy + dz * dz <= radius_sq).then(|| {
                    (
                        mob.entity_id,
                        p,
                        mob.def.hitbox_x.max(0.3),
                        mob.def.hitbox_y.max(0.5),
                    )
                })
            })
            .collect()
    }

    /// Find the dead mob whose body is closest to a point, within `radius`.
    pub fn nearest_dead_to(&self, point: (f64, f64, f64), radius: f64) -> Option<i64> {
        let radius_sq = radius * radius;
        self.mobs
            .read()
            .expect("mobs lock")
            .values()
            .filter(|mob| !mob.is_alive())
            .filter_map(|mob| {
                let p = mob.position();
                let half_x = mob.def.hitbox_x.max(0.3) / 2.0;
                let height = mob.def.hitbox_y.max(0.5);
                let dx = ((p.x - point.0).abs() - half_x).max(0.0);
                let dz = ((p.z - point.2).abs() - half_x).max(0.0);
                let dy = if point.1 < p.y {
                    p.y - point.1
                } else if point.1 > p.y + height {
                    point.1 - (p.y + height)
                } else {
                    0.0
                };
                let distance_sq = dx * dx + dy * dy + dz * dz;
                (distance_sq <= radius_sq).then_some((mob.entity_id, distance_sq))
            })
            .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(entity_id, _)| entity_id)
    }

    pub fn harvest_duration(&self, entity_id: i64) -> Option<f32> {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .map(|mob| mob.def.harvest_duration.max(0.0))
    }

    pub fn owner_uid(&self, entity_id: i64) -> Option<String> {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .and_then(|mob| {
                mob.runtime
                    .lock()
                    .expect("mob runtime lock")
                    .behavior
                    .owner_uid
                    .clone()
            })
    }

    pub fn name(&self, entity_id: i64) -> Option<String> {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .and_then(|mob| {
                mob.runtime
                    .lock()
                    .expect("mob runtime lock")
                    .behavior
                    .name
                    .clone()
            })
    }

    pub fn code(&self, entity_id: i64) -> Option<String> {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .map(|mob| mob.def.code.clone())
    }

    /// Animation packets for all nearby mobs, used when a player joins so a
    /// mob that is already walking or dead does not appear frozen until its
    /// next animation transition.
    pub fn nearby_animation_frames(&self, position: Position, radius: f64) -> Vec<Arc<[u8]>> {
        let radius_sq = radius * radius;
        let mobs: Vec<Arc<Mob>> = self
            .mobs
            .read()
            .expect("mobs lock")
            .values()
            .cloned()
            .collect();
        let mut frames = Vec::new();
        for mob in mobs {
            let p = mob.position();
            let dx = p.x - position.x;
            let dy = p.y - position.y;
            let dz = p.z - position.z;
            if dx * dx + dy * dy + dz * dz > radius_sq {
                continue;
            }
            let codes = mob
                .runtime
                .lock()
                .expect("mob runtime lock")
                .last_animation
                .clone();
            if codes.is_empty() {
                continue;
            }
            let payload = animation_payload(mob.entity_id, &codes);
            let packet = packets::custom_packet(1, 0, payload);
            frames.push(packets::frame(&packet, self.compress).into());
        }
        frames
    }

    /// One batched spawn packet for every mob within `radius` of a joining
    /// player. EntitySpawn updates an already-known entity by id, so this is
    /// also safe for reconnects.
    pub fn nearby_spawn_frame(&self, position: Position, radius: f64) -> Option<Arc<[u8]>> {
        let radius_sq = radius * radius;
        let entities: Vec<proto::Entity> = self
            .mobs
            .read()
            .expect("mobs lock")
            .values()
            .filter_map(|mob| {
                let p = mob.position();
                let dx = p.x - position.x;
                let dy = p.y - position.y;
                let dz = p.z - position.z;
                (dx * dx + dy * dy + dz * dz <= radius_sq).then(|| proto::Entity {
                    entity_type: Some(mob.def.code.clone()),
                    entity_id: Some(mob.entity_id),
                    simulation_range: Some(simulation_range(&mob.def)),
                    data: Some(mob.data().to_vec()),
                })
            })
            .collect();
        if entities.is_empty() {
            return None;
        }
        Some(packets::frame(&packets::entity_spawn(entities), self.compress).into())
    }

    pub fn network_snapshots(&self) -> Vec<crate::positions::EntitySnapshot> {
        self.mobs
            .read()
            .expect("mobs lock")
            .values()
            .map(|mob| crate::positions::EntitySnapshot {
                entity_id: mob.entity_id,
                position: mob.position(),
                range: crate::positions::TRACKING_RANGE,
                kind: crate::positions::EntityKind::Mob,
                spawn_already_broadcast: false,
            })
            .collect()
    }

    pub fn spawn_frame(&self, entity_id: i64) -> Option<Arc<[u8]>> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        let entity = proto::Entity {
            entity_type: Some(mob.def.code.clone()),
            entity_id: Some(mob.entity_id),
            simulation_range: Some(simulation_range(&mob.def)),
            data: Some(mob.data().to_vec()),
        };
        Some(packets::frame(&packets::entity_spawn(vec![entity]), self.compress).into())
    }

    /// Serialized `AnimationPacket` for one mob, if it has active animations.
    pub fn animation_payload(&self, entity_id: i64) -> Option<Vec<u8>> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        let codes = mob
            .runtime
            .lock()
            .expect("mob runtime lock")
            .last_animation
            .clone();
        (!codes.is_empty()).then(|| animation_payload(mob.entity_id, &codes))
    }

    pub fn position_payload(&self, entity_id: i64) -> Option<Arc<[u8]>> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        // `GetIntAndIncrement("tick")`.
        let tick = mob.pos_tick.fetch_add(1, Ordering::Relaxed);
        let position = mob.position();
        let motion = mob.motion();
        const SCALE: f64 = 16_384.0;
        let extra = packets::PositionExtra {
            body_yaw: (position.yaw * 1024.0) as i32,
            head_yaw: (position.yaw * 1024.0) as i32,
            head_pitch: (position.pitch * 1024.0) as i32,
            motion_x: (motion.0 * SCALE) as i64,
            motion_y: (motion.1 * SCALE) as i64,
            motion_z: (motion.2 * SCALE) as i64,
            mount_controls: mob.mount_controls.load(Ordering::Relaxed),
            ..Default::default()
        };
        let vanilla_controls = mob.controls.load(Ordering::Relaxed);
        let controls = if vanilla_controls >= 0 {
            vanilla_controls
        } else {
            i32::from(motion.0 * motion.0 + motion.2 * motion.2 > 0.0001)
        };
        let payload = packets::position_entry_payload(
            entity_id,
            (position.x * SCALE) as i64,
            (position.y * SCALE) as i64,
            (position.z * SCALE) as i64,
            (position.yaw * 1024.0) as i32,
            (position.pitch * 1024.0) as i32,
            tick,
            controls,
            &extra,
        );
        Some(payload.into())
    }

    pub fn damage_from_player(
        &self,
        entity_id: i64,
        attacker: &crate::world::PlayerHandle,
        damage: f32,
    ) -> bool {
        let now = Instant::now();
        {
            let mut cooldowns = self
                .player_attack_cooldowns
                .lock()
                .expect("mob attack cooldown lock");
            if cooldowns.len() > 16_384 {
                cooldowns.retain(|_, at| now.duration_since(*at) < Duration::from_secs(2));
            }
            if let Some(at) = cooldowns.get(&(attacker.client_id, entity_id)) {
                if now.duration_since(*at) < Duration::from_millis(250) {
                    return false;
                }
            }
            cooldowns.insert((attacker.client_id, entity_id), now);
        }
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        // `EntityFish.OnInteract`: an attacked swimming fish bolts away
        // (`TryFleeAway`) instead of taking damage.
        if mob.def.class == "EntityFish" {
            let mut rt = mob.runtime.lock().expect("mob runtime lock");
            if let Some(ai) = rt.ai.as_mut() {
                if ai.body.phys.swimming {
                    ai.pending_flee_away = true;
                    return true;
                }
            }
        }
        if mob
            .runtime
            .lock()
            .expect("mob runtime lock")
            .invulnerable_until
            .is_some_and(|until| Instant::now() < until)
            && damage > 0.0
        {
            return false;
        }
        let target = TargetRef::Player(attacker.client_id);
        self.apply_damage(&mob, damage, target);
        true
    }

    /// A projectile hit (`EntityProjectileBase.DealDamage`,
    /// `EntityThrownStone`/`EntityThrownItem`): the damage source is the
    /// projectile, the cause is its shooter (`attacker_client` for players,
    /// `owner_entity` for creatures).
    pub fn damage_from_projectile(
        &self,
        entity_id: i64,
        attacker_client: i32,
        owner_entity: i64,
        hit: EntityHit,
    ) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let attacker_player = (attacker_client > 0)
            .then(|| self.world.player(attacker_client))
            .flatten();
        let attacker = match &attacker_player {
            Some(player) => Some(TargetRef::Player(player.client_id)),
            None if owner_entity != 0 && self.position(owner_entity).is_some() => {
                Some(TargetRef::Mob(owner_entity))
            }
            None => None,
        };
        {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            if !runtime.alive {
                return false;
            }
            // `ReceiveDamage`: `IsActivityRunning("invulnerable")`.
            if !hit.ignore_inv_frames
                && runtime
                    .invulnerable_until
                    .is_some_and(|until| Instant::now() < until)
            {
                return false;
            }
            if let Some(ai) = runtime.ai.as_mut() {
                let kind = if attacker_player.is_some() {
                    crate::ai::task::DamageSourceKind::Player
                } else {
                    crate::ai::task::DamageSourceKind::Entity
                };
                let mut source = crate::ai::task::DamageSource::new(kind, hit.damage_type);
                source.cause_entity = attacker_player
                    .as_ref()
                    .map(|p| p.entity_id)
                    .or((owner_entity != 0).then_some(owner_entity));
                source.damage_tier = hit.damage_tier;
                source.knockback_strength = hit.knockback_strength;
                source.y_dir_knockback_div = hit.y_dir_knockback_div;
                source.ignore_inv_frames = hit.ignore_inv_frames;
                source.source_pos = hit
                    .source_pos
                    .map(|p| crate::ai::geom::Vec3d::new(p.x, p.y, p.z));
                ai.pending_hurts.push((source, hit.damage));
            }
        }
        self.apply_damage_hit(
            &mob,
            hit.damage,
            attacker,
            hit.source_pos,
            hit.knockback_strength,
            hit.y_dir_knockback_div,
            hit.thrown_boulder,
        );
        true
    }

    fn play_entity_sound(&self, mob: &Arc<Mob>, kind: &str) {
        let sound = match kind {
            "hurt" => mob.def.sounds.hurt.as_ref(),
            "death" => mob.def.sounds.death.as_ref(),
            "idle" => mob.def.sounds.idle.as_ref(),
            "attack" => mob.def.sounds.attack.as_ref(),
            _ => None,
        };
        let Some(sound) = sound else {
            return;
        };
        let position = mob.position();
        let mut rng = self.rng.lock().expect("mob rng lock");
        let pitch = sound.pitch_avg + (next_f64(&mut rng) as f32 * 2.0 - 1.0) * sound.pitch_var;
        let volume = sound.volume_avg + (next_f64(&mut rng) as f32 * 2.0 - 1.0) * sound.volume_var;
        drop(rng);
        let packet = packets::sound(
            &sound.path,
            position.x,
            position.y + mob.def.hitbox_y * 0.5,
            position.z,
            pitch.max(0.05),
            sound.range.max(1.0),
            volume.max(0.0),
            0,
        );
        let frame = packets::frame(&packet, self.compress);
        self.world.broadcast_around(
            position,
            f64::from(sound.range.max(1.0)),
            frame.into(),
            None,
        );
    }

    /// `ScreenshakeToClientModSystem.ShakeScreen`: every playing client gets
    /// `min(1, (range - dist) / dist) * strength` when that exceeds 0.05.
    fn shake_screen(&self, pos: crate::ai::geom::Vec3d, strength: f32, range: f32) {
        for player in self.world.players() {
            if !player.ready.load(Ordering::Acquire) {
                continue;
            }
            let at = player.position();
            let (dx, dy, dz) = (at.x - pos.x, at.y - pos.y, at.z - pos.z);
            let dist = (dx * dx + dy * dy + dz * dz).sqrt() as f32;
            let Some(str) = packets::screenshake_strength(dist, strength, range) else {
                continue;
            };
            let frame = packets::frame(&packets::screenshake(str), self.compress);
            player
                .outbound
                .push(crate::outbound::Outbound::Frame(frame.into()));
        }
    }

    /// `ModSystemDevastationEffects.DevaLocationPresent/Past` for the erel's
    /// dimension; worlds without a devastation story location fall back to
    /// the erel's spawn point.
    fn erel_tower(&self, position: Position, home: Position) -> Position {
        let dimension = crate::dimensions::dimension_of_y(position.y);
        match self.world.deva_location(dimension) {
            Some((x, y, z)) => Position {
                x,
                y,
                z,
                yaw: 0.0,
                pitch: 0.0,
            },
            None => home,
        }
    }

    /// `EntityErel.ChangeDimension` side effects followed by
    /// `Timeswitch.ChangeEntityDimensionOnClient`.
    fn erel_change_dimension(&self, entity_id: i64, from: crate::ai::geom::Vec3d, dimension: i32) {
        let old = crate::dimensions::dimension_of_y(from.y);
        if old != dimension {
            // `spawnTeleportParticles(Pos)`: `Pos.Y` is dimension-less, the
            // second burst is shifted into the old dimension.
            let local = crate::dimensions::local_y(from.y);
            for y in [
                local,
                local + old as f64 * crate::dimensions::DIMENSION_HEIGHT,
            ] {
                let at = Position {
                    x: from.x,
                    y,
                    z: from.z,
                    yaw: 0.0,
                    pitch: 0.0,
                };
                let data = crate::timeswitch::teleport_particles(
                    from.x,
                    y,
                    from.z,
                    crate::timeswitch::EREL_TELEPORT_PARTICLES,
                );
                let frame =
                    packets::frame(&packets::spawn_particles("simple", data), self.compress);
                self.world.broadcast_around(at, 128.0, frame.into(), None);
                let sound = packets::sound(
                    "sounds/effect/timeswitch",
                    from.x,
                    y,
                    from.z,
                    1.0,
                    128.0,
                    1.0,
                    0,
                );
                let frame = packets::frame(&sound, self.compress);
                self.world.broadcast_around(at, 128.0, frame.into(), None);
            }
        }
        let packet = packets::custom_packet(
            crate::timeswitch::CHANNEL_ID,
            1,
            crate::timeswitch::encode_dimension_switch(entity_id, dimension),
        );
        self.world.broadcast(&packet, None);
    }

    fn play_sound_path(&self, path: &str, position: Position, range: f32) {
        let path = if path.starts_with("sounds/") {
            path.to_string()
        } else {
            format!("sounds/{path}")
        };
        let packet = packets::sound(
            &path,
            position.x,
            position.y + 0.5,
            position.z,
            1.0,
            range.max(1.0),
            1.0,
            0,
        );
        let frame = packets::frame(&packet, self.compress);
        self.world
            .broadcast_around(position, f64::from(range.max(1.0)), frame.into(), None);
    }

    /// Vanilla `EntityEidolon.nearbyPlayerCount`: playing survival players
    /// within 7 blocks on both horizontal axes.
    fn nearby_survival_players(&self, pos: Position) -> usize {
        self.world
            .players()
            .into_iter()
            .filter(|player| {
                player.game_mode() == 1 && {
                    let other = player.position();
                    (other.x - pos.x).abs() <= 7.0 && (other.z - pos.z).abs() <= 7.0
                }
            })
            .count()
    }

    /// `EntityErel.OnGameTick` boss state: annoyed/flyleave activation, tower
    /// attack gating and the health-bar visibility toggle.
    fn update_erel_boss_state(&self, mob: &Arc<Mob>, runtime: &mut MobRuntime) {
        if mob.def.class == "EntityEidolon" {
            if runtime.behavior.eidolon_awake {
                return;
            }
            let position = mob.position();
            let near = self.world.players().iter().any(|player| {
                if !player.is_ready()
                    || player.game_mode() != 1
                    || !player.alive.load(Ordering::Acquire)
                {
                    return false;
                }
                let other = player.position();
                let dx = other.x - position.x;
                let dy = other.y - position.y;
                let dz = other.z - position.z;
                dx * dx + dy * dy + dz * dz <= 12.0 * 12.0
            });
            if near {
                runtime.behavior.eidolon_awake = true;
                runtime.behavior_dirty = true;
                if let Some(ai) = runtime.ai.as_mut() {
                    ai.pending_eidolon_wake = true;
                }
                self.play_sound_path("sounds/creature/eidolon/awaken", position, 32.0);
            }
            return;
        }
        if mob.def.class != "EntityErel" {
            return;
        }
        let position = mob.position();
        let max_health = mob.def.max_health.max(1.0);
        let total_days = self.total_days();
        let mut changed = false;
        let mut just_annoyed = false;
        if !runtime.behavior.annoyed {
            if runtime.health / max_health < 0.02 {
                runtime.behavior.annoyed = true;
                runtime.behavior.last_annoyed_days = total_days;
                changed = true;
                just_annoyed = true;
                self.play_sound_path("sounds/creature/erel/annoyed", position, 1024.0);
                crate::devastation::set_erel_annoyed(&self.world, true);
            }
        } else if total_days - runtime.behavior.last_annoyed_days > 14.0 {
            runtime.behavior.annoyed = false;
            runtime.health = max_health;
            changed = true;
            crate::devastation::set_erel_annoyed(&self.world, false);
        }
        let Some(ai) = runtime.ai.as_mut() else {
            if changed {
                runtime.behavior_dirty = true;
            }
            return;
        };
        ai.tasks
            .set_task_allow_execute("flyleave", runtime.behavior.annoyed);
        if just_annoyed {
            if let Some(meta) = ai.body.ty.animation("defeat").cloned() {
                ai.body.anims.start(&meta);
            }
        }
        let home = runtime.home;
        let dx = position.x - home.x;
        let dz = position.z - home.z;
        let at_boss_fight_area = dx * dx + dz * dz < 4900.0;
        if at_boss_fight_area != runtime.behavior.erel_at_boss_area {
            let codes = ["flyswoopattack", "flydiveattack", "firefeathersattack"];
            if let Some(base) = ai.erel_base_cooldowns {
                for (code, (min, max)) in codes.iter().zip(base) {
                    // Entering the arena halves every attack cooldown.
                    let factor = if at_boss_fight_area { 2 } else { 1 };
                    ai.tasks
                        .set_task_cooldowns(code, min / factor, max / factor);
                }
            }
            runtime.behavior.erel_at_boss_area = at_boss_fight_area;
            changed = true;
        }
        ai.tasks
            .set_task_enabled("flydiveattack", at_boss_fight_area);
        ai.tasks
            .set_task_enabled("firefeathersattack", at_boss_fight_area);
        // `distanceToTower()`: `Pos.DistanceTo(loc)` (internal Y) against the
        // present or past devastation location for the erel's dimension.
        let tower = self.erel_tower(position, home);
        let distance_sq = (position.x - tower.x).powi(2)
            + (position.y - tower.y).powi(2)
            + (position.z - tower.z).powi(2);
        if distance_sq > 600.0 * 600.0 {
            for code in [
                "flyswoopattack",
                "flydiveattack",
                "firefeathersattack",
                "flycircletarget",
            ] {
                ai.pending_stop_codes.push(code.to_string());
            }
        }
        // `Pos.InternalY > loc.Y + 70`.
        let show_healthbar = position.y > tower.y + 70.0;
        if show_healthbar != runtime.behavior.show_healthbar {
            runtime.behavior.show_healthbar = show_healthbar;
            changed = true;
        }
        if changed {
            runtime.behavior_dirty = true;
        }
    }

    fn apply_damage(&self, mob: &Arc<Mob>, damage: f32, attacker: TargetRef) {
        {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            if runtime.alive && runtime.ai.is_some() {
                match attacker {
                    TargetRef::Player(client) => {
                        if mob.def.class == "EntityEidolon" {
                            if let Some(player) = self.world.player(client) {
                                runtime.hurt_by_player_uids.insert(player.uid.clone());
                            }
                        }
                        self.vanilla_note_player_hurt(mob, &mut runtime, client, damage)
                    }
                    TargetRef::Mob(id) => {
                        let mut source = crate::ai::task::DamageSource::new(
                            crate::ai::task::DamageSourceKind::Entity,
                            "BluntAttack",
                        );
                        source.cause_entity = Some(id);
                        source.source_entity = Some(id);
                        source.source_pos = self
                            .position(id)
                            .map(|p| crate::ai::geom::Vec3d::new(p.x, p.y, p.z));
                        if let Some(ai) = runtime.ai.as_mut() {
                            ai.pending_hurts.push((source, damage));
                        }
                    }
                }
            }
        }
        self.apply_damage_raw(mob, damage, Some(attacker));
    }

    fn apply_damage_raw(&self, mob: &Arc<Mob>, damage: f32, attacker: Option<TargetRef>) {
        let source_pos = match attacker {
            Some(TargetRef::Player(client)) => self.world.player(client).map(|p| p.position()),
            Some(TargetRef::Mob(id)) => self.position(id),
            None => None,
        };
        self.apply_damage_hit(mob, damage, attacker, source_pos, 1.0, 1.0, false);
    }

    /// `Entity.ReceiveDamage` for a mob: health, `onHurt`/`onHurtCounter`
    /// (client red flash), the 500 ms `invulnerable` activity and the
    /// `kbdir`/`onHurtDir` knockback attributes.
    fn apply_damage_hit(
        &self,
        mob: &Arc<Mob>,
        damage: f32,
        attacker: Option<TargetRef>,
        source_pos: Option<Position>,
        mut knockback_strength: f32,
        y_dir_knockback_div: f32,
        hit_thrown_boulder: bool,
    ) {
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        if !runtime.alive {
            return;
        }
        if mob.def.class == "EntityEidolon"
            && runtime
                .ai
                .as_ref()
                .is_some_and(|ai| ai.tasks.is_task_id_active("inactive"))
        {
            // `EntityEidolon.ReceiveDamage`: dormant eidolons ignore all
            // damage except Heal.
            return;
        }
        let mut damage = damage.max(0.0);
        if mob.def.class == "EntityEidolon" {
            if hit_thrown_boulder {
                return;
            }
            let nearby = self.nearby_survival_players(mob.position());
            let divisor = 1.0 + (((nearby.saturating_sub(1)) / 2) as f32).sqrt();
            damage /= divisor;
            knockback_strength = 0.0;
        } else if mob.def.class == "EntityErel" {
            // `EntityErel.ReceiveDamage`: half damage outside the tower,
            // nearby survival players divide the hit and the last health
            // point is protected (the erel is only killable through its
            // scripted story fight).
            let position = mob.position();
            let tower = self.erel_tower(position, runtime.home);
            let dist_sq = (position.x - tower.x).powi(2)
                + (position.y - tower.y).powi(2)
                + (position.z - tower.z).powi(2);
            if dist_sq > 100.0 * 100.0 {
                damage /= 2.0;
            }
            let nearby = self.nearby_survival_players(position);
            let divisor = 1.0 + (((nearby.saturating_sub(1)) / 4) as f32).sqrt();
            damage /= divisor;
            if runtime.health - damage < 0.0 {
                damage = (runtime.health - 1.0).max(0.0);
            }
        }
        if runtime.behavior.health_state == 0 {
            if let Some(config) = mob.def.behavior("mortallywoundable") {
                let when_below = behavior_number(config, "whenBelowHealth").unwrap_or(5.0) as f32;
                if runtime.health - damage <= 0.0 {
                    damage = (runtime.health - when_below).max(0.0);
                    runtime.behavior.health_state = 2;
                    runtime.behavior.mortally_wounded_hours = self.total_hours();
                }
            }
        }
        runtime.health -= damage;
        if attacker.is_some() {
            runtime.last_attacker = attacker;
        }
        let now = Instant::now();
        if damage > 0.0 {
            runtime.behavior.hurt_counter = runtime.behavior.hurt_counter.wrapping_add(1);
            runtime.behavior.on_hurt = damage;
            if damage > 0.05 {
                runtime.invulnerable_until = Some(now + Duration::from_millis(500));
            }
            if let Some(src) = source_pos {
                let p = mob.position();
                let (kb, dir) = vanilla_knockback(
                    (p.x, p.y, p.z),
                    (src.x, src.y, src.z),
                    knockback_strength,
                    y_dir_knockback_div,
                    knockback_resistance(&mob.def),
                );
                runtime.behavior.kb_dir = kb;
                runtime.behavior.on_hurt_dir = dir;
                if runtime.ai.is_none() {
                    // `PModuleKnockback`: `Motion += kbdir` (blocks per
                    // 1/60 s frame) for the legacy movement step.
                    runtime.knockback_velocity.0 += kb[0] * 60.0;
                    runtime.knockback_velocity.1 += kb[2] * 60.0;
                    runtime.vertical_velocity += kb[1] * 60.0;
                }
            } else {
                runtime.behavior.kb_dir = [0.0; 3];
                runtime.behavior.on_hurt_dir = -999.0;
            }
        }
        runtime.last_hurt = now;
        let vanilla_ai = runtime.ai.is_some();
        let emotion = if vanilla_ai || attacker.is_none() {
            None
        } else {
            choose_emotion(
                &mob.def,
                &runtime,
                &mut self.rng.lock().expect("mob rng lock"),
            )
        };
        if let (Some(rule), Some(attacker)) = (emotion, attacker) {
            runtime.emotion = Some((
                rule.code.clone(),
                now + Duration::from_millis(rule.duration.max(1000) as u64),
            ));
            match rule.code.as_str() {
                "aggressiveondamage" => runtime.intent = Intent::Seek(attacker),
                "fleeondamage" => runtime.intent = Intent::Flee(attacker),
                _ => {}
            }
            runtime.active_task = None;
            runtime.intent_until = now;
            runtime.next_ai = now;
            runtime.next_ai_seconds = runtime.ai_seconds;
        }
        if runtime.health <= 0.0 {
            runtime.health = 0.0;
            runtime.alive = false;
            runtime.death_at = Some(now);
            runtime.behavior.dead_total_hours = self.total_hours();
            match attacker {
                // EnumDamageSource.Player / Entity, EnumDamageType.BluntAttack.
                Some(TargetRef::Player(_)) => self.record_death(&mut runtime, 1, 2, attacker),
                Some(TargetRef::Mob(_)) => self.record_death(&mut runtime, 8, 2, attacker),
                None => {}
            }
            if let Some(config) = mob.def.behavior("reviveondeath") {
                let min = behavior_number(config, "minHours").unwrap_or(24.0);
                let max = behavior_number(config, "maxHours").unwrap_or(72.0).max(min);
                let hours = self.total_hours();
                runtime.behavior.revive_total_hours = hours + min + self.rng_unit() * (max - min);
            }
            runtime.intent = Intent::Idle;
            runtime.active_task = None;
            runtime.path = None;
        } else if damage > 1.0 {
            // EntityBehaviorHealth starts the hurt animation for damage > 1.
            runtime.hurt_anim_until = now + Duration::from_millis(500);
        }
        let died = !runtime.alive;
        drop(runtime);
        mob.rebuild_data(self.total_hours());
        let frame: Arc<[u8]> = packets::frame(
            &packets::entity_attributes(mob.entity_id, mob.data().to_vec()),
            self.compress,
        )
        .into();
        self.world
            .broadcast_around(mob.position(), 96.0, frame, None);
        if died {
            self.play_entity_sound(mob, "death");
        } else {
            self.play_entity_sound(mob, "hurt");
        }
    }

    pub fn entity_debug_mode(&self) -> bool {
        self.entity_debug_mode
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_entity_debug_mode(&self, on: bool) {
        self.entity_debug_mode
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// `Entity.DebugAttributes` of every live mob while `EntityDebugMode`
    /// is on: `EntityAgent.UpdateDebugAttributes` ("Herd Id"),
    /// `AiTaskManager.LogRunningTasks` ("AI Tasks") and
    /// `EntityBehaviorEmotionStates` ("emotionstates").
    pub fn debug_attribute_trees(&self) -> Vec<(i64, Vec<u8>)> {
        use vs_treeattr::Attr;
        let mobs: Vec<Arc<Mob>> = self
            .mobs
            .read()
            .expect("mobs lock")
            .values()
            .cloned()
            .collect();
        let mut out = Vec::with_capacity(mobs.len());
        for mob in mobs {
            let runtime = mob.runtime.lock().expect("mob runtime lock");
            if !runtime.alive {
                continue;
            }
            let mut tree: vs_treeattr::Tree = Vec::new();
            let herd_id = runtime
                .ai
                .as_ref()
                .map(|ai| ai.body.herd_id)
                .unwrap_or(runtime.behavior.herd_id);
            tree.push(("Herd Id".to_string(), Attr::Str(herd_id.to_string())));
            if let Some(ai) = runtime.ai.as_ref() {
                let mut tasks = String::new();
                for index in ai.tasks.active.iter().flatten() {
                    let Some(task) = ai.tasks.tasks.get(*index) else {
                        continue;
                    };
                    let base = task.base();
                    if !tasks.is_empty() {
                        tasks.push_str(", ");
                    }
                    tasks.push_str(&format!(
                        "{}/{}(p{}, pc {})",
                        base.code,
                        base.id.as_deref().unwrap_or(""),
                        base.priority,
                        base.priority_for_cancel.unwrap_or(base.priority)
                    ));
                }
                if tasks.is_empty() {
                    tasks.push('-');
                }
                tree.push(("AI Tasks".to_string(), Attr::Str(tasks)));
                if !ai.body.emotions.available.is_empty() {
                    let states: Vec<&str> = ai
                        .body
                        .emotions
                        .active
                        .iter()
                        .map(|(code, _)| code.as_str())
                        .collect();
                    tree.push(("emotionstates".to_string(), Attr::Str(states.join(", "))));
                }
            }
            // `EntityActivitySystem.ActivityTick`: "activities".
            if let Some(collection) = runtime.activities.collection.as_ref() {
                let mut slots: Vec<(&i32, &ActiveActivity)> =
                    runtime.activities.active.iter().collect();
                slots.sort_by_key(|(slot, _)| **slot);
                let mut text = String::new();
                for (slot, active) in slots {
                    let Some(activity) = collection.activities.get(active.index) else {
                        continue;
                    };
                    let action_type = activity
                        .action_types
                        .get(active.action)
                        .copied()
                        .unwrap_or("");
                    text.push_str(&format!(
                        "{slot}: {}/{}. {action_type} / ",
                        activity.code, active.action
                    ));
                }
                tree.push(("activities".to_string(), Attr::Str(text)));
            }
            out.push((mob.entity_id, vs_treeattr::encode(&tree)));
        }
        out
    }

    pub fn step(&self, dt: f64) -> MobStep {
        let step_started = Instant::now();
        let result = self.step_inner(dt);
        self.vanilla.timing.lock().expect("ai timing lock").0 +=
            step_started.elapsed().as_micros() as u64;
        result
    }

    fn step_inner(&self, dt: f64) -> MobStep {
        let now = Instant::now();
        let mut result = MobStep {
            moved: Vec::new(),
            attacks: Vec::new(),
            loot: Vec::new(),
            despawned: Vec::new(),
            died: Vec::new(),
            animations: Vec::new(),
            particles: Vec::new(),
            eaten: Vec::new(),
            eaten_items: Vec::new(),
            block_changes: Vec::new(),
            spawned: Vec::new(),
            projectiles: Vec::new(),
            attributes: Vec::new(),
            trade_closed: Vec::new(),
            player_contacts: Vec::new(),
        };
        let mobs: Vec<Arc<Mob>> = self
            .mobs
            .read()
            .expect("mobs lock")
            .values()
            .cloned()
            .collect();
        self.tick_traders(now, &mobs, &mut result);
        let players = self.world.players();
        let collision = Collision::from_parts(
            &self.world,
            self.assets.as_deref(),
            self.flat,
            self.replay,
            self.ground_y,
            collision::surface_block(self.assets.as_deref()),
        );
        let is_day = is_day(self.world.total_seconds());
        let days = self.total_hours() / self.hours_per_day();
        let phase = Instant::now();
        let vanilla_frame = mobs
            .iter()
            .any(|m| vanilla::supported(&m.def))
            .then(|| self.vanilla_frame(&mobs, &players));
        slow_phase("snapshot", phase);
        let phase = Instant::now();
        let mut vanilla_out = vanilla::FrameOut::default();
        // Vanilla-AI mobs found by the sequential pass below, ticked
        // afterwards in parallel: (index into `mobs`, nearest player sq).
        let mut vanilla_jobs: Vec<(usize, f64)> = Vec::new();

        for (mob_index, mob) in mobs.iter().enumerate() {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            if !runtime.alive {
                let dead_animation = vec![animation_entry(&mob.def, "die")];
                if runtime.last_animation != dead_animation {
                    runtime.last_animation = dead_animation.clone();
                    result.animations.push(MobAnimation {
                        entity_id: mob.entity_id,
                        position: mob.position(),
                        codes: dead_animation,
                    });
                    let data = build_mob_data(
                        mob.entity_id,
                        &mob.def,
                        mob.position(),
                        mob.motion(),
                        runtime.health,
                        false,
                        runtime.harvested,
                        &runtime.harvest_inv,
                        &runtime.behavior,
                        self.total_hours(),
                    );
                    result
                        .attributes
                        .push((mob.entity_id, mob.position(), data));
                }
                if runtime.behavior.revive_total_hours > 0.0
                    && self.total_hours() >= runtime.behavior.revive_total_hours
                {
                    let mut next = runtime.behavior.clone();
                    next.revive_total_hours = 0.0;
                    next.dead_total_hours = 0.0;
                    next.health_state = 0;
                    next.spawn_total_hours = self.total_hours();
                    next.saturation = 0.0;
                    next.pregnant = false;
                    next.oxygen = 40_000.0;
                    result
                        .spawned
                        .push((mob.def.code.clone(), mob.position(), next));
                    result.despawned.push((mob.entity_id, mob.position()));
                    runtime.alive = false;
                    runtime.death_at = None;
                    continue;
                }
                if let Some(death_at) = runtime.death_at {
                    // Vanilla `EntityBehaviorDeadDecay`: decompose after
                    // `hoursToDecay` in-game hours. The optional
                    // `decayedBlock` is placed at the corpse position when
                    // the block there is replaceable.
                    let hours_to_decay = mob
                        .def
                        .behavior("deaddecay")
                        .and_then(|config| behavior_number(config, "hoursToDecay"))
                        .unwrap_or(96.0);
                    let dead_hours = self.total_hours() - death_at.elapsed().as_secs_f64() / 3600.0;
                    if self.total_hours() >= dead_hours + hours_to_decay {
                        let position = mob.position();
                        {
                            if let Some(block) = mob.def.decayed_block() {
                                result.block_changes.push((
                                    (
                                        position.x.floor() as i32,
                                        position.y.floor() as i32,
                                        position.z.floor() as i32,
                                    ),
                                    block,
                                ));
                            }
                        }
                        result.particles.push((
                            mob.entity_id,
                            position,
                            mob.def.hitbox_x,
                            if mob.def.dead_hitbox_y > 0.0 {
                                mob.def.dead_hitbox_y
                            } else {
                                mob.def.hitbox_y
                            },
                        ));
                        result.despawned.push((mob.entity_id, position));
                    }
                }
                continue;
            }

            // Vanilla has no universal mob lifetime; EntityBehaviorDespawn
            // owns expiry. This keeps imported long-lived animals alive.
            let hours = self.total_hours();
            let days = hours / self.hours_per_day();
            let nearest = {
                let position = mob.position();
                players
                    .iter()
                    .filter(|player| player.is_ready() && player.alive.load(Ordering::Acquire))
                    .map(|player| {
                        let p = player.position();
                        let dx = p.x - position.x;
                        let dy = p.y - position.y;
                        let dz = p.z - position.z;
                        dx * dx + dy * dy + dz * dz
                    })
                    .fold(f64::INFINITY, f64::min)
            };
            let active = mob.def.class == "EntityErel"
                || nearest < vanilla::SIMULATION_RANGE * vanilla::SIMULATION_RANGE;
            let lifecycle_done = self.update_lifecycle(
                mob,
                &mut runtime,
                active,
                &players,
                dt,
                now,
                hours,
                days,
                &mut result,
            );
            if lifecycle_done {
                continue;
            }
            if active {
                self.update_animal_weight(mob, &mut runtime, dt as f32);
            }
            let position = mob.position();
            if mob.def.has_behavior("mouthinventory") && runtime.behavior.left_hand.is_none() {
                if let Some(stack) = self.take_mouth_item(mob, position) {
                    runtime.behavior.left_hand = Some(SavedStack::from(&stack));
                    runtime.behavior_dirty = true;
                }
            }

            if vanilla_frame.is_some()
                && vanilla::supported(&mob.def)
                && runtime.behavior.mounted_by.is_none()
            {
                vanilla_jobs.push((mob_index, nearest));
                continue;
            }
            if nearest > MOB_ACTIVE_RANGE * MOB_ACTIVE_RANGE {
                runtime.next_ai = now + Duration::from_secs(1);
                runtime.next_ai_seconds = runtime.ai_seconds + 1.0;
                runtime.next_path = now + Duration::from_secs(4);
                continue;
            }

            if runtime
                .emotion
                .as_ref()
                .is_some_and(|(_, until)| now >= *until)
            {
                runtime.emotion = None;
            }

            if now >= runtime.intent_until {
                if let Some((index, _)) = runtime.active_task.take() {
                    let task = &mob.def.tasks[index];
                    let cooldown = self.task_cooldown(task);
                    runtime.task_cooldowns.insert(index, now + cooldown);
                    let hours = self.total_hours();
                    let min_hours = task.min_cooldown_hours.max(0.0);
                    let max_hours = task.max_cooldown_hours.max(min_hours);
                    let hour_cooldown = if max_hours > min_hours {
                        min_hours + self.rng_unit() * (max_hours - min_hours)
                    } else {
                        min_hours
                    };
                    runtime
                        .task_hour_cooldowns
                        .insert(index, hours + hour_cooldown);
                }
                runtime.intent = Intent::Idle;
                runtime.laying = None;
            }

            runtime.ai_seconds += dt as f32;
            if runtime.ai_seconds >= runtime.next_ai_seconds {
                let hours = self.total_hours();
                let (intent, task_index, priority) =
                    self.choose_intent(mob, &runtime, &players, &collision, now, hours);
                let keep_active = runtime.active_task.is_some_and(|(_, active_priority)| {
                    now < runtime.intent_until && priority <= active_priority + 0.05
                });
                if !keep_active {
                    if let Some((index, _)) = runtime.active_task.take() {
                        let task = &mob.def.tasks[index];
                        let cooldown = self.task_cooldown(task);
                        runtime.task_cooldowns.insert(index, now + cooldown);
                        let min_hours = task.min_cooldown_hours.max(0.0);
                        let max_hours = task.max_cooldown_hours.max(min_hours);
                        let hour_cooldown = if max_hours > min_hours {
                            min_hours + self.rng_unit() * (max_hours - min_hours)
                        } else {
                            min_hours
                        };
                        runtime
                            .task_hour_cooldowns
                            .insert(index, hours + hour_cooldown);
                    }
                    runtime.active_task = task_index.map(|index| (index, priority));
                    // `AiTaskLookAround.StartExecute` instantly turns the body
                    // by up to `PI/4 * turnSpeedMul` (default 22.5°). The task
                    // then idles for its configured duration.
                    let intent = if matches!(intent, Intent::LookAround) {
                        let turn_speed_mul = task_index
                            .and_then(|index| mob.def.tasks.get(index))
                            .and_then(|task| task.param_f64("turnSpeedMul"))
                            .unwrap_or(0.5)
                            .max(0.0) as f32;
                        let previous = mob.position();
                        let offset = (self.rng_unit() as f32 * 2.0 - 1.0)
                            * (std::f32::consts::FRAC_PI_4 * turn_speed_mul);
                        let next = Position {
                            yaw: (previous.yaw + offset).rem_euclid(std::f32::consts::TAU),
                            ..previous
                        };
                        mob.set_position(next);
                        result
                            .moved
                            .push((mob.entity_id, previous, next, (0.0, 0.0, 0.0)));
                        Intent::Idle
                    } else {
                        intent
                    };
                    runtime.intent = intent;
                    runtime.intent_until = task_index
                        .map(|index| now + self.task_duration(&mob.def.tasks[index]))
                        .unwrap_or_else(|| now + Duration::from_secs(1));
                }
                runtime.next_ai = now + Duration::from_millis(150);
                runtime.next_ai_seconds = runtime.ai_seconds
                    + 0.12
                    + (next_u64(&mut self.rng.lock().expect("mob rng lock")) % 180) as f32 / 1000.0;
            }

            for (old, next) in
                self.tick_activities(mob, &mut runtime, now, days, &collision, &players)
            {
                result
                    .moved
                    .push((mob.entity_id, old, next, (0.0, 0.0, 0.0)));
            }
            if let Some(pos) = runtime.behavior.mounted_block {
                // Mounted entities sit on the seat and do not move on their own.
                if let Some(seat) = self.bed_seat_at(pos, &collision) {
                    self.bed_mounts
                        .lock()
                        .expect("bed mounts lock")
                        .entry(pos)
                        .or_insert(mob.entity_id);
                    runtime.intent = Intent::Idle;
                    runtime.path = None;
                    let old = mob.position();
                    if (old.x - seat.x).abs() > 1e-6
                        || (old.y - seat.y).abs() > 1e-6
                        || (old.z - seat.z).abs() > 1e-6
                    {
                        mob.set_position(seat);
                        result
                            .moved
                            .push((mob.entity_id, old, seat, (0.0, 0.0, 0.0)));
                    }
                } else {
                    // The bed was broken: unmount without teleporting.
                    runtime.behavior.mounted_block = None;
                    runtime.behavior_dirty = true;
                    let mut mounts = self.bed_mounts.lock().expect("bed mounts lock");
                    if mounts.get(&pos) == Some(&mob.entity_id) {
                        mounts.remove(&pos);
                    }
                }
            }

            let previous = mob.position();
            let intent = runtime.intent.clone();
            if now >= runtime.next_path {
                runtime.next_path = now
                    + Duration::from_millis(
                        1000 + (next_u64(&mut self.rng.lock().expect("mob rng lock")) % 500) as u64,
                    );
                let pathable = !mob.def.flying
                    && !mob.def.aquatic
                    && matches!(
                        intent,
                        Intent::Seek(_)
                            | Intent::Attack(_, _, _, _)
                            | Intent::Ranged(_, _, _, _, _)
                            | Intent::Wander(_)
                            | Intent::Eat(_)
                            | Intent::EatItem(_, _)
                            | Intent::Follow(_)
                            | Intent::StayClose(_, _)
                            | Intent::KeepRange(_, _, _)
                            | Intent::Lay(_)
                    );
                if pathable {
                    if let Some(target) = self.intent_target(&intent) {
                        let dx = target.x - previous.x;
                        let dz = target.z - previous.z;
                        let horizontal = (dx * dx + dz * dz).sqrt();
                        let stale = runtime.path.as_ref().is_none_or(|path| {
                            now >= path.expires
                                || path.index >= path.waypoints.len()
                                || (path.target.x - target.x).hypot(path.target.z - target.z) > 1.5
                        });
                        if horizontal > 2.0 && stale {
                            let path = self.find_path(
                                previous,
                                target,
                                &collision,
                                mob.def.hitbox_x.max(0.3) * 0.5,
                                mob.def.hitbox_y.max(0.5),
                                1.1,
                                4,
                            );
                            if path.is_none() {
                                // A failed full A* search is expensive. Back
                                // off instead of retrying every second.
                                runtime.next_path = now + Duration::from_secs(4);
                            }
                            runtime.path = path.map(|waypoints| MobPath {
                                waypoints,
                                index: 0,
                                target,
                                expires: now + Duration::from_secs(4),
                            });
                        }
                    } else {
                        runtime.path = None;
                    }
                } else {
                    runtime.path = None;
                }
            }
            let task_speed = self.active_task_speed(mob, &runtime) * MOB_TASK_SPEED_SCALE;
            let (mut vx, mut vy, mut vz, mut speed, face) = self.intent_motion(
                mob,
                &intent,
                &players,
                &collision,
                previous,
                runtime.path.as_ref(),
                task_speed,
            );
            // `WaypointsTraverser.OnGameTick` eases into the current waypoint:
            // `max(0.005, movingSpeed * max(sqDistToTarget, 0.2))`.
            const RAW_SPEED_SCALE: f64 = MOB_TASK_SPEED_SCALE * 20.0;
            let steer_sq = runtime
                .path
                .as_ref()
                .and_then(|path| path.waypoints.get(path.index))
                .map(|waypoint| {
                    (waypoint.x - previous.x).powi(2) + (waypoint.z - previous.z).powi(2)
                });
            if speed > 0.0 {
                if let Some(sq) = steer_sq.filter(|sq| *sq < 1.0) {
                    speed = (speed / RAW_SPEED_SCALE * sq.max(0.2)).max(0.005) * RAW_SPEED_SCALE;
                }
            }
            let had_direction = vx * vx + vz * vz > 1e-9;
            if speed > 0.0 && had_direction {
                let len = (vx * vx + vz * vz).sqrt().max(1e-6);
                vx = vx / len * speed;
                vz = vz / len * speed;
            }

            let grounded = collision.supported(
                previous.x,
                previous.y,
                previous.z,
                mob.def.hitbox_x * 0.5,
                0.0,
                mob.def.hitbox_y,
            );
            // Vertical speed must survive between simulation steps. Starting
            // from zero every step caps a jump at `JUMP_VELOCITY * dt`
            // (0.52 blocks at 10 Hz) and prevents climbing a full block.
            vy = runtime.vertical_velocity;
            if mob.def.flying {
                // Hovering entities keep their altitude but still stop at
                // solid geometry through resolve_box.
                vy = 0.0;
            } else if mob.def.aquatic && self.in_water(previous) {
                vy = 0.0;
            } else if grounded {
                if vy <= 0.0 {
                    vy = 0.0;
                }
            } else {
                vy -= GRAVITY * dt;
                vy = vy.max(-TERMINAL_VELOCITY);
            }

            // Jump when the next path waypoint is a step above; the vanilla
            // PathTraverser uses the same jump/step transition.
            let path_next = runtime
                .path
                .as_ref()
                .and_then(|path| path.waypoints.get(path.index))
                .copied();
            if !mob.def.flying
                && !mob.def.aquatic
                && grounded
                && path_next.is_some_and(|next| next.y > previous.y + 0.5)
            {
                vy = JUMP_VELOCITY;
            }
            // Legacy direct-steering step assist for paths that are still
            // being computed or for mobs without a path.
            if !mob.def.flying
                && !mob.def.aquatic
                && grounded
                && speed > 0.0
                && (vx * vx + vz * vz).sqrt() > 0.01
            {
                let probe = Position {
                    x: previous.x + vx * dt * 2.5,
                    y: previous.y,
                    z: previous.z + vz * dt * 2.5,
                    yaw: previous.yaw,
                    pitch: 0.0,
                };
                let blocked = collision.resolve_box(
                    previous,
                    probe,
                    mob.def.hitbox_x * 0.5,
                    0.0,
                    mob.def.hitbox_y,
                );
                if (blocked.0.x - probe.x).abs() > 0.05 || (blocked.0.z - probe.z).abs() > 0.05 {
                    vy = JUMP_VELOCITY;
                }
            }

            let (push_x, push_z) = if mob.def.has_behavior("repulseagents")
                || mob.def.has_behavior("ellipsoidalrepulseagents")
            {
                self.repulsion_push(mob, previous, &players, grounded)
            } else {
                (0.0, 0.0)
            };
            // `PathTraverserBase` turns the body toward the movement target at
            // the entity's pathfinder turn rate and derives the walk vector
            // from the *actual* yaw, not directly from the target vector. This
            // makes mobs bank into turns and stop snapping their body/head to
            // the player every tick. `WalkTowards` additionally scales the
            // turn rate by the task's raw `movespeed`; look tasks use the full
            // rate (vanilla `AiTaskLookAtEntity`).
            let desired_yaw = face.unwrap_or(previous.yaw);
            let yaw_dist = angle_rad_distance(previous.yaw, desired_yaw);
            let raw_speed = (task_speed / (MOB_TASK_SPEED_SCALE * 20.0)).max(0.0) as f32;
            // Vanilla `PathTraverserBase.OnGameTick` uses
            // `curTurnRadPerSec * 0.87266463 * movingSpeed`, while
            // `AiTaskLookAtEntity`/`AiTaskShootAtEntity` use
            // `curTurnRadPerSec` directly and `AiTaskMeleeAttack` uses
            // `curTurnRadPerSec * 0.87266463`.
            const PATHFINDER_TURN_SCALE: f32 = 0.872_664_63;
            let degrees_to_radians = std::f32::consts::PI / 180.0;
            let moving = speed > 0.0 && had_direction;
            let turn_rate = match intent {
                Intent::Look(_) => runtime.turn_deg_per_sec * degrees_to_radians,
                Intent::Ranged(..) | Intent::KeepRange(..) if !moving => {
                    runtime.turn_deg_per_sec * degrees_to_radians
                }
                Intent::Attack(..) if !moving => runtime.turn_deg_per_sec * PATHFINDER_TURN_SCALE,
                _ => runtime.turn_deg_per_sec * PATHFINDER_TURN_SCALE * raw_speed,
            };
            let max_turn = turn_rate * dt as f32;
            let next_yaw = (previous.yaw + yaw_dist.clamp(-max_turn, max_turn))
                .rem_euclid(std::f32::consts::TAU);
            if speed > 0.0 && had_direction {
                let turn_slowdown = 1.0 / (yaw_dist.abs() * 3.0).max(1.0);
                // Entity yaw convention: 0 faces +Z, PI/2 faces +X.
                vx = (next_yaw.sin() as f64) * speed * turn_slowdown as f64;
                vz = (next_yaw.cos() as f64) * speed * turn_slowdown as f64;
            }
            let (kb_x, kb_z) = runtime.knockback_velocity;
            // Ground drag `motion *= 0.7` per 1/60 s frame, air drag
            // `0.983^(dt * 33)`, as in the controlled-physics modules.
            let kb_decay = if grounded {
                0.7f64.powf(dt * 60.0)
            } else {
                0.983f64.powf(dt * 33.0)
            };
            runtime.knockback_velocity = if kb_x.abs() + kb_z.abs() < 1e-3 {
                (0.0, 0.0)
            } else {
                (kb_x * kb_decay, kb_z * kb_decay)
            };
            let desired = Position {
                x: previous.x + vx * dt + push_x * dt + kb_x * dt,
                y: previous.y + vy * dt,
                z: previous.z + vz * dt + push_z * dt + kb_z * dt,
                yaw: next_yaw,
                pitch: 0.0,
            };
            let (next, _) = collision.resolve_box(
                previous,
                desired,
                mob.def.hitbox_x * 0.5,
                0.0,
                mob.def.hitbox_y,
            );
            let now_grounded = collision.supported(
                next.x,
                next.y,
                next.z,
                mob.def.hitbox_x * 0.5,
                0.0,
                mob.def.hitbox_y,
            );
            if !mob.def.flying {
                if now_grounded && vy <= 0.0 {
                    vy = 0.0;
                }
                // A ceiling or other solid box stopped an upward move.
                if vy > 0.0 && next.y < desired.y - 1e-6 {
                    vy = 0.0;
                }
            }
            runtime.vertical_velocity = if mob.def.flying { 0.0 } else { vy };
            if !mob.def.flying && !mob.def.aquatic && mob.def.fall_damage_multiplier > 0.0 {
                if !now_grounded && next.y < previous.y {
                    runtime.fall_start_y.get_or_insert(previous.y);
                } else if now_grounded {
                    if let Some(start) = runtime.fall_start_y.take() {
                        let fall = (start - next.y).max(0.0);
                        if fall > 3.5 {
                            let damage = ((fall - 3.5) * mob.def.fall_damage_multiplier as f64)
                                .max(0.0) as f32;
                            runtime.health -= damage;
                            if runtime.health <= 0.0 {
                                runtime.health = 0.0;
                                runtime.alive = false;
                                runtime.death_at = Some(now);
                                runtime.behavior.dead_total_hours = self.total_hours();
                                // EnumDamageSource.Fall, EnumDamageType.Gravity.
                                self.record_death(&mut runtime, 2, 0, None);
                            } else if damage > 1.0 {
                                runtime.hurt_anim_until = now + Duration::from_millis(500);
                            }
                        }
                    }
                }
            }
            let moved = (next.x - previous.x).abs() > 1e-4
                || (next.y - previous.y).abs() > 1e-4
                || (next.z - previous.z).abs() > 1e-4
                || (next.yaw - previous.yaw).abs() > 0.005;
            if moved {
                mob.set_position(next);
                result
                    .moved
                    .push((mob.entity_id, previous, next, (vx, vy, vz)));
            }
            mob.set_motion((vx, vy, vz));
            if let Some(path) = runtime.path.as_mut() {
                while path.index < path.waypoints.len() {
                    let waypoint = path.waypoints[path.index];
                    let dx = waypoint.x - next.x;
                    let dz = waypoint.z - next.z;
                    if dx * dx + dz * dz <= 0.36 && (waypoint.y - next.y).abs() <= 1.5 {
                        path.index += 1;
                    } else {
                        break;
                    }
                }
                if path.index >= path.waypoints.len() {
                    runtime.path = None;
                }
            }

            if let Intent::UseInventory = intent {
                let use_time = runtime
                    .active_task
                    .and_then(|(index, _)| mob.def.tasks.get(index))
                    .and_then(|task| task.param_f64("useTime"))
                    .unwrap_or(1.5);
                let started = runtime.laying.map(|(_, time)| time).unwrap_or(now);
                if runtime.laying.is_none() {
                    runtime.laying = Some((next, now));
                }
                if now.duration_since(started).as_secs_f64() >= use_time {
                    if let Some(stack) = runtime.behavior.left_hand.take() {
                        runtime.behavior.saturation += 1.0;
                        runtime.behavior_dirty = true;
                        let _ = stack;
                    }
                    runtime.laying = None;
                    runtime.intent_until = now;
                }
            }
            if let Intent::Eat(target) | Intent::EatItem(_, target) = intent {
                let dx = target.x - next.x;
                let dz = target.z - next.z;
                if dx * dx + dz * dz < 2.25
                    && runtime
                        .last_eat
                        .is_none_or(|last| now.duration_since(last) > Duration::from_secs(4))
                {
                    runtime.last_eat = Some(now);
                    runtime.eat_anim_until = Some(now + Duration::from_millis(1500));
                    if let Intent::EatItem(item_id, _) = intent {
                        result.eaten_items.push((mob.entity_id, item_id));
                    } else {
                        result.eaten.push((
                            mob.entity_id,
                            (
                                target.x.floor() as i32,
                                target.y.floor() as i32,
                                target.z.floor() as i32,
                            ),
                        ));
                    }
                }
            }
            if let Intent::Lay(target) = intent {
                let dx = target.x - next.x;
                let dz = target.z - next.z;
                if dx * dx + dz * dz < 1.2 {
                    let lay_time = runtime
                        .active_task
                        .and_then(|(index, _)| mob.def.tasks.get(index))
                        .and_then(|task| task.param_f64("layTime"))
                        .unwrap_or(5.0);
                    let started = match runtime.laying {
                        Some((started_pos, started))
                            if (started_pos.x - target.x).hypot(started_pos.z - target.z) < 1.0 =>
                        {
                            started
                        }
                        _ => {
                            runtime.laying = Some((target, now));
                            runtime.attack_anim_until = now + Duration::from_millis(800);
                            now
                        }
                    };
                    if now.duration_since(started).as_secs_f64() >= lay_time {
                        let active = runtime
                            .active_task
                            .and_then(|(index, _)| mob.def.tasks.get(index));
                        let fail_code = active.and_then(|task| task.param_str("failBlockCode"));
                        let chick_codes = active
                            .map(|task| task.param_strings("chickCodes"))
                            .unwrap_or_default();
                        let incubation_days = active
                            .and_then(|task| task.param_f64("incubationDays"))
                            .unwrap_or(5.0);
                        let fertile = active.is_some_and(|task| {
                            let required = task
                                .param_str("requiresNearbyEntityCode")
                                .map(|pattern| vec![expand_companion(pattern, &mob.def)])
                                .unwrap_or_default();
                            required.is_empty()
                                || self.has_nearby_mate(
                                    mob,
                                    &required,
                                    task.param_f64("requiresNearbyEntityRange").unwrap_or(5.0),
                                    runtime.behavior.saturation,
                                )
                        });
                        if let Some(stack) = self.egg_stack(
                            mob,
                            fail_code,
                            &chick_codes,
                            incubation_days,
                            fertile,
                            runtime.behavior.generation,
                            runtime.behavior.herd_id,
                        ) {
                            let block = crate::blocks::effective_block_for(
                                &self.world,
                                self.assets.as_deref(),
                                self.flat,
                                self.ground_y,
                                (
                                    target.x.floor() as i32,
                                    target.y.floor() as i32,
                                    target.z.floor() as i32,
                                ),
                            );
                            let henbox = self
                                .assets
                                .as_deref()
                                .and_then(|assets| assets.block(block))
                                .and_then(|block| block.code.as_deref())
                                .is_some_and(|code| code.starts_with("henbox"));
                            let landed = if henbox {
                                self.add_egg_to_nest(
                                    (
                                        target.x.floor() as i32,
                                        target.y.floor() as i32,
                                        target.z.floor() as i32,
                                    ),
                                    stack,
                                    incubation_days,
                                )
                            } else {
                                result.loot.push((stack, target));
                                true
                            };
                            if landed {
                                runtime.behavior.saturation =
                                    (runtime.behavior.saturation - 3.0).max(0.0);
                                runtime.behavior_dirty = true;
                            }
                        }
                        runtime.laying = None;
                        runtime.intent_until = now;
                    }
                } else {
                    runtime.laying = None;
                }
            }
            if let Intent::Ranged(target, damage, speed, min_range, max_range) = intent {
                if now >= runtime.next_attack {
                    if let Some(target_position) = self.target_position(target) {
                        let dx = target_position.x - next.x;
                        let dy = target_position.y + 0.8 - (next.y + mob.def.eye_height.max(0.8));
                        let dz = target_position.z - next.z;
                        let horizontal = (dx * dx + dz * dz).sqrt();
                        if horizontal <= max_range.max(1.0) + 4.0 && horizontal >= min_range * 0.5 {
                            let task = runtime
                                .active_task
                                .and_then(|(index, _)| mob.def.tasks.get(index));
                            let code =
                                task.and_then(|task| task.projectile_code.clone())
                                    .or_else(|| {
                                        task.and_then(|task| {
                                            task.param_str("projectileCode").map(str::to_string)
                                        })
                                    });
                            if let Some(code) = code {
                                let dist = (horizontal * horizontal + dy * dy).sqrt().max(0.1);
                                let dir = (dx / dist, dy / dist, dz / dist);
                                result.projectiles.push(MobProjectile {
                                    owner_entity_id: mob.entity_id,
                                    entity_type: code,
                                    position: Position {
                                        x: next.x,
                                        y: next.y + mob.def.eye_height.max(0.8),
                                        z: next.z,
                                        yaw: next.yaw,
                                        pitch: 0.0,
                                    },
                                    direction: dir,
                                    damage,
                                    speed,
                                });
                                let cooldown = task
                                    .map(|task| {
                                        task.min_cooldown.max(300) as u64
                                            + next_u64(&mut self.rng.lock().expect("mob rng lock"))
                                                % (task
                                                    .max_cooldown
                                                    .saturating_sub(task.min_cooldown)
                                                    .max(1)
                                                    as u64)
                                    })
                                    .unwrap_or(1500);
                                runtime.next_attack = now + Duration::from_millis(cooldown);
                                runtime.attack_anim_until = now + Duration::from_millis(700);
                                runtime.attack_anim_code = task
                                    .and_then(|task| task.animation.clone())
                                    .or_else(|| Some("attack".to_string()));
                                runtime.attack_anim_speed = 1024;
                                if let Some(sound) = task.and_then(|task| task.param_str("sound")) {
                                    self.play_sound_path(sound, next, 24.0);
                                }
                            }
                        }
                    }
                }
            }
            if let Intent::Attack(target, damage, min_cooldown, max_cooldown) = intent {
                if now >= runtime.next_attack {
                    if let Some(target_position) = self.target_position(target) {
                        let dx = target_position.x - next.x;
                        let dy = target_position.y - next.y;
                        let dz = target_position.z - next.z;
                        let reach = runtime
                            .active_task
                            .and_then(|(index, _)| mob.def.tasks.get(index))
                            .map(|task| task.attack_range.max(2.0))
                            .unwrap_or(2.0)
                            .max(mob.def.hitbox_x * 0.5 + 1.4);
                        if dx * dx + dz * dz <= reach * reach && dy.abs() <= mob.def.hitbox_y + 1.8
                        {
                            let cooldown = min_cooldown.max(250) as u64
                                + next_u64(&mut self.rng.lock().expect("mob rng lock"))
                                    % (max_cooldown.saturating_sub(min_cooldown).max(1) as u64);
                            runtime.next_attack = now + Duration::from_millis(cooldown);
                            runtime.attack_anim_until = now + Duration::from_millis(400);
                            let attack_task = runtime
                                .active_task
                                .and_then(|(index, _)| mob.def.tasks.get(index));
                            runtime.attack_anim_code = Some(
                                attack_task
                                    .and_then(|task| task.animation.clone())
                                    .unwrap_or_else(|| "attack".to_string()),
                            );
                            runtime.attack_anim_speed = attack_task
                                .map(|task| (task.animation_speed.max(0.0) * 1024.0) as i32)
                                .filter(|speed| *speed > 0)
                                .unwrap_or(1024);
                            match target {
                                TargetRef::Player(client_id) => {
                                    result.attacks.push(MobAttack {
                                        mob_code: mob.def.code.clone(),
                                        target_client_id: client_id,
                                        damage,
                                        source_pos: Some(mob.position()),
                                        knockback_strength: (damage / 4.0).sqrt(),
                                        ignore_inv_frames: attack_task
                                            .and_then(|task| task.param_bool("ignoreInvFrames"))
                                            .unwrap_or(true),
                                    });
                                }
                                TargetRef::Mob(other_id) => {
                                    if let Some(other) =
                                        self.mobs.read().expect("mobs lock").get(&other_id).cloned()
                                    {
                                        self.apply_damage(
                                            &other,
                                            damage,
                                            TargetRef::Mob(mob.entity_id),
                                        );
                                    }
                                }
                            }
                            if let Some(sound) =
                                attack_task.and_then(|task| task.param_str("sound"))
                            {
                                self.play_sound_path(sound, next, 24.0);
                            }
                        }
                    }
                }
            }

            let moving = speed > 0.0 && (vx * vx + vz * vz).sqrt() > 0.05;
            // Vanilla sends every active animation in one packet. The AI task
            // supplies the movement/attack animation code (Walk, Canter, Run,
            // attack-withwindup, ...); the shape animation is resolved by the
            // client from that code.
            let mut desired_animation = Vec::new();
            let push_entry = |desired: &mut Vec<(u32, i32)>, entry: (u32, i32)| {
                if !desired.iter().any(|(crc, _)| *crc == entry.0) {
                    desired.push(entry);
                }
            };
            if runtime.behavior.mounted_block.is_some() {
                // `BlockEntityBed.SuggestedAnimation` (code "sleep").
                push_entry(&mut desired_animation, animation_entry(&mob.def, "sleep"));
            }
            if moving {
                let task = runtime
                    .active_task
                    .and_then(|(index, _)| mob.def.tasks.get(index));
                let code =
                    task.and_then(|task| task.animation.as_deref())
                        .unwrap_or(if mob.def.flying {
                            "fly"
                        } else if mob.def.aquatic && self.in_water(next) {
                            "swim"
                        } else {
                            "walk"
                        });
                let mut entry = animation_entry(&mob.def, code);
                if let Some(task) = task {
                    if task.animation.is_some() && task.animation_speed > 0.0 {
                        entry.1 = (task.animation_speed * 1024.0) as i32;
                    }
                }
                push_entry(&mut desired_animation, entry);
            }
            if !moving {
                if let Some((index, _)) = runtime.active_task {
                    if let Some(task) = mob.def.tasks.get(index) {
                        if matches!(
                            task.code.as_str(),
                            "idle" | "butterflyrest" | "useinventory"
                        ) {
                            if let Some(code) =
                                task.animation.as_deref().filter(|code| !code.is_empty())
                            {
                                let mut entry = animation_entry(&mob.def, code);
                                if task.animation_speed > 0.0 {
                                    entry.1 = (task.animation_speed * 1024.0) as i32;
                                }
                                push_entry(&mut desired_animation, entry);
                            }
                        }
                    }
                }
            }
            if runtime.attack_anim_until > now {
                if let Some(code) = runtime.attack_anim_code.as_deref() {
                    let entry = (animation_crc(code), runtime.attack_anim_speed);
                    push_entry(&mut desired_animation, entry);
                }
            }
            if runtime.hurt_anim_until > now {
                push_entry(&mut desired_animation, animation_entry(&mob.def, "hurt"));
            }
            if runtime.eat_anim_until.is_some_and(|until| now < until) {
                let task = runtime
                    .active_task
                    .and_then(|(index, _)| mob.def.tasks.get(index));
                let code = task
                    .and_then(|task| task.animation.as_deref())
                    .filter(|code| !code.is_empty())
                    .unwrap_or("eat");
                push_entry(&mut desired_animation, animation_entry(&mob.def, code));
            }
            if runtime.last_animation != desired_animation {
                runtime.last_animation = desired_animation.clone();
                result.animations.push(MobAnimation {
                    entity_id: mob.entity_id,
                    position: next,
                    codes: desired_animation,
                });
            }
            if runtime.behavior_dirty {
                runtime.behavior_dirty = false;
                let data = build_mob_data(
                    mob.entity_id,
                    &mob.def,
                    next,
                    mob.motion(),
                    runtime.health,
                    runtime.alive,
                    runtime.harvested,
                    &runtime.harvest_inv,
                    &runtime.behavior,
                    hours,
                );
                result.attributes.push((mob.entity_id, next, data));
            }
        }

        if let Some(frame) = vanilla_frame.as_ref() {
            self.vanilla_tick_parallel(
                &mobs,
                &vanilla_jobs,
                frame,
                &collision,
                &mut vanilla_out,
                &mut result,
            );
        }
        slow_phase("entity ticks", phase);
        if vanilla_frame.is_some() {
            self.vanilla_after_frame(&mut vanilla_out);
        }

        // Remove all mobs that reached a terminal state.
        if !result.despawned.is_empty() || !result.died.is_empty() {
            let mut mobs = self.mobs.write().expect("mobs lock");
            for (id, _) in &result.despawned {
                mobs.remove(id);
            }
            for (id, _) in &result.died {
                mobs.remove(id);
            }
        }

        self.tick_nests(days, &mut result);
        result.player_contacts = self.vanilla_player_contacts(&players, &collision);

        if self.spawning {
            let _ = is_day;
            let phase = Instant::now();
            if !self.vanilla.spawner_offthread.load(Ordering::Acquire) {
                self.vanilla_natural_spawn(&players, &collision, dt as f32, &mut result);
            }
            slow_phase("spawner", phase);
        }
        self.vanilla_devastation_spawns(&collision);
        self.apply_pending_alarms();
        result
    }

    /// Queue a `ModSystemDevastationEffects.trySpawnMobsForPlayer` call.
    pub fn queue_devastation_spawn(&self, request: DevastationSpawn) {
        self.devastation_spawns
            .lock()
            .expect("devastation spawn lock")
            .push(request);
    }

    fn intent_motion(
        &self,
        mob: &Arc<Mob>,
        intent: &Intent,
        _players: &[Arc<crate::world::PlayerHandle>],
        _collision: &Collision<'_>,
        position: Position,
        path: Option<&MobPath>,
        task_speed: f64,
    ) -> (f64, f64, f64, f64, Option<f32>) {
        let path_position = path
            .and_then(|path| path.waypoints.get(path.index))
            .copied();
        match intent {
            Intent::Idle | Intent::LookAround | Intent::UseInventory => (0.0, 0.0, 0.0, 0.0, None),
            Intent::Eat(target) | Intent::EatItem(_, target) => {
                let dx = target.x - position.x;
                let dz = target.z - position.z;
                let dist = (dx * dx + dz * dz).sqrt();
                if dist < 1.2 {
                    (0.0, 0.0, 0.0, 0.0, None)
                } else {
                    let steer = path_position.unwrap_or(*target);
                    (
                        steer.x - position.x,
                        0.0,
                        steer.z - position.z,
                        task_speed,
                        Some(yaw_to(position, steer)),
                    )
                }
            }
            Intent::Look(target) => {
                if let Some(target) = self.target_position(*target) {
                    let yaw = yaw_to(position, target);
                    (0.0, 0.0, 0.0, 0.0, Some(yaw))
                } else {
                    (0.0, 0.0, 0.0, 0.0, None)
                }
            }
            Intent::Wander(target) => {
                let dx = target.x - position.x;
                let dz = target.z - position.z;
                let dist = (dx * dx + dz * dz).sqrt();
                if dist < 0.8 {
                    (0.0, 0.0, 0.0, 0.0, None)
                } else {
                    let steer = path_position.unwrap_or(*target);
                    (
                        steer.x - position.x,
                        0.0,
                        steer.z - position.z,
                        task_speed,
                        Some(yaw_to(position, steer)),
                    )
                }
            }
            Intent::Seek(target) => {
                let Some(target_position) = self.target_position(*target) else {
                    return (0.0, 0.0, 0.0, 0.0, None);
                };
                let dx = target_position.x - position.x;
                let dz = target_position.z - position.z;
                let dist = (dx * dx + dz * dz).sqrt();
                if dist < 2.0 {
                    (0.0, 0.0, 0.0, 0.0, Some(yaw_to(position, target_position)))
                } else {
                    let steer = path_position.unwrap_or(target_position);
                    let speed = task_speed;
                    (
                        steer.x - position.x,
                        0.0,
                        steer.z - position.z,
                        speed,
                        Some(yaw_to(position, steer)),
                    )
                }
            }
            Intent::Flee(target) => {
                let Some(target_position) = self.target_position(*target) else {
                    return (0.0, 0.0, 0.0, 0.0, None);
                };
                let dx = position.x - target_position.x;
                let dz = position.z - target_position.z;
                let dist = (dx * dx + dz * dz).sqrt();
                let flee_limit = self.flee_distance_for(mob, *target);
                if dist > flee_limit {
                    (0.0, 0.0, 0.0, 0.0, None)
                } else {
                    let speed = task_speed;
                    (
                        dx,
                        0.0,
                        dz,
                        speed,
                        Some(yaw_to(position, target_position) + std::f32::consts::PI),
                    )
                }
            }
            Intent::Attack(target, _, _, _) => {
                let Some(target_position) = self.target_position(*target) else {
                    return (0.0, 0.0, 0.0, 0.0, None);
                };
                let dx = target_position.x - position.x;
                let dz = target_position.z - position.z;
                let dist = (dx * dx + dz * dz).sqrt();
                if dist < 2.2 {
                    (0.0, 0.0, 0.0, 0.0, Some(yaw_to(position, target_position)))
                } else {
                    let steer = path_position.unwrap_or(target_position);
                    let speed = task_speed;
                    (
                        steer.x - position.x,
                        0.0,
                        steer.z - position.z,
                        speed,
                        Some(yaw_to(position, steer)),
                    )
                }
            }
            Intent::Ranged(target, _, _, min_range, max_range) => {
                let Some(target_position) = self.target_position(*target) else {
                    return (0.0, 0.0, 0.0, 0.0, None);
                };
                let dx = target_position.x - position.x;
                let dz = target_position.z - position.z;
                let dist = (dx * dx + dz * dz).sqrt();
                if dist > *max_range {
                    let steer = path_position.unwrap_or(target_position);
                    let speed = task_speed;
                    (
                        steer.x - position.x,
                        0.0,
                        steer.z - position.z,
                        speed,
                        Some(yaw_to(position, steer)),
                    )
                } else if dist < *min_range * 0.8 {
                    (
                        position.x - target_position.x,
                        0.0,
                        position.z - target_position.z,
                        task_speed,
                        Some(yaw_to(position, target_position) + std::f32::consts::PI),
                    )
                } else {
                    (0.0, 0.0, 0.0, 0.0, Some(yaw_to(position, target_position)))
                }
            }
            Intent::Follow(client_id) => {
                let Some(target_position) = self
                    .world
                    .player(*client_id)
                    .map(|player| player.position())
                else {
                    return (0.0, 0.0, 0.0, 0.0, None);
                };
                let dx = target_position.x - position.x;
                let dz = target_position.z - position.z;
                let dist = (dx * dx + dz * dz).sqrt();
                if dist <= 2.5 {
                    (0.0, 0.0, 0.0, 0.0, Some(yaw_to(position, target_position)))
                } else {
                    let steer = path_position.unwrap_or(target_position);
                    (
                        steer.x - position.x,
                        0.0,
                        steer.z - position.z,
                        task_speed,
                        Some(yaw_to(position, steer)),
                    )
                }
            }
            Intent::StayClose(target, max_distance) => {
                let Some(target_position) = self.target_position(*target) else {
                    return (0.0, 0.0, 0.0, 0.0, None);
                };
                let dx = target_position.x - position.x;
                let dz = target_position.z - position.z;
                let dist = (dx * dx + dz * dz).sqrt();
                if dist <= *max_distance {
                    (0.0, 0.0, 0.0, 0.0, Some(yaw_to(position, target_position)))
                } else {
                    let steer = path_position.unwrap_or(target_position);
                    let speed = task_speed;
                    (
                        steer.x - position.x,
                        0.0,
                        steer.z - position.z,
                        speed.max(0.25),
                        Some(yaw_to(position, steer)),
                    )
                }
            }
            Intent::KeepRange(target, min_range, max_range) => {
                let Some(target_position) = self.target_position(*target) else {
                    return (0.0, 0.0, 0.0, 0.0, None);
                };
                let dx = target_position.x - position.x;
                let dz = target_position.z - position.z;
                let dist = (dx * dx + dz * dz).sqrt();
                let speed = task_speed;
                if dist < *min_range {
                    (
                        position.x - target_position.x,
                        0.0,
                        position.z - target_position.z,
                        speed,
                        Some(yaw_to(position, target_position) + std::f32::consts::PI),
                    )
                } else if dist > *max_range {
                    let steer = path_position.unwrap_or(target_position);
                    (
                        steer.x - position.x,
                        0.0,
                        steer.z - position.z,
                        speed,
                        Some(yaw_to(position, steer)),
                    )
                } else {
                    (0.0, 0.0, 0.0, 0.0, Some(yaw_to(position, target_position)))
                }
            }
            Intent::Lay(target) => {
                let dx = target.x - position.x;
                let dz = target.z - position.z;
                if dx * dx + dz * dz < 1.0 {
                    (0.0, 0.0, 0.0, 0.0, None)
                } else {
                    let steer = path_position.unwrap_or(*target);
                    (
                        steer.x - position.x,
                        0.0,
                        steer.z - position.z,
                        task_speed,
                        Some(yaw_to(position, steer)),
                    )
                }
            }
        }
    }

    /// Vanilla `AStar.FindPath` traversal over the block grid. Nodes are feet
    /// positions; a neighbour is accepted when the entity box is free there and
    /// the entity can stand on the block below it. Diagonal moves require both
    /// cardinal neighbours to be usable, matching vanilla's corner check.
    fn find_path(
        &self,
        start: Position,
        goal: Position,
        collision: &Collision<'_>,
        half_width: f64,
        height: f64,
        step_height: f64,
        max_fall: i32,
    ) -> Option<Vec<Position>> {
        let start_key = (
            start.x.floor() as i32,
            start.y.floor() as i32,
            start.z.floor() as i32,
        );
        let goal_key = (
            goal.x.floor() as i32,
            goal.y.floor() as i32,
            goal.z.floor() as i32,
        );
        if (start_key.0 - goal_key.0).abs() > 64 || (start_key.2 - goal_key.2).abs() > 64 {
            return None;
        }
        if start_key == goal_key {
            return Some(Vec::new());
        }
        // Vanilla `ControlledPhysics.stepHeight` is about 1.125, which allows
        // exactly one block; larger rises need a jump.
        let max_up = step_height.max(1.0).floor() as i32;
        let directions = [
            (1, 0, false),
            (-1, 0, false),
            (0, 1, false),
            (0, -1, false),
            (1, 1, true),
            (1, -1, true),
            (-1, 1, true),
            (-1, -1, true),
        ];
        let mut open = BinaryHeap::new();
        let mut best_g: HashMap<(i32, i32, i32), i64> = HashMap::new();
        let mut parent: HashMap<(i32, i32, i32), (i32, i32, i32)> = HashMap::new();
        let mut closed: HashSet<(i32, i32, i32)> = HashSet::new();
        let heuristic = |key: (i32, i32, i32)| -> i64 {
            let dx = (key.0 - goal_key.0) as i64;
            let dz = (key.2 - goal_key.2) as i64;
            let dy = (key.1 - goal_key.1).abs() as i64;
            ((dx * dx + dz * dz) as f64).sqrt() as i64 * 1000 + dy * 400
        };
        best_g.insert(start_key, 0);
        open.push(OpenNode {
            f: heuristic(start_key),
            key: start_key,
        });
        let mut checked = 0usize;
        let mut found = false;
        let mut found_key = goal_key;
        while let Some(node) = open.pop() {
            if !closed.insert(node.key) {
                continue;
            }
            checked += 1;
            if checked > 4000 {
                break;
            }
            if (node.key.0 - goal_key.0).abs() <= 1
                && (node.key.1 - goal_key.1).abs() <= 2
                && (node.key.2 - goal_key.2).abs() <= 1
            {
                found = true;
                found_key = node.key;
                break;
            }
            let base_g = *best_g.get(&node.key).unwrap_or(&i64::MAX);
            for (dx, dz, diagonal) in directions {
                let nx = node.key.0 + dx;
                let nz = node.key.2 + dz;
                let Some(ny) = self.ground_node(
                    nx, node.key.1, nz, max_up, max_fall, collision, half_width, height,
                ) else {
                    continue;
                };
                if diagonal {
                    let ax = self.ground_node(
                        nx, node.key.1, node.key.2, max_up, max_fall, collision, half_width, height,
                    );
                    let az = self.ground_node(
                        node.key.0, node.key.1, nz, max_up, max_fall, collision, half_width, height,
                    );
                    if ax.is_none()
                        || az.is_none()
                        || (ax.unwrap() - ny).abs() > 1
                        || (az.unwrap() - ny).abs() > 1
                    {
                        continue;
                    }
                }
                let key = (nx, ny, nz);
                if closed.contains(&key) {
                    continue;
                }
                let move_cost =
                    if diagonal { 1414 } else { 1000 } + (ny - node.key.1).abs() as i64 * 250;
                let ng = base_g.saturating_add(move_cost);
                if best_g.get(&key).is_some_and(|old| *old <= ng) {
                    continue;
                }
                best_g.insert(key, ng);
                parent.insert(key, node.key);
                open.push(OpenNode {
                    f: ng + heuristic(key),
                    key,
                });
            }
        }
        if !found {
            return None;
        }
        let mut waypoints = Vec::new();
        let mut current = found_key;
        while current != start_key {
            let Some(previous) = parent.get(&current).copied() else {
                return None;
            };
            if waypoints.len() > 512 {
                return None;
            }
            // Find the actual feet Y used for this node.
            let y = waypoints
                .last()
                .map(|position: &Position| position.y)
                .unwrap_or(current.1 as f64);
            let _ = y;
            waypoints.push(Position {
                x: current.0 as f64 + 0.5,
                y: current.1 as f64,
                z: current.2 as f64 + 0.5,
                yaw: 0.0,
                pitch: 0.0,
            });
            current = previous;
        }
        waypoints.reverse();
        Some(waypoints)
    }

    #[allow(clippy::too_many_arguments)]
    fn ground_node(
        &self,
        x: i32,
        base_y: i32,
        z: i32,
        max_up: i32,
        max_fall: i32,
        collision: &Collision<'_>,
        half_width: f64,
        height: f64,
    ) -> Option<i32> {
        let cx = x as f64 + 0.5;
        let cz = z as f64 + 0.5;
        let high = base_y.saturating_add(max_up);
        let low = base_y.saturating_sub(max_fall.max(0));
        for y in (low..=high).rev() {
            if collision.collides_box(cx, y as f64, cz, half_width, 0.0, height) {
                continue;
            }
            if collision.supported(cx, y as f64, cz, half_width, 0.0, height) {
                return Some(y);
            }
        }
        None
    }

    fn intent_target(&self, intent: &Intent) -> Option<Position> {
        match intent {
            Intent::Seek(target)
            | Intent::Attack(target, _, _, _)
            | Intent::Ranged(target, _, _, _, _)
            | Intent::Flee(target)
            | Intent::StayClose(target, _)
            | Intent::KeepRange(target, _, _)
            | Intent::Look(target) => self.target_position(*target),
            Intent::Wander(target)
            | Intent::Eat(target)
            | Intent::EatItem(_, target)
            | Intent::Lay(target) => Some(*target),
            Intent::Follow(client_id) => self
                .world
                .player(*client_id)
                .map(|player| player.position()),
            Intent::Idle | Intent::LookAround | Intent::UseInventory => None,
        }
    }

    fn find_food_crop(&self, mob: &Mob, position: Position, range: f64) -> Option<Position> {
        let assets = self.assets.as_deref()?;
        let radius = range.clamp(2.0, 10.0) as i32;
        let mut rng = self.rng.lock().expect("mob rng lock");
        for _ in 0..24 {
            let dx = (next_u64(&mut rng) % (radius as u64 * 2 + 1)) as i32 - radius;
            let dz = (next_u64(&mut rng) % (radius as u64 * 2 + 1)) as i32 - radius;
            let base_x = position.x.floor() as i32 + dx;
            let base_z = position.z.floor() as i32 + dz;
            for dy in -3..=3 {
                let pos = (base_x, position.y.floor() as i32 + dy, base_z);
                let id = crate::blocks::effective_block_for(
                    &self.world,
                    Some(assets),
                    self.flat,
                    self.ground_y,
                    pos,
                );
                let Some(block) = assets.block(id) else {
                    continue;
                };
                if block.blockclass.as_deref() != Some("BlockCrop") {
                    continue;
                }
                if !Self::crop_matches_diet(mob, block) {
                    continue;
                }
                let below = crate::blocks::effective_block_for(
                    &self.world,
                    Some(assets),
                    self.flat,
                    self.ground_y,
                    (pos.0, pos.1 - 1, pos.2),
                );
                if assets
                    .block(below)
                    .and_then(|block| block.blockclass.as_deref())
                    == Some("BlockFarmland")
                {
                    return Some(Position {
                        x: pos.0 as f64 + 0.5,
                        y: pos.1 as f64,
                        z: pos.2 as f64 + 0.5,
                        yaw: position.yaw,
                        pitch: 0.0,
                    });
                }
            }
        }
        None
    }

    /// Vanilla `BlockEntityFarmland.IsSuitableFor`: crops are `NoNutrition`
    /// sources, so matching is by the crop's `foodTags` against the creature diet.
    fn crop_matches_diet(mob: &Mob, crop: &proto::BlockType) -> bool {
        mob.def
            .diet
            .as_ref()
            .is_some_and(|diet| diet_matches_crop(diet, crop))
    }

    /// Record one consumed food portion. Vanilla
    /// `AiTaskSeekFoodAndEat` adds `SaturationPerPortion` to the entity's
    /// hunger tree; `EntityBehaviorMultiplyBase` reads that value.
    pub fn on_ate(&self, entity_id: i64, portion: f32) {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return;
        };
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        runtime.behavior.saturation += portion.max(0.0);
        runtime.behavior.does_eat = true;
        runtime.behavior_dirty = true;
    }

    /// `EntityBehaviorPettable`: calm an animal down by holding right-click on
    /// it with an empty hand. Vanilla stops movement tasks while petted.
    pub fn try_pet(&self, entity_id: i64) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if !mob.def.has_behavior("pettable") {
            return false;
        }
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        runtime.active_task = None;
        runtime.intent = Intent::Idle;
        runtime.path = None;
        runtime.next_ai = Instant::now() + Duration::from_secs(4);
        runtime.next_ai_seconds = runtime.ai_seconds + 4.0;
        runtime.intent_until = runtime.next_ai;
        true
    }

    /// `EntityBehaviorRopeTieable`: attach a lead. Vanilla uses a cloth
    /// simulation for the visible rope; the authoritative follow state is the
    /// part that affects entity AI and persistence.
    pub fn try_attach_lead(&self, entity_id: i64, client_id: i32) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let Some(config) = mob.def.behavior("ropetieable") else {
            return false;
        };
        let min_generation = config_number(config, "minGeneration").unwrap_or(0.0) as i32;
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        if runtime.behavior.generation < min_generation {
            return false;
        }
        runtime.behavior.lead_holder = Some(client_id);
        runtime.behavior.sitting = false;
        runtime.behavior_dirty = true;
        runtime.next_ai = Instant::now();
        runtime.next_ai_seconds = runtime.ai_seconds;
        drop(runtime);
        self.start_rope_visual(entity_id, client_id);
        true
    }

    pub fn try_detach_lead(&self, entity_id: i64) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        runtime.behavior.lead_holder = None;
        runtime.behavior_dirty = true;
        drop(runtime);
        self.stop_rope_visual(entity_id);
        true
    }

    pub fn lead_holder(&self, entity_id: i64) -> Option<i32> {
        self.mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .and_then(|mob| {
                mob.runtime
                    .lock()
                    .expect("mob runtime lock")
                    .behavior
                    .lead_holder
            })
    }

    fn start_rope_visual(&self, entity_id: i64, client_id: i32) {
        let Some(player) = self.world.player(client_id) else {
            return;
        };
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return;
        };
        let player_pos = player.position();
        let mob_pos = mob.position();
        let cloth_id = self.next_rope_id.fetch_add(1, Ordering::Relaxed) as i32;
        let payload = cloth_system_packet(
            cloth_id,
            player.entity_id,
            &player.uid,
            mob.entity_id,
            player_pos,
            mob_pos,
        );
        let packet = packets::custom_packet(25, 1, payload);
        let frame = packets::frame(&packet, self.compress);
        self.world
            .broadcast_around(mob_pos, 96.0, frame.into(), None);
        self.ropes
            .lock()
            .expect("ropes lock")
            .insert(cloth_id, (entity_id, client_id));
    }

    fn stop_rope_visual(&self, entity_id: i64) {
        let mut ropes = self.ropes.lock().expect("ropes lock");
        let ids: Vec<i32> = ropes
            .iter()
            .filter_map(|(id, (entity, _))| (*entity == entity_id).then_some(*id))
            .collect();
        for id in ids {
            ropes.remove(&id);
            let packet = packets::custom_packet(25, 0, unregister_cloth_packet(&[id]));
            let frame = packets::frame(&packet, self.compress);
            if let Some(position) = self.position(entity_id) {
                self.world
                    .broadcast_around(position, 96.0, frame.into(), None);
            }
        }
    }

    /// `EntityBehaviorMilkable`. Returns the liquid item code and litres.
    pub fn try_milk(&self, entity_id: i64) -> Option<(String, i32)> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        let config = mob.def.behavior("milkable")?;
        let lactating_days = config_number(config, "lactatingDaysAfterBirth").unwrap_or(21.0);
        let yield_litres = config_number(config, "yieldLitres").unwrap_or(10.0) as i32;
        let hours_per_day = self.hours_per_day();
        let hours = self.total_hours();
        let days = hours / hours_per_day;
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        if !runtime.alive || runtime.behavior.stress_level > 0.1 {
            return None;
        }
        if days - runtime.behavior.last_birth_days.max(0.0) >= lactating_days {
            return None;
        }
        if hours - runtime.behavior.last_milked_hours < hours_per_day {
            return None;
        }
        runtime.behavior.last_milked_hours = hours;
        runtime.behavior_dirty = true;
        let code = config
            .get("liquidStack")
            .and_then(|stack| stack.get("code"))
            .and_then(|code| code.as_str())
            .unwrap_or("milkportion")
            .to_string();
        Some((code, yield_litres.max(1)))
    }

    /// `EntityBehaviorRightClickPickup`: collect the entity as an item.
    pub fn try_right_click_pickup(&self, entity_id: i64) -> Option<(proto::ItemStack, Position)> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        let config = mob.def.behavior("rightclickpickup")?;
        let code = config_value(config, "collectedStack")
            .and_then(|stack| stack.get("code"))
            .and_then(|code| code.as_str())?;
        let item_class = config_value(config, "collectedStack")
            .and_then(|stack| stack.get("type"))
            .and_then(|kind| kind.as_str())
            .map(|kind| if kind == "block" { 0 } else { 1 })
            .unwrap_or(1);
        let assets = self.assets.as_deref()?;
        let item_id = if item_class == 0 {
            assets.block_by_code(code)?.block_id?
        } else {
            assets.item_by_code(code)?.item_id?
        };
        let position = mob.position();
        self.mobs.write().expect("mobs lock").remove(&entity_id);
        Some((
            proto::ItemStack {
                item_class: Some(item_class),
                item_id: Some(item_id),
                stack_size: Some(1),
                attributes: None,
            },
            position,
        ))
    }

    /// `EntityBehaviorOwnable`: bind an animal to a player with a medallion.
    pub fn try_claim_owner(&self, entity_id: i64, uid: &str, name: &str) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if !mob.def.has_behavior("ownable") {
            return false;
        }
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        runtime.behavior.owner_uid = Some(uid.to_string());
        runtime.behavior.owner_name = Some(name.to_string());
        if mob.def.has_behavior("commandable") {
            runtime.behavior.guarded_player_uid = Some(uid.to_string());
            runtime.behavior.guarded_entity_id = 0;
        }
        runtime.behavior_dirty = true;
        true
    }

    fn item_attr_value(&self, stack: &proto::ItemStack) -> Option<serde_json::Value> {
        let assets = self.assets.as_deref()?;
        let item = assets.item(stack.item_id?)?;
        if stack.item_class.unwrap_or(1) != 1 {
            return None;
        }
        let raw = item.attributes.as_deref()?;
        serde_json::from_str(raw).ok()
    }

    fn item_category(&self, stack: &proto::ItemStack) -> Option<String> {
        let value = self.item_attr_value(stack)?;
        config_value(&value, "attachableToEntity")
            .and_then(|attach| config_value(attach, "categoryCode"))
            .and_then(|code| code.as_str())
            .map(str::to_string)
    }

    fn item_is_saddle(&self, stack: &proto::ItemStack) -> bool {
        self.item_attr_value(stack)
            .and_then(|value| config_value(&value, "isSaddle").and_then(|v| v.as_bool()))
            .unwrap_or(false)
    }

    fn item_is_bridle(&self, stack: &proto::ItemStack) -> bool {
        self.item_attr_value(stack)
            .and_then(|value| config_value(&value, "isBridle").and_then(|v| v.as_bool()))
            .unwrap_or(false)
    }

    pub fn toggle_command_sit(&self, entity_id: i64) -> Option<bool> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        if !mob.def.has_behavior("commandable") {
            return None;
        }
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        runtime.behavior.command_sit = !runtime.behavior.command_sit;
        runtime.behavior_dirty = true;
        if runtime.behavior.command_sit {
            runtime.intent = Intent::Idle;
            runtime.active_task = None;
            runtime.path = None;
        }
        Some(runtime.behavior.command_sit)
    }

    fn guarded_ref(&self, runtime: &MobRuntime) -> Option<TargetRef> {
        if let Some(uid) = runtime.behavior.guarded_player_uid.as_deref() {
            return self
                .world
                .players()
                .iter()
                .find(|player| player.uid == uid && player.is_ready())
                .map(|player| TargetRef::Player(player.client_id));
        }
        (runtime.behavior.guarded_entity_id > 0)
            .then_some(TargetRef::Mob(runtime.behavior.guarded_entity_id))
    }

    fn nearest_guard_attacker(
        &self,
        position: Position,
        guarded: TargetRef,
        range: f64,
        self_id: i64,
    ) -> Option<TargetRef> {
        let range_sq = range * range;
        let mobs = self.mobs.read().expect("mobs lock");
        let mut best: Option<(f64, TargetRef)> = None;
        if let TargetRef::Mob(id) = guarded {
            if let Some(guarded_mob) = mobs.get(&id) {
                let Ok(runtime) = guarded_mob.runtime.try_lock() else {
                    return None;
                };
                if runtime.last_hurt.elapsed() < Duration::from_secs(30) {
                    if let Some(target) = runtime.last_attacker {
                        let p = guarded_mob.position();
                        let dx = p.x - position.x;
                        let dy = p.y - position.y;
                        let dz = p.z - position.z;
                        let distance = dx * dx + dy * dy + dz * dz;
                        if distance <= range_sq {
                            best = Some((distance, target));
                        }
                    }
                }
            }
        }
        for other in mobs.values() {
            if other.entity_id == self_id {
                continue;
            }
            let p = other.position();
            let dx = p.x - position.x;
            let dy = p.y - position.y;
            let dz = p.z - position.z;
            let distance = dx * dx + dy * dy + dz * dz;
            if distance > range_sq {
                continue;
            }
            let Ok(runtime) = other.runtime.try_lock() else {
                continue;
            };
            if !runtime.alive || intent_target(&runtime.intent) != Some(guarded) {
                continue;
            }
            if best.as_ref().is_none_or(|(best, _)| distance < *best) {
                best = Some((distance, TargetRef::Mob(other.entity_id)));
            }
        }
        best.map(|(_, target)| target)
    }

    pub fn attach_wearable(
        &self,
        entity_id: i64,
        selection_box_index: i32,
        stack: proto::ItemStack,
    ) -> Option<usize> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        let slots = wearable_slot_configs(mob.def.as_ref());
        if slots.is_empty() {
            return None;
        }
        let category = self.item_category(&stack)?;
        let preferred = (selection_box_index - 1).max(0) as usize;
        let mut candidates = Vec::new();
        if preferred < slots.len() {
            candidates.push(preferred);
        }
        for index in 0..slots.len() {
            if !candidates.contains(&index) {
                candidates.push(index);
            }
        }
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        if runtime.behavior.wearables.len() < slots.len() {
            runtime.behavior.wearables.resize(slots.len(), None);
        }
        for index in candidates {
            if runtime.behavior.wearables[index].is_some() {
                continue;
            }
            let allowed = config_value(&slots[index], "forCategoryCodes")
                .and_then(|codes| codes.as_array())
                .map(|codes| {
                    codes.iter().any(|code| {
                        code.as_str()
                            .is_some_and(|code| code.eq_ignore_ascii_case(&category))
                    })
                })
                .unwrap_or(true);
            if !allowed {
                continue;
            }
            runtime.behavior.wearables[index] = Some(SavedStack::from(&stack));
            runtime.behavior_dirty = true;
            return Some(index);
        }
        None
    }

    pub fn detach_wearable(
        &self,
        entity_id: i64,
        selection_box_index: i32,
    ) -> Option<proto::ItemStack> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        let slots = wearable_slot_configs(mob.def.as_ref());
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        let preferred = (selection_box_index - 1).max(0) as usize;
        let index = if preferred < slots.len()
            && runtime
                .behavior
                .wearables
                .get(preferred)
                .is_some_and(Option::is_some)
        {
            preferred
        } else {
            runtime
                .behavior
                .wearables
                .iter()
                .position(Option::is_some)?
        };
        let stack = runtime.behavior.wearables.get_mut(index)?.take()?;
        runtime.behavior_dirty = true;
        Some((&stack).into())
    }

    /// The wearable slot `EntityBehaviorAttachable` resolves for a clicked
    /// selection box (`seleBox - 1`).
    pub fn wearable_slot_for_selection(&self, entity_id: i64, selection: i32) -> Option<usize> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        let index = usize::try_from(selection - 1).ok()?;
        (index < wearable_slot_configs(mob.def.as_ref()).len()).then_some(index)
    }

    pub fn wearable_at(&self, entity_id: i64, index: usize) -> Option<proto::ItemStack> {
        let mob = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()?;
        let runtime = mob.runtime.lock().expect("mob runtime lock");
        runtime
            .behavior
            .wearables
            .get(index)?
            .as_ref()
            .map(Into::into)
    }

    /// Replace one wearable slot; the tick rebuilds and broadcasts
    /// `wearablesInv` from `behavior_dirty`.
    pub fn set_wearable_at(
        &self,
        entity_id: i64,
        index: usize,
        stack: Option<proto::ItemStack>,
    ) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let slots = wearable_slot_configs(mob.def.as_ref()).len();
        if index >= slots {
            return false;
        }
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        if runtime.behavior.wearables.len() < slots {
            runtime.behavior.wearables.resize(slots, None);
        }
        runtime.behavior.wearables[index] = stack.as_ref().map(SavedStack::from);
        runtime.behavior_dirty = true;
        true
    }

    /// Collision box (length, height) for pick-range checks.
    pub fn hitbox(&self, entity_id: i64) -> Option<(f64, f64)> {
        let mobs = self.mobs.read().expect("mobs lock");
        let mob = mobs.get(&entity_id)?;
        Some((mob.def.hitbox_x, mob.def.hitbox_y))
    }

    pub fn has_wearable(
        &self,
        entity_id: i64,
        predicate: impl Fn(&proto::ItemStack) -> bool,
    ) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let runtime = mob.runtime.lock().expect("mob runtime lock");
        runtime
            .behavior
            .wearables
            .iter()
            .flatten()
            .any(|stack| predicate(&stack.into()))
    }

    /// The rideable creature this client is mounted on, if any.
    pub fn mounted_by_client(&self, client_id: i32) -> Option<i64> {
        self.mobs
            .read()
            .expect("mobs lock")
            .values()
            .find(|mob| {
                mob.runtime
                    .try_lock()
                    .is_ok_and(|runtime| runtime.behavior.mounted_by == Some(client_id))
            })
            .map(|mob| mob.entity_id)
    }

    /// `EntityBehaviorRideable`/`Seatable`: mount a tamed animal.
    pub fn try_mount(&self, entity_id: i64, client_id: i32) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let Some(config) = mob.def.behavior("rideable") else {
            return false;
        };
        let min_generation = config_number(config, "minGeneration").unwrap_or(0.0) as i32;
        if mob.def.has_behavior("rideableaccessories") {
            let has_saddle = self.has_wearable(entity_id, |stack| self.item_is_saddle(stack));
            let has_bridle = self.has_wearable(entity_id, |stack| self.item_is_bridle(stack));
            if !has_saddle || !has_bridle {
                return false;
            }
        }
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        if !runtime.alive
            || runtime.behavior.generation < min_generation
            || runtime.behavior.mounted_by.is_some()
        {
            return false;
        }
        runtime.behavior.mounted_by = Some(client_id);
        runtime.mounted_at = Some(Instant::now());
        runtime.behavior_dirty = true;
        runtime.active_task = None;
        runtime.path = None;
        runtime.intent = Intent::Idle;
        true
    }

    /// Accept a client-authoritative mount position (`UdpPacket{Id=3}`) for a
    /// rideable mob. Only the client currently mounted may move it.
    pub fn apply_mount_position(
        &self,
        entity_id: i64,
        client_id: i32,
        position: Position,
        mount_controls: i32,
    ) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            if runtime.behavior.mounted_by != Some(client_id) {
                return false;
            }
            runtime.behavior_dirty = true;
        }
        mob.set_position(position);
        mob.set_motion((0.0, 0.0, 0.0));
        mob.mount_controls.store(mount_controls, Ordering::Relaxed);
        mob.rebuild_data(self.total_hours());
        true
    }

    pub fn try_dismount(&self, entity_id: i64, client_id: i32) -> bool {
        let Some(mob) = self
            .mobs
            .read()
            .expect("mobs lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        if runtime.behavior.mounted_by != Some(client_id) {
            return false;
        }
        runtime.behavior.mounted_by = None;
        runtime.mounted_at = None;
        runtime.behavior.last_dismount_hours = self.total_hours();
        runtime.behavior_dirty = true;
        runtime.next_ai = Instant::now();
        runtime.next_ai_seconds = runtime.ai_seconds;
        true
    }

    fn henbox_at(&self, pos: (i32, i32, i32)) -> Option<String> {
        let assets = self.assets.as_deref()?;
        let id = crate::blocks::effective_block_for(
            &self.world,
            Some(assets),
            self.flat,
            self.ground_y,
            pos,
        );
        let block = assets.block(id)?;
        let code = block.code.clone()?;
        code.starts_with("henbox").then_some(code)
    }

    fn nest_tree(&self, pos: (i32, i32, i32), nest: &NestState) -> proto::BlockEntity {
        let slots = nest
            .eggs
            .iter()
            .enumerate()
            .map(|(index, stack)| {
                (
                    index.to_string(),
                    Attr::ItemStack(Some(crate::treeattr::ItemStackAttr::from_proto(
                        &stack.into(),
                    ))),
                )
            })
            .collect();
        let tree = vec![
            (
                "inventory".to_string(),
                Attr::Tree(vec![
                    ("qslots".to_string(), Attr::Int(3)),
                    ("slots".to_string(), Attr::Tree(slots)),
                ]),
            ),
            ("inc".to_string(), Attr::Double(nest.incubation_days)),
            ("occ".to_string(), Attr::Double(nest.last_day)),
            ("isOccupied".to_string(), Attr::Bool(nest.occupied)),
        ];
        proto::BlockEntity {
            classname: Some("HenBox".to_string()),
            pos_x: Some(pos.0),
            pos_y: Some(pos.1),
            pos_z: Some(pos.2),
            data: Some(treeattr::encode(&tree)),
        }
    }

    pub fn nest_block_entities(&self) -> Vec<proto::BlockEntity> {
        let nests = self.nests.lock().expect("nests lock");
        nests
            .iter()
            .map(|(pos, nest)| self.nest_tree(*pos, nest))
            .collect()
    }

    fn broadcast_nest(&self, pos: (i32, i32, i32)) {
        let nest = {
            let nests = self.nests.lock().expect("nests lock");
            nests.get(&pos).cloned()
        };
        let Some(nest) = nest else { return };
        let entity = self.nest_tree(pos, &nest);
        let frame = packets::frame(&packets::block_entities(vec![entity]), self.compress);
        let position = Position {
            x: pos.0 as f64 + 0.5,
            y: pos.1 as f64 + 0.5,
            z: pos.2 as f64 + 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        self.world
            .broadcast_around(position, 64.0, frame.into(), None);
    }

    fn add_egg_to_nest(
        &self,
        pos: (i32, i32, i32),
        egg: proto::ItemStack,
        incubation_days: f64,
    ) -> bool {
        if self.henbox_at(pos).is_none() {
            return false;
        }
        self.seed_nest_from_official(pos);
        let mut nests = self.nests.lock().expect("nests lock");
        let nest = nests.entry(pos).or_insert_with(|| NestState {
            eggs: Vec::new(),
            incubation_days: 0.0,
            last_day: self.total_days(),
            occupied: false,
        });
        if nest.eggs.len() >= 3 {
            return false;
        }
        nest.eggs.push(SavedStack::from(&egg));
        nest.incubation_days = nest.incubation_days.max(incubation_days);
        nest.last_day = self.total_days();
        drop(nests);
        self.broadcast_nest(pos);
        true
    }

    pub fn take_nest_eggs(&self, pos: (i32, i32, i32)) -> Vec<proto::ItemStack> {
        self.seed_nest_from_official(pos);
        let nest = self.nests.lock().expect("nests lock").remove(&pos);
        if let Some(nest) = nest {
            let empty = NestState {
                eggs: Vec::new(),
                incubation_days: 0.0,
                last_day: self.total_days(),
                occupied: false,
            };
            let entity = self.nest_tree(pos, &empty);
            let frame = packets::frame(&packets::block_entities(vec![entity]), self.compress);
            let position = Position {
                x: pos.0 as f64 + 0.5,
                y: pos.1 as f64 + 0.5,
                z: pos.2 as f64 + 0.5,
                yaw: 0.0,
                pitch: 0.0,
            };
            self.world
                .broadcast_around(position, 64.0, frame.into(), None);
            nest.eggs.iter().map(proto::ItemStack::from).collect()
        } else {
            Vec::new()
        }
    }

    fn seed_nest_from_official(&self, pos: (i32, i32, i32)) {
        if self.nests.lock().expect("nests lock").contains_key(&pos) {
            return;
        }
        let Some(data) = self.world.official_block_entity_data(pos) else {
            return;
        };
        let Ok((tree, _)) = treeattr::decode(&data) else {
            return;
        };
        let Some((_, Attr::Tree(inventory))) = tree.iter().find(|(key, _)| key == "inventory")
        else {
            return;
        };
        let Some((_, Attr::Tree(slots))) = inventory.iter().find(|(key, _)| key == "slots") else {
            return;
        };
        let eggs: Vec<SavedStack> = slots
            .iter()
            .filter_map(|(_, value)| match value {
                Attr::ItemStack(Some(stack)) if stack.id > 0 && stack.size > 0 => {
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
                _ => None,
            })
            .collect();
        if eggs.is_empty() {
            return;
        }
        let double = |key: &str| {
            tree.iter().find_map(|(name, value)| {
                (name == key).then(|| match value {
                    Attr::Double(value) => *value,
                    Attr::Float(value) => f64::from(*value),
                    _ => 0.0,
                })
            })
        };
        self.nests.lock().expect("nests lock").insert(
            pos,
            NestState {
                eggs,
                incubation_days: double("inc").unwrap_or(0.0),
                last_day: double("occ").unwrap_or_else(|| self.total_days()),
                occupied: false,
            },
        );
    }

    /// Close any open trade window belonging to `uid` and drop the selling
    /// cart at the trader, matching `InventoryTrader.Close` on disconnect.
    pub fn close_trades_for_player(&self, uid: &str) {
        let mobs: Vec<Arc<Mob>> = self
            .mobs
            .read()
            .expect("mobs lock")
            .values()
            .cloned()
            .collect();
        for mob in mobs {
            if !crate::trading::is_trading_humanoid(&mob.def) {
                continue;
            }
            let dropped = {
                let mut runtime = mob.runtime.lock().expect("mob runtime lock");
                if runtime.behavior.trading_player_uid.as_deref() != Some(uid) {
                    continue;
                }
                runtime.behavior.trading_player_uid = None;
                let Some(inventory) = runtime.behavior.trader_inventory.as_mut() else {
                    continue;
                };
                let dropped = crate::trading::close_carts(inventory);
                let data = build_mob_data(
                    mob.entity_id,
                    &mob.def,
                    mob.position(),
                    mob.motion(),
                    runtime.health,
                    runtime.alive,
                    runtime.harvested,
                    &runtime.harvest_inv,
                    &runtime.behavior,
                    self.total_hours(),
                );
                *mob.data.write().expect("mob data lock") = data.into();
                dropped
            };
            let position = mob.position();
            for stack in dropped {
                let Some(items) = self
                    .item_entities
                    .read()
                    .expect("mob item entities lock")
                    .clone()
                else {
                    break;
                };
                let outcome = items.spawn_item_unmerged(stack, position, (0.0, 0.1, 0.0));
                if let Some(frame) = outcome.spawn_frame.or(outcome.update_frame) {
                    self.world
                        .broadcast_around(outcome.position, 64.0, frame, None);
                }
            }
        }
    }

    /// `EntityTradingHumanoid.OnGameTick`: close stale trade windows and
    /// restock/refresh buy/sell lists every seven in-game days.
    fn tick_traders(&self, now: Instant, mobs: &[Arc<Mob>], result: &mut MobStep) {
        let restock_due = {
            let mut last = self.last_trader_tick.lock().expect("trader tick lock");
            if now.saturating_duration_since(*last) < Duration::from_millis(6_667) {
                false
            } else {
                *last = now;
                true
            }
        };
        let total_days = self.total_days();
        for mob in mobs {
            if !crate::trading::is_trading_humanoid(&mob.def) {
                continue;
            }
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            let position = mob.position();
            let mut changed = false;
            if let Some(uid) = runtime.behavior.trading_player_uid.clone() {
                let player = self.world.player_by_uid(&uid);
                let close = match &player {
                    Some(player) => {
                        if !runtime.alive
                            || !player.alive.load(Ordering::Acquire)
                            || !player.is_ready()
                        {
                            true
                        } else {
                            let p = player.position();
                            let dx = p.x - position.x;
                            let dy = p.y - position.y;
                            let dz = p.z - position.z;
                            dx * dx + dy * dy + dz * dz > 5.0
                        }
                    }
                    None => true,
                };
                if close {
                    runtime.behavior.trading_player_uid = None;
                    changed = true;
                    if let Some(player) = player {
                        result.trade_closed.push((mob.entity_id, player.client_id));
                    }
                }
            }
            if !runtime.alive {
                if changed {
                    let data = build_mob_data(
                        mob.entity_id,
                        &mob.def,
                        position,
                        mob.motion(),
                        runtime.health,
                        runtime.alive,
                        runtime.harvested,
                        &runtime.harvest_inv,
                        &runtime.behavior,
                        self.total_hours(),
                    );
                    *mob.data.write().expect("mob data lock") = data.clone().into();
                    result.attributes.push((mob.entity_id, position, data));
                }
                continue;
            }
            if restock_due
                && runtime.behavior.trading_player_uid.is_none()
                && runtime.behavior.trader_inventory.is_some()
            {
                if let (Some(assets), Some(properties)) = (
                    self.assets.as_deref(),
                    crate::trading::trade_properties(&mob.def),
                ) {
                    let mut rng = self.trader_rng.lock().expect("trader rng lock");
                    let mut refreshes = 0;
                    while total_days - runtime.behavior.trader_last_refresh_days > 7.0
                        && refreshes < 10
                    {
                        let inventory = runtime
                            .behavior
                            .trader_inventory
                            .as_mut()
                            .expect("trader inventory");
                        let trader_assets = crate::trading::trader_assets(assets, inventory);
                        let give_rel = 0.07 + rng.next_double() * 0.21;
                        let mut money = properties.money;
                        let now_wealth = money.next_float(1.0, &mut rng);
                        let to_give = (f64::max(
                            -3.0,
                            f64::min(
                                now_wealth as f64,
                                trader_assets as f64 + give_rel * (now_wealth as i32) as f64,
                            ) - trader_assets as f64,
                        )) as i32;
                        crate::trading::give_to_trader(assets, inventory, to_give);
                        crate::trading::refresh_inventory(
                            &properties,
                            inventory,
                            0.5,
                            assets,
                            &mut rng,
                            self.world.official().is_some(),
                        );
                        runtime.behavior.trader_last_refresh_days += 7.0;
                        refreshes += 1;
                        changed = true;
                    }
                    if refreshes >= 10 {
                        runtime.behavior.trader_last_refresh_days =
                            total_days + 1.0 + rng.next_double() * 5.0;
                        changed = true;
                    }
                }
            }
            if changed {
                let data = build_mob_data(
                    mob.entity_id,
                    &mob.def,
                    position,
                    mob.motion(),
                    runtime.health,
                    runtime.alive,
                    runtime.harvested,
                    &runtime.harvest_inv,
                    &runtime.behavior,
                    self.total_hours(),
                );
                *mob.data.write().expect("mob data lock") = data.clone().into();
                result.attributes.push((mob.entity_id, position, data));
            }
        }
    }

    fn tick_nests(&self, days: f64, result: &mut MobStep) {
        let hens: Vec<Position> = self
            .mobs
            .read()
            .expect("mobs lock")
            .values()
            .filter(|mob| mob.def.code.starts_with("chicken-") && mob.is_alive())
            .map(|mob| mob.position())
            .collect();
        let mut changed = Vec::new();
        // Draw the small hatchling scatter before taking the nest lock: egg
        // laying/incubation paths take the RNG before the nest map, so holding
        // the nest lock while locking the RNG could deadlock under load.
        let jitter: Vec<f64> = (0..16).map(|_| self.rng_unit()).collect();
        {
            let mut nests = self.nests.lock().expect("nests lock");
            for (pos, nest) in nests.iter_mut() {
                let occupied = hens.iter().any(|hen| {
                    (hen.x - pos.0 as f64).hypot(hen.z - pos.2 as f64) <= 2.5
                        && (hen.y - pos.1 as f64).abs() <= 2.5
                });
                let elapsed = (days - nest.last_day).max(0.0);
                nest.last_day = days;
                nest.occupied = occupied;
                if occupied && elapsed > 0.0 {
                    nest.incubation_days = (nest.incubation_days - elapsed).max(0.0);
                }
                let mut hatchlings = Vec::new();
                if nest.incubation_days <= 0.0 && occupied {
                    for egg in nest.eggs.drain(..) {
                        let Some(attributes) = egg.attributes.as_deref() else {
                            continue;
                        };
                        let Ok((tree, _)) = treeattr::decode(attributes) else {
                            continue;
                        };
                        let Some((_, Attr::Tree(chick))) =
                            tree.iter().find(|(key, _)| key == "chick")
                        else {
                            continue;
                        };
                        let code =
                            chick
                                .iter()
                                .find_map(|(key, value)| match (key.as_str(), value) {
                                    ("code", Attr::Str(code)) => Some(code.clone()),
                                    _ => None,
                                });
                        let generation = chick
                            .iter()
                            .find_map(|(key, value)| match (key.as_str(), value) {
                                ("generation", Attr::Int(value)) => Some(*value),
                                _ => None,
                            })
                            .unwrap_or(0);
                        let herd_id = chick
                            .iter()
                            .find_map(|(key, value)| match (key.as_str(), value) {
                                ("herdID", Attr::Long(value)) => Some(*value),
                                _ => None,
                            })
                            .unwrap_or(0);
                        if let Some(code) = code {
                            let mut behavior = SavedMobBehavior::default();
                            behavior.generation = generation;
                            behavior.herd_id = herd_id;
                            behavior.spawn_total_hours = self.total_hours();
                            behavior.oxygen = 40_000.0;
                            let index = hatchlings.len() % jitter.len();
                            let next_index = (index + 1) % jitter.len();
                            hatchlings.push((
                                code,
                                Position {
                                    x: pos.0 as f64 + 0.5 + (jitter[index] - 0.5) * 0.4,
                                    y: pos.1 as f64,
                                    z: pos.2 as f64 + 0.5 + (jitter[next_index] - 0.5) * 0.4,
                                    yaw: 0.0,
                                    pitch: 0.0,
                                },
                                behavior,
                            ));
                        }
                    }
                    if !hatchlings.is_empty() {
                        result.spawned.extend(hatchlings);
                    }
                }
                changed.push(*pos);
            }
        }
        for pos in changed {
            self.broadcast_nest(pos);
        }
    }

    fn egg_stack(
        &self,
        mob: &Arc<Mob>,
        fail_code: Option<&str>,
        chick_codes: &[String],
        incubation_days: f64,
        fertile: bool,
        generation: i32,
        herd_id: i64,
    ) -> Option<proto::ItemStack> {
        let assets = self.assets.as_deref()?;
        let mut code = None;
        if let Some(types) = config_value(&mob.def.attributes, "eggTypes")
            .and_then(|value| value.as_array())
            .filter(|types| !types.is_empty())
        {
            let index = {
                let mut rng = self.rng.lock().expect("mob rng lock");
                next_u64(&mut rng) as usize % types.len()
            };
            code = types[index]
                .get("code")
                .and_then(|value| value.as_str())
                .map(str::to_string);
        }
        let code = code
            .or_else(|| fail_code.map(str::to_string))
            .unwrap_or_else(|| "egg-chicken-raw".to_string());
        let item = assets
            .item_by_code(&code)
            .and_then(|item| item.item_id)
            .or_else(|| {
                assets
                    .item_by_code("egg-chicken-raw")
                    .and_then(|item| item.item_id)
            })?;
        let attributes = if fertile && !chick_codes.is_empty() {
            let mut rng = self.rng.lock().expect("mob rng lock");
            let code = expand_entity_code(
                &chick_codes[next_u64(&mut rng) as usize % chick_codes.len()],
                &mob.def,
            );
            let tree = vec![(
                "chick".to_string(),
                Attr::Tree(vec![
                    ("code".to_string(), Attr::Str(code)),
                    ("generation".to_string(), Attr::Int(generation + 1)),
                    ("incubationDays".to_string(), Attr::Double(incubation_days)),
                    ("herdID".to_string(), Attr::Long(herd_id)),
                ]),
            )];
            Some(treeattr::encode(&tree))
        } else {
            None
        };
        Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(item),
            stack_size: Some(1),
            attributes,
        })
    }

    fn repulsion_push(
        &self,
        mob: &Arc<Mob>,
        position: Position,
        players: &[Arc<crate::world::PlayerHandle>],
        on_ground: bool,
    ) -> (f64, f64) {
        let mut push_x = 0.0;
        let mut push_z = 0.0;
        // `ICustomRepulseBehavior` entities (sailed boats) apply their own
        // vanilla ellipse rule to us. Vanilla adds the result to the same
        // push vector the spherical rule uses, whose on-ground factor is 3;
        // this port's spherical push carries an extra 8/3 velocity scale, so
        // the ellipse push gets the same conversion.
        let generic = self
            .generic_entities
            .read()
            .expect("mob generic entities lock")
            .clone();
        if let Some(generic) = generic {
            let my_size = mob.def.hitbox_x.max(0.2) * mob.def.hitbox_y.max(0.2);
            for repulser in generic.ellipsoid_repulsers() {
                if let Some((px, _, pz)) =
                    repulser.repulse(position, mob.def.hitbox_y, my_size, on_ground)
                {
                    push_x += px * (8.0 / 3.0);
                    push_z += pz * (8.0 / 3.0);
                }
            }
        }
        let my_size = (mob.def.hitbox_x.max(0.2) * mob.def.hitbox_y.max(0.2)).max(0.01);
        let my_touch = mob.def.hitbox_x.max(0.2) * 0.5 + 0.15;
        let mut consider = |other_position: Position, other_size: f64, other_touch: f64| {
            let dx = position.x - other_position.x;
            let dz = position.z - other_position.z;
            if (position.y - other_position.y).abs() > 2.0 {
                return;
            }
            let min = (my_touch + other_touch).max(0.1);
            let dist_sq = dx * dx + dz * dz;
            if dist_sq >= min * min || dist_sq < 1e-8 {
                return;
            }
            let dist = dist_sq.sqrt();
            let force = (1.0 - dist_sq / (min * min)) / dist.max(0.001);
            let push_diff = (other_size / my_size).clamp(0.0, 1.0);
            push_x += dx * force * push_diff * 8.0;
            push_z += dz * force * push_diff * 8.0;
        };
        for player in players {
            if !player.is_ready() || !player.alive.load(Ordering::Acquire) {
                continue;
            }
            let p = player.position();
            consider(p, 0.6 * 1.8, 0.45);
        }
        let mobs = self.mobs.read().expect("mobs lock");
        for other in mobs.values() {
            if other.entity_id == mob.entity_id || !other.is_alive() {
                continue;
            }
            let p = other.position();
            consider(
                p,
                (other.def.hitbox_x.max(0.2) * other.def.hitbox_y.max(0.2)).max(0.01),
                other.def.hitbox_x.max(0.2) * 0.5 + 0.15,
            );
        }
        (push_x.clamp(-3.0, 3.0), push_z.clamp(-3.0, 3.0))
    }

    fn has_line_of_sight(
        &self,
        from: Position,
        to: Position,
        collision: &Collision<'_>,
        from_eye: f64,
        to_eye: f64,
    ) -> bool {
        let start = Position {
            y: from.y + from_eye,
            ..from
        };
        let end = Position {
            y: to.y + to_eye,
            ..to
        };
        let dx = end.x - start.x;
        let dy = end.y - start.y;
        let dz = end.z - start.z;
        let distance = (dx * dx + dy * dy + dz * dz).sqrt();
        if distance <= 0.01 {
            return true;
        }
        let steps = (distance / 0.35).ceil() as i32;
        for index in 1..steps {
            let t = index as f64 / steps as f64;
            if collision.collides_box(
                start.x + dx * t,
                start.y + dy * t,
                start.z + dz * t,
                0.0,
                0.0,
                0.0,
            ) {
                return false;
            }
        }
        true
    }

    fn nearest_mob_by_pattern(&self, pattern: &str, position: Position, range: f64) -> Option<i64> {
        let range_sq = range * range;
        self.mobs
            .read()
            .expect("mobs lock")
            .values()
            .filter(|mob| wildcard_match(pattern, &mob.def.code) && mob.is_alive())
            .filter_map(|mob| {
                let p = mob.position();
                let dx = p.x - position.x;
                let dy = p.y - position.y;
                let dz = p.z - position.z;
                let distance = dx * dx + dy * dy + dz * dz;
                (distance <= range_sq).then_some((mob.entity_id, distance))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
    }

    fn stop_on_nearby_entity(
        &self,
        task: &AiTask,
        mob: &Arc<Mob>,
        runtime: &MobRuntime,
        players: &[Arc<crate::world::PlayerHandle>],
        position: Position,
    ) -> bool {
        if task.param_bool("stopOnHurt").unwrap_or(false)
            && runtime.last_hurt.elapsed() < Duration::from_secs(5)
        {
            return true;
        }
        let codes = task.param_strings("stopOnNearbyEntityCodes");
        let tags = task.param_strings("stopOnNearbyEntityTags");
        if codes.is_empty() && tags.is_empty() {
            return false;
        }
        let range = task.param_f64("stopRange").unwrap_or(8.0);
        let range_sq = range * range;
        for player in players {
            if !player.is_ready() || !player.alive.load(Ordering::Acquire) {
                continue;
            }
            let p = player.position();
            let dx = p.x - position.x;
            let dy = p.y - position.y;
            let dz = p.z - position.z;
            if dx * dx + dy * dy + dz * dz <= range_sq
                && (codes.iter().any(|code| wildcard_match(code, "player"))
                    || tags.iter().any(|tag| tag == "player"))
            {
                return true;
            }
        }
        for other in self.mobs.read().expect("mobs lock").values() {
            if other.entity_id == mob.entity_id || !other.is_alive() {
                continue;
            }
            let p = other.position();
            let dx = p.x - position.x;
            let dy = p.y - position.y;
            let dz = p.z - position.z;
            if dx * dx + dy * dy + dz * dz > range_sq {
                continue;
            }
            if codes
                .iter()
                .any(|code| wildcard_match(code, &other.def.code))
                || tags
                    .iter()
                    .any(|tag| other.def.tags.iter().any(|candidate| candidate == tag))
            {
                return true;
            }
        }
        false
    }

    fn take_mouth_item(&self, mob: &Arc<Mob>, position: Position) -> Option<proto::ItemStack> {
        let items = self
            .item_entities
            .read()
            .expect("mob item entities lock")
            .clone()?;
        let assets = self.assets.as_deref()?;
        let config = mob.def.behavior("mouthinventory")?;
        let accepted: Vec<String> = config_value(config, "acceptStacks")
            .and_then(|stacks| stacks.as_array())
            .map(|stacks| {
                stacks
                    .iter()
                    .filter_map(|stack| stack.get("code").and_then(|code| code.as_str()))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        for (entity_id, stack, _) in items.nearby_items(position, 4.0) {
            if stack.item_class.unwrap_or(1) != 1 {
                continue;
            }
            let Some(code) = stack
                .item_id
                .and_then(|id| assets.item(id))
                .and_then(|item| item.code.as_deref())
            else {
                continue;
            };
            if accepted
                .iter()
                .any(|accepted| wildcard_match(accepted, code))
            {
                // Only eat it if this call actually removed it.
                if items.remove_item(entity_id).is_some() {
                    return Some(stack);
                }
            }
        }
        None
    }

    fn find_loose_food(
        &self,
        mob: &Mob,
        position: Position,
        range: f64,
    ) -> Option<(i64, Position)> {
        let items = self
            .item_entities
            .read()
            .expect("mob item entities lock")
            .clone()?;
        let assets = self.assets.as_deref()?;
        let diet = mob.def.diet.as_ref()?;
        let mut best: Option<(f64, i64, Position)> = None;
        for (entity_id, stack, item_position) in
            items.nearby_items(position, range.clamp(2.0, 12.0))
        {
            let Some(item) = stack
                .item_id
                .and_then(|id| assets.item(id))
                .filter(|_| stack.item_class.unwrap_or(1) == 1)
            else {
                continue;
            };
            if !diet_matches_item(diet, item) {
                continue;
            }
            let dx = item_position.x - position.x;
            let dy = item_position.y - position.y;
            let dz = item_position.z - position.z;
            let distance = dx * dx + dy * dy + dz * dz;
            if best.as_ref().is_none_or(|(best, _, _)| distance < *best) {
                best = Some((distance, entity_id, item_position));
            }
        }
        best.map(|(_, entity_id, position)| (entity_id, position))
    }

    fn find_flower_near(&self, position: Position) -> Option<Position> {
        let assets = self.assets.as_deref()?;
        let base = (
            position.x.floor() as i32,
            position.y.floor() as i32,
            position.z.floor() as i32,
        );
        for radius in 1i32..=8 {
            for dx in -radius..=radius {
                for dz in -radius..=radius {
                    if dx.abs() != radius && dz.abs() != radius {
                        continue;
                    }
                    for dy in -2..=2 {
                        let pos = (base.0 + dx, base.1 + dy, base.2 + dz);
                        let id = crate::blocks::effective_block_for(
                            &self.world,
                            Some(assets),
                            self.flat,
                            self.ground_y,
                            pos,
                        );
                        let Some(block) = assets.block(id) else {
                            continue;
                        };
                        let Some(code) = block.code.as_deref() else {
                            continue;
                        };
                        if code.starts_with("flower") || code.starts_with("tallgrass") {
                            return Some(Position {
                                x: pos.0 as f64 + 0.5,
                                y: pos.1 as f64,
                                z: pos.2 as f64 + 0.5,
                                yaw: position.yaw,
                                pitch: 0.0,
                            });
                        }
                    }
                }
            }
        }
        None
    }

    fn find_nest_or_ground(&self, position: Position, task: &AiTask) -> Option<Intent> {
        let assets = self.assets.as_deref();
        let base = (
            position.x.floor() as i32,
            position.y.floor() as i32,
            position.z.floor() as i32,
        );
        if let Some(assets) = assets {
            for radius in 1i32..=10 {
                for dx in -radius..=radius {
                    for dz in -radius..=radius {
                        if dx.abs() != radius && dz.abs() != radius {
                            continue;
                        }
                        for dy in -2..=2 {
                            let pos = (base.0 + dx, base.1 + dy, base.2 + dz);
                            let id = crate::blocks::effective_block_for(
                                &self.world,
                                Some(assets),
                                self.flat,
                                self.ground_y,
                                pos,
                            );
                            let Some(block) = assets.block(id) else {
                                continue;
                            };
                            let Some(code) = block.code.as_deref() else {
                                continue;
                            };
                            if code.starts_with("henbox") || code.contains("nest") {
                                return Some(Intent::Lay(Position {
                                    x: pos.0 as f64 + 0.5,
                                    y: pos.1 as f64,
                                    z: pos.2 as f64 + 0.5,
                                    yaw: position.yaw,
                                    pitch: 0.0,
                                }));
                            }
                        }
                    }
                }
            }
        }
        let nest_types = task.param_strings("nestTypes");
        if nest_types.iter().any(|kind| kind == "ground") && self.rng_roll(0.3) {
            let angle = self.rng_unit() * std::f64::consts::TAU;
            let radius = 1.0 + self.rng_unit() * 2.0;
            return Some(Intent::Lay(Position {
                x: position.x + angle.cos() * radius,
                y: position.y,
                z: position.z + angle.sin() * radius,
                yaw: position.yaw,
                pitch: 0.0,
            }));
        }
        None
    }

    fn choose_intent(
        &self,
        mob: &Arc<Mob>,
        runtime: &MobRuntime,
        players: &[Arc<crate::world::PlayerHandle>],
        collision: &Collision<'_>,
        now: Instant,
        hours: f64,
    ) -> (Intent, Option<usize>, f64) {
        if runtime.behavior.trading_player_uid.is_some() {
            return (Intent::Idle, None, 0.0);
        }
        let position = mob.position();
        let guarded = self.guarded_ref(runtime);
        let command_sit = runtime.behavior.command_sit;
        let max_player_range = mob
            .def
            .tasks
            .iter()
            .map(|task| {
                task.seeking_range
                    .max(task.attack_range)
                    .max(task.param_f64("searchRange").unwrap_or(0.0))
                    .max(task.param_f64("sensingRange").unwrap_or(0.0))
            })
            .fold(16.0, f64::max)
            .clamp(16.0, 128.0);
        let nearest_player = self.nearest_player(players, position, max_player_range);
        let day_hour = if hours.is_finite() {
            (hours.rem_euclid(self.hours_per_day())) / self.hours_per_day() * 24.0
        } else {
            12.0
        };
        let mut best_priority = f64::NEG_INFINITY;
        let mut best: Option<Intent> = None;
        let mut best_index = None;

        for (task_index, task) in mob.def.tasks.iter().enumerate() {
            if command_sit
                && !matches!(
                    task.code.as_str(),
                    "idle" | "lookaround" | "cometoowner" | "lookatentity"
                )
            {
                continue;
            }
            if runtime
                .task_cooldowns
                .get(&task_index)
                .is_some_and(|until| now < *until)
            {
                continue;
            }
            if runtime
                .task_hour_cooldowns
                .get(&task_index)
                .is_some_and(|until| hours < *until)
            {
                continue;
            }
            if !emotion_matches(task, runtime, now) {
                continue;
            }
            if let Some(min_generation) = task.param_i64("minGeneration") {
                if (runtime.behavior.generation as i64) < min_generation {
                    continue;
                }
            }
            if let Some(max_generation) = task.param_i64("maxGeneration") {
                if (runtime.behavior.generation as i64) > max_generation {
                    continue;
                }
            }
            if task.param_bool("onlyIfLowerId").unwrap_or(false) {
                if let Some(entity_code) = task.param_str("entityCode") {
                    let entity_code = expand_companion(entity_code, &mob.def);
                    if let Some(other) = self.nearest_mob_by_pattern(&entity_code, position, 128.0)
                    {
                        if other <= mob.entity_id {
                            continue;
                        }
                    }
                }
            }
            if !in_day_time_frames(task, day_hour) {
                continue;
            }
            if let Some(min_day_light) = task.min_day_light {
                if min_day_light >= 0.0 {
                    let daylight = day_light_level(hours, self.hours_per_day());
                    if daylight < min_day_light as f64 {
                        continue;
                    }
                }
            }
            if task.code == "idle" || task.code == "wander" {
                if self.stop_on_nearby_entity(task, mob, runtime, players, position) {
                    continue;
                }
            }
            if !self.rng_roll(task.execution_chance.clamp(0.0, 1.0) as f64) {
                continue;
            }

            let target_range = task_target_range(task);
            let patterns = &task.entity_codes;
            let player_only = !patterns.is_empty()
                && patterns
                    .iter()
                    .all(|pattern| pattern == "player" || pattern == "*");
            let target = if patterns.is_empty() {
                None
            } else if player_only {
                nearest_player
                    .filter(|(distance, _)| *distance <= target_range * target_range)
                    .map(|(_, client_id)| TargetRef::Player(client_id))
            } else {
                self.nearest_target(patterns, target_range, position, players, mob.entity_id)
            };
            let mut target = target;
            if let Some(target_ref) = target {
                if let Some(target_position) = self.target_position(target_ref) {
                    let target_eye = match target_ref {
                        TargetRef::Player(_) => 1.6,
                        TargetRef::Mob(id) => self
                            .mobs
                            .read()
                            .expect("mobs lock")
                            .get(&id)
                            .map(|mob| mob.def.eye_height.max(0.8))
                            .unwrap_or(1.2),
                    };
                    if !self.has_line_of_sight(
                        position,
                        target_position,
                        collision,
                        mob.def.eye_height.max(0.8),
                        target_eye,
                    ) {
                        target = None;
                    }
                }
            }
            let aggressive = runtime.emotion.as_ref().is_some_and(|(code, until)| {
                now < *until
                    && matches!(
                        code.as_str(),
                        "aggressiveondamage" | "aggressivearoundentities"
                    )
            });
            let mut task_target = target;
            if task_target.is_none() && matches!(task.code.as_str(), "fleeentity" | "seekentity") {
                let chance = task
                    .param_f64("instafleeOnDamageChance")
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0);
                if chance > 0.0 && self.rng_roll(chance) {
                    task_target = runtime.last_attacker;
                }
            }

            let intent = match task.code.as_str() {
                "fleeentity" => task_target.map(Intent::Flee),
                "meleeattack" | "eidolonmeleeattack" | "eidolonslam" | "flydiveattack"
                | "flyswoopattack" => {
                    if !mob.def.hostile && !aggressive && task.when_in_emotion_state.is_none() {
                        None
                    } else {
                        task_target.map(|target| {
                            Intent::Attack(
                                target,
                                task.damage.max(0.05),
                                task.min_cooldown,
                                task.max_cooldown,
                            )
                        })
                    }
                }
                "seekentity" | "seekbobber" => {
                    if task.param_bool("alarmHerd").unwrap_or(false) {
                        if let Some(target) = task_target {
                            if runtime.behavior.herd_id != 0 {
                                self.alarm_herd(
                                    position,
                                    mob.entity_id,
                                    runtime.behavior.herd_id,
                                    target,
                                    task.param_f64("herdAlarmRange")
                                        .unwrap_or(task.seeking_range),
                                );
                            }
                        }
                    }
                    if mob.def.hostile
                        || aggressive
                        || task.when_in_emotion_state.is_some()
                        || task.param_f64("instafleeOnDamageChance").unwrap_or(0.0) > 0.0
                    {
                        task_target.map(Intent::Seek)
                    } else {
                        None
                    }
                }
                "throwatentity" => task_target.map(|target| {
                    Intent::Ranged(
                        target,
                        task.projectile_damage.max(task.damage).max(0.5),
                        24.0 / 60.0,
                        task.param_f64("minDist").unwrap_or(2.0),
                        task.seeking_range.max(15.0),
                    )
                }),
                "turretmode" => task_target.map(|target| {
                    Intent::Ranged(
                        target,
                        task.projectile_damage.max(task.damage).max(0.5),
                        28.0 / 60.0,
                        task.param_f64("firingRangeMin").unwrap_or(2.0),
                        task.param_f64("firingRangeMax").unwrap_or(30.0),
                    )
                }),
                "firefeathersattack" | "flycircleifentity" | "flycircletarget" => {
                    task_target.map(|target| {
                        Intent::Ranged(
                            target,
                            task.damage.max(0.5),
                            24.0 / 60.0,
                            task.param_f64("minRadius").unwrap_or(3.0),
                            task.param_f64("maxRadius").unwrap_or(20.0),
                        )
                    })
                }
                "stayinrange" => task_target.map(|target| {
                    let target_range = task.param_f64("targetRange").unwrap_or(8.0);
                    let tolerance = task.param_f64("targetRangeTolerance").unwrap_or(2.0);
                    Intent::KeepRange(
                        target,
                        (target_range - tolerance).max(0.5),
                        target_range + tolerance,
                    )
                }),
                "stayclosetoguardedentity" => guarded.map(|target| {
                    Intent::StayClose(target, task.param_f64("maxDistance").unwrap_or(5.0))
                }),
                "seektargetingentity" | "jealousseekentity" => guarded.and_then(|guarded| {
                    self.nearest_guard_attacker(position, guarded, target_range, mob.entity_id)
                        .map(Intent::Seek)
                }),
                "meleeattacktargetingentity" | "jealousmeleeattack" => {
                    guarded.and_then(|guarded| {
                        self.nearest_guard_attacker(position, guarded, target_range, mob.entity_id)
                            .map(|target| {
                                Intent::Attack(
                                    target,
                                    task.damage.max(0.05),
                                    task.min_cooldown,
                                    task.max_cooldown,
                                )
                            })
                    })
                }
                "stayclosetoentity" => {
                    let code = task
                        .param_str("entityCode")
                        .map(|pattern| expand_companion(pattern, &mob.def));
                    let max_distance = task.param_f64("maxDistance").unwrap_or(5.0);
                    let search = task.param_f64("searchRange").unwrap_or(25.0);
                    code.and_then(|code| {
                        self.nearest_mob_by_pattern(&code, position, search)
                            .map(|id| Intent::StayClose(TargetRef::Mob(id), max_distance))
                    })
                }
                "followleadholder" => runtime
                    .behavior
                    .lead_holder
                    .filter(|client_id| self.world.player(*client_id).is_some())
                    .map(Intent::Follow),
                "cometoowner" => runtime
                    .behavior
                    .owner_uid
                    .as_ref()
                    .and_then(|uid| {
                        players
                            .iter()
                            .find(|player| player.uid == *uid && player.is_ready())
                            .map(|player| player.client_id)
                    })
                    .map(Intent::Follow),
                "lookatentity" => task_target.map(Intent::Look),
                "getoutofwater" => {
                    if self.in_water(position) {
                        self.find_land_near(position).map(Intent::Wander)
                    } else {
                        None
                    }
                }
                "fishoutofwater" => {
                    if !self.in_water(position) {
                        self.find_water_near(position).map(Intent::Wander)
                    } else {
                        None
                    }
                }
                "wander" | "fishmovefast" | "butterflywander" | "flywander" | "flycircle"
                | "flyleave" => Some(Intent::Wander(self.wander_target(position, runtime.home))),
                "useinventory" => {
                    if runtime.behavior.left_hand.is_some() {
                        Some(Intent::UseInventory)
                    } else {
                        None
                    }
                }
                "lookaround" => Some(Intent::LookAround),
                "idle" | "butterflyrest" | "beacon" => Some(Intent::Idle),
                "seekfoodandeat" => {
                    let food_sources = task.param_bool("eatFoodSources").unwrap_or(true);
                    let loose_items = task.param_bool("eatLooseItems").unwrap_or(true);
                    let crop = food_sources
                        .then(|| self.find_food_crop(mob, position, task.seeking_range))
                        .flatten()
                        .map(Intent::Eat);
                    crop.or_else(|| {
                        loose_items
                            .then(|| {
                                self.find_loose_food(mob, position, task.seeking_range)
                                    .map(|(id, target)| Intent::EatItem(id, target))
                            })
                            .flatten()
                    })
                }
                "butterflyfeedonflowers" => self
                    .find_flower_near(position)
                    .map(Intent::Eat)
                    .or_else(|| Some(Intent::Idle)),
                "seekblockandlay" => {
                    let portions = task.param_f64("portionsEatenForLay").unwrap_or(3.0) as f32;
                    if runtime.behavior.saturation >= portions {
                        self.find_nest_or_ground(position, task)
                    } else {
                        None
                    }
                }
                "butterflyflee" => task_target.map(Intent::Flee),
                "butterflychase" => task_target.map(Intent::Seek),
                "bellalarm" => {
                    if let Some(target) = task_target {
                        self.alarm_nearby(position, mob.entity_id, target, 32.0);
                        Some(Intent::Look(target))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(intent) = intent {
                if task.priority > best_priority {
                    best_priority = task.priority;
                    best = Some(intent);
                    best_index = Some(task_index);
                }
            }
        }

        if let Some(intent) = best {
            (intent, best_index, best_priority)
        } else {
            (Intent::Idle, None, f64::NEG_INFINITY)
        }
    }
    fn task_duration(&self, task: &AiTask) -> Duration {
        let mut min = task.min_duration.max(0) as u64;
        let mut max = task.max_duration.max(0) as u64;
        // `AiTaskIdle` and `AiTaskLookAround` default to 2-4 seconds when the
        // task config omits durations.
        if max == 0 && matches!(task.code.as_str(), "idle" | "lookaround") {
            min = task.param_i64("minduration").unwrap_or(2000).max(0) as u64;
            max = task
                .param_i64("maxduration")
                .unwrap_or(4000)
                .max(min as i64) as u64;
        }
        if max == 0 {
            // AiTaskBase treats MaxDurationMs <= 0 as "until the task's own
            // ContinueExecute stops it". Recheck target validity regularly.
            return Duration::from_secs(30);
        }
        let max = max.max(min);
        let mut rng = self.rng.lock().expect("mob rng lock");
        let ms = if max > min {
            min + next_u64(&mut rng) % (max - min + 1)
        } else {
            min
        };
        Duration::from_millis(ms)
    }

    fn task_cooldown(&self, task: &AiTask) -> Duration {
        let min = task.min_cooldown.max(0) as u64;
        let max = task.max_cooldown.max(min as i64) as u64;
        let mut rng = self.rng.lock().expect("mob rng lock");
        let ms = if max > min {
            min + next_u64(&mut rng) % (max - min + 1)
        } else {
            min
        };
        Duration::from_millis(ms)
    }

    /// Speed of the task that produced the current intent. Using the active
    /// task, rather than the fastest task in the definition, keeps wandering
    /// animals at their walk speed while still letting chase/flee tasks run.
    fn active_task_speed(&self, mob: &Arc<Mob>, runtime: &MobRuntime) -> f64 {
        runtime
            .active_task
            .and_then(|(index, _)| mob.def.tasks.get(index))
            .map(|task| {
                if task.movespeed > 0.0 {
                    task.movespeed
                } else {
                    mob.def.speed
                }
            })
            .unwrap_or(mob.def.speed)
    }

    fn flee_distance_for(&self, mob: &Arc<Mob>, target: TargetRef) -> f64 {
        let code = match target {
            TargetRef::Player(_) => "player".to_string(),
            TargetRef::Mob(id) => {
                let mobs = self.mobs.read().expect("mobs lock");
                match mobs.get(&id) {
                    Some(target) => target.def.code.clone(),
                    None => return 32.0,
                }
            }
        };
        mob.def
            .tasks
            .iter()
            .filter(|task| task.code == "fleeentity" && matches_code(&task.entity_codes, &code))
            .map(|task| task.fleeing_distance.max(8.0))
            .fold(32.0, f64::max)
    }

    fn target_position(&self, target: TargetRef) -> Option<Position> {
        match target {
            TargetRef::Player(client_id) => {
                self.world.player(client_id).map(|player| player.position())
            }
            TargetRef::Mob(entity_id) => self
                .mobs
                .read()
                .expect("mobs lock")
                .get(&entity_id)
                .map(|mob| mob.position()),
        }
    }

    fn nearest_player(
        &self,
        players: &[Arc<crate::world::PlayerHandle>],
        position: Position,
        max_distance: f64,
    ) -> Option<(f64, i32)> {
        let max_sq = max_distance * max_distance;
        let mut best: Option<(f64, i32)> = None;
        for player in players {
            if !player.is_ready()
                || !player.alive.load(Ordering::Acquire)
                || player.game_mode() == 3
            {
                continue;
            }
            let p = player.position();
            let dx = p.x - position.x;
            let dy = p.y - position.y;
            let dz = p.z - position.z;
            let distance = dx * dx + dy * dy + dz * dz;
            if distance <= max_sq && best.map_or(true, |(best, _)| distance < best) {
                best = Some((distance, player.client_id));
            }
        }
        best
    }

    fn nearest_target(
        &self,
        patterns: &[String],
        max_distance: f64,
        position: Position,
        players: &[Arc<crate::world::PlayerHandle>],
        self_id: i64,
    ) -> Option<TargetRef> {
        if patterns.is_empty() {
            return None;
        }
        let max_sq = max_distance * max_distance;
        let mut best: Option<(f64, TargetRef)> = None;
        for player in players {
            if !player.is_ready()
                || !player.alive.load(Ordering::Acquire)
                || player.game_mode() == 3
            {
                continue;
            }
            if !matches_code(patterns, "player") {
                continue;
            }
            let p = player.position();
            let dx = p.x - position.x;
            let dy = p.y - position.y;
            let dz = p.z - position.z;
            let distance = dx * dx + dy * dy + dz * dz;
            if distance <= max_sq && best.map_or(true, |(best, _)| distance < best) {
                best = Some((distance, TargetRef::Player(player.client_id)));
            }
        }
        if patterns.iter().any(|pattern| pattern != "player") {
            let mobs = self.mobs.read().expect("mobs lock");
            for (entity_id, mob) in mobs.iter() {
                if *entity_id == self_id || !mob.is_alive() {
                    continue;
                }
                if !matches_code(patterns, &mob.def.code) {
                    continue;
                }
                let p = mob.position();
                let dx = p.x - position.x;
                let dy = p.y - position.y;
                let dz = p.z - position.z;
                let distance = dx * dx + dy * dy + dz * dz;
                if distance <= max_sq && best.map_or(true, |(best, _)| distance < best) {
                    best = Some((distance, TargetRef::Mob(*entity_id)));
                }
            }
        }
        best.map(|(_, target)| target)
    }

    fn wander_target(&self, position: Position, home: Position) -> Position {
        let mut rng = self.rng.lock().expect("mob rng lock");
        let angle = next_f64(&mut rng) * std::f64::consts::TAU;
        let radius = 4.0 + next_f64(&mut rng) * 12.0;
        Position {
            x: home.x + angle.cos() * radius,
            y: position.y,
            z: home.z + angle.sin() * radius,
            yaw: position.yaw,
            pitch: 0.0,
        }
    }

    fn sun_light_at(&self, position: Position) -> i32 {
        let height = self
            .world
            .rain_height_at(position.x.floor() as i32, position.z.floor() as i32)
            .unwrap_or_else(|| if self.flat { self.ground_y } else { 110 });
        if position.y + 0.2 < height as f64 {
            return 0;
        }
        let hours = self.total_hours();
        (day_light_level(hours, self.hours_per_day()) * 15.0).round() as i32
    }

    /// Match the official `EnumLightLevelType` variants used by spawn and AI
    /// conditions. Sunlight is only present above the saved rain heightmap.
    fn light_level(&self, position: Position, kind: &str) -> i32 {
        let kind = kind.to_ascii_lowercase();
        let block = self.block_light(position);
        let sun = self.sun_light_at(position);
        if kind.contains("onlyblock") {
            block
        } else if kind.contains("onlysun") || kind.contains("timeofdaysun") {
            sun
        } else if kind.contains("maxtimeofday") || kind.contains("maxlight") {
            block.max(sun)
        } else {
            block.max(sun)
        }
    }

    /// Approximate vanilla block light from nearby `LightHsv` emitters.
    /// The official client handles relighting; this is for spawn/despawn rules.
    fn block_light(&self, position: Position) -> i32 {
        let Some(assets) = self.assets.as_deref() else {
            return 0;
        };
        let cx = position.x.floor() as i32;
        let cy = position.y.floor() as i32;
        let cz = position.z.floor() as i32;
        if let Some(light) = self.light.get() {
            // Region builds take tens of ms: never build on the mob frame.
            // A miss queues a background build and this lookup falls back to
            // the nearby-emitter scan below.
            match light.cached_block_light((cx, cy, cz)) {
                Some(Some(level)) => return level as i32,
                Some(None) => {}
                None => light.prefetch((cx, cy, cz)),
            }
        }
        let mut best = 0;
        for dx in -8..=8 {
            for dy in -8..=8 {
                for dz in -8..=8 {
                    let id = crate::blocks::effective_block_for(
                        &self.world,
                        self.assets.as_deref(),
                        self.flat,
                        self.ground_y,
                        (cx + dx, cy + dy, cz + dz),
                    );
                    let Some(block) = assets.block(id) else {
                        continue;
                    };
                    let level = block.light_hsv.get(2).copied().unwrap_or(0);
                    if level <= 0 {
                        continue;
                    }
                    let distance = dx.abs().max(dy.abs()).max(dz.abs());
                    best = best.max((level - distance).max(0));
                }
            }
        }
        best
    }

    fn in_water(&self, position: Position) -> bool {
        let block = crate::blocks::effective_block_for(
            &self.world,
            self.assets.as_deref(),
            self.flat,
            self.ground_y,
            (
                position.x.floor() as i32,
                position.y.floor() as i32,
                position.z.floor() as i32,
            ),
        );
        self.assets
            .as_ref()
            .and_then(|assets| assets.block(block))
            .and_then(|block| block.code.clone())
            .is_some_and(|code| code.starts_with("water"))
    }

    fn find_land_near(&self, position: Position) -> Option<Position> {
        let mut rng = self.rng.lock().expect("mob rng lock");
        for _ in 0..12 {
            let angle = next_f64(&mut rng) * std::f64::consts::TAU;
            let radius = 4.0 + next_f64(&mut rng) * 8.0;
            let x = position.x + angle.cos() * radius;
            let z = position.z + angle.sin() * radius;
            for y in ((position.y as i32) - 4..=(position.y as i32) + 4).rev() {
                if !self.in_water(Position {
                    x,
                    y: y as f64,
                    z,
                    ..position
                }) {
                    return Some(Position {
                        x,
                        y: y as f64 + 1.0,
                        z,
                        ..position
                    });
                }
            }
        }
        None
    }

    fn find_water_near(&self, position: Position) -> Option<Position> {
        let mut rng = self.rng.lock().expect("mob rng lock");
        for _ in 0..12 {
            let angle = next_f64(&mut rng) * std::f64::consts::TAU;
            let radius = 3.0 + next_f64(&mut rng) * 10.0;
            let x = position.x + angle.cos() * radius;
            let z = position.z + angle.sin() * radius;
            for y in ((position.y as i32) - 8..=(position.y as i32) + 4).rev() {
                if self.in_water(Position {
                    x,
                    y: y as f64,
                    z,
                    ..position
                }) {
                    return Some(Position {
                        x,
                        y: y as f64,
                        z,
                        ..position
                    });
                }
            }
        }
        None
    }

    fn rng_roll(&self, probability: f64) -> bool {
        let mut rng = self.rng.lock().expect("mob rng lock");
        next_f64(&mut rng) < probability
    }

    /// Vanilla `EntityBehaviorHarvestable.dropQuantityMultiplier`.
    fn death_drop_multiplier(&self, behavior: &SavedMobBehavior) -> f32 {
        if behavior.death_reason == Some(2) || behavior.death_damage_type == Some(9) {
            return 0.5;
        }
        if behavior.death_damage_type == Some(14) {
            return 0.25;
        }
        match &behavior.death_by_entity {
            Some(code) if behavior.death_by_player.is_none() => {
                let bare = code.strip_prefix("game:").unwrap_or(code);
                self.definitions
                    .get(bare)
                    .or_else(|| self.definitions.get(code.as_str()))
                    .and_then(|def| def.attributes.get("deathByMultiplier"))
                    .and_then(serde_json::Value::as_f64)
                    .map_or(0.4, |value| value as f32)
            }
            _ => 1.0,
        }
    }

    /// Vanilla `EntityBehaviorHarvestable.GenerateDrops`.
    fn generate_harvest_drops(
        &self,
        def: &MobDefinition,
        behavior: &SavedMobBehavior,
        ctx: &HarvestContext<'_>,
    ) -> Vec<proto::ItemStack> {
        let Some(assets) = self.assets.as_ref() else {
            return Vec::new();
        };
        let mechanical = def
            .attributes
            .get("isMechanical")
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        let mut multiplier = self.death_drop_multiplier(behavior);
        if !mechanical {
            multiplier *= (ctx.stat)("animalLootDropRate");
        }
        let weight = behavior.animal_weight.unwrap_or(1.0);
        let specs: Vec<HarvestDrop> = match def
            .behavior("harvestable")
            .and_then(|config| config.get("drops"))
            .and_then(serde_json::Value::as_array)
        {
            Some(list) => list.iter().filter_map(HarvestDrop::from_json).collect(),
            None => def.drops.iter().map(HarvestDrop::from_mob_drop).collect(),
        };
        let mut rng = crate::ai::Rng::new(next_u64(&mut self.rng.lock().expect("mob rng lock")));
        let mut out = Vec::new();
        for spec in specs {
            if let Some(tool) = spec.tool {
                if ctx.active_tool != Some(tool) {
                    continue;
                }
            }
            let code = expand_companion(&spec.code, def);
            let id = if spec.item_class == 0 {
                assets.block_by_code(&code).and_then(|block| block.block_id)
            } else {
                assets.item_by_code(&code).and_then(|item| item.item_id)
            };
            let Some(id) = id else {
                continue;
            };
            let mut stack = proto::ItemStack {
                item_class: Some(spec.item_class),
                item_id: Some(id),
                stack_size: Some(1),
                attributes: None,
            };
            let mut extra = 1.0;
            if let Some(stat) = &spec.drop_mod_by_stat {
                extra = (ctx.stat)(stat);
            }
            if (ctx.has_nutrition)(&stack) {
                extra *= weight;
            }
            let mut quantity = spec.quantity;
            let value = quantity.next_float(multiplier * extra, &mut rng);
            let fraction = value - value.trunc();
            let quantity = value as i32 + i32::from(rng.next_double() < f64::from(fraction));
            if quantity <= 0 {
                continue;
            }
            let max = (ctx.max_stack_size)(&stack).max(1);
            let mut remaining = quantity;
            while remaining > max {
                stack.stack_size = Some(max);
                out.push(stack.clone());
                remaining -= max;
            }
            stack.stack_size = Some(remaining);
            out.push(stack);
            if spec.last_drop {
                break;
            }
        }
        out
    }

    /// Vanilla `EntityBehaviorActivityDriven`: pick the matching activity with
    /// the highest priority for each slot and execute its actions. Only the
    /// actions that have a server-side effect are simulated; sound/animation
    /// actions complete immediately.
    fn tick_activities(
        &self,
        mob: &Arc<Mob>,
        runtime: &mut MobRuntime,
        now: Instant,
        days: f64,
        collision: &Collision<'_>,
        players: &[Arc<crate::world::PlayerHandle>],
    ) -> Vec<(Position, Position)> {
        if !mob.def.has_behavior("activitydriven") {
            return Vec::new();
        }
        if runtime.behavior.trading_player_uid.is_some() {
            return Vec::new();
        }
        if runtime.last_hurt.elapsed() < Duration::from_secs(8) {
            return Vec::new();
        }
        if runtime
            .emotion
            .as_ref()
            .is_some_and(|(_, until)| now < *until)
        {
            return Vec::new();
        }
        if !runtime.activities.load_attempted {
            runtime.activities.load_attempted = true;
            if let Some(config) = mob.def.behavior("activitydriven") {
                if let Some(name) = behavior_string(config, "activityCollectionPath") {
                    let mut cache = self.activity_cache.lock().expect("activity cache lock");
                    let collection = cache
                        .entry(name.clone())
                        .or_insert_with(|| {
                            crate::mob_activities::load_collection(&name).map(Arc::new)
                        })
                        .clone();
                    runtime.activities.collection = collection;
                }
            }
        }
        let Some(collection) = runtime.activities.collection.clone() else {
            return Vec::new();
        };
        let position = mob.position();
        let mut cancel_moves: Vec<(Position, Position)> = Vec::new();
        if now >= runtime.activities.next_select {
            runtime.activities.next_select = now + Duration::from_millis(250);
            let mut best: HashMap<i32, (usize, f64)> = HashMap::new();
            for (index, activity) in collection.activities.iter().enumerate() {
                if !self
                    .activity_matches(mob, runtime, activity, position, days, collision, players)
                {
                    continue;
                }
                match best.get(&activity.slot) {
                    Some((_, priority)) if *priority >= activity.priority => {}
                    _ => {
                        best.insert(activity.slot, (index, activity.priority));
                    }
                }
            }
            for (slot, (index, priority)) in best {
                let current = runtime
                    .activities
                    .active
                    .get(&slot)
                    .and_then(|active| collection.activities.get(active.index))
                    .map(|activity| activity.priority)
                    .unwrap_or(f64::NEG_INFINITY);
                if priority > current {
                    if let Some(moved) =
                        self.cancel_activity_slot(mob, runtime, &collection, slot, collision)
                    {
                        cancel_moves.push(moved);
                    }
                    runtime.activities.active.insert(
                        slot,
                        ActiveActivity {
                            index,
                            action: 0,
                            action_started: now,
                            started: false,
                        },
                    );
                }
            }
        }

        let mut teleports = cancel_moves;
        let entries: Vec<(i32, usize, usize, Instant, bool)> = runtime
            .activities
            .active
            .iter()
            .map(|(slot, active)| {
                (
                    *slot,
                    active.index,
                    active.action,
                    active.action_started,
                    active.started,
                )
            })
            .collect();
        let mut starts: Vec<i32> = Vec::new();
        let offset = (
            f64::from(runtime.behavior.import_offset_x),
            f64::from(runtime.behavior.import_offset_y),
            f64::from(runtime.behavior.import_offset_z),
        );
        let mut advances: Vec<(i32, usize, usize)> = Vec::new();
        let mut replaces: Vec<(i32, usize, f64)> = Vec::new();
        let mut movement: Option<(i32, Intent, Instant)> = None;
        for (slot, index, action_index, action_started, started) in entries {
            let Some(activity) = collection.activities.get(index) else {
                advances.push((slot, index, action_index));
                continue;
            };
            let Some(action) = activity.actions.get(action_index).cloned() else {
                advances.push((slot, index, action_index));
                continue;
            };
            let elapsed = now.saturating_duration_since(action_started).as_secs_f64();
            match action {
                ActivityAction::Goto { x, y, z, radius } => {
                    let target = Position {
                        x: x + f64::from(runtime.behavior.import_offset_x),
                        y: y + f64::from(runtime.behavior.import_offset_y),
                        z: z + f64::from(runtime.behavior.import_offset_z),
                        yaw: position.yaw,
                        pitch: 0.0,
                    };
                    let dx = target.x - position.x;
                    let dy = target.y - position.y;
                    let dz = target.z - position.z;
                    let reach = radius.max(0.75);
                    if (dx * dx + dz * dz <= reach * reach && dy.abs() <= 2.5) || elapsed > 30.0 {
                        advances.push((slot, index, action_index));
                    } else {
                        movement = Some((
                            slot,
                            Intent::Wander(target),
                            now + Duration::from_millis(500),
                        ));
                    }
                }
                ActivityAction::Wait { seconds } => {
                    if elapsed >= seconds {
                        advances.push((slot, index, action_index));
                    } else {
                        movement = Some((slot, Intent::Idle, now + Duration::from_millis(250)));
                    }
                }
                ActivityAction::StandardAi { seconds } => {
                    if elapsed >= seconds {
                        advances.push((slot, index, action_index));
                    }
                }
                ActivityAction::Teleport { x, y, z, yaw } => {
                    let old = mob.position();
                    let next = Position {
                        x: x + f64::from(runtime.behavior.import_offset_x),
                        y: y + f64::from(runtime.behavior.import_offset_y),
                        z: z + f64::from(runtime.behavior.import_offset_z),
                        yaw: yaw as f32,
                        pitch: old.pitch,
                    };
                    mob.set_position(next);
                    runtime.path = None;
                    teleports.push((old, next));
                    advances.push((slot, index, action_index));
                }
                ActivityAction::Turn { yaw } => {
                    let old = mob.position();
                    let next = Position {
                        yaw: (yaw as f32).to_radians(),
                        ..old
                    };
                    mob.set_position(next);
                    teleports.push((old, next));
                    advances.push((slot, index, action_index));
                }
                ActivityAction::Equip {
                    left,
                    item_class,
                    code,
                } => {
                    if let Some(stack) = self.activity_stack(item_class, &code) {
                        let saved = SavedStack::from(&stack);
                        if left {
                            runtime.behavior.left_hand = Some(saved);
                        } else {
                            runtime.behavior.right_hand = Some(saved);
                        }
                        runtime.behavior_dirty = true;
                    }
                    advances.push((slot, index, action_index));
                }
                ActivityAction::Unequip { left } => {
                    if left {
                        runtime.behavior.left_hand = None;
                    } else {
                        runtime.behavior.right_hand = None;
                    }
                    runtime.behavior_dirty = true;
                    advances.push((slot, index, action_index));
                }
                ActivityAction::StartActivity {
                    codes,
                    slot: target_slot,
                    priority,
                } => {
                    if !codes.is_empty() {
                        let code = &codes[next_u64(&mut self.rng.lock().expect("mob rng lock"))
                            as usize
                            % codes.len()];
                        if let Some((target_index, target)) = collection
                            .activities
                            .iter()
                            .enumerate()
                            .find(|(_, activity)| activity.code == *code)
                        {
                            replaces.push((
                                target_slot.unwrap_or(target.slot),
                                target_index,
                                priority.unwrap_or(target.priority),
                            ));
                        }
                    }
                    advances.push((slot, index, action_index));
                }
                ActivityAction::ActivateBlock {
                    code,
                    range,
                    exact,
                    opened,
                    close_ms,
                } => {
                    if let Some(target) =
                        self.activate_block_target(position, code.as_deref(), range, exact, offset)
                    {
                        let old = mob.position();
                        let dx = f64::from(target.0) + 0.5 - old.x;
                        let dz = f64::from(target.2) + 0.5 - old.z;
                        let next = Position {
                            yaw: (dx as f32).atan2(dz as f32),
                            ..old
                        };
                        mob.set_position(next);
                        teleports.push((old, next));
                        self.block_activations
                            .lock()
                            .expect("block activations lock")
                            .push((target, opened, close_ms, mob.entity_id));
                    }
                    advances.push((slot, index, action_index));
                }
                ActivityAction::MountBlock { code, range, exact } => {
                    if !started {
                        starts.push(slot);
                        if runtime.behavior.mounted_block.is_none() {
                            let seat = match exact {
                                Some((x, y, z)) => {
                                    let pos = (
                                        x + runtime.behavior.import_offset_x,
                                        y + runtime.behavior.import_offset_y,
                                        z + runtime.behavior.import_offset_z,
                                    );
                                    self.bed_seat_at(pos, collision)
                                        .map(|_| pos)
                                        .into_iter()
                                        .collect()
                                }
                                None => {
                                    self.mountable_beds(position, code.as_deref(), range, collision)
                                }
                            };
                            for pos in seat {
                                if let Some(moved) = self.mount_bed(mob, runtime, pos, collision) {
                                    teleports.push(moved);
                                    break;
                                }
                            }
                        }
                    }
                    if runtime.behavior.mounted_block.is_some() {
                        advances.push((slot, index, action_index));
                    }
                }
                ActivityAction::Unmount => {
                    if let Some(moved) = self.unmount_bed(mob, runtime, collision) {
                        teleports.push(moved);
                    }
                    advances.push((slot, index, action_index));
                }
                ActivityAction::SetVar {
                    scope,
                    op,
                    name,
                    value,
                } => {
                    match op.as_str() {
                        "set" => self.set_activity_variable(runtime, scope, &name, value),
                        "incrementby" | "decrementby" => {
                            let current = self
                                .activity_variable(runtime, scope, &name)
                                .unwrap_or_default();
                            let sign = if op == "decrementby" { -1.0 } else { 1.0 };
                            let next = cs_to_double(&current) + sign * cs_to_double(&value);
                            self.set_activity_variable(
                                runtime,
                                scope,
                                &name,
                                cs_double_string(next),
                            );
                        }
                        _ => {}
                    }
                    advances.push((slot, index, action_index));
                }
                ActivityAction::Instant => advances.push((slot, index, action_index)),
            }
        }
        for slot in starts {
            if let Some(active) = runtime.activities.active.get_mut(&slot) {
                active.started = true;
            }
        }
        for (slot, index, action_index) in advances {
            let Some(active) = runtime.activities.active.get(&slot) else {
                continue;
            };
            if active.index != index || active.action != action_index {
                continue;
            }
            let finished = collection
                .activities
                .get(index)
                .is_none_or(|activity| action_index + 1 >= activity.actions.len());
            if finished {
                if let Some(active) = runtime.activities.active.remove(&slot) {
                    if let Some(activity) = collection.activities.get(active.index) {
                        runtime.behavior.last_activity = Some(activity.code.clone());
                        runtime.behavior_dirty = true;
                    }
                }
            } else if let Some(active) = runtime.activities.active.get_mut(&slot) {
                active.action += 1;
                active.action_started = now;
                active.started = false;
            }
        }
        for (slot, index, priority) in replaces {
            if collection.activities.get(index).is_some() {
                let current = runtime
                    .activities
                    .active
                    .get(&slot)
                    .and_then(|active| collection.activities.get(active.index))
                    .map(|activity| activity.priority)
                    .unwrap_or(f64::NEG_INFINITY);
                if priority > current || priority < 0.0 {
                    if let Some(moved) =
                        self.cancel_activity_slot(mob, runtime, &collection, slot, collision)
                    {
                        teleports.push(moved);
                    }
                    runtime.activities.active.insert(
                        slot,
                        ActiveActivity {
                            index,
                            action: 0,
                            action_started: now,
                            started: false,
                        },
                    );
                }
            }
        }
        if let Some((_, intent, until)) = movement {
            runtime.intent = intent;
            runtime.intent_until = until;
        }
        teleports
    }

    fn activity_block_code(&self, pos: (i32, i32, i32)) -> Option<(i32, String)> {
        let id = crate::blocks::effective_block_for(
            &self.world,
            self.assets.as_deref(),
            self.flat,
            self.ground_y,
            pos,
        );
        let code = self.assets.as_deref()?.block(id)?.code.clone()?;
        Some((id, code))
    }

    /// `ActivateBlockAction.getTarget`.
    fn activate_block_target(
        &self,
        from: Position,
        code: Option<&str>,
        range: f64,
        exact: (f64, f64, f64),
        offset: (f64, f64, f64),
    ) -> Option<(i32, i32, i32)> {
        if (exact.0 * exact.0 + exact.1 * exact.1 + exact.2 * exact.2).sqrt() > 0.0 {
            let target = (exact.0 + offset.0, exact.1 + offset.1, exact.2 + offset.2);
            let dx = target.0 - from.x;
            let dy = target.1 - from.y;
            let dz = target.2 - from.z;
            return ((dx * dx + dy * dy + dz * dz).sqrt() < range).then(|| {
                (
                    target.0.floor() as i32,
                    target.1.floor() as i32,
                    target.2.floor() as i32,
                )
            });
        }
        let code = code?;
        let range = (range as f32).clamp(-10.0, 10.0) as f64;
        let a = (
            (from.x - range).floor() as i32,
            (from.y - 1.0).floor() as i32,
            (from.z - range).floor() as i32,
        );
        let b = (
            (from.x + range).floor() as i32,
            (from.y + 1.0).floor() as i32,
            (from.z + range).floor() as i32,
        );
        let bounds = |a: i32, b: i32| (a.min(b).max(0), a.max(b).max(0));
        let (min_x, max_x) = bounds(a.0, b.0);
        let (min_y, max_y) = bounds(a.1, b.1);
        let (min_z, max_z) = bounds(a.2, b.2);
        // `WalkBlocks(centerOrder: true)` keeps overwriting the result, so
        // the last match in center order wins.
        let mut target = None;
        for x in center_order(min_x, max_x) {
            for y in center_order(min_y, max_y) {
                for z in center_order(min_z, max_z) {
                    if self
                        .activity_block_code((x, y, z))
                        .is_some_and(|(_, block)| wildcard_match(code, &block))
                    {
                        target = Some((x, y, z));
                    }
                }
            }
        }
        target
    }

    /// `BlockEntityBed.Position` for the bed head at `pos` (only head blocks
    /// carry the bed entity that is the `IMountableSeat`).
    fn bed_seat_at(&self, pos: (i32, i32, i32), collision: &Collision<'_>) -> Option<Position> {
        let (id, code) = self.activity_block_code(pos)?;
        let parts: Vec<&str> = code.split('-').collect();
        if parts.first() != Some(&"bed") || parts.len() < 3 || parts[parts.len() - 2] != "head" {
            return None;
        }
        let facing = parts[parts.len() - 1];
        let y2 = collision
            .block_boxes(pos.0, pos.1, pos.2, id)
            .first()
            .map(|cube| cube.y2)
            .unwrap_or(0.5);
        let (angle_index, dx, dz) = match facing {
            "north" => (1.0, 0.5, 0.0),
            "east" => (0.0, 1.0, 0.5),
            "south" => (3.0, 0.5, 1.0),
            "west" => (2.0, 0.0, 0.5),
            _ => return None,
        };
        Some(Position {
            x: f64::from(pos.0) + dx,
            y: f64::from(pos.1) + y2,
            z: f64::from(pos.2) + dz,
            yaw: (angle_index * std::f64::consts::FRAC_PI_2 + std::f64::consts::FRAC_PI_2) as f32,
            pitch: 0.0,
        })
    }

    /// `MountBlockAction.searchMountable` (`SearchBlocks`, ascending x/y/z).
    fn mountable_beds(
        &self,
        from: Position,
        code: Option<&str>,
        range: f64,
        collision: &Collision<'_>,
    ) -> Vec<(i32, i32, i32)> {
        let Some(code) = code else {
            return Vec::new();
        };
        let range = range.clamp(-64.0, 64.0);
        let a = (
            (from.x - range).floor() as i32,
            (from.y - 1.0).floor() as i32,
            (from.z - range).floor() as i32,
        );
        let b = (
            (from.x + range).floor() as i32,
            (from.y + 1.0).floor() as i32,
            (from.z + range).floor() as i32,
        );
        let mut found = Vec::new();
        for x in a.0.min(b.0).max(0)..=a.0.max(b.0).max(0) {
            for y in a.1.min(b.1).max(0)..=a.1.max(b.1).max(0) {
                for z in a.2.min(b.2).max(0)..=a.2.max(b.2).max(0) {
                    let pos = (x, y, z);
                    if self
                        .activity_block_code(pos)
                        .is_some_and(|(_, block)| wildcard_match(code, &block))
                        && self.bed_seat_at(pos, collision).is_some()
                    {
                        found.push(pos);
                    }
                }
            }
        }
        found
    }

    /// `EntityAgent.TryMount` on a bed (`BlockEntityBed.CanMount`/`DidMount`),
    /// then `TaskManager.StopTasks` and `StopAllMovement`.
    fn mount_bed(
        &self,
        mob: &Arc<Mob>,
        runtime: &mut MobRuntime,
        pos: (i32, i32, i32),
        collision: &Collision<'_>,
    ) -> Option<(Position, Position)> {
        let seat = self.bed_seat_at(pos, collision)?;
        {
            let mut mounts = self.bed_mounts.lock().expect("bed mounts lock");
            if mounts.get(&pos).is_some_and(|id| *id != mob.entity_id) {
                return None;
            }
            mounts.insert(pos, mob.entity_id);
        }
        runtime.behavior.mounted_block = Some(pos);
        runtime.behavior_dirty = true;
        runtime.active_task = None;
        runtime.path = None;
        runtime.intent = Intent::Idle;
        let old = mob.position();
        mob.set_position(seat);
        Some((old, seat))
    }

    /// `EntityAgent.TryUnmount` from a bed (`BlockEntityBed.DidUnmount`).
    fn unmount_bed(
        &self,
        mob: &Arc<Mob>,
        runtime: &mut MobRuntime,
        collision: &Collision<'_>,
    ) -> Option<(Position, Position)> {
        let pos = runtime.behavior.mounted_block.take()?;
        runtime.behavior_dirty = true;
        {
            let mut mounts = self.bed_mounts.lock().expect("bed mounts lock");
            if mounts.get(&pos) == Some(&mob.entity_id) {
                mounts.remove(&pos);
            }
        }
        let (_, code) = self.activity_block_code(pos)?;
        if self.bed_seat_at(pos, collision).is_none() {
            // `blockBroken`: no teleport.
            return None;
        }
        let facing = code.rsplit('-').next().unwrap_or("");
        let (fx, fz) = horizontal_facing_vector(facing)?;
        let feet = (pos.0 + fx, pos.1, pos.2 + fz);
        let half_width = mob.def.hitbox_x / 2.0;
        let height = mob.def.hitbox_y;
        let old = mob.position();
        for (dx, dz) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
            for base in [pos, feet] {
                let x = f64::from(base.0 + dx) + 0.5;
                let y = f64::from(base.1) + 0.001;
                let z = f64::from(base.2 + dz) + 0.5;
                if !collision.collides_box(x, y, z, half_width, 0.0, height) {
                    let next = Position {
                        x,
                        y: y % 32768.0,
                        z,
                        ..old
                    };
                    mob.set_position(next);
                    return Some((old, next));
                }
            }
        }
        None
    }

    /// `EntityActivity.Cancel`: the current action's `Cancel`
    /// (`MountBlockAction.Cancel` unmounts).
    fn cancel_activity_slot(
        &self,
        mob: &Arc<Mob>,
        runtime: &mut MobRuntime,
        collection: &ActivityCollection,
        slot: i32,
        collision: &Collision<'_>,
    ) -> Option<(Position, Position)> {
        let active = runtime.activities.active.get(&slot)?;
        let action = collection
            .activities
            .get(active.index)?
            .actions
            .get(active.action)?;
        if matches!(action, ActivityAction::MountBlock { .. }) {
            return self.unmount_bed(mob, runtime, collision);
        }
        None
    }

    /// `VariablesModSystem.GetVariable` for a non-player entity.
    fn activity_variable(&self, runtime: &MobRuntime, scope: i32, name: &str) -> Option<String> {
        match scope {
            crate::variables::SCOPE_ENTITY => runtime.behavior.variables.get(name).cloned(),
            crate::variables::SCOPE_GLOBAL => self.variables.get()?.global(name),
            // Group scope reads the entity's `groupCode` watched attribute,
            // which no vanilla entity sets; player scopes need a player.
            _ => None,
        }
    }

    /// `VariablesModSystem.SetVariable` for a non-player entity.
    fn set_activity_variable(
        &self,
        runtime: &mut MobRuntime,
        scope: i32,
        name: &str,
        value: String,
    ) {
        match scope {
            crate::variables::SCOPE_ENTITY => {
                runtime.behavior.variables.insert(name.to_string(), value);
                runtime.behavior_dirty = true;
            }
            crate::variables::SCOPE_GLOBAL => {
                if let Some(variables) = self.variables.get() {
                    variables.set_global(name, value);
                }
            }
            _ => {}
        }
    }

    pub fn set_variables(&self, variables: Arc<crate::variables::VariablesSystem>) {
        let _ = self.variables.set(variables);
    }

    /// Current temporal storm strength (`SystemTemporalStability.StormStrength`).
    pub fn set_storm_strength(&self, strength: f32) {
        self.storm_strength
            .store(strength.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }

    fn storm_strength(&self) -> f32 {
        f32::from_bits(
            self.storm_strength
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Block activations queued by `ActivateBlockAction`, applied by the
    /// server loop: `(pos, opened, closeAfterMs, entityId)`.
    pub fn take_block_activations(&self) -> Vec<BlockActivation> {
        std::mem::take(
            &mut *self
                .block_activations
                .lock()
                .expect("block activations lock"),
        )
    }

    fn activity_matches(
        &self,
        mob: &Arc<Mob>,
        runtime: &MobRuntime,
        activity: &crate::mob_activities::Activity,
        position: Position,
        days: f64,
        collision: &Collision<'_>,
        players: &[Arc<crate::world::PlayerHandle>],
    ) -> bool {
        let mut result = activity.conditions_and;
        for condition in &activity.conditions {
            let ok = self
                .activity_condition(mob, runtime, condition, position, days, collision, players);
            if activity.conditions_and {
                result &= ok;
                if !result {
                    break;
                }
            } else {
                result |= ok;
                if result {
                    break;
                }
            }
        }
        result
    }

    fn activity_condition(
        &self,
        mob: &Arc<Mob>,
        runtime: &MobRuntime,
        condition: &ActivityCondition,
        position: Position,
        days: f64,
        collision: &Collision<'_>,
        players: &[Arc<crate::world::PlayerHandle>],
    ) -> bool {
        let invert = match condition {
            ActivityCondition::TimeOfDay { invert, .. }
            | ActivityCondition::PositionVicinity { invert, .. }
            | ActivityCondition::Coordinate { invert, .. }
            | ActivityCondition::Held { invert, .. }
            | ActivityCondition::EmotionState { invert, .. }
            | ActivityCondition::Temperature { invert, .. }
            | ActivityCondition::Month { invert, .. }
            | ActivityCondition::LightLevel { invert, .. }
            | ActivityCondition::AfterActivity { invert, .. }
            | ActivityCondition::Random { invert, .. }
            | ActivityCondition::BlockVicinity { invert, .. }
            | ActivityCondition::EntityVicinity { invert, .. }
            | ActivityCondition::Mounted { invert, .. }
            | ActivityCondition::TemporalStorm { invert }
            | ActivityCondition::Variable { invert, .. }
            | ActivityCondition::Dressed { invert, .. }
            | ActivityCondition::Animation { invert, .. }
            | ActivityCondition::Unknown { invert } => *invert,
        };
        let offset = (
            f64::from(runtime.behavior.import_offset_x),
            f64::from(runtime.behavior.import_offset_y),
            f64::from(runtime.behavior.import_offset_z),
        );
        let raw = match condition {
            ActivityCondition::TimeOfDay { min, max, .. } => {
                let hour = self.total_hours() % self.hours_per_day().max(1.0);
                if max < min {
                    hour >= *min || hour <= *max
                } else {
                    hour >= *min && hour <= *max
                }
            }
            ActivityCondition::PositionVicinity {
                x,
                y,
                z,
                range,
                yrange,
                ..
            } => {
                let dx = position.x - (x + offset.0);
                let dy = position.y - (y + offset.1);
                let dz = position.z - (z + offset.2);
                if *yrange >= 0.0 {
                    (dx * dx + dz * dz).sqrt() < *range && dy.abs() < *yrange
                } else {
                    (dx * dx + dy * dy + dz * dz).sqrt() < *range
                }
            }
            ActivityCondition::Coordinate { axis, value, .. } => match axis {
                0 => position.x < value + offset.0,
                1 => position.y < value + offset.1,
                2 => position.z < value + offset.2,
                _ => false,
            },
            ActivityCondition::Held { code, .. } => {
                let code = strip_game_prefix(code);
                runtime
                    .behavior
                    .left_hand
                    .iter()
                    .chain(runtime.behavior.right_hand.iter())
                    .filter_map(|stack| self.saved_stack_code(stack))
                    .any(|held| wildcard_match(&code, &held))
            }
            ActivityCondition::EmotionState { states, .. } => runtime
                .emotion
                .as_ref()
                .is_some_and(|(code, _)| states.iter().any(|state| wildcard_match(state, code))),
            ActivityCondition::Temperature { below, .. } => self
                .world
                .climate_at(
                    position.x.floor() as i32,
                    position.y.floor() as i32,
                    position.z.floor() as i32,
                )
                .is_some_and(|climate| f64::from(climate.worldgen_temperature) < *below),
            ActivityCondition::Month { months, .. } => {
                let days_per_month = 9.0;
                let month = ((days / days_per_month).floor() as i32 % 12) + 1;
                months.contains(&month)
            }
            ActivityCondition::LightLevel { min, max, kind, .. } => {
                let kind = light_level_type_name(kind);
                let level = self.light_level(position, &kind) as f64;
                level >= *min && level <= *max
            }
            ActivityCondition::AfterActivity { activities, .. } => {
                activities.iter().any(|activity| {
                    runtime.behavior.last_activity.as_deref() == Some(activity.as_str())
                })
            }
            ActivityCondition::Random { chance, .. } => (self.rng_unit() as f64) < *chance,
            ActivityCondition::BlockVicinity { code, range, .. } => {
                self.activity_block_near(position, code, *range)
            }
            ActivityCondition::EntityVicinity { code, range, .. } => {
                let range_sq = range * range;
                players.iter().any(|player| {
                    if !player.is_ready() {
                        return false;
                    }
                    let p = player.position();
                    let dx = p.x - position.x;
                    let dy = p.y - position.y;
                    let dz = p.z - position.z;
                    dx * dx + dy * dy + dz * dz <= range_sq
                        && wildcard_match(&strip_game_prefix(code), "player")
                }) || self.mobs.read().expect("mobs lock").values().any(|other| {
                    if other.entity_id == mob.entity_id {
                        return false;
                    }
                    let p = other.position();
                    let dx = p.x - position.x;
                    let dy = p.y - position.y;
                    let dz = p.z - position.z;
                    dx * dx + dy * dy + dz * dz <= range_sq
                        && wildcard_match(&strip_game_prefix(code), &other.def.code)
                })
            }
            ActivityCondition::Mounted { code, .. } => {
                let code = strip_game_prefix(code);
                runtime
                    .behavior
                    .mounted_block
                    .and_then(|pos| self.activity_block_code(pos))
                    .is_some_and(|(_, block)| wildcard_match(&code, &block))
            }
            ActivityCondition::TemporalStorm { .. } => self.storm_strength() > 0.0,
            ActivityCondition::Variable {
                scope,
                name,
                comparison,
                value,
                ..
            } => {
                let mut now_value = self
                    .activity_variable(runtime, *scope, name)
                    .unwrap_or_default();
                if now_value.is_empty() {
                    now_value = "0".to_string();
                }
                match comparison.as_str() {
                    ">" => cs_to_double(&now_value) > cs_to_double(value),
                    "<" => cs_to_double(&now_value) < cs_to_double(value),
                    "==" => now_value == *value,
                    _ => false,
                }
            }
            ActivityCondition::Dressed { code, .. } => {
                let code = strip_game_prefix(code);
                runtime.behavior.wearables.iter().flatten().any(|stack| {
                    self.saved_stack_code(stack)
                        .is_some_and(|held| wildcard_match(&code, &held))
                })
            }
            ActivityCondition::Animation { codes, .. } => codes.iter().any(|code| {
                let crc = animation_crc(code);
                runtime
                    .last_animation
                    .iter()
                    .any(|(entry, _)| *entry == crc)
            }),
            ActivityCondition::Unknown { .. } => false,
        };
        let _ = collision;
        if invert {
            !raw
        } else {
            raw
        }
    }

    fn saved_stack_code(&self, stack: &SavedStack) -> Option<String> {
        let assets = self.assets.as_deref()?;
        if stack.item_class == 0 {
            assets
                .block(stack.item_id)
                .and_then(|block| block.code.clone())
        } else {
            assets
                .item(stack.item_id)
                .and_then(|item| item.code.clone())
        }
    }

    fn activity_block_near(&self, position: Position, code: &str, range: f64) -> bool {
        let range = range.clamp(0.0, 10.0) as i32;
        let code = strip_game_prefix(code);
        let base_x = position.x.floor() as i32;
        let base_y = position.y.floor() as i32;
        let base_z = position.z.floor() as i32;
        for dy in -1..=1 {
            for dz in -range..=range {
                for dx in -range..=range {
                    let id = crate::blocks::effective_block_for(
                        &self.world,
                        self.assets.as_deref(),
                        self.flat,
                        self.ground_y,
                        (base_x + dx, base_y + dy, base_z + dz),
                    );
                    if self
                        .assets
                        .as_deref()
                        .and_then(|assets| assets.block(id))
                        .and_then(|block| block.code.as_deref())
                        .is_some_and(|block| wildcard_match(&code, block))
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// `EntityPlayerBot.OnEntitySpawn`: `TryGiveItemStack` of every
    /// `attributes.inventory` stack into the `InventoryGear` of
    /// `EntityBehaviorSeraphInventory`.
    fn playerbot_spawn_gear(&self, def: &MobDefinition) -> Vec<Option<SavedStack>> {
        let mut gear = vec![None; crate::npc::GEAR_SLOTS];
        let Some(entries) = def.attributes.get("inventory").and_then(|v| v.as_array()) else {
            return gear;
        };
        for entry in entries {
            let class = match entry.get("type").and_then(|v| v.as_str()) {
                Some("block") => 0,
                _ => 1,
            };
            let Some(code) = entry.get("code").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(mut stack) = self.activity_stack(class, code) else {
                continue;
            };
            if let Some(size) = entry.get("quantity").and_then(|v| v.as_i64()) {
                stack.stack_size = Some(size as i32);
            }
            let category = self.stack_clothes_category(&stack);
            if let Some(slot) = crate::npc::gear_slot_for(&gear, category.as_deref()) {
                gear[slot] = Some(SavedStack::from(&stack));
            }
        }
        gear
    }

    /// `attributes.clothescategory` of an item or block.
    fn stack_clothes_category(&self, stack: &proto::ItemStack) -> Option<String> {
        let assets = self.assets.as_deref()?;
        let text = match stack.item_class {
            Some(0) => assets.block(stack.item_id?)?.attributes.as_deref(),
            _ => assets.item(stack.item_id?)?.attributes.as_deref(),
        }?;
        let json: serde_json::Value = serde_json::from_str(text).ok()?;
        json.get("clothescategory")?.as_str().map(str::to_string)
    }

    /// `HeldRightTpIdleAnimation`/`HeldLeftTpIdleAnimation` of a stack.
    fn held_tp_idle_animation(&self, stack: &SavedStack, left: bool) -> Option<String> {
        let assets = self.assets.as_deref()?;
        let anim = if stack.item_class == 0 {
            let block = assets.block(stack.item_id)?;
            if left {
                block.held_left_tp_idle_animation.clone()
            } else {
                block.held_right_tp_idle_animation.clone()
            }
        } else {
            let item = assets.item(stack.item_id)?;
            if left {
                item.held_left_tp_idle_animation.clone()
            } else {
                item.held_right_tp_idle_animation.clone()
            }
        };
        anim.filter(|a| !a.is_empty())
    }

    fn activity_stack(&self, item_class: i32, code: &str) -> Option<proto::ItemStack> {
        let assets = self.assets.as_deref()?;
        let code = strip_game_prefix(code);
        let id = if item_class == 0 {
            assets.block_by_code(&code)?.block_id?
        } else {
            assets.item_by_code(&code)?.item_id?
        };
        Some(proto::ItemStack {
            item_class: Some(item_class),
            item_id: Some(id),
            stack_size: Some(1),
            attributes: None,
        })
    }

    fn try_natural_spawn(
        &self,
        players: &[Arc<crate::world::PlayerHandle>],
        collision: &Collision<'_>,
        is_day: bool,
        result: &mut MobStep,
    ) {
        if self.count() >= self.cap {
            return;
        }
        let now = Instant::now();
        {
            let mut last = self.last_natural_spawn.lock().expect("natural spawn lock");
            if now.duration_since(*last) < Duration::from_secs(2) {
                return;
            }
            *last = now;
        }
        for player in players {
            if !player.is_ready()
                || !player.alive.load(Ordering::Acquire)
                || player.game_mode() != 1
            {
                continue;
            }
            let center = player.position();
            let nearby = self
                .mobs
                .read()
                .expect("mobs lock")
                .values()
                .filter(|mob| {
                    let p = mob.position();
                    let dx = p.x - center.x;
                    let dy = p.y - center.y;
                    let dz = p.z - center.z;
                    dx * dx + dy * dy + dz * dz <= 128.0 * 128.0
                })
                .count();
            if nearby >= self.per_player {
                continue;
            }
            let near_water = self.near_water(center);
            let climate = self.world.climate_at(
                center.x.floor() as i32,
                center.y.floor() as i32,
                center.z.floor() as i32,
            );
            let forest = self
                .world
                .forest_at(center.x.floor() as i32, center.z.floor() as i32);
            let shrubs = self
                .world
                .shrub_at(center.x.floor() as i32, center.z.floor() as i32);
            let mut candidates: Vec<(&Arc<MobDefinition>, f64)> = Vec::new();
            let grace_days = 5.0;
            let total_days = self.total_days();
            for def in &self.natural {
                let Some(spawn) = &def.spawn else {
                    continue;
                };
                if spawn.max_quantity <= 0 && spawn.max_group_code.is_none() {
                    continue;
                }
                if let Some(climate) = &climate {
                    // Vanilla `SpawnConditions.climate`: polar bears and other
                    // climate-locked animals must not spawn in temperate or
                    // warm regions.
                    if climate.worldgen_temperature < spawn.min_temp
                        || climate.worldgen_temperature > spawn.max_temp
                        || climate.rainfall < spawn.min_rain
                        || climate.rainfall > spawn.max_rain
                    {
                        continue;
                    }
                    if let Some(forest) = forest {
                        if forest < spawn.min_forest || forest > spawn.max_forest {
                            continue;
                        }
                    }
                    if let Some(shrubs) = shrubs {
                        if shrubs < spawn.min_shrubs || shrubs > spawn.max_shrubs {
                            continue;
                        }
                        if spawn.min_forest_or_shrubs > 0.0
                            && forest.unwrap_or(0.0).max(shrubs) < spawn.min_forest_or_shrubs
                        {
                            continue;
                        }
                    }
                }
                if (def.hostile || def.spawn_group.as_deref() == Some("hostile"))
                    && total_days < grace_days
                {
                    continue;
                }
                if def.hostile || def.spawn_group.as_deref() == Some("hostile") {
                    if is_day || spawn.max_light < 0 {
                        continue;
                    }
                } else if !is_day && !def.aquatic && !def.flying {
                    // Passive land animals are mostly day-active.
                    if self.rng_roll(0.7) {
                        continue;
                    }
                }
                if def.aquatic && !near_water {
                    continue;
                }
                if def.flying && is_day == false {
                    continue;
                }
                let weight = def.weight.max(20.0) as f64;
                let chance = (spawn.chance as f64).max(0.00001).sqrt();
                candidates.push((def, weight * chance));
            }
            if candidates.is_empty() {
                continue;
            }
            let total: f64 = candidates.iter().map(|(_, score)| *score).sum();
            if total <= 0.0 {
                continue;
            }
            let mut roll = next_f64(&mut self.rng.lock().expect("mob rng lock")) * total;
            let mut chosen = candidates.last().unwrap().0;
            for (def, score) in &candidates {
                if roll <= *score {
                    chosen = def;
                    break;
                }
                roll -= *score;
            }
            let Some(spawn) = &chosen.spawn else {
                continue;
            };
            let max_quantity = spawn.max_quantity.max(1) as usize;
            if max_quantity > 0 {
                let group_code = spawn
                    .max_group_code
                    .as_deref()
                    .map(|pattern| expand_companion(pattern, chosen))
                    .unwrap_or_else(|| chosen.code.clone());
                let count = self
                    .mobs
                    .read()
                    .expect("mobs lock")
                    .values()
                    .filter(|mob| {
                        if !wildcard_match(&group_code, &mob.def.code) {
                            return false;
                        }
                        let p = mob.position();
                        let dx = p.x - center.x;
                        let dy = p.y - center.y;
                        let dz = p.z - center.z;
                        dx * dx + dy * dy + dz * dz <= 128.0 * 128.0
                    })
                    .count();
                if count >= max_quantity {
                    continue;
                }
            }
            let exact_count = self
                .mobs
                .read()
                .expect("mobs lock")
                .values()
                .filter(|mob| mob.def.code == chosen.code)
                .count();
            let cap_mul = (1.0
                + (players.len().saturating_sub(1)) as f32
                    * self.spawn_cap_player_scaling
                    * spawn.spawn_cap_player_scaling)
                .max(1.0);
            let exact_cap = (spawn.max_quantity.max(1) as f32 * cap_mul.max(1.0)) as usize;
            if exact_count >= exact_cap {
                continue;
            }
            let distance = spawn.min_distance.max(16) as f64
                + next_f64(&mut self.rng.lock().expect("mob rng lock")) * 24.0;
            let mut group = spawn.group_avg.round() as usize;
            if spawn.group_var > 0.0 {
                group = (group as f32
                    + (next_f64(&mut self.rng.lock().expect("mob rng lock")) as f32 - 0.5)
                        * spawn.group_var)
                    .round()
                    .max(1.0) as usize;
            }
            let remaining = self.per_player.saturating_sub(nearby);
            if remaining == 0 {
                continue;
            }
            group = group.clamp(1, 4).min(remaining);
            let Some(position) = self.find_spawn_position(center, distance, chosen, collision)
            else {
                continue;
            };
            let sea = self.sea_level.max(1) as f64;
            let sky = self
                .world
                .official()
                .map(|official| official.info().map_size_y.max(self.sea_level + 1))
                .unwrap_or(256) as f64
                - sea;
            let y_rel = if position.y > sea {
                1.0 + (position.y - sea) / sky.max(1.0)
            } else {
                (position.y / sea).max(0.0)
            };
            if (y_rel as f32) < spawn.min_y || (y_rel as f32) > spawn.max_y {
                continue;
            }
            let light = self.light_level(position, &spawn.light_level_type);
            if spawn.max_light >= 0 && light > spawn.max_light {
                continue;
            }
            if spawn.min_light > 0 && light < spawn.min_light {
                continue;
            }
            let spawned = self.spawn_group(&chosen.code, position, group);
            for spawn in &spawned {
                result.moved.push((
                    spawn.entity_id,
                    spawn.position,
                    spawn.position,
                    (0.0, 0.0, 0.0),
                ));
            }
            for companion in &spawn.companions {
                let companion = expand_companion(companion, chosen);
                if self.definition(&companion).is_some() && self.count() < self.cap {
                    self.spawn_group(&companion, position, 1);
                }
            }
        }
    }

    fn alarm_herd(
        &self,
        position: Position,
        self_id: i64,
        herd_id: i64,
        target: TargetRef,
        radius: f64,
    ) {
        let radius_sq = radius * radius;
        let ids: Vec<i64> = {
            let mobs = self.mobs.read().expect("mobs lock");
            mobs.values()
                .filter(|mob| {
                    if mob.entity_id == self_id || !mob.is_alive() {
                        return false;
                    }
                    let p = mob.position();
                    let dx = p.x - position.x;
                    let dy = p.y - position.y;
                    let dz = p.z - position.z;
                    dx * dx + dy * dy + dz * dz <= radius_sq
                })
                .map(|mob| mob.entity_id)
                .collect()
        };
        let mut pending = self.pending_alarms.lock().expect("pending alarms lock");
        let until = Instant::now() + Duration::from_secs(20);
        for id in ids {
            pending.push((id, Intent::Seek(target), until));
        }
    }

    fn alarm_nearby(&self, position: Position, self_id: i64, target: TargetRef, radius: f64) {
        let radius_sq = radius * radius;
        let ids: Vec<i64> = {
            let mobs = self.mobs.read().expect("mobs lock");
            mobs.values()
                .filter(|mob| {
                    if mob.entity_id == self_id || !mob.def.hostile || !mob.is_alive() {
                        return false;
                    }
                    let p = mob.position();
                    let dx = p.x - position.x;
                    let dy = p.y - position.y;
                    let dz = p.z - position.z;
                    dx * dx + dy * dy + dz * dz <= radius_sq
                })
                .map(|mob| mob.entity_id)
                .collect()
        };
        let mut pending = self.pending_alarms.lock().expect("pending alarms lock");
        let until = Instant::now() + Duration::from_secs(20);
        for id in ids {
            pending.push((id, Intent::Seek(target), until));
        }
    }

    fn apply_pending_alarms(&self) {
        let alarms = {
            let mut pending = self.pending_alarms.lock().expect("pending alarms lock");
            std::mem::take(&mut *pending)
        };
        if alarms.is_empty() {
            return;
        }
        let mobs = self.mobs.read().expect("mobs lock");
        for (id, intent, until) in alarms {
            let Some(mob) = mobs.get(&id) else {
                continue;
            };
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            if runtime.alive {
                runtime.intent = intent.clone();
                runtime.intent_until = until;
                runtime.next_ai = Instant::now();
                runtime.next_ai_seconds = runtime.ai_seconds;
            }
        }
    }

    fn is_free_spawn_space(&self, block_id: i32, inside: &[String]) -> bool {
        if block_id == 0 {
            return true;
        }
        if inside.is_empty() {
            return false;
        }
        let Some(code) = self
            .assets
            .as_ref()
            .and_then(|assets| assets.block(block_id))
            .and_then(|block| block.code.as_deref())
        else {
            return false;
        };
        inside.iter().any(|pattern| wildcard_match(pattern, code))
    }

    fn near_water(&self, center: Position) -> bool {
        for radius in [4.0, 8.0, 12.0, 16.0] {
            for index in 0..12 {
                let angle = index as f64 * std::f64::consts::TAU / 12.0;
                let position = Position {
                    x: center.x + angle.cos() * radius,
                    y: center.y - 2.0,
                    z: center.z + angle.sin() * radius,
                    yaw: 0.0,
                    pitch: 0.0,
                };
                if self.in_water(position) {
                    return true;
                }
            }
        }
        false
    }

    fn find_spawn_position(
        &self,
        center: Position,
        distance: f64,
        def: &MobDefinition,
        collision: &Collision<'_>,
    ) -> Option<Position> {
        let inside = def
            .spawn
            .as_ref()
            .map(|spawn| spawn.inside.as_slice())
            .unwrap_or(&[]);
        let mut rng = self.rng.lock().expect("mob rng lock");
        for _ in 0..16 {
            let angle = next_f64(&mut rng) * std::f64::consts::TAU;
            let radius = distance + next_f64(&mut rng) * 8.0;
            let x = center.x + angle.cos() * radius;
            let z = center.z + angle.sin() * radius;
            if def.aquatic {
                for y in ((center.y as i32) - 16..=(center.y as i32) + 2).rev() {
                    let pos = Position {
                        x,
                        y: y as f64 + 0.2,
                        z,
                        yaw: 0.0,
                        pitch: 0.0,
                    };
                    if !self.in_water(pos) {
                        continue;
                    }
                    let habitat = def
                        .spawn
                        .as_ref()
                        .map(|spawn| spawn.habitat_size)
                        .unwrap_or(0);
                    if habitat > 0 {
                        let inside_ok = [
                            (0, 0, -habitat),
                            (habitat, 0, 0),
                            (-habitat, 0, 0),
                            (0, 0, habitat),
                        ]
                        .into_iter()
                        .all(|(dx, dy, dz)| {
                            let id = crate::blocks::effective_block_for(
                                &self.world,
                                self.assets.as_deref(),
                                self.flat,
                                self.ground_y,
                                (
                                    (x.floor() as i32) + dx,
                                    (y as i32) + dy,
                                    (z.floor() as i32) + dz,
                                ),
                            );
                            self.is_free_spawn_space(id, inside)
                        });
                        if !inside_ok {
                            continue;
                        }
                    }
                    return Some(pos);
                }
                continue;
            }
            if def.flying {
                let y = center.y + 2.0 + next_f64(&mut rng) * 6.0;
                let pos = Position {
                    x,
                    y,
                    z,
                    yaw: 0.0,
                    pitch: 0.0,
                };
                let block = crate::blocks::effective_block_for(
                    &self.world,
                    self.assets.as_deref(),
                    self.flat,
                    self.ground_y,
                    (x.floor() as i32, y.floor() as i32, z.floor() as i32),
                );
                if !self.in_water(pos) && self.is_free_spawn_space(block, inside) {
                    return Some(pos);
                }
                continue;
            }
            let surface = def.spawn.as_ref().is_some_and(|spawn| spawn.surface);
            let high = (center.y as i32) + 28;
            let low = (center.y as i32) - 40;
            let scan_high = if surface {
                high
            } else {
                low + (next_u64(&mut rng) % (high - low + 1) as u64) as i32
            };
            let scan_low = if surface {
                low
            } else {
                (scan_high - 6).max(low)
            };
            for y in (scan_low..=scan_high).rev() {
                let block = crate::blocks::effective_block_for(
                    &self.world,
                    self.assets.as_deref(),
                    self.flat,
                    self.ground_y,
                    (x.floor() as i32, y, z.floor() as i32),
                );
                if block == 0 {
                    continue;
                }
                let solid = collision.solid_at_point(x, y as f64 + 0.5, z);
                if !solid {
                    continue;
                }
                let above = crate::blocks::effective_block_for(
                    &self.world,
                    self.assets.as_deref(),
                    self.flat,
                    self.ground_y,
                    (x.floor() as i32, y + 1, z.floor() as i32),
                );
                let above2 = crate::blocks::effective_block_for(
                    &self.world,
                    self.assets.as_deref(),
                    self.flat,
                    self.ground_y,
                    (x.floor() as i32, y + 2, z.floor() as i32),
                );
                if self.is_free_spawn_space(above, inside)
                    && self.is_free_spawn_space(above2, inside)
                {
                    return Some(Position {
                        x,
                        y: y as f64 + 1.0,
                        z,
                        yaw: 0.0,
                        pitch: 0.0,
                    });
                }
            }
        }
        None
    }
}

/// Behavior updates that mirror the official `EntityBehavior*` game tick
/// handlers. Returns true when the entity was removed (grown, despawned or
/// died) and must not run AI or physics this step.
impl MobManager {
    #[allow(clippy::too_many_arguments)]
    fn update_lifecycle(
        &self,
        mob: &Arc<Mob>,
        runtime: &mut MobRuntime,
        active: bool,
        players: &[Arc<crate::world::PlayerHandle>],
        dt: f64,
        now: Instant,
        hours: f64,
        days: f64,
        result: &mut MobStep,
    ) -> bool {
        // EntityBehaviorBreathe: skipped while inactive, oxygen every tick,
        // air re-checked once a second (`breathAccum > 1`). The eye is below
        // the water surface when the eye block is a liquid.
        if active && mob.def.has_behavior("breathe") {
            let has_air = runtime.behavior.has_air;
            if has_air {
                runtime.behavior.oxygen =
                    (runtime.behavior.oxygen + dt as f32 * 10_000.0).min(40_000.0);
            } else {
                runtime.behavior.oxygen = (runtime.behavior.oxygen - dt as f32 * 1000.0).max(0.0);
                if runtime.behavior.oxygen <= 0.0 {
                    runtime.breath_damage_accum += dt as f32;
                    if runtime.breath_damage_accum >= 0.75 {
                        runtime.breath_damage_accum = 0.0;
                        runtime.health -= 0.5;
                    }
                    if runtime.health <= 0.0 {
                        runtime.health = 0.0;
                        runtime.alive = false;
                        runtime.death_at = Some(now);
                        runtime.behavior.dead_total_hours = hours;
                        return true;
                    }
                }
            }
            runtime.breath_accum += dt as f32;
            if runtime.breath_accum > 1.0 {
                runtime.breath_accum = 0.0;
                let position = mob.position();
                let eye = Position {
                    y: position.y + mob.def.eye_height.max(mob.def.hitbox_y * 0.9),
                    ..position
                };
                let has_air = !self.in_water(eye);
                if runtime.behavior.has_air != has_air {
                    runtime.behavior.has_air = has_air;
                    runtime.behavior_dirty = true;
                }
            }
        }

        // Fire/lava contact. Vanilla entities do not have a dedicated
        // burning behavior for most mobs, but fire blocks damage them.
        runtime.fire_damage_accum += dt as f32;
        if runtime.fire_damage_accum >= 1.0 {
            runtime.fire_damage_accum = 0.0;
            if let Some(assets) = self.assets.as_deref() {
                let feet = crate::blocks::effective_block_for(
                    &self.world,
                    Some(assets),
                    self.flat,
                    self.ground_y,
                    (
                        mob.position().x.floor() as i32,
                        mob.position().y.floor() as i32,
                        mob.position().z.floor() as i32,
                    ),
                );
                let in_fire = assets
                    .block(feet)
                    .and_then(|block| block.code.as_deref())
                    .is_some_and(|code| {
                        code.starts_with("fire")
                            || code.starts_with("lava")
                            || code.starts_with("ember")
                    });
                if in_fire {
                    runtime.health -= 1.0;
                    runtime.behavior_dirty = true;
                    if runtime.health <= 0.0 {
                        runtime.health = 0.0;
                        runtime.alive = false;
                        runtime.death_at = Some(now);
                        runtime.behavior.dead_total_hours = hours;
                        return true;
                    }
                }
            }
        }

        // EntityBehaviorMortallyWoundable.
        if let Some(config) = mob.def.behavior("mortallywoundable") {
            let when_below = behavior_number(config, "whenBelowHealth").unwrap_or(5.0) as f32;
            let remain_hours = behavior_number(config, "remainAliveHours").unwrap_or(24.0);
            let heal_required =
                behavior_number(config, "healingRequiredForRescue").unwrap_or(15.0) as f32;
            if runtime.behavior.health_state == 0
                && runtime.health <= when_below
                && runtime.health > 0.0
            {
                runtime.behavior.health_state = 2; // MortallyWounded
                runtime.behavior.mortally_wounded_hours = hours;
                runtime.intent = Intent::Idle;
                runtime.active_task = None;
                runtime.path = None;
            } else if runtime.behavior.health_state == 2 {
                if runtime.health >= heal_required {
                    runtime.behavior.health_state = 0;
                    runtime.behavior.health_healed = 0.0;
                    runtime.behavior.health_damaged = 0.0;
                } else if hours > runtime.behavior.mortally_wounded_hours + remain_hours {
                    runtime.health = 0.0;
                    runtime.alive = false;
                    runtime.death_at = Some(now);
                    runtime.behavior.dead_total_hours = hours;
                    return true;
                }
            }
        }

        // EntityBehaviorRideable saddle breaking. The official server lets
        // the player ride for four seconds, then throws them off (and often
        // hurts them) before counting the attempt.
        if let Some(client_id) = runtime.behavior.mounted_by {
            if let Some(config) = mob.def.behavior("rideable") {
                let breaks = runtime.behavior.remaining_saddle_breaks;
                if breaks > 0 {
                    if runtime
                        .mounted_at
                        .is_some_and(|at| now.duration_since(at) >= Duration::from_secs(4))
                    {
                        if self.rng_roll(0.5) {
                            result.attacks.push(MobAttack {
                                mob_code: mob.def.code.clone(),
                                target_client_id: client_id,
                                damage: 1.0 + self.rng_unit() as f32 * 2.0,
                                source_pos: None,
                                knockback_strength: 1.0,
                                ignore_inv_frames: false,
                            });
                        }
                        runtime.behavior.mounted_by = None;
                        runtime.mounted_at = None;
                        let interval =
                            behavior_number(config, "saddleBreakDayInterval").unwrap_or(0.0);
                        if days - runtime.behavior.last_saddle_break_days > interval as f64 {
                            runtime.behavior.remaining_saddle_breaks -= 1;
                            runtime.behavior.last_saddle_break_days = days;
                            runtime.behavior_dirty = true;
                        }
                        if runtime.behavior.remaining_saddle_breaks <= 0 {
                            if let Some(code) = behavior_string(config, "tamedEntityCode") {
                                let code = expand_entity_code(&code, &mob.def);
                                if self.definition(&code).is_some() {
                                    let mut next = runtime.behavior.clone();
                                    next.remaining_saddle_breaks = 0;
                                    next.mounted_by = None;
                                    next.spawn_total_hours = hours;
                                    result.spawned.push((code, mob.position(), next));
                                    result.despawned.push((mob.entity_id, mob.position()));
                                    runtime.alive = false;
                                    return true;
                                }
                            }
                        }
                    }
                }
            }
        }

        // EntityBehaviorGrow: spawn the adult and remove the child.
        if let Some(config) = mob.def.behavior("grow") {
            let hours_to_grow = behavior_number(config, "hoursToGrow").unwrap_or(96.0);
            let or_portions =
                behavior_number(config, "orPortionsEatenForGrowing").unwrap_or(12.0) as f32;
            let fed_codes = behavior_strings(config, "fedAdultEntityCodes");
            let was_fed = !fed_codes.is_empty() && runtime.behavior.saturation >= or_portions;
            let codes = if was_fed {
                fed_codes
            } else {
                behavior_strings(config, "adultEntityCodes")
            };
            let old_enough = hours - runtime.behavior.spawn_total_hours >= hours_to_grow as f64;
            if (old_enough || was_fed) && !codes.is_empty() {
                let mut rng = self.rng.lock().expect("mob rng lock");
                let code =
                    expand_entity_code(&codes[next_u64(&mut rng) as usize % codes.len()], &mob.def);
                drop(rng);
                if self.definition(&code).is_some() {
                    let mut next = runtime.behavior.clone();
                    next.spawn_total_hours = hours;
                    next.pregnant = false;
                    next.pregnancy_start_days = 0.0;
                    next.sitting = false;
                    next.mounted_by = None;
                    next.lead_holder = None;
                    next.oxygen = 40_000.0;
                    next.health_state = 0;
                    result.spawned.push((code, mob.position(), next));
                    result.despawned.push((mob.entity_id, mob.position()));
                    runtime.alive = false;
                    return true;
                }
            }
        }

        if now >= runtime.next_behavior_check
            && runtime.alive
            && runtime.health < mob.def.max_health
            && runtime.behavior.saturation >= 1.0
            && runtime.last_hurt.elapsed() > Duration::from_secs(8)
        {
            runtime.health = (runtime.health + 0.25).min(mob.def.max_health);
            runtime.behavior_dirty = true;
        }

        if now >= runtime.next_behavior_check && mob.def.has_behavior("antlergrowth") {
            self.update_antler(mob, runtime, days, result);
        }

        // EntityBehaviorMultiply / MultiplyBase. Vanilla checks every 3 s.
        if now >= runtime.next_behavior_check {
            runtime.next_behavior_check = now + Duration::from_secs(3);
            if let Some(config) = mob.def.behavior("multiply") {
                let pregnancy_days = behavior_number(config, "pregnancyDays").unwrap_or(3.0);
                let portions =
                    behavior_number(config, "portionsEatenForMultiply").unwrap_or(3.0) as f32;
                if runtime.behavior.pregnant {
                    if days - runtime.behavior.pregnancy_start_days > pregnancy_days {
                        let min = behavior_number(config, "spawnQuantityMin").unwrap_or(1.0);
                        let max = behavior_number(config, "spawnQuantityMax")
                            .unwrap_or(2.0)
                            .max(min);
                        let mut q = {
                            let mut rng = self.rng.lock().expect("mob rng lock");
                            min + next_f64(&mut rng) * (max - min)
                        };
                        let child_codes = behavior_strings(config, "spawnEntityCodes");
                        let mut spawned = 0usize;
                        while q >= 1.0 || self.rng_roll(q.max(0.0)) {
                            q -= 1.0;
                            if spawned >= 16 || child_codes.is_empty() {
                                break;
                            }
                            let code = {
                                let mut rng = self.rng.lock().expect("mob rng lock");
                                let code =
                                    &child_codes[next_u64(&mut rng) as usize % child_codes.len()];
                                expand_entity_code(code, &mob.def)
                            };
                            if self.definition(&code).is_none() {
                                continue;
                            }
                            let mut child = SavedMobBehavior::default();
                            child.generation = runtime.behavior.generation.saturating_add(1);
                            child.herd_id = runtime.behavior.herd_id;
                            child.spawn_total_hours = hours;
                            child.last_birth_days = -9999.0;
                            let cooldown_min =
                                behavior_number(config, "multiplyCooldownDaysMin").unwrap_or(6.0);
                            let cooldown_max = behavior_number(config, "multiplyCooldownDaysMax")
                                .unwrap_or(12.0)
                                .max(cooldown_min);
                            child.multiply_cooldown_days = days
                                + cooldown_min
                                + self.rng_unit() * (cooldown_max - cooldown_min);
                            child.oxygen = if self
                                .definition(&code)
                                .is_some_and(|def| def.has_behavior("breathe"))
                            {
                                40_000.0
                            } else {
                                0.0
                            };
                            let mut offset = Position {
                                x: mob.position().x + (self.rng_unit() - 0.5) * 0.1,
                                z: mob.position().z + (self.rng_unit() - 0.5) * 0.1,
                                ..mob.position()
                            };
                            offset.y = mob.position().y;
                            result.spawned.push((code, offset, child));
                            spawned += 1;
                        }
                        runtime.behavior.pregnant = false;
                        runtime.behavior.last_birth_days = days;
                        runtime.behavior_dirty = true;
                        runtime.behavior.multiply_cooldown_days = days
                            + behavior_number(config, "multiplyCooldownDaysMin").unwrap_or(6.0)
                            + self.rng_unit()
                                * (behavior_number(config, "multiplyCooldownDaysMax")
                                    .unwrap_or(12.0)
                                    - behavior_number(config, "multiplyCooldownDaysMin")
                                        .unwrap_or(6.0));
                    }
                } else if runtime.behavior.saturation >= portions
                    && days >= runtime.behavior.multiply_cooldown_days
                    && self.rng_roll(0.06)
                {
                    let mut required = behavior_strings(config, "requiresNearbyEntityCodes");
                    if required.is_empty() {
                        if let Some(code) = behavior_string(config, "requiresNearbyEntityCode") {
                            required.push(code);
                        }
                    }
                    let range = behavior_number(config, "requiresNearbyEntityRange").unwrap_or(5.0);
                    let required: Vec<String> = required
                        .iter()
                        .map(|pattern| expand_entity_code(pattern, &mob.def))
                        .collect();
                    if required.is_empty()
                        || self.has_nearby_mate(mob, &required, range, runtime.behavior.saturation)
                    {
                        if self.rng_roll(0.2) {
                            runtime.behavior.saturation =
                                (runtime.behavior.saturation - 1.0).max(0.0);
                        } else {
                            runtime.behavior.saturation =
                                (runtime.behavior.saturation - portions).max(0.0);
                            runtime.behavior.pregnant = true;
                            runtime.behavior.pregnancy_start_days = days;
                            runtime.behavior_dirty = true;
                        }
                    }
                }
            }
        }

        if mob.def.has_behavior("milkable") {
            runtime.behavior.stress_level =
                (runtime.behavior.stress_level - dt as f32 * 0.01).max(0.0);
        }

        if let Some(client_id) = runtime.behavior.lead_holder {
            if self.world.player(client_id).is_none() {
                runtime.behavior.lead_holder = None;
                runtime.behavior_dirty = true;
                self.stop_rope_visual(mob.entity_id);
            }
        }
        if let Some(client_id) = runtime.behavior.mounted_by {
            if self.world.player(client_id).is_none() {
                runtime.behavior.mounted_by = None;
                runtime.behavior_dirty = true;
            }
        }

        // EntityBehaviorDespawn. Missing distances mean "ignore"; the
        // minSeconds timer is real time while neither light nor player keeps
        // the entity alive.
        if vanilla::supported(&mob.def) {
            if self.vanilla_despawn(mob, runtime, players, dt as f32) {
                result.despawned.push((mob.entity_id, mob.position()));
                runtime.alive = false;
                return true;
            }
        } else if now.duration_since(runtime.last_despawn_check) > Duration::from_secs(5) {
            runtime.last_despawn_check = now;
            if let Some(rule) = &mob.def.despawn {
                if rule.after_days > 0.0 && days > runtime.behavior.despawn_total_days {
                    result.despawned.push((mob.entity_id, mob.position()));
                    runtime.alive = false;
                    return true;
                }
                let position = mob.position();
                let player_ok = rule.min_player_distance >= 0.0
                    && players.iter().any(|player| {
                        if !player.is_ready() || !player.alive.load(Ordering::Acquire) {
                            return false;
                        }
                        let p = player.position();
                        let dx = p.x - position.x;
                        let dy = p.y - position.y;
                        let dz = p.z - position.z;
                        dx * dx + dy * dy + dz * dz
                            <= rule.min_player_distance * rule.min_player_distance
                    });
                let light_ok = rule.below_light_level >= 0
                    && self.light_level(position, "MaxLight") >= rule.below_light_level;
                if player_ok || light_ok {
                    runtime.despawn_seconds = 0.0;
                } else {
                    runtime.despawn_seconds += 5.0;
                    if runtime.despawn_seconds >= rule.min_seconds.max(0.0) as f32 {
                        result.despawned.push((mob.entity_id, position));
                        runtime.alive = false;
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn set_animal_weight_climate(
        &self,
        harsh_winters: bool,
        temperature_at_days: Arc<dyn Fn(Position, f64) -> f32 + Send + Sync>,
    ) {
        self.harsh_winters.store(harsh_winters, Ordering::Relaxed);
        let _ = self.temperature_at_days.set(temperature_at_days);
    }

    /// Vanilla `EntityBehaviorHarvestable.OnGameTick`: every 1.5 s, advance
    /// the animal weight in 3-hour steps (at most one month per update).
    /// Fed animals gain weight, animals that went four months without a
    /// meal lose 0.003 per step while the temperature is at or below zero,
    /// down to the 0.5 minimum.
    fn update_animal_weight(&self, mob: &Arc<Mob>, runtime: &mut MobRuntime, dt: f32) {
        let Some(config) = mob.def.behavior("harvestable") else {
            return;
        };
        runtime.weight_accum += dt;
        if runtime.weight_accum <= 1.5 {
            return;
        }
        runtime.weight_accum = 0.0;
        let fixed = config
            .get("fixedweight")
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        if !self.harsh_winters.load(Ordering::Relaxed) || fixed {
            if runtime.behavior.animal_weight != Some(1.0) {
                runtime.behavior.animal_weight = Some(1.0);
                runtime.behavior_dirty = true;
            }
            return;
        }
        let hours_per_day = self.hours_per_day();
        let days_per_month = 9.0;
        let mut start_hours = runtime.behavior.last_weight_update_hours.unwrap_or(1.0);
        let total_hours = self
            .total_hours()
            .min(start_hours + hours_per_day * days_per_month);
        if start_hours >= total_hours - 1.0 {
            return;
        }
        let last_eaten = runtime.behavior.last_meal_hours.unwrap_or(-9999.0);
        let four_months = 4.0 * days_per_month * hours_per_day;
        let one_week = 7.0 * hours_per_day;
        let position = mob.position();
        let mut weight = runtime.behavior.animal_weight.unwrap_or(1.0);
        let previous = weight;
        let step = 3.0f32;
        let temperature = self.temperature_at_days.get().cloned();
        loop {
            start_hours += f64::from(step);
            let mut meal_diff = start_hours - last_eaten;
            if meal_diff < 0.0 {
                meal_diff = four_months;
            }
            if meal_diff >= four_months {
                if weight <= 0.5 {
                    start_hours = total_hours;
                    break;
                }
                let Some(temperature) = temperature.as_ref() else {
                    return;
                };
                if temperature(position, start_hours / hours_per_day) <= 0.0 {
                    weight = (weight - step * 0.001).max(0.5);
                }
            } else {
                let ate_recently = meal_diff < one_week;
                weight = (weight + step * (0.001 + if ate_recently { 0.05 } else { 0.0 })).min(1.0);
            }
            if start_hours >= total_hours - 1.0 {
                break;
            }
        }
        if weight != previous {
            runtime.behavior.animal_weight = Some(weight);
        }
        runtime.behavior.last_weight_update_hours = Some(start_hours);
        runtime.behavior_dirty = true;
    }

    /// `Entity.Die` death watched attributes (`deathReason`,
    /// `deathDamageType`, `deathByEntity`, `deathByPlayer`).
    fn record_death(
        &self,
        runtime: &mut MobRuntime,
        source: i32,
        damage_type: i32,
        attacker: Option<TargetRef>,
    ) {
        runtime.behavior.death_reason = Some(source);
        runtime.behavior.death_damage_type = Some(damage_type);
        runtime.behavior.death_by_entity = None;
        runtime.behavior.death_by_player = None;
        match attacker {
            Some(TargetRef::Player(client)) => {
                runtime.behavior.death_by_entity = Some("game:player".to_string());
                runtime.behavior.death_by_player =
                    self.world.player(client).map(|player| player.name.clone());
            }
            Some(TargetRef::Mob(id)) => {
                runtime.behavior.death_by_entity =
                    self.mobs.read().expect("mobs lock").get(&id).map(|other| {
                        if other.def.code.contains(':') {
                            other.def.code.clone()
                        } else {
                            format!("game:{}", other.def.code)
                        }
                    });
            }
            None => {}
        }
        runtime.behavior_dirty = true;
    }

    fn rng_unit(&self) -> f64 {
        let mut rng = self.rng.lock().expect("mob rng lock");
        next_f64(&mut rng)
    }

    fn update_antler(
        &self,
        mob: &Arc<Mob>,
        runtime: &mut MobRuntime,
        days: f64,
        result: &mut MobStep,
    ) {
        let Some(config) = mob.def.behavior("antlergrowth") else {
            return;
        };
        let variants = behavior_strings(config, "variants");
        if variants.is_empty() {
            return;
        }
        if runtime.behavior.antler_max_growth <= 0 {
            let mut rng = self.rng.lock().expect("mob rng lock");
            let count = variants.len() as u64;
            let first = (next_u64(&mut rng) % count) as i32;
            let second = (next_u64(&mut rng) % count) as i32;
            runtime.behavior.antler_max_growth = (first + second) / 2;
        }
        let begin = behavior_number(config, "beginGrowMonth").unwrap_or(-1.0);
        let grow = behavior_number(config, "growDurationMonths").unwrap_or(0.0);
        let grown = behavior_number(config, "grownDurationMonths").unwrap_or(0.0);
        let shed = behavior_number(config, "shedDurationMonths").unwrap_or(0.0);
        let days_per_month = 9.0;
        let age_days = (days - runtime.behavior.antler_birth_days).max(0.0);
        let mut stage = -1i32;
        let mut shedding = false;
        if begin < 0.0 {
            if grow > 0.0 {
                let max = runtime.behavior.antler_max_growth.max(1) as f64;
                stage = ((age_days / days_per_month) / (grow * max) * max) as i32;
                stage = stage.clamp(0, runtime.behavior.antler_max_growth);
            }
        } else {
            let total_months = days / days_per_month;
            let year = (total_months / 12.0).floor() * 12.0;
            let mid = begin + grow / 2.0;
            let mut distance = total_months - (year + mid);
            while distance > 6.0 {
                distance -= 12.0;
            }
            while distance < -6.0 {
                distance += 12.0;
            }
            if distance > grow / 2.0 + grown + shed {
                stage = -1;
            } else {
                let rel = ((distance + grow / 2.0) / grow.max(0.01)).clamp(0.0, 1.0);
                stage = (rel * runtime.behavior.antler_max_growth.max(1) as f64).round() as i32;
                shedding = distance > grow / 2.0 + grown;
            }
        }
        let wanted = if stage < 0 || shedding {
            None
        } else {
            let variant = &variants[stage.clamp(0, variants.len() as i32 - 1) as usize];
            let base = behavior_string(config, "itemBaseName").unwrap_or_else(|| {
                format!(
                    "antler-{}",
                    mob.def
                        .variants
                        .get("type")
                        .map(String::as_str)
                        .unwrap_or("elk")
                )
            });
            let code = format!("{base}-{variant}");
            self.assets
                .as_ref()
                .and_then(|assets| assets.item_by_code(&code))
                .and_then(|item| item.item_id)
                .map(|item_id| proto::ItemStack {
                    item_class: Some(1),
                    item_id: Some(item_id),
                    stack_size: Some(1),
                    attributes: None,
                })
        };
        let current_code = runtime.behavior.antler.as_ref().and_then(|stack| {
            self.assets
                .as_ref()
                .and_then(|assets| assets.item(stack.item_id))
                .and_then(|item| item.code.clone())
        });
        let wanted_code = wanted.as_ref().and_then(|stack| {
            self.assets
                .as_ref()
                .and_then(|assets| assets.item(stack.item_id.unwrap_or(0)))
                .and_then(|item| item.code.clone())
        });
        if wanted_code != current_code {
            if wanted.is_none() && runtime.behavior.antler.is_some() {
                if !behavior_bool(config, "noItemDrop") {
                    if let Some(old) = runtime.behavior.antler.as_ref() {
                        result.loot.push(((old).into(), mob.position()));
                    }
                }
                runtime.behavior.antler_last_shed_days = days;
            }
            runtime.behavior.antler = wanted.as_ref().map(SavedStack::from);
            runtime.behavior_dirty = true;
        }
    }

    fn has_nearby_mate(
        &self,
        mob: &Arc<Mob>,
        patterns: &[String],
        range: f64,
        own_saturation: f32,
    ) -> bool {
        let position = mob.position();
        let range_sq = range * range;
        let mobs = self.mobs.read().expect("mobs lock");
        for other in mobs.values() {
            if other.entity_id == mob.entity_id || !matches_code(patterns, &other.def.code) {
                continue;
            }
            let p = other.position();
            let dx = p.x - position.x;
            let dy = p.y - position.y;
            let dz = p.z - position.z;
            if dx * dx + dy * dy + dz * dz > range_sq {
                continue;
            }
            let Ok(runtime) = other.runtime.try_lock() else {
                continue;
            };
            if runtime.alive && (runtime.behavior.saturation >= 1.0 || own_saturation >= 1.0) {
                return true;
            }
        }
        false
    }
}

fn pb_key(out: &mut Vec<u8>, field: u32, wire: u32) {
    pb_varint(out, u64::from(field << 3 | wire));
}

fn pb_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn pb_int(out: &mut Vec<u8>, field: u32, value: i32) {
    pb_key(out, field, 0);
    pb_varint(out, value as u64);
}

fn pb_long(out: &mut Vec<u8>, field: u32, value: i64) {
    pb_key(out, field, 0);
    pb_varint(out, value as u64);
}

fn pb_bool(out: &mut Vec<u8>, field: u32, value: bool) {
    pb_key(out, field, 0);
    pb_varint(out, u64::from(value));
}

fn pb_float(out: &mut Vec<u8>, field: u32, value: f32) {
    pb_key(out, field, 5);
    out.extend_from_slice(&value.to_le_bytes());
}

fn pb_double(out: &mut Vec<u8>, field: u32, value: f64) {
    pb_key(out, field, 1);
    out.extend_from_slice(&value.to_le_bytes());
}

fn pb_string(out: &mut Vec<u8>, field: u32, value: &str) {
    pb_key(out, field, 2);
    pb_varint(out, value.len() as u64);
    out.extend_from_slice(value.as_bytes());
}

fn pb_message(out: &mut Vec<u8>, field: u32, value: &[u8]) {
    pb_key(out, field, 2);
    pb_varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

fn vec3d(value: (f64, f64, f64)) -> Vec<u8> {
    let mut out = Vec::new();
    pb_double(&mut out, 1, value.0);
    pb_double(&mut out, 2, value.1);
    pb_double(&mut out, 3, value.2);
    out
}

fn vec3f(value: (f32, f32, f32)) -> Vec<u8> {
    let mut out = Vec::new();
    pb_float(&mut out, 1, value.0);
    pb_float(&mut out, 2, value.1);
    pb_float(&mut out, 3, value.2);
    out
}

fn cloth_point(
    index: i32,
    position: (f64, f64, f64),
    pinned_entity: i64,
    player_uid: &str,
    offset: (f32, f32, f32),
) -> Vec<u8> {
    let mut out = Vec::new();
    pb_int(&mut out, 1, index);
    pb_float(&mut out, 2, 1.0);
    pb_float(&mut out, 3, 1.0);
    pb_message(&mut out, 4, &vec3d(position));
    pb_message(&mut out, 5, &vec3f((0.0, 0.0, 0.0)));
    pb_message(&mut out, 6, &vec3f((0.0, 0.0, 0.0)));
    pb_float(&mut out, 7, 1.0);
    pb_bool(&mut out, 8, pinned_entity != 0);
    pb_long(&mut out, 9, pinned_entity);
    pb_message(&mut out, 11, &vec3f(offset));
    pb_float(&mut out, 12, 0.0);
    if !player_uid.is_empty() {
        pb_string(&mut out, 13, player_uid);
    }
    pb_bool(&mut out, 14, false);
    out
}

fn cloth_constraint(a: i32, b: i32, distance: f64) -> Vec<u8> {
    let mut out = Vec::new();
    pb_int(&mut out, 1, a);
    pb_int(&mut out, 2, b);
    pb_float(&mut out, 3, (distance * distance) as f32);
    out
}

fn cloth_system_packet(
    cloth_id: i32,
    player_entity_id: i64,
    player_uid: &str,
    mob_entity_id: i64,
    player_position: Position,
    mob_position: Position,
) -> Vec<u8> {
    let start = (
        player_position.x,
        player_position.y + 1.2,
        player_position.z,
    );
    let end = (mob_position.x, mob_position.y + 0.6, mob_position.z);
    let mut point_list = Vec::new();
    pb_message(
        &mut point_list,
        1,
        &cloth_point(0, start, player_entity_id, player_uid, (0.2, 0.0, 0.2)),
    );
    pb_message(
        &mut point_list,
        1,
        &cloth_point(1, end, mob_entity_id, "", (0.0, 0.5, 0.0)),
    );
    let distance =
        ((end.0 - start.0).powi(2) + (end.1 - start.1).powi(2) + (end.2 - start.2).powi(2)).sqrt();
    let constraint = cloth_constraint(0, 1, distance.max(0.1));
    let mut system = Vec::new();
    pb_int(&mut system, 1, cloth_id);
    pb_int(&mut system, 2, 0); // EnumClothType.Rope
    pb_message(&mut system, 3, &point_list);
    pb_message(&mut system, 4, &constraint);
    pb_bool(&mut system, 5, true);
    pb_bool(&mut system, 6, true);
    pb_bool(&mut system, 7, true);
    pb_float(&mut system, 8, 1.0);
    let mut packet = Vec::new();
    pb_message(&mut packet, 1, &system);
    packet
}

fn unregister_cloth_packet(ids: &[i32]) -> Vec<u8> {
    let mut out = Vec::new();
    for id in ids {
        pb_int(&mut out, 1, *id);
    }
    out
}

thread_local! {
    /// Catalog fields already parsed during this `load_catalog`, keyed by
    /// field type and JSON text.
    static CATALOG_INTERNER: std::cell::RefCell<
        HashMap<(std::any::TypeId, String), Box<dyn std::any::Any>>,
    > = std::cell::RefCell::new(HashMap::new());
}

/// Deserializes a catalog field once per distinct JSON text and shares it:
/// mob variants repeat the same tasks, behaviors and animation tables, and
/// a parsed copy per variant cost tens of megabytes.
fn interned<'de, D, T>(deserializer: D) -> std::result::Result<Arc<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + 'static,
{
    use serde::de::Error;
    let raw = serde_json::Value::deserialize(deserializer)?;
    let key = (std::any::TypeId::of::<T>(), raw.to_string());
    if let Some(found) = CATALOG_INTERNER.with(|interner| {
        interner
            .borrow()
            .get(&key)
            .and_then(|value| value.downcast_ref::<Arc<T>>().cloned())
    }) {
        return Ok(found);
    }
    let value = Arc::new(serde_json::from_value::<T>(raw).map_err(D::Error::custom)?);
    CATALOG_INTERNER.with(|interner| {
        interner
            .borrow_mut()
            .insert(key, Box::new(Arc::clone(&value)));
    });
    Ok(value)
}

fn load_catalog(path: &Path) -> Result<HashMap<String, Arc<MobDefinition>>> {
    let data = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let parsed: serde_json::Result<Vec<MobDefinition>> = serde_json::from_slice(&data);
    CATALOG_INTERNER.with(|interner| interner.borrow_mut().clear());
    let definitions = parsed.with_context(|| format!("parse {}", path.display()))?;
    let mut out = HashMap::with_capacity(definitions.len());
    for definition in definitions {
        out.insert(definition.code.clone(), Arc::new(definition));
    }
    Ok(out)
}

fn wearable_slot_configs(def: &MobDefinition) -> Vec<serde_json::Value> {
    let Some(config) = def
        .behavior("rideableaccessories")
        .or_else(|| def.behavior("attachable"))
    else {
        return Vec::new();
    };
    config_value(config, "wearableSlots")
        .and_then(|slots| slots.as_array())
        .cloned()
        .unwrap_or_default()
}

fn build_mob_data(
    entity_id: i64,
    def: &MobDefinition,
    position: Position,
    motion: (f64, f64, f64),
    health: f32,
    alive: bool,
    harvested: bool,
    harvest_inv: &[Option<proto::ItemStack>],
    behavior: &SavedMobBehavior,
    now_hours: f64,
) -> Vec<u8> {
    let mut tree = Tree::new();
    tree.push((
        "entityDead".to_string(),
        Attr::Int(if alive { 0 } else { 1 }),
    ));
    if !behavior.variables.is_empty() {
        // `VariablesModSystem` entity-scope variables.
        tree.push((
            "variables".to_string(),
            Attr::Tree(
                behavior
                    .variables
                    .iter()
                    .map(|(name, value)| (name.clone(), Attr::Str(value.clone())))
                    .collect(),
            ),
        ));
    }
    if let Some((x, y, z)) = behavior.mounted_block {
        // `BlockEntityBed.MountableToTreeAttributes`.
        tree.push((
            "mountedOn".to_string(),
            Attr::Tree(vec![
                ("className".to_string(), Attr::Str("bed".to_string())),
                ("posx".to_string(), Attr::Int(x)),
                ("posy".to_string(), Attr::Int(y)),
                ("posz".to_string(), Attr::Int(z)),
            ]),
        ));
    }
    if def.class == "EntityEidolon" {
        tree.push(("showHealthbar".to_string(), Attr::Bool(false)));
    } else if def.class == "EntityErel" {
        tree.push((
            "showHealthbar".to_string(),
            Attr::Bool(behavior.show_healthbar),
        ));
        tree.push(("annoyed".to_string(), Attr::Bool(behavior.annoyed)));
        tree.push((
            "lastannoyedtotaldays".to_string(),
            Attr::Double(if behavior.annoyed {
                behavior.last_annoyed_days
            } else {
                -9999999.0
            }),
        ));
    }
    if harvested {
        tree.push(("harvested".to_string(), Attr::Int(1)));
        tree.push(("dropsgenerated".to_string(), Attr::Int(1)));
        // The client's EntityBehaviorHarvestable reads qslots and expands its
        // local inventory before the InventoryContents packet arrives.
        let slots = harvest_inv
            .iter()
            .enumerate()
            .filter_map(|(slot, stack)| {
                stack.as_ref().map(|stack| {
                    (
                        slot.to_string(),
                        Attr::ItemStack(Some(crate::treeattr::ItemStackAttr::from_proto(stack))),
                    )
                })
            })
            .collect();
        tree.push((
            "harvestableInv".to_string(),
            Attr::Tree(vec![
                ("qslots".to_string(), Attr::Int(harvest_inv.len() as i32)),
                ("slots".to_string(), Attr::Tree(slots)),
            ]),
        ));
    }
    tree.push((
        "health".to_string(),
        Attr::Tree(vec![
            ("currenthealth".to_string(), Attr::Float(health)),
            ("maxhealth".to_string(), Attr::Float(def.max_health)),
            ("basemaxhealth".to_string(), Attr::Float(def.max_health)),
            ("previousHealthValue".to_string(), Attr::Float(health)),
        ]),
    ));
    tree.push(("headYaw".to_string(), Attr::Float(position.yaw)));
    tree.push(("headPitch".to_string(), Attr::Float(position.pitch)));
    // `Entity.ReceiveDamage`. The client's EntityBehaviorHealth listener on
    // `onHurt` flashes the entity red when `onHurtCounter` changes; it runs
    // for full attribute packets as well as partial updates.
    if behavior.hurt_counter != 0 {
        tree.push((
            "onHurtCounter".to_string(),
            Attr::Int(behavior.hurt_counter),
        ));
        tree.push(("onHurt".to_string(), Attr::Float(behavior.on_hurt)));
        tree.push(("onHurtDir".to_string(), Attr::Float(behavior.on_hurt_dir)));
        tree.push(("kbdirX".to_string(), Attr::Double(behavior.kb_dir[0])));
        tree.push(("kbdirY".to_string(), Attr::Double(behavior.kb_dir[1])));
        tree.push(("kbdirZ".to_string(), Attr::Double(behavior.kb_dir[2])));
    }
    // EntityBehaviorMultiply/MultiplyBase reads this tree on the client as
    // well. If it is absent, `multiplyTree` stays null and hovering over an
    // animal crashes in IsPregnant/GetInfoText.
    tree.push(("generation".to_string(), Attr::Int(behavior.generation)));
    if def.has_behavior("activitydriven") {
        tree.push((
            "importOffsetX".to_string(),
            Attr::Int(behavior.import_offset_x),
        ));
        tree.push((
            "importOffsetY".to_string(),
            Attr::Int(behavior.import_offset_y),
        ));
        tree.push((
            "importOffsetZ".to_string(),
            Attr::Int(behavior.import_offset_z),
        ));
    }
    tree.push((
        "multiply".to_string(),
        Attr::Tree(vec![
            ("isPregnant".to_string(), Attr::Bool(behavior.pregnant)),
            (
                "totalDaysLastBirth".to_string(),
                Attr::Double(behavior.last_birth_days),
            ),
            (
                "totalDaysPregnancyStart".to_string(),
                Attr::Double(behavior.pregnancy_start_days),
            ),
            (
                "totalDaysCooldownUntil".to_string(),
                Attr::Double(behavior.multiply_cooldown_days),
            ),
        ]),
    ));
    tree.push((
        "hunger".to_string(),
        Attr::Tree(vec![(
            "saturation".to_string(),
            Attr::Float(behavior.saturation),
        )]),
    ));
    if def.has_behavior("breathe") {
        tree.push((
            "oxygen".to_string(),
            Attr::Tree(vec![
                ("currentoxygen".to_string(), Attr::Float(behavior.oxygen)),
                ("maxoxygen".to_string(), Attr::Float(40_000.0)),
                ("hasair".to_string(), Attr::Bool(behavior.has_air)),
            ]),
        ));
    }
    if def.has_behavior("deaddecay") {
        tree.push((
            "decay".to_string(),
            Attr::Tree(vec![(
                "totalHoursDead".to_string(),
                Attr::Double(behavior.dead_total_hours),
            )]),
        ));
    }
    if def.has_behavior("grow") {
        tree.push((
            "grow".to_string(),
            Attr::Tree(vec![
                (
                    "timeSpawned".to_string(),
                    Attr::Double(behavior.spawn_total_hours),
                ),
                (
                    "age".to_string(),
                    Attr::Float({
                        let hours = behavior_hours_to_grow(def).unwrap_or(96.0);
                        let age = (now_hours - behavior.spawn_total_hours).max(0.0);
                        ((age / hours) - 0.1).clamp(0.0, 1.0) as f32
                    }),
                ),
            ]),
        ));
    }
    if def.has_behavior("nametag") {
        tree.push((
            "nametag".to_string(),
            Attr::Tree(vec![
                (
                    "name".to_string(),
                    Attr::Str(behavior.name.clone().unwrap_or_default()),
                ),
                ("showtagonlywhentargeted".to_string(), Attr::Int(0)),
                ("renderRange".to_string(), Attr::Int(999)),
            ]),
        ));
    }
    if crate::outfits::is_dressed_humanoid(def) {
        // Always send both arrays. A missing/null `outfitcodes` makes the
        // official client crash in HumanoidOutfits.Outfit2Shapes.
        tree.push((
            "outfitcodes".to_string(),
            Attr::StringArray(behavior.outfit_codes.clone()),
        ));
        tree.push((
            "outfitslots".to_string(),
            Attr::StringArray(behavior.outfit_slots.clone()),
        ));
        tree.push((
            "outfitversion".to_string(),
            Attr::Int(behavior.outfit_version),
        ));
    }
    if let Some(inventory) = &behavior.trader_inventory {
        tree.push((
            "traderInventory".to_string(),
            Attr::Tree(crate::trading::inventory_to_tree(inventory)),
        ));
        tree.push((
            "lastRefreshTotalDays".to_string(),
            Attr::Double(behavior.trader_last_refresh_days),
        ));
    }
    if let Some(personality) = &behavior.personality {
        tree.push(("personality".to_string(), Attr::Str(personality.clone())));
    }
    if let Some(uid) = &behavior.trading_player_uid {
        tree.push(("tradingPlayerUID".to_string(), Attr::Str(uid.clone())));
    }
    if let Some(weight) = behavior.animal_weight {
        tree.push(("animalWeight".to_string(), Attr::Float(weight)));
    }
    if let Some(hours) = behavior.last_weight_update_hours {
        tree.push((
            "lastWeightUpdateTotalHours".to_string(),
            Attr::Double(hours),
        ));
    }
    if let Some(hours) = behavior.last_meal_hours {
        tree.push(("lastMealEatenTotalHours".to_string(), Attr::Double(hours)));
    }
    if let Some(reason) = behavior.death_reason {
        tree.push(("deathReason".to_string(), Attr::Int(reason)));
    }
    if let Some(damage_type) = behavior.death_damage_type {
        tree.push(("deathDamageType".to_string(), Attr::Int(damage_type)));
    }
    if let Some(code) = &behavior.death_by_entity {
        tree.push(("deathByEntity".to_string(), Attr::Str(code.clone())));
    }
    if let Some(name) = &behavior.death_by_player {
        tree.push(("deathByPlayer".to_string(), Attr::Str(name.clone())));
    }
    if def.has_behavior("milkable") {
        tree.push((
            "lastMilkedTotalHours".to_string(),
            Attr::Float(behavior.last_milked_hours as f32),
        ));
        tree.push((
            "stressLevel".to_string(),
            Attr::Float(behavior.stress_level),
        ));
    }
    if def.has_behavior("mortallywoundable") {
        tree.push(("healthState".to_string(), Attr::Int(behavior.health_state)));
        tree.push((
            "mortallyWoundedTotalHours".to_string(),
            Attr::Double(behavior.mortally_wounded_hours),
        ));
        tree.push((
            "healthHealed".to_string(),
            Attr::Double(behavior.health_healed),
        ));
        tree.push((
            "healthDamaged".to_string(),
            Attr::Double(behavior.health_damaged),
        ));
    }
    if def.has_behavior("commandable") {
        tree.push(("commandSit".to_string(), Attr::Bool(behavior.command_sit)));
    }
    if let Some(uid) = &behavior.guarded_player_uid {
        tree.push(("guardedPlayerUid".to_string(), Attr::Str(uid.clone())));
    }
    if behavior.guarded_entity_id > 0 {
        tree.push((
            "guardedEntityId".to_string(),
            Attr::Long(behavior.guarded_entity_id),
        ));
    }
    if behavior.no_spawn_anim {
        tree.push(("noSpawnAnim".to_string(), Attr::Bool(true)));
    }
    if behavior.herd_id != 0 {
        tree.push(("herdId".to_string(), Attr::Long(behavior.herd_id)));
    }
    if def.has_behavior("rideable") {
        tree.push((
            "remainingSaddleBreaksRequired".to_string(),
            Attr::Int(behavior.remaining_saddle_breaks),
        ));
        tree.push((
            "lastSaddlebreakTotalDays".to_string(),
            Attr::Double(behavior.last_saddle_break_days),
        ));
        tree.push((
            "lastDismountTotalHours".to_string(),
            Attr::Double(behavior.last_dismount_hours),
        ));
    }
    if let (Some(uid), Some(name)) = (&behavior.owner_uid, &behavior.owner_name) {
        tree.push((
            "ownedby".to_string(),
            Attr::Tree(vec![
                ("uid".to_string(), Attr::Str(uid.clone())),
                ("name".to_string(), Attr::Str(name.clone())),
            ]),
        ));
    }
    if def.has_behavior("antlergrowth") {
        let mut tree_attrs = vec![
            (
                "birthTotalDays".to_string(),
                Attr::Double(behavior.antler_birth_days),
            ),
            (
                "lastShedTotalDays".to_string(),
                Attr::Double(behavior.antler_last_shed_days),
            ),
            (
                "maxGrowth".to_string(),
                Attr::Int(behavior.antler_max_growth),
            ),
        ];
        if let Some(stack) = &behavior.antler {
            tree_attrs.push((
                "antlerinv".to_string(),
                Attr::Tree(vec![
                    ("qslots".to_string(), Attr::Int(1)),
                    (
                        "slots".to_string(),
                        Attr::Tree(vec![(
                            "0".to_string(),
                            Attr::ItemStack(Some(crate::treeattr::ItemStackAttr::from_proto(
                                &stack.into(),
                            ))),
                        )]),
                    ),
                ]),
            ));
        }
        for (key, value) in tree_attrs {
            tree.push((key, value));
        }
    }
    if def.has_behavior("villagerinventory") {
        let mut slots = Vec::new();
        if let Some(stack) = &behavior.right_hand {
            slots.push((
                "0".to_string(),
                Attr::ItemStack(Some(crate::treeattr::ItemStackAttr::from_proto(
                    &stack.into(),
                ))),
            ));
        }
        if let Some(stack) = &behavior.left_hand {
            slots.push((
                "1".to_string(),
                Attr::ItemStack(Some(crate::treeattr::ItemStackAttr::from_proto(
                    &stack.into(),
                ))),
            ));
        }
        tree.push((
            "villagerinv".to_string(),
            Attr::Tree(vec![
                ("qslots".to_string(), Attr::Int(6)),
                ("slots".to_string(), Attr::Tree(slots)),
            ]),
        ));
    } else if let Some(stack) = &behavior.left_hand {
        let mut slots = Vec::new();
        slots.push((
            "0".to_string(),
            Attr::ItemStack(Some(crate::treeattr::ItemStackAttr::from_proto(
                &stack.into(),
            ))),
        ));
        tree.push((
            "mouthInv".to_string(),
            Attr::Tree(vec![
                ("qslots".to_string(), Attr::Int(1)),
                ("slots".to_string(), Attr::Tree(slots)),
            ]),
        ));
    }
    let wearable_slots = wearable_slot_configs(def);
    // `EntityBehaviorSeraphInventory` uses the 19-slot `InventoryGear`.
    let seraph_inventory = def.has_behavior("seraphinventory");
    if !wearable_slots.is_empty() || seraph_inventory {
        let qslots = if seraph_inventory {
            crate::npc::GEAR_SLOTS
        } else {
            wearable_slots.len()
        };
        let slots = behavior
            .wearables
            .iter()
            .enumerate()
            .filter_map(|(index, stack)| {
                stack.as_ref().map(|stack| {
                    (
                        index.to_string(),
                        Attr::ItemStack(Some(crate::treeattr::ItemStackAttr::from_proto(
                            &stack.into(),
                        ))),
                    )
                })
            })
            .collect();
        tree.push((
            "wearablesInv".to_string(),
            Attr::Tree(vec![
                ("qslots".to_string(), Attr::Int(qslots as i32)),
                ("slots".to_string(), Attr::Tree(slots)),
            ]),
        ));
    }
    if def.has_behavior("extraskinnable") {
        let applied: Vec<(String, Attr)> = behavior
            .skin_parts
            .iter()
            .map(|(part, variant)| (part.clone(), Attr::Str(variant.clone())))
            .collect();
        let mut skin = Vec::new();
        if !applied.is_empty() {
            skin.push(("appliedParts".to_string(), Attr::Tree(applied)));
        }
        tree.push(("skinConfig".to_string(), Attr::Tree(skin)));
        if let Some(voice) = &behavior.voice_type {
            tree.push(("voicetype".to_string(), Attr::Str(voice.clone())));
        }
        if let Some(pitch) = &behavior.voice_pitch {
            tree.push(("voicepitch".to_string(), Attr::Str(pitch.clone())));
        }
    }
    if crate::npc::is_bot_class(&def.class) {
        // `EntityAnimalBot.ToBytes(forClient: false)`.
        let commands = behavior
            .npc
            .commands
            .iter()
            .enumerate()
            .map(|(i, cmd)| (format!("cmd{i}"), Attr::Tree(cmd.to_tree())))
            .collect();
        tree.push((
            "commandQueue".to_string(),
            Attr::Tree(vec![("commands".to_string(), Attr::Tree(commands))]),
        ));
        tree.push(("loop".to_string(), Attr::Bool(behavior.npc.loop_commands)));
        if !behavior.npc.current_command.is_empty() {
            tree.push((
                "currentCommand".to_string(),
                Attr::Str(behavior.npc.current_command.clone()),
            ));
        }
    }
    if def.tasks.iter().any(|task| task.code == "seekblockandlay") {
        tree.push(("doesSit".to_string(), Attr::Bool(true)));
    }
    if def.has_behavior("multiplybase")
        || def.has_behavior("multiply")
        || def.tasks.iter().any(|task| task.code == "seekfoodandeat")
    {
        tree.push(("doesEat".to_string(), Attr::Bool(behavior.does_eat)));
    }
    let mut out = Vec::with_capacity(512);
    out.extend_from_slice(&entity_id.to_le_bytes());
    out.extend_from_slice(&treeattr::encode(&tree));
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    out.extend_from_slice(&0f32.to_le_bytes());
    out.extend_from_slice(&position.yaw.to_le_bytes());
    out.extend_from_slice(&position.pitch.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&motion.0.to_le_bytes());
    out.extend_from_slice(&motion.1.to_le_bytes());
    out.extend_from_slice(&motion.2.to_le_bytes());
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    treeattr::write_dotnet_string(&mut out, &def.code);
    out.push(0);
    out.extend_from_slice(&[0u8; 32]);
    // Entity.FromBytes reads the mount/controlling controls, then
    // EntityAgent.FromBytes reads the agent controls. Both ints are present
    // in EntityAgent.ToBytes, so the sync blob must contain both.
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out
}

fn config_value<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    let object = value.as_object()?;
    object.get(key).or_else(|| {
        object
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value)
    })
}

fn config_number(value: &serde_json::Value, key: &str) -> Option<f64> {
    config_value(value, key).and_then(|value| {
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
    })
}

fn behavior_number(value: &serde_json::Value, key: &str) -> Option<f64> {
    config_number(value, key)
}

fn behavior_string(value: &serde_json::Value, key: &str) -> Option<String> {
    config_value(value, key)
        .and_then(|value| value.as_str())
        .map(str::to_string)
}

fn behavior_strings(value: &serde_json::Value, key: &str) -> Vec<String> {
    config_value(value, key)
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| {
                    value.as_str().map(str::to_string).or_else(|| {
                        value
                            .get("code")
                            .and_then(|code| code.as_str())
                            .map(str::to_string)
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn behavior_bool(value: &serde_json::Value, key: &str) -> bool {
    config_value(value, key)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

fn behavior_hours_to_grow(def: &MobDefinition) -> Option<f64> {
    def.behavior("grow")
        .and_then(|config| behavior_number(config, "hoursToGrow"))
}

fn expand_entity_code(pattern: &str, def: &MobDefinition) -> String {
    let mut out = expand_companion(pattern, def);
    if let Some(rest) = out.strip_prefix('*') {
        // Official grow/spawn configs use `*` as "the current entity's
        // domain/prefix", e.g. tameddeer's `*{type}-male-adult`.
        let prefix = def.code.split('-').next().unwrap_or("");
        out = format!("{prefix}-{rest}");
    }
    out
}

fn strip_game_prefix(code: &str) -> String {
    code.strip_prefix("game:").unwrap_or(code).to_string()
}

fn light_level_type_name(kind: &str) -> String {
    match kind {
        "0" => "OnlyBlockLight",
        "1" => "OnlySunLight",
        "2" => "MaxLight",
        "3" => "MaxTimeOfDayLight",
        "4" => "TimeOfDaySunLight",
        "5" => "Sunbrightness",
        _ => kind,
    }
    .to_string()
}

fn intent_state(intent: &Intent) -> (&'static str, i64, bool, f64, f64, f64) {
    match intent {
        Intent::Idle | Intent::LookAround => ("idle", 0, false, 0.0, 0.0, 0.0),
        Intent::Wander(p) => ("wander", 0, false, p.x, p.y, p.z),
        Intent::Seek(TargetRef::Player(id)) => ("seek", i64::from(*id), true, 0.0, 0.0, 0.0),
        Intent::Seek(TargetRef::Mob(id)) => ("seek", *id, false, 0.0, 0.0, 0.0),
        Intent::Flee(TargetRef::Player(id)) => ("flee", i64::from(*id), true, 0.0, 0.0, 0.0),
        Intent::Flee(TargetRef::Mob(id)) => ("flee", *id, false, 0.0, 0.0, 0.0),
        Intent::Attack(TargetRef::Player(id), _, _, _) => {
            ("attack", i64::from(*id), true, 0.0, 0.0, 0.0)
        }
        Intent::Attack(TargetRef::Mob(id), _, _, _) => ("attack", *id, false, 0.0, 0.0, 0.0),
        Intent::Ranged(TargetRef::Player(id), _, _, _, _) => {
            ("ranged", i64::from(*id), true, 0.0, 0.0, 0.0)
        }
        Intent::Ranged(TargetRef::Mob(id), _, _, _, _) => ("ranged", *id, false, 0.0, 0.0, 0.0),
        Intent::Look(TargetRef::Player(id)) => ("look", i64::from(*id), true, 0.0, 0.0, 0.0),
        Intent::Look(TargetRef::Mob(id)) => ("look", *id, false, 0.0, 0.0, 0.0),
        Intent::Eat(p) => ("eat", 0, false, p.x, p.y, p.z),
        Intent::EatItem(id, p) => ("eatitem", *id, false, p.x, p.y, p.z),
        Intent::Follow(id) => ("follow", i64::from(*id), true, 0.0, 0.0, 0.0),
        Intent::StayClose(TargetRef::Player(id), _) => {
            ("stayclose", i64::from(*id), true, 0.0, 0.0, 0.0)
        }
        Intent::StayClose(TargetRef::Mob(id), _) => ("stayclose", *id, false, 0.0, 0.0, 0.0),
        Intent::KeepRange(TargetRef::Player(id), _, _) => {
            ("keeprange", i64::from(*id), true, 0.0, 0.0, 0.0)
        }
        Intent::KeepRange(TargetRef::Mob(id), _, _) => ("keeprange", *id, false, 0.0, 0.0, 0.0),
        Intent::Lay(p) => ("lay", 0, false, p.x, p.y, p.z),
        Intent::UseInventory => ("useinventory", 0, false, 0.0, 0.0, 0.0),
    }
}

fn intent_from_behavior(behavior: &SavedMobBehavior) -> Intent {
    let target = if behavior.intent_target_player {
        TargetRef::Player(behavior.intent_target_id as i32)
    } else {
        TargetRef::Mob(behavior.intent_target_id)
    };
    match behavior.intent_kind.as_str() {
        "wander" => Intent::Wander(Position {
            x: behavior.intent_x,
            y: behavior.intent_y,
            z: behavior.intent_z,
            yaw: 0.0,
            pitch: 0.0,
        }),
        "seek" => Intent::Seek(target),
        "flee" => Intent::Flee(target),
        "attack" | "ranged" => Intent::Idle,
        "look" => Intent::Look(target),
        "eat" => Intent::Eat(Position {
            x: behavior.intent_x,
            y: behavior.intent_y,
            z: behavior.intent_z,
            yaw: 0.0,
            pitch: 0.0,
        }),
        "eatitem" => Intent::EatItem(
            behavior.intent_target_id,
            Position {
                x: behavior.intent_x,
                y: behavior.intent_y,
                z: behavior.intent_z,
                yaw: 0.0,
                pitch: 0.0,
            },
        ),
        "follow" => Intent::Follow(behavior.intent_target_id as i32),
        "stayclose" => Intent::StayClose(target, 5.0),
        "keeprange" => Intent::KeepRange(target, 3.0, 12.0),
        "lay" => Intent::Lay(Position {
            x: behavior.intent_x,
            y: behavior.intent_y,
            z: behavior.intent_z,
            yaw: 0.0,
            pitch: 0.0,
        }),
        "useinventory" => Intent::UseInventory,
        _ => Intent::Idle,
    }
}

fn intent_target(intent: &Intent) -> Option<TargetRef> {
    match intent {
        Intent::Seek(target)
        | Intent::Attack(target, _, _, _)
        | Intent::Ranged(target, _, _, _, _)
        | Intent::Flee(target)
        | Intent::StayClose(target, _)
        | Intent::KeepRange(target, _, _)
        | Intent::Look(target) => Some(*target),
        _ => None,
    }
}

fn task_target_range(task: &AiTask) -> f64 {
    match task.code.as_str() {
        "meleeattack"
        | "meleeattacktargetingentity"
        | "eidolonmeleeattack"
        | "eidolonslam"
        | "jealousmeleeattack"
        | "flydiveattack"
        | "flyswoopattack" => task.attack_range.max(1.0),
        "turretmode" => task
            .param_f64("sensingRange")
            .unwrap_or(task.seeking_range)
            .max(1.0),
        "stayinrange" => task
            .param_f64("searchRange")
            .unwrap_or(task.seeking_range)
            .max(1.0),
        "stayclosetoentity" => task
            .param_f64("searchRange")
            .unwrap_or(task.seeking_range)
            .max(1.0),
        _ => task.seeking_range.max(task.attack_range).max(1.0),
    }
}

fn in_day_time_frames(task: &AiTask, day_hour: f64) -> bool {
    let frames = task.param_objects("duringDayTimeFrames");
    if frames.is_empty() {
        return true;
    }
    for frame in frames {
        let from = config_number(&frame, "fromHour").unwrap_or(0.0);
        let to = config_number(&frame, "toHour").unwrap_or(24.0);
        if from <= to {
            if day_hour >= from && day_hour <= to {
                return true;
            }
        } else if day_hour >= from || day_hour <= to {
            return true;
        }
    }
    false
}

/// Warn about mob frame phases that blow the 33 ms frame budget.
fn slow_phase(name: &str, started: Instant) {
    let elapsed = started.elapsed();
    if elapsed > Duration::from_millis(250) {
        warn!("slow mob frame phase {name}: {} ms", elapsed.as_millis());
    }
}

fn day_light_level(hours: f64, hours_per_day: f64) -> f64 {
    let hour = (hours.rem_euclid(hours_per_day)) / hours_per_day * 24.0;
    if (6.0..20.0).contains(&hour) {
        1.0
    } else if hour >= 4.5 && hour < 6.0 {
        (hour - 4.5) / 1.5
    } else if hour >= 20.0 && hour < 21.5 {
        (21.5 - hour) / 1.5
    } else {
        0.0
    }
}

fn emotion_matches(task: &AiTask, runtime: &MobRuntime, now: Instant) -> bool {
    let active = runtime
        .emotion
        .as_ref()
        .filter(|(_, until)| now < *until)
        .map(|(code, _)| code.as_str());
    if let Some(required) = task.when_in_emotion_state.as_deref() {
        if active != Some(required) {
            return false;
        }
    }
    if let Some(forbidden) = task.when_not_in_emotion_state.as_deref() {
        if active == Some(forbidden) {
            return false;
        }
    }
    true
}

fn choose_emotion<'a>(
    def: &'a MobDefinition,
    runtime: &MobRuntime,
    rng: &mut u64,
) -> Option<&'a EmotionRule> {
    let health_rel = if def.max_health > 0.0 {
        runtime.health / def.max_health
    } else {
        1.0
    };
    def.emotions
        .iter()
        .filter(|rule| {
            rule.when_health_rel_below
                .is_none_or(|threshold| health_rel <= threshold)
        })
        .filter(|rule| next_f64(rng) < rule.chance.clamp(0.0, 1.0) as f64)
        .max_by(|a, b| {
            a.priority
                .partial_cmp(&b.priority)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

fn matches_code(patterns: &[String], code: &str) -> bool {
    patterns.iter().any(|pattern| wildcard_match(pattern, code))
}

/// `WalkBlocks(centerOrder: true)` coordinate order along one axis.
fn center_order(min: i32, max: i32) -> impl Iterator<Item = i32> {
    let width = max - min;
    let mid = width / 2;
    (0..=width).map(move |i| {
        let p = i & 1;
        mid - (1 - p * 2) * (i + p) / 2 + min
    })
}

fn horizontal_facing_vector(code: &str) -> Option<(i32, i32)> {
    match code {
        "north" => Some((0, -1)),
        "east" => Some((1, 0)),
        "south" => Some((0, 1)),
        "west" => Some((-1, 0)),
        _ => None,
    }
}

/// `StringUtil.ToDouble` (invariant culture, 0 on failure).
fn cs_to_double(text: &str) -> f64 {
    text.trim().parse::<f64>().unwrap_or(0.0)
}

/// .NET `double.ToString()` (shortest round-trip form).
fn cs_double_string(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "∞" } else { "-∞" }.to_string();
    }
    if value == value.trunc() && value.abs() < 1e15 {
        return format!("{}", value as i64);
    }
    format!("{value}")
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    wildcard_match_impl(pattern, value)
}

pub(crate) fn wildcard_match_public(pattern: &str, value: &str) -> bool {
    wildcard_match_impl(pattern, value)
}

fn wildcard_match_impl(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == value;
    }
    let mut position = 0;
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if index == 0 {
            if !value[position..].starts_with(part) {
                return false;
            }
            position += part.len();
        } else if index == parts.len() - 1 {
            return value[position..].ends_with(part);
        } else if let Some(found) = value[position..].find(part) {
            position += found + part.len();
        } else {
            return false;
        }
    }
    true
}

/// Vanilla `Pos.Yaw` convention: 0 faces south (+Z), `PI/2` faces east (+X).
/// This matches `BlockFacing.HorizontalFromYaw` and the path traversers'
/// `atan2(dx, dz)` calculation.
fn yaw_to(from: Position, to: Position) -> f32 {
    (to.x - from.x).atan2(to.z - from.z) as f32
}

fn angle_rad_distance(from: f32, to: f32) -> f32 {
    let mut diff = (to - from) % std::f32::consts::TAU;
    if diff > std::f32::consts::PI {
        diff -= std::f32::consts::TAU;
    } else if diff < -std::f32::consts::PI {
        diff += std::f32::consts::TAU;
    }
    diff
}

/// Pick a `pathfinder.minTurnAnglePerSec..maxTurnAnglePerSec` value once per
/// entity, like `PathTraverserBase.BeginGo`. The official source stores the
/// angle in degrees per second; movement code applies its own scaling.
fn turn_rate_for(entity_id: i64, def: &MobDefinition) -> f32 {
    let min = def.pathfinder.min_turn_angle_per_sec.max(1.0);
    let max = def.pathfinder.max_turn_angle_per_sec.max(min);
    let mut x = entity_id as u64 ^ 0x9e37_79b9_7f4a_7c15;
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    let fraction = (x >> 11) as f64 / (1u64 << 53) as f64;
    (min as f64 + fraction * (max - min) as f64) as f32
}

fn is_day(total_seconds: i64) -> bool {
    let minutes = (total_seconds.rem_euclid(86_400) / 60) as i32;
    (360..1200).contains(&minutes)
}

fn expand_companion(pattern: &str, def: &MobDefinition) -> String {
    let mut out = pattern.to_string();
    for (key, value) in &def.variants {
        out = out.replace(&format!("{{{key}}}"), value);
    }
    out
}

/// Serialize `EntityCubeParticles` (`ClassRegistry` provider name "entity").
///
/// Used by `EntityBehaviorDeadDecay.DecayNow` when a carcass decomposes.
pub(crate) fn entity_cube_particles_data(
    position: Position,
    entity_id: i64,
    radius: f32,
    quantity: i32,
    min_scale: f32,
    max_scale: f32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(48);
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    out.extend_from_slice(&entity_id.to_le_bytes());
    out.extend_from_slice(&quantity.to_le_bytes());
    out.extend_from_slice(&radius.to_le_bytes());
    out.extend_from_slice(&min_scale.to_le_bytes());
    out.extend_from_slice(&max_scale.to_le_bytes());
    out
}

pub(crate) fn decay_particle_frame(
    position: Position,
    entity_id: i64,
    hitbox_x: f64,
    hitbox_y: f64,
    compress: bool,
) -> Arc<[u8]> {
    let center = Position {
        y: position.y + hitbox_y.max(0.0) * 0.5,
        ..position
    };
    let quantity = (40.0 + hitbox_x.max(0.0) * 60.0) as i32;
    let data = entity_cube_particles_data(center, entity_id, 0.15, quantity, 0.4, 1.0);
    packets::frame(&packets::spawn_particles("entity", data), compress).into()
}

pub(crate) fn animation_entry(def: &MobDefinition, code: &str) -> (u32, i32) {
    let speed = def
        .animation_speeds
        .get(&code.to_ascii_lowercase())
        .copied()
        .unwrap_or(1.0);
    (animation_crc(code), (speed * 1024.0).round() as i32)
}

pub(crate) fn animation_crc(code: &str) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in code.to_ascii_lowercase().as_bytes() {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    (!crc) & 0x7fff_ffff
}

fn write_animation_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Serialize the `EntityAnims` channel's `AnimationPacket`.
///
/// The protobuf-net contract uses `ImplicitFields.AllFields`, which numbers
/// fields alphabetically: speeds (1-3), animations (4-6), entity id (7).
pub(crate) fn animation_payload(entity_id: i64, codes: &[(u32, i32)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (_, speed) in codes {
        write_animation_varint(&mut out, (1u64 << 3) | 0);
        write_animation_varint(&mut out, *speed as u64);
    }
    write_animation_varint(&mut out, (2u64 << 3) | 0);
    write_animation_varint(&mut out, codes.len() as u64);
    write_animation_varint(&mut out, (3u64 << 3) | 0);
    write_animation_varint(&mut out, codes.len() as u64);
    for (crc, _) in codes {
        write_animation_varint(&mut out, (4u64 << 3) | 0);
        write_animation_varint(&mut out, u64::from(*crc));
    }
    write_animation_varint(&mut out, (5u64 << 3) | 0);
    write_animation_varint(&mut out, codes.len() as u64);
    write_animation_varint(&mut out, (6u64 << 3) | 0);
    write_animation_varint(&mut out, codes.len() as u64);
    write_animation_varint(&mut out, (7u64 << 3) | 0);
    write_animation_varint(&mut out, entity_id as u64);
    out
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn next_f64(state: &mut u64) -> f64 {
    (next_u64(state) >> 11) as f64 / ((1u64 << 53) as f64)
}

fn diet_matches_item(diet: &MobDiet, item: &proto::ItemType) -> bool {
    let Some(raw) = item.attributes.as_deref() else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    let tags: Vec<&str> = value
        .get("foodTags")
        .and_then(|tags| tags.as_array())
        .map(|tags| tags.iter().filter_map(|tag| tag.as_str()).collect())
        .unwrap_or_default();
    if diet
        .skip_food_tags
        .iter()
        .any(|skip| tags.iter().any(|tag| tag == skip))
    {
        return false;
    }
    let category = value
        .get("nutritionPropsWhenInMeal")
        .or_else(|| value.get("nutritionProps"))
        .and_then(|props| props.get("foodcategory"))
        .and_then(|category| category.as_str());
    if let Some(category) = category {
        if diet
            .food_categories
            .iter()
            .any(|diet_category| diet_category.eq_ignore_ascii_case(category))
        {
            return true;
        }
    }
    diet.weighted_food_tags
        .iter()
        .any(|weighted| weighted.weight >= 0.0 && tags.iter().any(|tag| *tag == weighted.code))
}

fn diet_matches_crop(diet: &MobDiet, crop: &proto::BlockType) -> bool {
    let Some(raw) = crop.attributes.as_deref() else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    let Some(tags) = value.get("foodTags").and_then(|tags| tags.as_array()) else {
        return false;
    };
    let tags: Vec<&str> = tags.iter().filter_map(|tag| tag.as_str()).collect();
    if diet
        .skip_food_tags
        .iter()
        .any(|skip| tags.iter().any(|tag| tag == skip))
    {
        return false;
    }
    if diet
        .food_categories
        .iter()
        .any(|category| category == "NoNutrition")
    {
        return true;
    }
    diet.weighted_food_tags
        .iter()
        .any(|weighted| weighted.weight >= 0.0 && tags.iter().any(|tag| *tag == weighted.code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_blocks_center_order_matches_vanilla() {
        assert_eq!(
            center_order(10, 14).collect::<Vec<_>>(),
            vec![12, 13, 11, 14, 10]
        );
        assert_eq!(center_order(5, 8).collect::<Vec<_>>(), vec![6, 7, 5, 8]);
        assert_eq!(center_order(3, 3).collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn set_var_numbers_format_like_dotnet() {
        assert_eq!(cs_double_string(cs_to_double("") + 1.0), "1");
        assert_eq!(cs_double_string(cs_to_double("2.5") - 1.0), "1.5");
        assert_eq!(cs_double_string(-3.0), "-3");
        assert_eq!(cs_to_double("abc"), 0.0);
    }
    use crate::outbound::OutboundQueue;
    use crate::world::{PlayerHandle, PlayerInventory};
    use clap::Parser;

    pub(super) fn test_manager(tag: &str) -> (Arc<MobManager>, std::path::PathBuf) {
        test_manager_with_spawning(tag, false)
    }

    fn test_manager_with_spawning(
        tag: &str,
        spawning: bool,
    ) -> (Arc<MobManager>, std::path::PathBuf) {
        let registry =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .expect("asset registry");
        let registry = Arc::new(registry);
        let dir = std::env::temp_dir().join(format!("vs-mobs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        config.mob_spawning = spawning;
        config.entity_ai_file =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/entity-ai.json");
        let world = Arc::new(World::load(&dir, false));
        let manager = Arc::new(MobManager::new(world, Some(registry), &config));
        (manager, dir)
    }

    #[test]
    fn catalog_loads_vanilla_mobs() {
        let catalog = load_catalog(std::path::Path::new("../../data/entity-ai.json"))
            .or_else(|_| load_catalog(std::path::Path::new("data/entity-ai.json")))
            .expect("mob catalog");
        assert!(catalog.len() > 400, "catalog entries: {}", catalog.len());
        let drifter = catalog.get("drifter-normal").expect("drifter");
        assert!(drifter.hostile);
        assert!(drifter.health > 0.0);
        assert!(drifter.tasks.iter().any(|task| task.code == "meleeattack"));
        let wolf = catalog.get("wolf-eurasian-adult-male").expect("wolf");
        assert!(wolf.hostile);
        assert!(wolf.tasks.iter().any(|task| task.code == "seekentity"));
        let chicken = catalog.get("chicken-hen").expect("chicken");
        assert!(!chicken.hostile);
        assert_eq!(chicken.pathfinder.min_turn_angle_per_sec, 720.0);
        assert_eq!(chicken.pathfinder.max_turn_angle_per_sec, 1440.0);
        assert_eq!(drifter.pathfinder.min_turn_angle_per_sec, 250.0);
    }

    #[test]
    fn erel_and_eidolon_step_without_panicking() {
        let (manager, dir) = test_manager("boss-ai");
        for code in ["erel-corrupted", "eidolon-immobilized"] {
            manager
                .spawn(
                    code,
                    Position {
                        x: 0.5,
                        y: 140.0,
                        z: 0.5,
                        yaw: 0.0,
                        pitch: 0.0,
                    },
                )
                .unwrap_or_else(|| panic!("spawn {code}"));
        }
        for _ in 0..20 {
            let _ = manager.step(0.1);
        }
        assert_eq!(manager.count(), 2);
        drop(manager);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn eidolon_starts_dormant_and_ignores_damage() {
        let (manager, dir) = test_manager("eidolon-dormant");
        let spawned = manager
            .spawn(
                "eidolon-immobilized",
                Position {
                    x: 0.5,
                    y: 100.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("eidolon spawn");
        let mob = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawned.entity_id)
            .cloned()
            .expect("eidolon");
        manager.step(0.1);
        let (health_before, dormant) = {
            let runtime = mob.runtime.lock().expect("mob runtime lock");
            (
                runtime.health,
                runtime
                    .ai
                    .as_ref()
                    .is_some_and(|ai| ai.tasks.is_task_id_active("inactive")),
            )
        };
        assert!(dormant, "eidolon should start on the inactive task");
        manager.apply_damage(&mob, 100.0, TargetRef::Player(1));
        let health_after = mob.runtime.lock().expect("mob runtime lock").health;
        assert_eq!(
            health_before, health_after,
            "dormant eidolon ignores damage"
        );
        // A survival player within 12 blocks wakes the dormant boss.
        let frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let player = Arc::new(PlayerHandle::new(
            1,
            11,
            "Watcher".to_string(),
            "watch-uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&frame),
            Arc::clone(&frame),
            None,
            Position {
                x: 1.5,
                y: 100.0,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        player.mark_ready();
        manager.world.add_player(Arc::clone(&player));
        manager.step(0.1);
        manager.step(0.1);
        let awake = !mob
            .runtime
            .lock()
            .expect("mob runtime lock")
            .ai
            .as_ref()
            .is_some_and(|ai| ai.tasks.is_task_id_active("inactive"));
        let flag = mob
            .runtime
            .lock()
            .expect("mob runtime lock")
            .behavior
            .eidolon_awake;
        assert!(
            awake,
            "approaching survival player should wake the eidolon (awake flag {flag})"
        );
        // The command can put it back to sleep and wake it again.
        assert!(manager.notify_task(spawned.entity_id, true, "inactive"));
        manager.step(0.1);
        let dormant_again = mob
            .runtime
            .lock()
            .expect("mob runtime lock")
            .ai
            .as_ref()
            .is_some_and(|ai| ai.tasks.is_task_id_active("inactive"));
        assert!(
            dormant_again,
            "/entity starttask inactive should re-enter dormancy"
        );
        assert!(manager.notify_task(spawned.entity_id, false, "inactive"));
        manager.step(0.1);
        let (awake, codes) = {
            let runtime = mob.runtime.lock().expect("mob runtime lock");
            let codes = runtime
                .ai
                .as_ref()
                .map(|ai| ai.tasks.active_codes())
                .unwrap_or_default();
            (
                !runtime
                    .ai
                    .as_ref()
                    .is_some_and(|ai| ai.tasks.is_task_id_active("inactive")),
                codes,
            )
        };
        assert!(
            awake,
            "/entity stoptask inactive should wake the eidolon (active {codes:?})"
        );
        drop(manager);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn erel_unload_snapshot_restores_with_annoyed_state() {
        let (manager, dir) = test_manager("erel-unload");
        let spawned = manager
            .spawn(
                "erel-corrupted",
                Position {
                    x: 0.5,
                    y: 200.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("erel spawn");
        let id = spawned.entity_id;
        assert_eq!(manager.first_of_class("EntityErel"), Some(id));
        assert_eq!(manager.erel_annoyed(id), Some(false));
        manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&id)
            .expect("erel")
            .runtime
            .lock()
            .expect("mob runtime lock")
            .behavior
            .annoyed = true;
        let saved = manager.snapshot_one(id).expect("erel snapshot");
        assert!(manager.remove(id).is_some());
        assert_eq!(manager.first_of_class("EntityErel"), None);
        manager.restore(&[saved]);
        let restored = manager.first_of_class("EntityErel").expect("erel restored");
        assert_eq!(manager.erel_annoyed(restored), Some(true));
        drop(manager);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn devastation_spawn_tags_origin_and_daylight_flee() {
        let (manager, dir) = test_manager("deva-spawn");
        let mut behavior =
            manager.initial_behavior(&manager.definition("drifter-corrupt").expect("drifter"));
        behavior.origin = Some("devastation".to_string());
        behavior.ignore_daylight_flee = true;
        let spawned = manager
            .spawn_with_behavior(
                "drifter-corrupt",
                Position {
                    x: 0.5,
                    y: 100.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                Some(behavior),
            )
            .expect("drifter spawn");
        let saved = manager
            .save_entities()
            .into_iter()
            .find(|entry| entry.0 == spawned.entity_id)
            .expect("saved drifter");
        let (attributes, _) = treeattr::decode(&saved.6).expect("attributes tree");
        assert_eq!(
            treeattr::get_string_path(&attributes, "origin").as_deref(),
            Some("devastation")
        );
        let restored = manager.snapshot_one(spawned.entity_id).expect("snapshot");
        assert_eq!(restored.behavior.origin.as_deref(), Some("devastation"));
        assert!(restored.behavior.ignore_daylight_flee);
        drop(manager);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn erel_annoyed_activates_flyleave_and_resets_after_two_weeks() {
        let (manager, dir) = test_manager("erel-annoyed");
        let spawned = manager
            .spawn(
                "erel-corrupted",
                Position {
                    x: 0.5,
                    y: 140.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("erel spawn");
        let mob = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawned.entity_id)
            .cloned()
            .expect("erel");
        manager.step(0.1);
        mob.runtime.lock().expect("mob runtime lock").health = 1.0;
        manager.step(0.1);
        manager.step(0.1);
        {
            let runtime = mob.runtime.lock().expect("mob runtime lock");
            assert!(runtime.behavior.annoyed, "low health should annoy the erel");
            let codes = runtime
                .ai
                .as_ref()
                .map(|ai| ai.tasks.active_codes())
                .unwrap_or_default();
            assert!(
                codes.iter().any(|c| c == "flyleave"),
                "annoyed erel should activate flyleave (active {codes:?})"
            );
        }
        {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            runtime.behavior.last_annoyed_days = manager.total_days() - 15.0;
        }
        manager.step(0.1);
        let runtime = mob.runtime.lock().expect("mob runtime lock");
        assert!(!runtime.behavior.annoyed, "annoyance resets after 14 days");
        assert_eq!(runtime.health, mob.def.max_health);
        drop(runtime);
        drop(manager);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn angle_rad_distance_wraps_across_the_turn() {
        let pi = std::f32::consts::PI;
        assert!((angle_rad_distance(0.0, pi / 2.0) - pi / 2.0).abs() < 1e-6);
        assert!((angle_rad_distance(0.0, -pi / 2.0) + pi / 2.0).abs() < 1e-6);
        assert!((angle_rad_distance(3.0, -3.0) - (std::f32::consts::TAU - 6.0)).abs() < 1e-5);
        assert!((angle_rad_distance(-3.0, 3.0) + (std::f32::consts::TAU - 6.0)).abs() < 1e-5);
    }

    #[test]
    fn yaw_to_matches_vanilla_entity_orientation() {
        let from = Position {
            x: 0.5,
            y: 0.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let at = |dx: f64, dz: f64| {
            yaw_to(
                from,
                Position {
                    x: from.x + dx,
                    y: from.y,
                    z: from.z + dz,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
        };
        let pi = std::f32::consts::PI;
        assert!(at(0.0, 1.0).abs() < 1e-6, "south is yaw 0");
        assert!((at(1.0, 0.0) - pi / 2.0).abs() < 1e-6, "east is yaw PI/2");
        assert!((at(0.0, -1.0).abs() - pi).abs() < 1e-6, "north is yaw PI");
        assert!((at(-1.0, 0.0) + pi / 2.0).abs() < 1e-6, "west is yaw -PI/2");
    }

    #[test]
    fn mob_data_has_health_and_sync_suffix() {
        let definition = MobDefinition {
            code: "drifter-normal".to_string(),
            class: "EntityDrifter".to_string(),
            variants: HashMap::new(),
            health: 12.0,
            max_health: 12.0,
            weight: 1.0,
            habitat: 1,
            can_climb: false,
            pathfinder: PathfinderSettings::default(),
            hitbox_x: 0.6,
            hitbox_y: 1.3,
            dead_hitbox_y: 1.3,
            eye_height: 1.2,
            flying: false,
            aquatic: false,
            hostile: true,
            speed: 0.4,
            tags: Vec::new(),
            diet: None,
            attributes: serde_json::Value::Null.into(),
            behaviors: HashMap::new().into(),
            fall_damage_multiplier: 1.0,
            knockback_resistance: 0.0,
            tasks: Vec::new().into(),
            drops: Vec::new(),
            despawn: None,
            emotions: Vec::new(),
            natural: false,
            spawn_group: None,
            spawn: None,
            sounds: MobSounds::default(),
            idle_sound_chance: 0.3,
            animation_speeds: HashMap::new(),
            harvest_duration: 5.0,
            props: serde_json::Value::Null.into(),
            server_attributes: serde_json::Value::Null.into(),
            client_animations: Vec::new().into(),
            shape_animations: HashMap::new().into(),
            spawn_conditions: serde_json::Value::Null.into(),
        };
        let data = build_mob_data(
            42,
            &definition,
            Position {
                x: 1.0,
                y: 100.0,
                z: 2.0,
                yaw: 0.5,
                pitch: 0.0,
            },
            (0.0, 0.0, 0.0),
            12.0,
            true,
            false,
            &[],
            &SavedMobBehavior::default(),
            0.0,
        );
        let (entity_id, tree, suffix) = treeattr::split_entity_data(&data).expect("entity data");
        assert_eq!(entity_id, 42);
        assert!(tree.iter().any(|(key, value)| {
            key == "health"
                && matches!(value, Attr::Tree(health) if health.iter().any(|(key, _)| key == "currenthealth"))
        }));
        let multiply = tree
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("multiply", Attr::Tree(tree)) => Some(tree),
                _ => None,
            })
            .expect("multiply tree");
        assert!(multiply
            .iter()
            .any(|(key, value)| key == "isPregnant" && *value == Attr::Bool(false)));
        assert!(multiply
            .iter()
            .any(|(key, _)| key == "totalDaysCooldownUntil"));
        // Parse the suffix with the client's Entity/EntityAgent layout. Apart
        // from the watched tree above, it is Pos, PositionBeforeFalling, code,
        // animation tree, tags, then two control ints.
        let mut reader = crate::binary::BinaryReader::new(&suffix);
        reader.take(3 * 8).unwrap();
        reader.take(4 * 4).unwrap();
        reader.take(3 * 8).unwrap();
        reader.take(3 * 8).unwrap();
        assert_eq!(reader.string().unwrap(), definition.code);
        let mut tree_offset = reader.off;
        crate::treeattr::skip_tree(reader.data, &mut tree_offset).unwrap();
        reader.off = tree_offset;
        reader.take(32).unwrap();
        assert_eq!(reader.i32().unwrap(), 0);
        assert_eq!(reader.i32().unwrap(), 0);
        assert_eq!(reader.off, suffix.len());
        assert_eq!(
            tree.iter()
                .find_map(|(key, value)| match (key.as_str(), value) {
                    ("entityDead", Attr::Int(dead)) => Some(*dead),
                    _ => None,
                }),
            Some(0)
        );
    }

    #[test]
    fn players_landing_on_spikes_take_vanilla_contact_damage() {
        let (manager, dir) = test_manager("spike-contact");
        let spike = manager
            .vanilla
            .table
            .id_by_code("locustnest-metalspike-large")
            .expect("metal spike block");
        manager.world.set_block((0, 100, 0), spike);
        let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let at = |y: f64| Position {
            x: 0.5,
            y,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let player = Arc::new(PlayerHandle::new(
            12,
            120,
            "Faller".to_string(),
            "faller-uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&empty_frame),
            Arc::clone(&empty_frame),
            None,
            at(100.5),
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        player.mark_ready();
        manager.world.add_player(Arc::clone(&player));
        assert!(manager.step(1.0 / 30.0).player_contacts.is_empty());
        // One remote physics tick moves the feet 0.5 down; the 0.125 high
        // spike box stops the sweep after 0.375, which is above the 0.3
        // threshold: 0.375 * fallIntoDamageMul 15.
        player.set_position(at(100.0));
        let step = manager.step(1.0 / 30.0);
        let hits: Vec<_> = step
            .player_contacts
            .iter()
            .filter(|(id, code, _)| *id == 12 && code == "locustnest-metalspike-large")
            .collect();
        assert_eq!(hits.len(), 1, "{:?}", step.player_contacts);
        let hit = &hits[0].2;
        assert_eq!(
            (hit.damage_type.as_str(), hit.tier, hit.pos),
            ("PiercingAttack", 1, (0, 100, 0))
        );
        assert!((hit.amount - 5.625).abs() < 1e-3, "damage {}", hit.amount);
        // Standing on the spikes: no new impact.
        player.set_position(at(100.125));
        manager.step(1.0 / 30.0);
        assert!(manager.step(1.0 / 30.0).player_contacts.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn passive_mob_flees_from_a_nearby_player() {
        let (manager, dir) = test_manager("flee");
        let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let player = Arc::new(PlayerHandle::new(
            8,
            88,
            "Threat".to_string(),
            "threat-uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&empty_frame),
            Arc::clone(&empty_frame),
            None,
            Position {
                x: 0.5,
                y: 101.0,
                z: 8.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        player.set_game_mode(1);
        player.mark_ready();
        manager.world.add_player(Arc::clone(&player));
        let spawn = manager
            .spawn(
                "chicken-hen",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn chicken");
        let before = manager.position(spawn.entity_id).unwrap();
        for _ in 0..120 {
            manager.step(0.1);
        }
        let after = manager.position(spawn.entity_id).unwrap();
        let traveled = (after.x - before.x).hypot(after.z - before.z);
        let start_distance = (before.x - 0.5).hypot(before.z - 8.5);
        let end_distance = (after.x - 0.5).hypot(after.z - 8.5);
        assert!(
            end_distance > start_distance + 0.5,
            "chicken should increase its distance from the player: before={before:?} after={after:?}"
        );
        assert!(
            traveled > 1.0,
            "chicken movement is too slow for vanilla task speeds: distance={traveled:.2}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lookaround_task_turns_the_body_once() {
        let (manager, dir) = test_manager("lookaround");
        let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let player = Arc::new(PlayerHandle::new(
            10,
            100,
            "Watcher".to_string(),
            "watcher-uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&empty_frame),
            Arc::clone(&empty_frame),
            None,
            Position {
                x: 0.5,
                y: 101.0,
                z: 8.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        player.set_game_mode(1);
        player.mark_ready();
        manager.world.add_player(Arc::clone(&player));
        let spawn = manager
            .spawn(
                "chicken-hen",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn chicken");
        let mob = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawn.entity_id)
            .cloned()
            .expect("chicken");
        // First frame creates the vanilla task manager; then silence every
        // other task (`Priority < 0` is skipped by `StartNewTasks`).
        manager.step(1.0 / 30.0);
        {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            let ai = runtime.ai.as_mut().expect("vanilla ai");
            for task in ai.tasks.tasks.iter_mut() {
                if task.base().code != "lookaround" {
                    task.base_mut().priority = -1.0;
                }
            }
            for slot in ai.tasks.active.iter_mut() {
                *slot = None;
            }
        }
        let is_looking = |mob: &Arc<Mob>| {
            mob.runtime
                .lock()
                .expect("mob runtime lock")
                .ai
                .as_ref()
                .is_some_and(|ai| ai.tasks.is_task_active("lookaround"))
        };
        let mut activated = None;
        for _ in 0..500 {
            let before = manager.position(spawn.entity_id).unwrap();
            let step = manager.step(1.0 / 30.0);
            let after = manager.position(spawn.entity_id).unwrap();
            if is_looking(&mob) {
                activated = Some((before, after, step));
                break;
            }
        }
        let (before, after, step) = activated.expect("lookaround never ran");
        assert!(
            step.moved
                .iter()
                .any(|(id, _, _, _)| *id == spawn.entity_id),
            "lookaround yaw change must be broadcast"
        );
        let turned = angle_rad_distance(before.yaw, after.yaw);
        assert!(turned.abs() > 1e-4, "lookaround did not turn the body");
        assert!(
            turned.abs() <= std::f32::consts::FRAC_PI_4 * 0.5 + 1e-4,
            "lookaround turned too far: {turned}"
        );
        // `idleUntilMs = now + minduration + rand(maxduration - minduration)`
        // with the 2000..4000 ms defaults: 60..120 frames.
        let mut frames = 1;
        while is_looking(&mob) && frames < 400 {
            manager.step(1.0 / 30.0);
            frames += 1;
        }
        assert!(
            (55..=125).contains(&frames),
            "lookaround lasted {frames} frames"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn natural_spawner_populates_around_a_player() {
        let (manager, dir) = test_manager_with_spawning("natural", true);
        let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let player = Arc::new(PlayerHandle::new(
            9,
            99,
            "Spawner".to_string(),
            "spawner-uid".to_string(),
            Arc::new(OutboundQueue::new(1024 * 1024)),
            Arc::clone(&empty_frame),
            Arc::clone(&empty_frame),
            None,
            Position {
                x: 0.5,
                y: 101.0,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        player.set_game_mode(1);
        player.mark_ready();
        manager.world.add_player(Arc::clone(&player));
        manager.world.advance(12 * 3600);
        for _ in 0..64 {
            *manager.last_natural_spawn.lock().expect("spawn lock") =
                Instant::now() - Duration::from_secs(3);
            manager.step(0.1);
            if manager.count() > 0 {
                break;
            }
        }
        assert!(manager.count() > 0, "natural spawner produced no mobs");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hostile_mob_chases_a_nearby_player() {
        let (manager, dir) = test_manager("chase");
        let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let player = Arc::new(PlayerHandle::new(
            7,
            77,
            "Target".to_string(),
            "target-uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&empty_frame),
            Arc::clone(&empty_frame),
            None,
            Position {
                x: 0.5,
                y: 101.0,
                z: 8.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        player.set_game_mode(1);
        player.mark_ready();
        manager.world.add_player(Arc::clone(&player));

        let spawn = manager
            .spawn(
                "wolf-eurasian-adult-male",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn wolf");
        let before = manager.position(spawn.entity_id).unwrap();
        let mut moved_steps = 0;
        for _ in 0..1800 {
            let previous = manager.position(spawn.entity_id).unwrap();
            manager.step(0.1);
            let current = manager.position(spawn.entity_id).unwrap();
            let dx = current.x - previous.x;
            let dz = current.z - previous.z;
            if dx.hypot(dz) > 0.05 {
                moved_steps += 1;
                let alignment = dx * (current.yaw.sin() as f64) + dz * (current.yaw.cos() as f64);
                assert!(
                    alignment > 0.0,
                    "wolf moved opposite its facing: dx={dx:.3} dz={dz:.3} yaw={:.3} alignment={alignment:.3}",
                    current.yaw
                );
            }
        }
        let after = manager.position(spawn.entity_id).unwrap();
        assert!(
            after.z > before.z + 0.1,
            "wolf should move toward the player: before={before:?} after={after:?}"
        );
        assert!(moved_steps > 0, "wolf never moved during the chase");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hostile_mob_attacks_a_player_in_reach() {
        let (manager, dir) = test_manager("attack");
        let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let player = Arc::new(PlayerHandle::new(
            7,
            77,
            "Target".to_string(),
            "target-uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&empty_frame),
            Arc::clone(&empty_frame),
            None,
            Position {
                x: 0.5,
                y: 101.0,
                z: 2.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        player.set_game_mode(1);
        player.mark_ready();
        manager.world.add_player(Arc::clone(&player));
        manager
            .spawn(
                "wolf-eurasian-adult-male",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn wolf");
        let mut attacked = false;
        for _ in 0..1800 {
            let step = manager.step(0.1);
            if step
                .attacks
                .iter()
                .any(|attack| attack.target_client_id == 7)
            {
                attacked = true;
                break;
            }
        }
        assert!(attacked, "wolf should attack the player in reach");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn animation_payload_matches_the_vanilla_protobuf_net_layout() {
        let bytes = animation_payload(123, &[(0x1234_5678, 1024)]);
        assert_eq!(
            bytes,
            vec![
                0x08, 0x80, 0x08, 0x10, 0x01, 0x18, 0x01, 0x20, 0xf8, 0xac, 0xd1, 0x91, 0x01, 0x28,
                0x01, 0x30, 0x01, 0x38, 0x7b,
            ]
        );
        assert_eq!(animation_crc("walk"), 227_637_845);
        assert_eq!(animation_crc("die"), 964_231_127);
    }

    #[test]
    fn animation_entries_use_entity_metadata_speeds() {
        let catalog = load_catalog(std::path::Path::new("../../data/entity-ai.json"))
            .or_else(|_| load_catalog(std::path::Path::new("data/entity-ai.json")))
            .expect("mob catalog");
        let chicken = catalog.get("chicken-hen").expect("chicken");
        assert_eq!(
            animation_entry(chicken, "die"),
            (animation_crc("die"), 1280)
        );
        assert_eq!(animation_entry(chicken, "hurt").1, 2253);
        assert_eq!(animation_entry(chicken, "walk").1, 1024);
    }

    #[test]
    fn entity_cube_particles_match_the_vanilla_binary_layout() {
        let position = Position {
            x: 1.5,
            y: 100.25,
            z: -2.0,
            yaw: 0.0,
            pitch: 0.0,
        };
        let data = entity_cube_particles_data(position, 123, 0.15, 70, 0.4, 1.0);
        assert_eq!(data.len(), 48);
        assert_eq!(f64::from_le_bytes(data[0..8].try_into().unwrap()), 1.5);
        assert_eq!(f64::from_le_bytes(data[8..16].try_into().unwrap()), 100.25);
        assert_eq!(f64::from_le_bytes(data[16..24].try_into().unwrap()), -2.0);
        assert_eq!(i64::from_le_bytes(data[24..32].try_into().unwrap()), 123);
        assert_eq!(i32::from_le_bytes(data[32..36].try_into().unwrap()), 70);
        assert_eq!(f32::from_le_bytes(data[36..40].try_into().unwrap()), 0.15);
        assert_eq!(f32::from_le_bytes(data[40..44].try_into().unwrap()), 0.4);
        assert_eq!(f32::from_le_bytes(data[44..48].try_into().unwrap()), 1.0);
    }

    #[test]
    fn catalog_reads_entity_sounds_and_idle_chance() {
        let catalog = load_catalog(std::path::Path::new("../../data/entity-ai.json"))
            .or_else(|_| load_catalog(std::path::Path::new("data/entity-ai.json")))
            .expect("mob catalog");
        let chicken = catalog.get("chicken-hen").expect("chicken");
        let drifter = catalog.get("drifter-normal").expect("drifter");
        assert_eq!(drifter.harvest_duration, 2.0);
        let hurt = chicken.sounds.hurt.as_ref().expect("chicken hurt sound");
        assert_eq!(hurt.path, "sounds/creature/chicken/hurt");
        assert!(chicken.sounds.idle.is_some());
        assert!(chicken.idle_sound_chance > 0.0);
    }

    /// Frame-time benchmark: `cargo test --release bench_vanilla_mob_frames
    /// -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_vanilla_mob_frames() {
        let (manager, dir) = test_manager("bench-frames");
        let assets = manager.assets.as_ref().expect("assets");
        // Production attaches the block light map on the first join.
        manager.set_light_map(Arc::new(crate::light::BlockLightMap::new(
            Arc::clone(&manager.world),
            assets,
        )));
        let stone = assets
            .block_by_code("rock-granite")
            .and_then(|b| b.block_id)
            .expect("stone");
        let base = 512_000;
        // Scattered walls and plateaus so pathfinding has work to do.
        let mut seed = 12345u64;
        let mut rnd = |n: i32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as i32
        };
        for _ in 0..120 {
            let (x, z) = (base + rnd(160) - 80, base + rnd(160) - 80);
            let (len, h) = (3 + rnd(8), 1 + rnd(3));
            let along_x = rnd(2) == 0;
            for i in 0..len {
                for y in 100..100 + h {
                    let p = if along_x {
                        (x + i, y, z)
                    } else {
                        (x, y, z + i)
                    };
                    manager.world.set_block(p, stone);
                }
            }
        }
        let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        for (i, (dx, dz)) in [(0, 0), (30, 10), (-20, 25)].into_iter().enumerate() {
            let player = Arc::new(PlayerHandle::new(
                20 + i as i32,
                900 + i as i64,
                format!("Bench{i}"),
                format!("bench-{i}"),
                Arc::new(OutboundQueue::new(64 * 1024)),
                Arc::clone(&empty_frame),
                Arc::clone(&empty_frame),
                None,
                Position {
                    x: base as f64 + dx as f64 + 0.5,
                    y: 100.0,
                    z: base as f64 + dz as f64 + 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                PlayerInventory::new(),
                "player".to_string(),
                128,
                false,
            ));
            player.set_game_mode(1);
            player.mark_ready();
            manager.world.add_player(player);
        }
        let codes = [
            "wolf-eurasian-adult-male",
            "chicken-hen",
            "hare-european-adult-male",
            "fox-red-adult-male",
            "raccoon-common-adult-female",
            "deer-redbrocket-adult-male",
            "bear-brown-adult-male",
            "sheep-bighorn-adult-female",
            "butterfly-monarch",
        ];
        for i in 0..400 {
            let code = codes[i % codes.len()];
            // Two thirds near the players, the rest beyond simulation range.
            let r = if i % 3 == 2 { 300 } else { 90 };
            let pos = Position {
                x: (base + rnd(2 * r) - r) as f64 + 0.5,
                y: 103.0,
                z: (base + rnd(2 * r) - r) as f64 + 0.5,
                yaw: 0.0,
                pitch: 0.0,
            };
            manager.spawn(code, pos);
        }
        // Warm up (AI creation, first paths), then measure.
        for _ in 0..60 {
            manager.step(1.0 / 30.0);
        }
        *manager.vanilla.prof.lock().unwrap() = [0; 8];
        let frames = 900;
        let mut worst = std::time::Duration::ZERO;
        let started = Instant::now();
        for _ in 0..frames {
            let t = Instant::now();
            manager.step(1.0 / 30.0);
            worst = worst.max(t.elapsed());
        }
        let total = started.elapsed();
        let prof = *manager.vanilla.prof.lock().unwrap();
        let per = |v: u64| v as f64 / 1e6 / frames as f64;
        eprintln!(
            "BENCH {} mobs: {:.3} ms/frame avg, worst {:.1} ms | setup {:.3} inactive {:.3} emotions {:.3} traverser {:.3} tasks {:.3} repulse {:.3} physics {:.3} finish {:.3}",
            manager.count(),
            total.as_secs_f64() * 1000.0 / frames as f64,
            worst.as_secs_f64() * 1000.0,
            per(prof[0]), per(prof[1]), per(prof[2]), per(prof[3]), per(prof[4]), per(prof[5]), per(prof[6]), per(prof[7])
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vanilla_astar_detours_a_wall_and_steps_up_a_block() {
        use crate::ai::blocks::BlockAccess;
        use crate::ai::geom::Cuboidf;
        use crate::ai::pathfind::AStar;
        let (manager, dir) = test_manager("vanilla-astar");
        let assets = manager.assets.as_ref().expect("assets");
        let stone = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .expect("stone");
        // Vanilla truncates coordinates (`(int)`), valid only for the
        // positive world range, so the scene sits at x/z >= 100.
        // Three-high wall across z=98..102 at x=105, and a one-block plateau
        // at x>=108 that the goal stands on.
        for z in 98..=102 {
            for y in 100..=102 {
                manager.world.set_block((105, y, z), stone);
            }
        }
        for x in 108..=112 {
            for z in 97..=103 {
                manager.world.set_block((x, 100, z), stone);
            }
        }
        let collision = Collision::from_parts(
            &manager.world,
            Some(assets),
            true,
            false,
            100,
            collision::surface_block(Some(assets)),
        );
        let ba = BlockAccess::new(
            &collision,
            &manager.vanilla.table,
            &crate::ai::blocks::NoBlockEntityState,
            256,
        );
        let mut astar = AStar::default();
        let mut rng = crate::ai::Rng::new(7);
        let path = astar
            .find_path_as_waypoints(
                &ba,
                &mut rng,
                (100, 100, 100),
                (110, 101, 100),
                -1.0,
                4,
                1.1251,
                // 0.6 wide: vanilla A* tests the box at a random 0.3..0.7 in-block
                // offset, so wider boxes cannot hug a step edge.
                &Cuboidf::entity_box(0.6, 0.9),
                9999,
                0,
                crate::ai::blocks::CreatureType::Default,
            )
            .expect("vanilla A* path");
        assert!(
            path.iter().any(|w| (w.z - 100.5).abs() > 2.5),
            "path must leave the blocked row: {path:?}"
        );
        let last = path.last().expect("waypoint");
        assert_eq!(
            (last.x as i32, last.y as i32, last.z as i32),
            (110, 101, 100)
        );
        assert!(
            path.iter().any(|w| w.y >= 101.0),
            "path must step up onto the plateau"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vanilla_physics_lands_on_the_ground_and_stops() {
        use crate::ai::blocks::BlockAccess;
        use crate::ai::geom::{Cuboidf, Vec3d};
        use crate::ai::physics::{
            physics_tick, CollisionTester, Habitat, PhysicsConfig, PhysicsEnv, PhysicsState,
        };
        struct NoEnv;
        impl PhysicsEnv for NoEnv {
            fn elapsed_ms(&self) -> i64 {
                10_000
            }
            fn wind_speed_at(&self, _pos: Vec3d) -> Vec3d {
                Vec3d::ZERO
            }
        }
        let (manager, dir) = test_manager("vanilla-physics");
        let assets = manager.assets.as_ref().expect("assets");
        let collision = Collision::from_parts(
            &manager.world,
            Some(assets),
            true,
            false,
            100,
            collision::surface_block(Some(assets)),
        );
        let ba = BlockAccess::new(
            &collision,
            &manager.vanilla.table,
            &crate::ai::blocks::NoBlockEntityState,
            256,
        );
        let cfg = PhysicsConfig::new(
            Cuboidf::entity_box(0.9, 1.0),
            Cuboidf::entity_box(0.9, 1.0),
            None,
            None,
            Habitat::Land,
            false,
            false,
            0.5,
            1.0,
            false,
        );
        let mut st = PhysicsState::new(Vec3d::new(0.5, 104.0, 0.5), 0.0);
        let mut tester = CollisionTester::default();
        let mut landed = None;
        for tick in 0..120 {
            let ev = physics_tick(&cfg, &mut st, &ba, &NoEnv, &mut tester, 1.0 / 30.0);
            if let Some((before, motion_y)) = ev.fell_to_ground {
                landed = Some((tick, before, motion_y));
                // `OnEntityCollide` fires for the ground block it landed on.
                assert!(
                    ev.collided
                        .iter()
                        .any(|c| c.pos == (0, 99, 0) && c.block != 0 && c.axis == 1 && c.is_impact),
                    "landing collides with the ground: {:?}",
                    ev.collided
                );
            }
        }
        let (tick, before, motion_y) = landed.expect("entity never landed");
        assert!(
            (st.pos.y - 100.0).abs() < 1e-6,
            "rests on the ground, y={}",
            st.pos.y
        );
        assert!(st.on_ground && st.motion.y == 0.0);
        assert!(
            (before.y - 104.0).abs() < 1e-6,
            "fall started at the drop height"
        );
        assert!(motion_y < -0.1, "landing speed {motion_y}");
        // 4 blocks with 0.37 g/s per 1/60 frame and 0.983 drag: about 1 s.
        // 4 blocks: n ticks fall ~0.0123*n^2 blocks (0.37/s per 1/60 frame, x2 per tick).
        assert!((15..=22).contains(&tick), "landed after {tick} ticks");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pathfinding_routes_around_a_wall() {
        let (manager, dir) = test_manager("pathfind-wall");
        let assets = manager.assets.as_ref().expect("assets");
        let wall_id = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .expect("wall block");
        for z in -2..=2 {
            for y in 100..=102 {
                manager.world.set_block((5, y, z), wall_id);
            }
        }
        let collision = Collision::from_parts(
            &manager.world,
            Some(assets),
            true,
            false,
            100,
            collision::surface_block(Some(assets)),
        );
        let start = Position {
            x: 0.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let goal = Position {
            x: 10.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let path = manager
            .find_path(start, goal, &collision, 0.3, 1.3, 1.1, 4)
            .expect("path around wall");
        assert!(!path.is_empty());
        assert!(
            path.iter().any(|node| node.z.abs() > 2.0),
            "path must leave the blocked row: {path:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mob_jumps_onto_a_one_block_step() {
        let (manager, dir) = test_manager("jump-step");
        let assets = manager.assets.as_ref().expect("assets");
        let step_id = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .expect("step block");
        // Raise a plateau one block above the flat ground. The target stands
        // on top, so the only route uses the A* step-up transition.
        for x in 5..=12 {
            for z in -2..=2 {
                manager.world.set_block((x, 100, z), step_id);
            }
        }
        let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let player = Arc::new(PlayerHandle::new(
            11,
            110,
            "Climber".to_string(),
            "climber-uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&empty_frame),
            Arc::clone(&empty_frame),
            None,
            Position {
                x: 10.5,
                y: 101.0,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        player.set_game_mode(1);
        player.mark_ready();
        manager.world.add_player(Arc::clone(&player));
        let spawn = manager
            .spawn(
                "wolf-eurasian-adult-male",
                Position {
                    x: 0.5,
                    y: 100.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn wolf");
        let mut max_y = 100.0f64;
        let mut last_y = 100.0f64;
        for _ in 0..3600 {
            manager.step(0.1);
            let position = manager.position(spawn.entity_id).unwrap();
            max_y = max_y.max(position.y);
            last_y = position.y;
            if position.x > 6.0 && position.y >= 100.95 {
                break;
            }
        }
        assert!(
            max_y >= 100.95,
            "wolf never climbed the one-block step: max_y={max_y:.3} last_y={last_y:.3}"
        );
        assert!(
            last_y >= 100.95,
            "wolf did not stay on the step: last_y={last_y:.3}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mob_snapshot_restores_live_mobs_and_corpses() {
        let (manager, dir) = test_manager("mob-snapshot");
        let pig = manager
            .spawn(
                "pig-eurasian-adult-male",
                Position {
                    x: 2.5,
                    y: 100.0,
                    z: 1.5,
                    yaw: 0.5,
                    pitch: 0.0,
                },
            )
            .expect("pig");
        let chicken = manager
            .spawn(
                "chicken-hen",
                Position {
                    x: -1.5,
                    y: 100.0,
                    z: 3.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("chicken");
        let pig_mob = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&pig.entity_id)
            .cloned()
            .expect("pig mob");
        manager.apply_damage(&pig_mob, 1000.0, TargetRef::Mob(1));
        let saved = manager.snapshot();
        assert_eq!(saved.len(), 2);

        let (restored, restore_dir) = test_manager("mob-snapshot-restore");
        restored.restore(&saved);
        assert_eq!(restored.count(), 2);
        let mobs = restored.mobs.read().expect("mobs lock");
        let dead = mobs.values().filter(|mob| !mob.is_alive()).count();
        assert_eq!(dead, 1, "dead corpse should survive restart");
        assert!(mobs.values().any(|mob| mob.is_alive()));
        assert!(mobs.values().any(|mob| {
            let p = mob.position();
            (p.x - chicken.position.x).abs() < 1e-9 && (p.z - chicken.position.z).abs() < 1e-9
        }));
        drop(mobs);
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(restore_dir).unwrap();
    }

    fn neutral_harvest() -> HarvestContext<'static> {
        HarvestContext {
            stat: &|_| 1.0,
            active_tool: Some(0),
            has_nutrition: &|_| true,
            max_stack_size: &|_| 64,
        }
    }

    #[test]
    fn harvest_drop_multiplier_follows_death_cause() {
        let (manager, dir) = test_manager("death-mul");
        let mut behavior = SavedMobBehavior::default();
        assert_eq!(manager.death_drop_multiplier(&behavior), 1.0);
        behavior.death_reason = Some(2);
        assert_eq!(manager.death_drop_multiplier(&behavior), 0.5);
        behavior.death_reason = Some(1);
        behavior.death_damage_type = Some(14);
        assert_eq!(manager.death_drop_multiplier(&behavior), 0.25);
        behavior.death_damage_type = Some(2);
        behavior.death_by_entity = Some("game:wolf-eurasian-adult-male".to_string());
        assert_eq!(manager.death_drop_multiplier(&behavior), 0.4);
        behavior.death_by_player = Some("tester".to_string());
        assert_eq!(manager.death_drop_multiplier(&behavior), 1.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn harvest_drops_scale_with_loot_stat_and_weight() {
        let (manager, dir) = test_manager("harvest-gen");
        let def = manager.definition("pig-eurasian-adult-male").expect("pig");
        let behavior = SavedMobBehavior {
            animal_weight: Some(1.0),
            ..SavedMobBehavior::default()
        };
        let none = HarvestContext {
            stat: &|_| 0.0,
            ..neutral_harvest()
        };
        assert!(manager
            .generate_harvest_drops(&def, &behavior, &none)
            .is_empty());
        let full: i32 = (0..40)
            .flat_map(|_| manager.generate_harvest_drops(&def, &behavior, &neutral_harvest()))
            .map(|stack| stack.stack_size.unwrap_or(0))
            .sum();
        let thin = SavedMobBehavior {
            animal_weight: Some(0.5),
            ..behavior
        };
        let half: i32 = (0..40)
            .flat_map(|_| manager.generate_harvest_drops(&def, &thin, &neutral_harvest()))
            .map(|stack| stack.stack_size.unwrap_or(0))
            .sum();
        assert!(full > 0);
        assert!(
            (half as f32) < full as f32 * 0.7,
            "half-weight animals yield about half: {half} vs {full}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn animal_weight_starts_light_and_tracks_meals() {
        let (manager, dir) = test_manager("animal-weight");
        let spawn = manager
            .spawn(
                "pig-eurasian-adult-male",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn");
        let mob = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawn.entity_id)
            .cloned()
            .expect("mob");
        let now = manager.total_hours();
        {
            let runtime = mob.runtime.lock().expect("mob runtime lock");
            let weight = runtime.behavior.animal_weight.expect("harvestable weight");
            assert!((0.66..=0.86).contains(&weight), "spawn weight {weight}");
        }
        manager.set_animal_weight_climate(true, Arc::new(|_, _| -10.0));
        let mut runtime = mob.runtime.lock().expect("mob runtime lock");
        // Recently fed: 30 hours of 3-hour steps at 0.051 each reach full weight.
        runtime.behavior.animal_weight = Some(0.6);
        runtime.behavior.last_meal_hours = Some(now - 40.0);
        runtime.behavior.last_weight_update_hours = Some(now - 30.0);
        manager.update_animal_weight(&mob, &mut runtime, 2.0);
        assert_eq!(runtime.behavior.animal_weight, Some(1.0));
        // Starving in the cold: loses 0.003 per 3-hour step.
        runtime.behavior.last_meal_hours = None;
        runtime.behavior.last_weight_update_hours = Some(now - 31.0);
        manager.update_animal_weight(&mob, &mut runtime, 2.0);
        let weight = runtime.behavior.animal_weight.unwrap();
        assert!((weight - 0.97).abs() < 1e-4, "starved weight {weight}");
        // harshWinters off pins the weight at 1.
        manager.harsh_winters.store(false, Ordering::Relaxed);
        manager.update_animal_weight(&mob, &mut runtime, 2.0);
        assert_eq!(runtime.behavior.animal_weight, Some(1.0));
        drop(runtime);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn spawning_and_killing_a_mob_produces_loot() {
        let (manager, dir) = test_manager("spawn-loot");
        let spawn = manager
            .spawn(
                "pig-eurasian-adult-male",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn");
        assert_eq!(manager.count(), 1);
        let mob = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawn.entity_id)
            .cloned()
            .expect("mob");
        manager.apply_damage(&mob, 1000.0, TargetRef::Mob(1));
        assert!(!mob.is_alive());
        let (_corpse, stacks) = manager
            .harvest(spawn.entity_id, &neutral_harvest())
            .expect("skin pig");
        assert!(stacks > 0, "expected pig loot on the carcass");
        let inventory = manager
            .harvest_inventory(spawn.entity_id)
            .expect("carcass inventory");
        assert!(
            inventory
                .iter()
                .flatten()
                .any(|stack| stack.stack_size.unwrap_or(0) > 0),
            "skinning should fill the carcass inventory"
        );
        {
            // Simulate the death timer having elapsed instead of sleeping.
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            runtime.death_at = Some(Instant::now() - Duration::from_secs(96 * 3600));
        }
        let step = manager.step(0.1);
        assert!(
            step.loot.is_empty(),
            "vanilla dead decay does not spawn uneaten loot"
        );
        assert_eq!(step.particles.len(), 1, "decay should emit cube particles");
        assert!(
            step.despawned.iter().any(|(id, _)| *id == spawn.entity_id),
            "dead mob should despawn"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn grow_behavior_replaces_a_baby_with_its_adult_code() {
        let (manager, dir) = test_manager("grow");
        let spawn = manager
            .spawn(
                "chicken-henpoult",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn poult");
        let mob = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawn.entity_id)
            .cloned()
            .expect("mob");
        {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            runtime.behavior.spawn_total_hours -= 1000.0;
            runtime.next_behavior_check = Instant::now();
        }
        let step = manager.step(0.1);
        assert!(
            step.spawned
                .iter()
                .any(|(code, _, _)| code == "chicken-hen"),
            "poult should grow into a hen: {:?}",
            step.spawned
                .iter()
                .map(|(code, _, _)| code)
                .collect::<Vec<_>>()
        );
        assert!(step.despawned.iter().any(|(id, _)| *id == spawn.entity_id));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pregnant_animal_gives_birth_to_the_configured_offspring() {
        let (manager, dir) = test_manager("birth");
        let spawn = manager
            .spawn(
                "pig-eurasian-adult-female",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn pig");
        let mob = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawn.entity_id)
            .cloned()
            .expect("mob");
        {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            runtime.behavior.pregnant = true;
            runtime.behavior.pregnancy_start_days = manager.total_days() - 100.0;
            runtime.next_behavior_check = Instant::now();
        }
        let step = manager.step(0.1);
        assert!(
            step.spawned
                .iter()
                .any(|(code, _, _)| code.starts_with("pig-eurasian-baby-")),
            "pig should give birth: {:?}",
            step.spawned
                .iter()
                .map(|(code, _, _)| code)
                .collect::<Vec<_>>()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn villager_activity_schedule_drives_movement() {
        if crate::mob_activities::load_collection("baker").is_none() {
            return;
        }
        let (manager, dir) = test_manager("activity");
        let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let player = Arc::new(PlayerHandle::new(
            8,
            88,
            "Watcher".to_string(),
            "watcher-uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&empty_frame),
            Arc::clone(&empty_frame),
            None,
            Position {
                x: 0.5,
                y: 101.0,
                z: 8.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        player.set_game_mode(1);
        player.mark_ready();
        manager.world.add_player(Arc::clone(&player));
        manager.world.advance(12 * 3600);
        let spawn = manager
            .spawn(
                "villager-nadiya-female-baker-beata",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn villager");
        for _ in 0..12 {
            manager.step(0.1);
        }
        let mob = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawn.entity_id)
            .cloned()
            .expect("villager");
        let runtime = mob.runtime.lock().expect("mob runtime lock");
        assert!(
            matches!(runtime.intent, Intent::Wander(_)),
            "activity should drive a goto, got {:?}",
            runtime.intent
        );
        drop(runtime);
        drop(mob);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn trader_spawn_gets_a_stocked_inventory() {
        let (manager, dir) = test_manager("trader-stock");
        let spawn = manager
            .spawn(
                "trader-female-commodities-temperate",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn trader");
        let inventory = manager
            .trader_inventory(spawn.entity_id)
            .expect("trader inventory");
        let stocked = inventory
            .trade_items
            .iter()
            .filter(|trade| trade.as_ref().is_some_and(|trade| trade.stock > 0))
            .count();
        assert!(stocked > 0, "trader inventory should be stocked");
        assert!(
            inventory.slots[crate::trading::MONEY_SLOT].is_some(),
            "trader starts with currency"
        );
        let data = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawn.entity_id)
            .expect("trader")
            .data();
        let (tree, _) = crate::treeattr::decode(&data[8..]).expect("entity tree");
        assert!(
            tree.iter().any(|(key, _)| key == "traderInventory"),
            "entity blob carries traderInventory"
        );
        let outfit_codes = tree
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("outfitcodes", crate::treeattr::Attr::StringArray(values)) => Some(values),
                _ => None,
            });
        let outfit_slots = tree
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("outfitslots", crate::treeattr::Attr::StringArray(values)) => Some(values),
                _ => None,
            });
        let codes = outfit_codes.expect("outfitcodes watched attribute");
        let slots = outfit_slots.expect("outfitslots watched attribute");
        assert!(!codes.is_empty(), "trader outfit must not be empty");
        assert_eq!(codes.len(), slots.len());
        assert!(tree.iter().any(|(key, value)| matches!(
            (key.as_str(), value),
            ("outfitversion", crate::treeattr::Attr::Int(1))
        )));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn villager_spawn_has_outfit_attributes() {
        let (manager, dir) = test_manager("villager-outfit");
        let spawn = manager
            .spawn(
                "villager-nadiya-female-baker-beata",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn villager");
        let data = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawn.entity_id)
            .expect("villager")
            .data();
        let (tree, _) = crate::treeattr::decode(&data[8..]).expect("entity tree");
        let codes = tree
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("outfitcodes", crate::treeattr::Attr::StringArray(values)) => Some(values),
                _ => None,
            })
            .expect("outfitcodes watched attribute");
        let slots = tree
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("outfitslots", crate::treeattr::Attr::StringArray(values)) => Some(values),
                _ => None,
            })
            .expect("outfitslots watched attribute");
        assert!(!codes.is_empty());
        assert_eq!(codes.len(), slots.len());
        assert!(slots.iter().any(|slot| slot == "upperbody"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn milkable_animal_can_be_milked_once_per_day() {
        let (manager, dir) = test_manager("milk");
        let spawn = manager
            .spawn(
                "goat-angora-adult-female",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn goat");
        let mob = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawn.entity_id)
            .cloned()
            .expect("mob");
        {
            let mut runtime = mob.runtime.lock().expect("mob runtime lock");
            runtime.behavior.last_birth_days = manager.total_days() - 1.0;
            runtime.behavior.last_milked_hours = -1000.0;
            runtime.behavior.stress_level = 0.0;
        }
        let milk = manager.try_milk(spawn.entity_id).expect("milk goat");
        assert_eq!(milk.0, "milkportion");
        assert!(milk.1 >= 1);
        assert!(manager.try_milk(spawn.entity_id).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rope_lead_is_limited_by_generation() {
        let (manager, dir) = test_manager("lead");
        let spawn = manager
            .spawn(
                "chicken-hen",
                Position {
                    x: 0.5,
                    y: 101.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )
            .expect("spawn chicken");
        assert!(!manager.try_attach_lead(spawn.entity_id, 4));
        let mob = manager
            .mobs
            .read()
            .expect("mobs lock")
            .get(&spawn.entity_id)
            .cloned()
            .expect("mob");
        mob.runtime
            .lock()
            .expect("mob runtime lock")
            .behavior
            .generation = 2;
        assert!(manager.try_attach_lead(spawn.entity_id, 4));
        assert_eq!(manager.lead_holder(spawn.entity_id), Some(4));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn erel_and_eidolon_tasks_are_supported_by_the_vanilla_ai() {
        let path = if std::path::Path::new("data/entity-ai.json").exists() {
            std::path::Path::new("data/entity-ai.json")
        } else {
            std::path::Path::new("../../data/entity-ai.json")
        };
        let catalog = load_catalog(path).expect("mob catalog");
        for code in ["erel-corrupted", "erel-pristine", "eidolon-immobilized"] {
            let def = catalog.get(code).expect("definition");
            assert!(
                crate::mobs::vanilla::supported(def),
                "{code} must run the vanilla AI"
            );
        }
    }

    #[test]
    fn crop_diet_matches_vanilla_food_tags() {
        let (manager, dir) = test_manager("diet");
        let assets =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .expect("assets");
        let carrot = assets.block_by_code("crop-carrot-1").expect("carrot");
        let chicken = manager.definition("chicken-hen").expect("chicken");
        let hare = manager
            .definition("hare-european-adult-female")
            .expect("hare");
        assert!(
            !diet_matches_crop(chicken.diet.as_ref().expect("chicken diet"), carrot),
            "chickens eat grain, not nibbleCrop vegetables"
        );
        assert!(
            diet_matches_crop(hare.diet.as_ref().expect("hare diet"), carrot),
            "hares eat nibbleCrop vegetables"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod projectile_hurt_tests {
    use super::*;
    use crate::outbound::OutboundQueue;
    use crate::world::{PlayerHandle, PlayerInventory};

    fn manager(tag: &str) -> (Arc<MobManager>, std::path::PathBuf) {
        super::tests::test_manager(tag)
    }

    fn hit(source: Position, knockback: f32, y_div: f32, ignore: bool) -> EntityHit {
        EntityHit {
            damage: 1.0,
            damage_type: "PiercingAttack",
            damage_tier: 0,
            source_pos: Some(source),
            knockback_strength: knockback,
            y_dir_knockback_div: y_div,
            ignore_inv_frames: ignore,
            thrown_boulder: false,
        }
    }

    fn at(x: f64, y: f64, z: f64) -> Position {
        Position {
            x,
            y,
            z,
            yaw: 0.0,
            pitch: 0.0,
        }
    }

    #[test]
    fn knockback_matches_entity_receive_damage() {
        // Source level with the target: horizontal attack -> Y = 0.05, then
        // normalized; resistance 0 -> factor = strength / 10.
        let (kb, dir) =
            vanilla_knockback((101.0, 100.0, 100.0), (100.0, 100.0, 100.0), 2.0, 1.0, 0.0);
        let len = (1.0f64 + 0.05 * 0.05).sqrt();
        assert!((kb[0] - 0.2 / len).abs() < 1e-6, "{kb:?}");
        assert!((kb[1] - 0.2 * 0.05 / len).abs() < 1e-6);
        assert_eq!(kb[2], 0.0);
        assert!((dir - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        // Source above at 45 degrees -> Y = 0.7, divided by YDirKnockbackDiv.
        let (kb, _) =
            vanilla_knockback((101.0, 100.0, 100.0), (100.0, 101.0, 100.0), 1.0, 3.0, 0.0);
        assert!((kb[1] - 0.7 / 3.0 * 0.1).abs() < 1e-9, "{kb:?}");
        // Full knockback resistance cancels knockback.
        let (kb, _) =
            vanilla_knockback((101.0, 100.0, 100.0), (100.0, 100.0, 100.0), 2.0, 1.0, 1.0);
        assert_eq!(kb, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn projectile_hit_knocks_a_vanilla_mob_away_from_the_projectile() {
        /// Largest +X displacement over half a second after one hit.
        fn push(tag: &str, strength: f32) -> f64 {
            let (manager, dir) = manager(tag);
            // Creatures are only simulated near a player.
            let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
            let player = Arc::new(PlayerHandle::new(
                8,
                88,
                "Archer".to_string(),
                "archer-uid".to_string(),
                Arc::new(OutboundQueue::new(64 * 1024)),
                Arc::clone(&empty_frame),
                Arc::clone(&empty_frame),
                None,
                at(110.5, 100.0, 124.5),
                PlayerInventory::new(),
                "player".to_string(),
                128,
                false,
            ));
            player.set_game_mode(1);
            player.mark_ready();
            manager.world.add_player(Arc::clone(&player));
            let mob = manager
                .spawn("chicken-hen", at(110.5, 100.0, 110.5))
                .expect("spawn chicken");
            for _ in 0..30 {
                manager.step(1.0 / 30.0);
            }
            let start = manager.position(mob.entity_id).unwrap();
            assert!(manager.damage_from_projectile(
                mob.entity_id,
                0,
                0,
                hit(
                    at(start.x - 1.0, start.y + 0.5, start.z),
                    strength,
                    1.0,
                    false
                )
            ));
            let mut max_dx: f64 = 0.0;
            for _ in 0..6 {
                manager.step(1.0 / 30.0);
                max_dx = max_dx.max(manager.position(mob.entity_id).unwrap().x - start.x);
            }
            std::fs::remove_dir_all(dir).unwrap();
            max_dx
        }
        // Spear: Weight 0.3 * 0.65 blocks/frame * knockbackFactor 10.
        let pushed = push("projectile-knockback", 0.3 * 0.65 * 10.0);
        let control = push("projectile-knockback-none", 0.0);
        eprintln!("knockback displacement {pushed:.3} (no-knockback control {control:.3})");
        assert!(
            pushed > control + 0.2,
            "pushed {pushed:.3}, control {control:.3}"
        );
    }

    #[test]
    fn creatures_without_the_vanilla_ai_are_knocked_back_too() {
        let (manager, dir) = manager("legacy-knockback");
        let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let player = Arc::new(PlayerHandle::new(
            8,
            88,
            "Archer".to_string(),
            "archer-uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&empty_frame),
            Arc::clone(&empty_frame),
            None,
            at(110.5, 100.0, 124.5),
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        player.set_game_mode(1);
        player.mark_ready();
        manager.world.add_player(Arc::clone(&player));
        let spawned = manager
            .spawn(
                "trader-female-commodities-temperate",
                at(110.5, 100.0, 110.5),
            )
            .or_else(|| manager.spawn("trader-male-commodities-temperate", at(110.5, 100.0, 110.5)))
            .expect("spawn trader");
        let mob = Arc::clone(&manager.mobs.read().unwrap()[&spawned.entity_id]);
        assert!(!vanilla::supported(&mob.def), "traders use the legacy AI");
        let start = manager.position(spawned.entity_id).unwrap();
        assert!(manager.damage_from_projectile(
            spawned.entity_id,
            0,
            0,
            hit(at(start.x - 1.0, start.y + 0.5, start.z), 1.95, 1.0, false)
        ));
        let kb = mob.runtime.lock().unwrap().knockback_velocity;
        // kbdir (0.195 blocks/frame) as blocks per second.
        assert!(kb.0 > 10.0 && kb.1.abs() < 1e-6, "{kb:?}");
        for _ in 0..10 {
            manager.step(0.1);
        }
        let moved = manager.position(spawned.entity_id).unwrap().x - start.x;
        assert!(moved > 0.3, "moved {moved:.3}");
        // Ground/air drag has removed most of it after a second.
        let left = mob.runtime.lock().unwrap().knockback_velocity;
        assert!(left.0 < kb.0 * 0.1, "{left:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn projectile_hit_sets_hurt_attributes_and_invulnerability() {
        let (manager, dir) = manager("projectile-hurt");
        let mob = manager
            .spawn("chicken-hen", at(110.5, 100.0, 110.5))
            .expect("spawn chicken");
        let before = manager.snapshot()[0].health;
        assert!(manager.damage_from_projectile(
            mob.entity_id,
            0,
            0,
            hit(at(109.5, 100.0, 110.5), 1.95, 1.0, false)
        ));
        let saved = manager.snapshot();
        assert!(saved[0].health < before);
        let behavior = &saved[0].behavior;
        assert_eq!(behavior.hurt_counter, 1);
        assert_eq!(behavior.on_hurt, 1.0);
        // Pushed away from the projectile (+X).
        assert!(behavior.kb_dir[0] > 0.0, "{:?}", behavior.kb_dir);
        // The client flashes red when `onHurtCounter` changes.
        let data = manager.mobs.read().unwrap()[&mob.entity_id].data();
        let (_, tree, _) = crate::treeattr::split_entity_data(&data).unwrap();
        assert!(tree
            .iter()
            .any(|(key, value)| key == "onHurtCounter" && matches!(value, Attr::Int(1))));
        assert!(tree.iter().any(|(key, _)| key == "kbdirX"));
        // `invulnerable` for 500 ms: a second arrow is ignored, a thrown
        // stone (IgnoreInvFrames) still hits.
        assert!(!manager.damage_from_projectile(
            mob.entity_id,
            0,
            0,
            hit(at(109.5, 100.0, 110.5), 1.95, 1.0, false)
        ));
        assert!(manager.damage_from_projectile(
            mob.entity_id,
            0,
            0,
            hit(at(109.5, 100.0, 110.5), 1.0, 3.0, true)
        ));
        assert_eq!(manager.snapshot()[0].behavior.hurt_counter, 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
