//! `AiTaskManager`, `AiTaskBase`, `AiTaskBaseTargetable` and the per-entity
//! simulation context the task ports run against.

use std::sync::Arc;

use super::anim::{AnimManager, AnimMeta};
use super::blocks::{BlockAccess, CreatureType, Layer};
use super::emotion::{EmotionCtx, EmotionStates};
use super::geom::{Cuboidd, Cuboidf, Vec3d};
use super::pathfind::{AStar, Callbacks, TraverserEntity, TraverserEvent, WaypointsTraverser};
use super::physics::{PhysicsConfig, PhysicsState};
use super::Rng;

/// Case-insensitive JSON object lookup (Newtonsoft `Populate` and
/// `JsonObject[...]` on entity configs are case-insensitive).
pub fn json_get<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    let obj = v.as_object()?;
    if let Some(x) = obj.get(key) {
        return Some(x);
    }
    obj.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
}

/// Typed accessors over a task's JSON config (`taskConfig[...]`).
#[derive(Clone)]
pub struct Cfg<'a>(pub &'a serde_json::Value);

impl<'a> Cfg<'a> {
    pub fn get(&self, key: &str) -> Option<&'a serde_json::Value> {
        json_get(self.0, key).filter(|v| !v.is_null())
    }
    pub fn exists(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    pub fn f32(&self, key: &str, def: f32) -> f32 {
        self.get(key)
            .and_then(as_f64)
            .map(|v| v as f32)
            .unwrap_or(def)
    }
    pub fn f64(&self, key: &str, def: f64) -> f64 {
        self.get(key).and_then(as_f64).unwrap_or(def)
    }
    pub fn i32(&self, key: &str, def: i32) -> i32 {
        self.get(key)
            .and_then(as_f64)
            .map(|v| v as i32)
            .unwrap_or(def)
    }
    pub fn bool(&self, key: &str, def: bool) -> bool {
        match self.get(key) {
            Some(serde_json::Value::Bool(b)) => *b,
            Some(serde_json::Value::String(s)) => s.eq_ignore_ascii_case("true"),
            _ => def,
        }
    }
    pub fn str(&self, key: &str) -> Option<&'a str> {
        self.get(key).and_then(|v| v.as_str())
    }
    pub fn strings(&self, key: &str) -> Option<Vec<String>> {
        match self.get(key)? {
            serde_json::Value::Array(a) => Some(
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_string))
                    .collect(),
            ),
            serde_json::Value::String(s) => Some(vec![s.clone()]),
            _ => None,
        }
    }
}

fn as_f64(v: &serde_json::Value) -> Option<f64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.parse().ok(),
        serde_json::Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// `EnumDamageSource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DamageSourceKind {
    Block,
    Player,
    Fall,
    Drown,
    Revive,
    Void,
    Explosion,
    Machine,
    Unknown,
    Weather,
    Internal,
    Entity,
}

/// `DamageSource`.
#[derive(Debug, Clone)]
pub struct DamageSource {
    pub kind: DamageSourceKind,
    /// `GetCauseEntity()`: `CauseEntity ?? SourceEntity`.
    pub cause_entity: Option<i64>,
    pub source_entity: Option<i64>,
    pub damage_type: String,
    pub damage_tier: i32,
    pub knockback_strength: f32,
    /// `DamageSource.YDirKnockbackDiv` (3 for thrown stones/items).
    pub y_dir_knockback_div: f32,
    pub source_pos: Option<Vec3d>,
    pub ignore_inv_frames: bool,
}

impl DamageSource {
    pub fn new(kind: DamageSourceKind, damage_type: &str) -> Self {
        Self {
            kind,
            cause_entity: None,
            source_entity: None,
            damage_type: damage_type.to_string(),
            damage_tier: 0,
            knockback_strength: 1.0,
            y_dir_knockback_div: 1.0,
            source_pos: None,
            ignore_inv_frames: false,
        }
    }

    pub fn is_heal(&self) -> bool {
        self.damage_type.eq_ignore_ascii_case("Heal")
    }
}

/// What kind of entity a perception snapshot describes.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewKind {
    Player {
        client_id: i32,
        uid: String,
        /// Creative or spectator.
        invulnerable_mode: bool,
        playing: bool,
        sneaking: bool,
        animal_seeking_range: f32,
        temporal_stability: f64,
        tries_to_move: bool,
    },
    Creature,
    /// Dropped item (`EntityItem`), for loose-food search.
    Item {
        item_class: i32,
        item_id: i32,
        stack_size: i32,
    },
}

/// Read-only snapshot of an entity, taken once per server frame.
#[derive(Debug, Clone)]
pub struct EntityView {
    pub id: i64,
    /// `Code.Path` (`player` for players).
    pub code: String,
    pub kind: ViewKind,
    pub pos: Vec3d,
    pub motion: Vec3d,
    pub yaw: f32,
    pub alive: bool,
    pub interactable: bool,
    pub should_despawn: bool,
    pub on_ground: bool,
    pub selection_box: Cuboidf,
    pub weight: f32,
    pub tags: Arc<Vec<String>>,
    pub health: f32,
    pub max_health: f32,
    pub herd_id: i64,
    pub generation: i32,
    pub owner_uid: Option<String>,
    /// Targets of this entity's active `AggressiveTargeting` tasks.
    pub aggressive_targets: Vec<i64>,
    /// Entity guarded by this entity's `stayclosetoguardedentity` task.
    pub guards: Option<i64>,
    /// `EntityBehaviorRepulseAgents` present (`BHRepulseAgents != null`).
    pub repulses: bool,
    /// `Entity.touchDistance`.
    pub touch_distance: f64,
}

impl EntityView {
    pub fn is_player(&self) -> bool {
        matches!(self.kind, ViewKind::Player { .. })
    }
    pub fn is_creature(&self) -> bool {
        !matches!(self.kind, ViewKind::Item { .. })
    }
    pub fn is_agent(&self) -> bool {
        self.is_creature()
    }
}

/// Side effects tasks request on other entities or the world. Applied by the
/// mob manager right after the acting entity's tick.
#[derive(Debug, Clone)]
pub enum AiAction {
    Damage {
        target: i64,
        source: DamageSource,
        damage: f32,
    },
    /// `Entity.Notify(key, data)` on another entity's task manager.
    NotifySeekEntity { target: i64, seek: i64 },
    /// `TryTriggerState` on another entity's emotion behaviour.
    TriggerEmotion {
        target: i64,
        state: String,
        source: i64,
    },
    Sound {
        path: String,
        pos: Vec3d,
        range: f32,
        randomize_pitch: bool,
    },
    /// Eat one portion of a loose item entity.
    ConsumeItem { item: i64 },
    /// `World.SpawnEntity` of a new creature.
    SpawnEntity { code: String, pos: Vec3d, yaw: f32 },
    /// `BlockAccessor.SetBlock`.
    PlaceBlock { pos: (i32, i32, i32), code: String },
    /// `IAnimalNest.TryAddEgg(MakeEggItem(chickCode))`.
    LayEgg {
        nest: (i32, i32, i32),
        chick_code: Option<String>,
        incubation_days: f64,
    },
    /// `BroadcastEntityPacket(entityId, packetId, data)`.
    EntityPacket {
        packet_id: i32,
        data: Option<Vec<u8>>,
    },
    /// Drop the whole left-hand (mouth) stack as an item entity.
    DropLeftHand,
    /// `ExecuteTask<AiTaskButterflyChase>()` on another butterfly.
    ForceChase {
        target: i64,
        chaser: i64,
        chase_time: f32,
    },
    /// `ThrowAtEntity`/`ShootAtEntity` projectile.
    Projectile {
        code: String,
        pos: Vec3d,
        velocity: Vec3d,
        damage: f32,
        damage_tier: i32,
        damage_type: String,
    },
    /// Cube particles at an eating position (cosmetic).
    EatParticles { pos: Vec3d, item: i64 },
    /// `EntityErel.ChangeDimension(dim)` already applied to the body: the
    /// teleport particles/sounds at `from` (when the dimension changed) and
    /// `Timeswitch.ChangeEntityDimensionOnClient`.
    ChangeDimension { from: Vec3d, dimension: i32 },
    /// `ScreenshakeToClientModSystem.ShakeScreen(pos, strength, range)`.
    ScreenShake {
        pos: Vec3d,
        strength: f32,
        range: f32,
    },
}

/// Food point of interest (`IAnimalFoodSource`).
#[derive(Debug, Clone, PartialEq)]
pub enum FoodPoi {
    LooseItem {
        entity_id: i64,
        pos: Vec3d,
    },
    Block {
        kind: String,
        pos: (i32, i32, i32),
        center: Vec3d,
    },
}

impl FoodPoi {
    pub fn position(&self) -> Vec3d {
        match self {
            FoodPoi::LooseItem { pos, .. } => *pos,
            FoodPoi::Block { center, .. } => *center,
        }
    }
}

/// `CreatureDiet`.
#[derive(Debug, Clone, Default)]
pub struct Diet {
    pub food_categories: Vec<String>,
    pub food_tags: Vec<String>,
    pub weighted_food_tags: Vec<(String, f32)>,
    pub skip_food_tags: Vec<String>,
}

impl Diet {
    pub fn from_json(v: Option<&serde_json::Value>) -> Option<Self> {
        let v = v?;
        let strs = |k: &str| {
            json_get(v, k)
                .and_then(|a| a.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let weighted = json_get(v, "weightedFoodTags")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|t| {
                        Some((
                            json_get(t, "code")?.as_str()?.to_string(),
                            json_get(t, "weight")
                                .and_then(|w| w.as_f64())
                                .unwrap_or(1.0) as f32,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut food_tags: Vec<String> = strs("foodTags");
        // `CreatureDiet.OnDeserialized`: plain foodTags become weight 1.
        let mut weighted_food_tags: Vec<(String, f32)> = weighted;
        for tag in food_tags.drain(..) {
            weighted_food_tags.push((tag, 1.0));
        }
        Some(Self {
            food_categories: strs("foodCategories"),
            food_tags: Vec::new(),
            weighted_food_tags,
            skip_food_tags: strs("skipFoodTags"),
        })
    }

    /// `CreatureDiet.Matches(category, tags, minWeight)`.
    pub fn matches(&self, category: Option<&str>, tags: &[String], min_weight: f32) -> bool {
        if tags.iter().any(|t| self.skip_food_tags.contains(t)) {
            return false;
        }
        if let Some(cat) = category {
            if self
                .food_categories
                .iter()
                .any(|c| c.eq_ignore_ascii_case(cat))
            {
                return true;
            }
        }
        for t in tags {
            for (code, w) in &self.weighted_food_tags {
                if *w >= min_weight && code == t {
                    return true;
                }
            }
        }
        false
    }
}

/// World services implemented by the server (light, climate, POIs, ...).
pub trait AiEnv {
    /// `GetLightLevel(pos, type)`.
    fn light_level(&self, pos: (i32, i32, i32), kind: LightKind) -> i32;
    /// `GetClimateAt(pos, ForSuppliedDate_TemperatureOnly, totalDays)`.
    fn temperature(&self, pos: (i32, i32, i32)) -> f32;
    fn sea_level(&self) -> i32;
    /// `World.SunBrightness`.
    fn sun_brightness(&self) -> i32;
    /// `GetTerrainMapheightAt`.
    fn terrain_height(&self, x: i32, z: i32) -> i32;
    /// `creatureHostility` world config.
    fn creature_hostility(&self) -> Hostility;
    /// Nearest suitable food POI (`POIRegistry.GetNearestPoi("food")`).
    fn nearest_food_poi(
        &self,
        pos: Vec3d,
        range: f32,
        diet: &Diet,
        exclude: &dyn Fn(&FoodPoi) -> bool,
    ) -> Option<FoodPoi>;
    /// `IAnimalFoodSource.IsSuitableFor(entity, diet)`.
    fn food_poi_suitable(&self, poi: &FoodPoi, diet: &Diet) -> bool;
    /// `IAnimalFoodSource.ConsumeOnePortion(entity)`.
    fn consume_food_poi(&self, poi: &FoodPoi, eater: i64) -> f32;
    /// Food category and tags of a loose item stack.
    fn item_food(&self, item_class: i32, item_id: i32) -> (Option<String>, Vec<String>);
    /// `ClothManager`: the entity this one is tied to by a rope, if any.
    fn lead_holder(&self, entity_id: i64) -> Option<i64>;
    fn wind_speed(&self, pos: Vec3d) -> Vec3d;
    /// `WeatherDataSlowAccess.GetWindSpeed(pos)`.
    fn wind_strength(&self, pos: Vec3d) -> f32;
    /// `WeatherSystemServer.GetPrecipitation(pos)`.
    fn precipitation(&self, pos: Vec3d) -> f32;
    /// `Calendar.GetDayLightStrength(x, z)`.
    fn daylight_strength(&self, x: f64, z: f64) -> f32;
    /// Nearest unoccupied suitable nest POI (`POIRegistry` "nest").
    fn nearest_nest(
        &self,
        pos: Vec3d,
        radius: f32,
        nest_types: &[String],
        exclude: &dyn Fn((i32, i32, i32)) -> bool,
    ) -> Option<((i32, i32, i32), Vec3d)>;
    /// `IAnimalNest.Occupied(entity)`.
    fn nest_occupied(&self, nest: (i32, i32, i32), by: i64) -> bool;
    /// `IAnimalNest.SetOccupier`.
    fn set_nest_occupier(&self, nest: (i32, i32, i32), by: Option<i64>);
    /// `IAnimalNest.IsSuitableFor` (still a nest with room for an egg).
    fn nest_suitable(&self, nest: (i32, i32, i32)) -> bool;
    /// `MapChunk.TopRockIdMap` rock variant at a column.
    fn rock_type(&self, x: i32, z: i32) -> String;
    /// Collectible code and food category of an item stack.
    fn stack_code_and_category(
        &self,
        item_class: i32,
        item_id: i32,
    ) -> (Option<String>, Option<String>);
    /// `World.GetEntityType(code) != null`.
    fn entity_type_exists(&self, code: &str) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightKind {
    OnlyBlockLight,
    OnlySunLight,
    MaxLight,
    MaxTimeOfDayLight,
    TimeOfDaySunLight,
    Sunbrightness,
}

impl LightKind {
    pub fn parse(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "onlyblocklight" => Self::OnlyBlockLight,
            "onlysunlight" => Self::OnlySunLight,
            "maxlight" => Self::MaxLight,
            "timeofdaysunlight" => Self::TimeOfDaySunLight,
            "sunbrightness" => Self::Sunbrightness,
            _ => Self::MaxTimeOfDayLight,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hostility {
    Aggressive,
    Passive,
    NeverHostile,
}

/// Static per-type data (from `EntityProperties`).
#[derive(Debug)]
pub struct EntityType {
    pub code: String,
    pub weight: f32,
    pub tags: Arc<Vec<String>>,
    pub collision_box: Cuboidf,
    pub selection_box: Cuboidf,
    pub fall_damage: bool,
    pub fall_damage_multiplier: f32,
    pub can_climb_anywhere: bool,
    pub rotate_model_on_climb: bool,
    pub reckless: bool,
    /// `Attributes["tamed"]`.
    pub tamed: bool,
    /// `Attributes["spawnCloserDuringLowStability"]`.
    pub spawn_closer_low_stability: bool,
    pub diet: Option<Diet>,
    pub animations: Vec<AnimMeta>,
    /// Shape animation timing by animation code.
    pub shape_anims: std::collections::HashMap<String, super::anim::ShapeAnim>,
    pub creature_type: CreatureType,
    pub min_turn_angle_per_sec: f32,
    pub max_turn_angle_per_sec: f32,
}

impl EntityType {
    /// `Properties.Client.AnimationsByMetaCode`.
    pub fn animation(&self, code: &str) -> Option<&AnimMeta> {
        let code = code.to_ascii_lowercase();
        self.animations.iter().find(|a| a.code == code)
    }
}

/// Live state of the creature being simulated.
pub struct Body {
    pub id: i64,
    pub ty: Arc<EntityType>,
    pub cfg: Arc<PhysicsConfig>,
    pub phys: PhysicsState,
    pub traverser: WaypointsTraverser,
    pub emotions: EmotionStates,
    pub anims: AnimManager,
    pub health: f32,
    pub max_health: f32,
    pub herd_id: i64,
    pub generation: i32,
    pub owner_uid: Option<String>,
    /// Entity id of the rider controlling this entity (`Rideable`).
    pub controller: Option<i64>,
    pub idle_sound_chance_modifier: f32,
    pub active: bool,
    pub stress_level: f32,
    /// `Attributes` used by tasks.
    pub wander_range_mul: f32,
    pub failed_consecutive_pathfinds: i32,
    pub spawn_pos: Option<Vec3d>,
    pub ignore_daylight_flee: bool,
    pub last_meal_total_hours: f64,
    pub saturation: f32,
    /// `EntityBehaviorMultiply.ShouldEat` / `PortionsLeftToEat` / `IsPregnant`.
    pub should_eat: Option<bool>,
    pub portions_left_to_eat: f32,
    pub pregnant: bool,
    pub watched_dirty: bool,
    /// Set by a teleport; the manager sends a teleport position update.
    pub teleported: bool,
    /// `LeftHandItemSlot` stack: (item class, item id, stack size).
    pub left_hand: Option<(i32, i32, i32)>,
    /// `EntityAgent.LocalEyePos.Y`.
    pub eye_height: f64,
    /// `TaskManager.IsTaskActive("listen")` at the start of the tick.
    pub listening: bool,
    /// `Attributes["spawnAngleRad"]`.
    pub spawn_angle_rad: f32,
    /// `Attributes["lastCoalBurnTick"]` (`BlockCoalPile.OnEntityCollide`).
    pub last_coal_burn_ms: i64,
    /// `Attributes["lastGoodPathSearchTotalMs"]` / `lastFailedPathSearchTotalMs`.
    pub last_good_path_ms: i64,
    pub last_failed_path_ms: i64,
    /// `GetGuardedEntity()` (watched `guardedPlayerUid`/`guardedEntityId`).
    pub guarded_entity: Option<i64>,
    /// Watched `commandSit`.
    pub command_sit: bool,
    /// `EntityErel.LastAttackTime`, shared by its attack tasks.
    pub last_attack_ms: i64,
}

impl Body {
    /// `EntityAgent.ToleratesDamageFrom(eOther)`.
    pub fn tolerates_damage_from(&self, other: Option<&EntityView>) -> bool {
        let Some(other) = other else { return false };
        if let (Some(owner), ViewKind::Player { uid, .. }) = (&self.owner_uid, &other.kind) {
            if owner == uid {
                return true;
            }
        }
        self.controller == Some(other.id)
    }

    pub fn selection_box(&self) -> Cuboidf {
        self.cfg.selection_box
    }
}

/// Per-frame world view shared by all entities.
pub struct World<'w> {
    pub ba: &'w BlockAccess<'w>,
    pub env: &'w dyn AiEnv,
    pub views: &'w [EntityView],
    pub elapsed_ms: i64,
    pub total_hours: f64,
    pub total_days: f64,
    /// `Calendar.HourOfDay`.
    pub hour_of_day: f64,
    /// `Calendar.HoursPerDay`.
    pub hours_per_day: f64,
    pub rng: Rng,
    pub astar: AStar,
    pub out: Vec<(i64, AiAction)>,
}

impl<'w> World<'w> {
    pub fn view(&self, id: i64) -> Option<&EntityView> {
        self.views.iter().find(|v| v.id == id)
    }

    /// `EntityPartitioning.GetNearestEntity(pos, radius, matches, Creatures)`.
    pub fn nearest_creature(
        &self,
        pos: Vec3d,
        radius: f64,
        mut matches: impl FnMut(&EntityView) -> bool,
    ) -> Option<i64> {
        let r2 = radius * radius;
        let mut best = None;
        let mut best_d = r2;
        for e in self.views.iter().filter(|e| e.is_creature()) {
            let d = e.pos.square_distance_to(pos.x, pos.y, pos.z);
            if d >= r2 {
                continue;
            }
            if d < best_d && matches(e) {
                best_d = d;
                best = Some(e.id);
            }
        }
        best
    }

    /// `EntityPartitioning.WalkEntities(pos, radius, cb, searchType)`.
    pub fn walk_entities(
        &self,
        pos: Vec3d,
        radius: f64,
        inanimate: bool,
        mut cb: impl FnMut(&EntityView) -> bool,
    ) {
        let r2 = radius * radius;
        for e in self.views.iter() {
            if e.is_creature() == inanimate {
                continue;
            }
            if e.pos.square_distance_to(pos.x, pos.y, pos.z) < r2 && !cb(e) {
                return;
            }
        }
    }

    /// `IWorldAccessor.GetNearestEntity(pos, horRange, vertRange, matches)`.
    /// Like vanilla, `matches` runs (with its side effects) on every entity
    /// in the surrounding chunks before the range test.
    pub fn nearest_entity_around(
        &self,
        pos: Vec3d,
        hor_range: f32,
        vert_range: f32,
        mut matches: impl FnMut(&EntityView) -> bool,
    ) -> Option<i64> {
        let cmin = |v: f64, r: f32| ((v - r as f64) / 32.0) as i32;
        let cmax = |v: f64, r: f32| ((v + r as f64) / 32.0) as i32;
        let (x0, x1) = (cmin(pos.x, hor_range), cmax(pos.x, hor_range));
        let (y0, y1) = (cmin(pos.y, vert_range), cmax(pos.y, vert_range));
        let (z0, z1) = (cmin(pos.z, hor_range), cmax(pos.z, hor_range));
        let hr2 = (hor_range * hor_range) as f64;
        let mut best: Option<(f64, i64)> = None;
        for e in self.views.iter() {
            let (cx, cy, cz) = (
                (e.pos.x / 32.0) as i32,
                (e.pos.y / 32.0) as i32,
                (e.pos.z / 32.0) as i32,
            );
            if cx < x0 || cx > x1 || cy < y0 || cy > y1 || cz < z0 || cz > z1 {
                continue;
            }
            if !matches(e) {
                continue;
            }
            let dx = e.pos.x - pos.x;
            let dz = e.pos.z - pos.z;
            if dx * dx + dz * dz > hr2 || (e.pos.y - pos.y).abs() > vert_range as f64 {
                continue;
            }
            let d = e.pos.square_distance_to(pos.x, pos.y, pos.z);
            if best.map_or(true, |(bd, _)| d < bd) {
                best = Some((d, e.id));
            }
        }
        best.map(|(_, id)| id)
    }

    pub fn emit(&mut self, from: i64, action: AiAction) {
        self.out.push((from, action));
    }
}

/// Context handed to task methods.
pub struct Cx<'a, 'w> {
    pub me: &'a mut Body,
    pub w: &'a mut World<'w>,
    /// Requests from one task to sibling tasks (`AllTasks.ForEach(...)`).
    pub sibling: Vec<SiblingRequest>,
}

#[derive(Debug, Clone)]
pub enum SiblingRequest {
    /// `AiTaskFleeEntity.InstaFleeFrom(entity)` on every flee task.
    InstaFleeFrom(Option<i64>),
    /// `GetTask<AiTaskStayInRange>().targetEntity = t; ExecuteTask<...>()`.
    StayInRangeOf(Option<i64>),
}

impl<'a, 'w> Cx<'a, 'w> {
    pub fn elapsed_ms(&self) -> i64 {
        self.w.elapsed_ms
    }

    pub fn emotion_ctx_eval<R>(
        &mut self,
        f: impl FnOnce(&mut EmotionStates, &mut Rng, &EmotionCtx<'_>) -> R,
    ) -> R {
        let pos = self.me.phys.pos;
        let env = self.w.env;
        let views = self.w.views;
        let me_id = self.me.id;
        let temperature = move || env.temperature(pos.as_block_pos());
        let nearby = move |st: &super::emotion::EmotionStateDef| {
            let Some(codes) = &st.entity_codes else {
                return false;
            };
            let r2 = (st.notify_range as f64) * (st.notify_range as f64);
            views.iter().any(|e| {
                e.id != me_id
                    && e.is_creature()
                    && e.pos.square_distance_to(pos.x, pos.y, pos.z) < r2
                    && codes.iter().any(|c| c == &e.code)
                    && e.interactable
            })
        };
        let ecx = EmotionCtx {
            generation: self.me.generation,
            temperature: &temperature,
            entities_nearby: &nearby,
        };
        f(&mut self.me.emotions, &mut self.w.rng, &ecx)
    }

    /// `TryTriggerState(code, sourceId)` on this entity.
    pub fn trigger_emotion(&mut self, code: &str, source: i64) -> bool {
        self.emotion_ctx_eval(|em, rng, ecx| em.try_trigger(code, source, rng, ecx))
    }

    pub fn trigger_emotion_with(&mut self, code: &str, rnd: f64, source: i64) -> bool {
        self.emotion_ctx_eval(|em, _rng, ecx| em.try_trigger_with(code, rnd, source, ecx))
    }

    pub fn traverser_entity(&self) -> TraverserEntity<'_> {
        TraverserEntity {
            cfg: &self.me.cfg,
            fall_damage: self.me.ty.fall_damage,
            fall_damage_multiplier: self.me.ty.fall_damage_multiplier,
            reckless: self.me.ty.reckless,
            rotate_model_on_climb: self.me.ty.rotate_model_on_climb,
            alive: self.me.phys.alive,
        }
    }

    // --- Path traverser wrappers --------------------------------------

    pub fn walk_towards(
        &mut self,
        owner: u32,
        target: Vec3d,
        speed: f32,
        dist: f32,
        goal: bool,
        stuck: bool,
    ) -> bool {
        let cb = Callbacks {
            owner,
            goal_reached: goal,
            stuck,
            no_path: false,
        };
        let me = &mut *self.me;
        me.traverser.walk_towards(
            &mut me.phys,
            &mut self.w.rng,
            self.w.elapsed_ms,
            target,
            speed,
            dist,
            cb,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn navigate_to(
        &mut self,
        owner: u32,
        target: Vec3d,
        speed: f32,
        dist: f32,
        cb: (bool, bool, bool),
        search_depth: i32,
        mh: i32,
        creature: Option<CreatureType>,
    ) -> bool {
        let cbs = Callbacks {
            owner,
            goal_reached: cb.0,
            stuck: cb.1,
            no_path: cb.2,
        };
        let ent = TraverserEntity {
            cfg: &self.me.cfg,
            fall_damage: self.me.ty.fall_damage,
            fall_damage_multiplier: self.me.ty.fall_damage_multiplier,
            reckless: self.me.ty.reckless,
            rotate_model_on_climb: self.me.ty.rotate_model_on_climb,
            alive: self.me.phys.alive,
        };
        let w = &mut *self.w;
        self.me.traverser.navigate_to(
            &mut self.me.phys,
            &ent,
            w.ba,
            &mut w.astar,
            &mut w.rng,
            w.elapsed_ms,
            target,
            speed,
            dist,
            cbs,
            search_depth,
            mh,
            creature,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn navigate_to_async(
        &mut self,
        owner: u32,
        target: Vec3d,
        speed: f32,
        dist: f32,
        cb: (bool, bool, bool),
        search_depth: i32,
        mh: i32,
        creature: Option<CreatureType>,
    ) -> bool {
        let cbs = Callbacks {
            owner,
            goal_reached: cb.0,
            stuck: cb.1,
            no_path: cb.2,
        };
        let ent = TraverserEntity {
            cfg: &self.me.cfg,
            fall_damage: self.me.ty.fall_damage,
            fall_damage_multiplier: self.me.ty.fall_damage_multiplier,
            reckless: self.me.ty.reckless,
            rotate_model_on_climb: self.me.ty.rotate_model_on_climb,
            alive: self.me.phys.alive,
        };
        let w = &mut *self.w;
        self.me.traverser.navigate_to_async(
            &mut self.me.phys,
            &ent,
            w.ba,
            &mut w.rng,
            w.elapsed_ms,
            target,
            speed,
            dist,
            cbs,
            search_depth,
            mh,
            creature,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn flee_async(
        &mut self,
        owner: u32,
        from: Vec3d,
        flee_distance: f32,
        speed: f32,
        cb: (bool, bool, bool),
        search_depth: i32,
        creature: Option<CreatureType>,
    ) -> bool {
        let cbs = Callbacks {
            owner,
            goal_reached: cb.0,
            stuck: cb.1,
            no_path: cb.2,
        };
        let ent = TraverserEntity {
            cfg: &self.me.cfg,
            fall_damage: self.me.ty.fall_damage,
            fall_damage_multiplier: self.me.ty.fall_damage_multiplier,
            reckless: self.me.ty.reckless,
            rotate_model_on_climb: self.me.ty.rotate_model_on_climb,
            alive: self.me.phys.alive,
        };
        let w = &mut *self.w;
        self.me.traverser.flee_async(
            &mut self.me.phys,
            &ent,
            w.ba,
            &mut w.rng,
            w.elapsed_ms,
            from,
            flee_distance,
            speed,
            cbs,
            search_depth,
            creature,
        )
    }

    pub fn stop_traverser(&mut self) {
        self.me.traverser.stop(&mut self.me.phys);
    }

    pub fn play_sound(&mut self, path: &str, range: f32, randomize_pitch: bool) {
        let pos = self.me.phys.pos;
        self.w.emit(
            self.me.id,
            AiAction::Sound {
                path: path.to_string(),
                pos,
                range,
                randomize_pitch,
            },
        );
    }

    /// `IsColliding(blockAccessor, box, pos, alsoCheckTouch)`.
    pub fn is_colliding(&self, b: &Cuboidf, pos: Vec3d, touch: bool) -> bool {
        super::physics::CollisionTester::is_colliding(self.w.ba, b, pos, touch)
    }

    /// `IBlockAccessor.IsSideSolid(x, y, z, face)`.
    pub fn is_side_solid(&self, x: i32, y: i32, z: i32, face: usize) -> bool {
        self.w.ba.block(x, y, z, Layer::MostSolid).side_solid[face]
    }

    pub fn light(&self, pos: (i32, i32, i32), kind: LightKind) -> i32 {
        self.w.env.light_level(pos, kind)
    }

    /// Ray trace for blocking blocks between two points
    /// (`RayTraceForSelection` with a block-only filter).
    pub fn ray_hits_block(&self, from: Vec3d, to: Vec3d) -> bool {
        let d = to - from;
        let len = d.length();
        if len <= 0.0 {
            return false;
        }
        let steps = (len / 0.1).ceil() as i32;
        let mut last = (i32::MIN, i32::MIN, i32::MIN);
        for i in 0..=steps {
            let p = from + d * (i as f64 / steps as f64);
            let bp = (p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32);
            if bp == last {
                continue;
            }
            last = bp;
            let id = self.w.ba.block_id(bp.0, bp.1, bp.2, Layer::MostSolid);
            if id == 0 {
                continue;
            }
            // Selection boxes approximate as collision boxes.
            for cb in self.w.ba.collision_boxes(bp.0, bp.1, bp.2, id) {
                let b = cb.offset_copy_double(bp.0 as f64, bp.1 as f64, bp.2 as f64);
                if segment_hits_box(from, to, &b) {
                    return true;
                }
            }
        }
        false
    }
}

fn segment_hits_box(a: Vec3d, b: Vec3d, bx: &Cuboidd) -> bool {
    let d = b - a;
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    for (o, dd, lo, hi) in [
        (a.x, d.x, bx.x1, bx.x2),
        (a.y, d.y, bx.y1, bx.y2),
        (a.z, d.z, bx.z1, bx.z2),
    ] {
        if dd.abs() < 1e-12 {
            if o < lo || o > hi {
                return false;
            }
        } else {
            let mut ta = (lo - o) / dd;
            let mut tb = (hi - o) / dd;
            if ta > tb {
                std::mem::swap(&mut ta, &mut tb);
            }
            t0 = t0.max(ta);
            t1 = t1.min(tb);
            if t0 > t1 {
                return false;
            }
        }
    }
    true
}

/// `DayTimeFrame`.
#[derive(Debug, Clone, Copy)]
pub struct DayTimeFrame {
    pub from_hour: f64,
    pub to_hour: f64,
}

impl DayTimeFrame {
    pub fn matches(&self, hour: f64) -> bool {
        if self.from_hour <= hour && self.to_hour >= hour {
            return true;
        }
        if self.from_hour > self.to_hour {
            return self.from_hour <= hour || self.to_hour >= hour;
        }
        false
    }
}

/// `AiTaskBase` state.
#[derive(Debug, Clone)]
pub struct TaskBase {
    pub code: String,
    pub id: Option<String>,
    pub priority: f32,
    pub priority_for_cancel: Option<f32>,
    pub slot: usize,
    pub execution_chance: f64,
    pub min_cooldown_ms: i32,
    pub max_cooldown_ms: i32,
    pub min_cooldown_hours: f64,
    pub max_cooldown_hours: f64,
    pub when_swimming: Option<bool>,
    pub when_in_emotion_states: Option<Vec<String>>,
    pub when_not_in_emotion_states: Option<Vec<String>>,
    pub min_generation: Option<i32>,
    pub max_generation: Option<i32>,
    pub during_day_time_frames: Option<Vec<DayTimeFrame>>,
    pub day_time_frame_inaccuracy: f32,
    pub entity_light_levels: [i32; 2],
    pub entity_light_level_type: LightKind,
    pub temperature_range: Option<[f32; 2]>,
    pub anim_meta: Option<AnimMeta>,
    pub sound: Option<String>,
    pub finish_sound: Option<String>,
    pub sound_range: f32,
    pub sound_start_ms: i32,
    pub sound_repeat_ms: i32,
    pub sound_chance: f32,
    pub last_sound_total_ms: i64,
    pub pending_sound_at_ms: Option<i64>,
    pub cooldown_until_ms: i64,
    pub cooldown_until_total_hours: f64,
    pub timeout_ms: f64,
    pub execution_start_ms: i64,
}

impl TaskBase {
    /// `AiTaskBase` constructor (`SetDefaultValues` then `Populate`).
    pub fn new(
        code: &str,
        c: &Cfg<'_>,
        ty: &EntityType,
        rng: &mut Rng,
        elapsed_ms: i64,
        default_exec_chance: f64,
    ) -> Self {
        let when_in = c.strings("whenInEmotionStates").or_else(|| {
            c.str("whenInEmotionState")
                .map(|s| s.split('|').map(str::to_string).collect())
        });
        let when_not_in = c.strings("whenNotInEmotionStates").or_else(|| {
            c.str("whenNotInEmotionState")
                .map(|s| s.split('|').map(str::to_string).collect())
        });
        let min_cd = c.i32("minCooldownMs", c.i32("mincooldown", 0));
        let max_cd = c.i32("maxCooldownMs", c.i32("maxcooldown", 100));
        let anim_meta = c.str("animation").map(|code| {
            let code = code.to_ascii_lowercase();
            let speed_cfg = c.get("animationSpeed").and_then(as_f64).map(|v| v as f32);
            match ty.animation(&code) {
                Some(meta) => {
                    let mut m = meta.clone();
                    if let Some(s) = speed_cfg {
                        m.animation_speed = s;
                    }
                    m
                }
                None => {
                    let mut m = AnimMeta::new(&code, speed_cfg.unwrap_or(1.0));
                    m.ease_in_speed = 1.0;
                    m.ease_out_speed = 1.0;
                    m
                }
            }
        });
        let sound_path = |s: &str| {
            let s = s.strip_prefix("game:").unwrap_or(s);
            if s.starts_with("sounds/") {
                s.to_string()
            } else {
                format!("sounds/{s}")
            }
        };
        let day_frames = c
            .get("duringDayTimeFrames")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .map(|f| DayTimeFrame {
                        from_hour: json_get(f, "fromHour").and_then(as_f64).unwrap_or(0.0),
                        to_hour: json_get(f, "toHour").and_then(as_f64).unwrap_or(0.0),
                    })
                    .collect()
            });
        let light_levels = c
            .get("entityLightLevels")
            .and_then(|v| v.as_array())
            .filter(|a| a.len() == 2)
            .map(|a| {
                [
                    a[0].as_i64().unwrap_or(0) as i32,
                    a[1].as_i64().unwrap_or(32) as i32,
                ]
            })
            .unwrap_or([0, 32]);
        let temp_range = c
            .get("temperatureRange")
            .and_then(|v| v.as_array())
            .filter(|a| a.len() == 2)
            .map(|a| {
                [
                    a[0].as_f64().unwrap_or(-99.0) as f32,
                    a[1].as_f64().unwrap_or(99.0) as f32,
                ]
            });
        let init_min = c.i32("initialMinCoolDown", min_cd);
        let init_max = c.i32("initialMaxCoolDown", max_cd);
        Self {
            code: code.to_string(),
            id: c.str("id").map(str::to_string),
            priority: c.f32("priority", 0.0),
            priority_for_cancel: c
                .get("priorityForCancel")
                .and_then(as_f64)
                .map(|v| v as f32),
            slot: c.i32("slot", 0).clamp(0, 7) as usize,
            execution_chance: c.f64("executionChance", default_exec_chance),
            min_cooldown_ms: min_cd,
            max_cooldown_ms: max_cd,
            min_cooldown_hours: c.f64("minCooldownHours", c.f64("mincooldownHours", 0.0)),
            max_cooldown_hours: c.f64("maxCooldownHours", c.f64("maxcooldownHours", 0.0)),
            when_swimming: c.get("whenSwimming").and_then(|v| v.as_bool()),
            when_in_emotion_states: when_in,
            when_not_in_emotion_states: when_not_in,
            min_generation: c.get("minGeneration").and_then(as_f64).map(|v| v as i32),
            max_generation: c.get("maxGeneration").and_then(as_f64).map(|v| v as i32),
            during_day_time_frames: day_frames,
            day_time_frame_inaccuracy: c.f32("dayTimeFrameInaccuracy", 0.15),
            entity_light_levels: light_levels,
            entity_light_level_type: c
                .str("entityLightLevelType")
                .map(LightKind::parse)
                .unwrap_or(LightKind::MaxTimeOfDayLight),
            temperature_range: temp_range,
            anim_meta,
            sound: c.str("sound").map(sound_path),
            finish_sound: c.str("finishSound").map(sound_path),
            sound_range: c.f32("soundRange", 16.0),
            sound_start_ms: c.i32("soundStartMs", 0),
            sound_repeat_ms: c.i32("soundRepeatMs", 0),
            sound_chance: c.f32("soundChance", 1.01),
            last_sound_total_ms: 0,
            pending_sound_at_ms: None,
            cooldown_until_ms: elapsed_ms
                + init_min as i64
                + rng.next_int(init_max - init_min) as i64,
            cooldown_until_total_hours: 0.0,
            timeout_ms: c.f64("timeoutSec", 30.0) * 1000.0,
            execution_start_ms: 0,
        }
    }

    pub fn priority_for_cancel(&self) -> f32 {
        self.priority_for_cancel.unwrap_or(self.priority)
    }

    /// `IsOnCooldown`.
    pub fn is_on_cooldown(&self, cx: &Cx<'_, '_>) -> bool {
        if self.cooldown_until_ms <= cx.w.elapsed_ms {
            return self.cooldown_until_total_hours > cx.w.total_hours;
        }
        true
    }

    /// `ResetCooldown`.
    pub fn reset_cooldown(&mut self, cx: &mut Cx<'_, '_>) {
        self.cooldown_until_ms = cx.w.elapsed_ms
            + self.min_cooldown_ms as i64
            + cx.w
                .rng
                .next_int(self.max_cooldown_ms - self.min_cooldown_ms) as i64;
        self.cooldown_until_total_hours = cx.w.total_hours
            + self.min_cooldown_hours
            + cx.w.rng.next_double() * (self.max_cooldown_hours - self.min_cooldown_hours);
    }

    pub fn is_in_emotion_states(cx: &Cx<'_, '_>, states: &[String]) -> bool {
        states.iter().any(|s| cx.me.emotions.is_in(s))
    }

    /// `PreconditionsSatisfied`.
    pub fn preconditions_satisfied(&self, cx: &mut Cx<'_, '_>) -> bool {
        if let Some(w) = self.when_swimming {
            if w != cx.me.phys.swimming {
                return false;
            }
        }
        if let Some(states) = &self.when_in_emotion_states {
            if !Self::is_in_emotion_states(cx, states) {
                return false;
            }
        }
        if let Some(states) = &self.when_not_in_emotion_states {
            if Self::is_in_emotion_states(cx, states) {
                return false;
            }
        }
        if let Some(min) = self.min_generation {
            if cx.me.generation < min {
                return false;
            }
        }
        if let Some(max) = self.max_generation {
            if cx.me.generation > max {
                return false;
            }
        }
        if let Some([lo, hi]) = self.temperature_range {
            let t = cx.w.env.temperature(cx.me.phys.pos.as_block_pos());
            if !(lo <= t && t <= hi) {
                return false;
            }
        }
        if !(self.entity_light_levels[0] == 0 && self.entity_light_levels[1] == 32) {
            let l = cx.light(cx.me.phys.pos.as_block_pos(), self.entity_light_level_type);
            if !(self.entity_light_levels[0] <= l && l <= self.entity_light_levels[1]) {
                return false;
            }
        }
        self.is_in_valid_day_time_hours(cx, true)
    }

    /// `IsInValidDayTimeHours`.
    pub fn is_in_valid_day_time_hours(
        &self,
        cx: &mut Cx<'_, '_>,
        initial_randomness: bool,
    ) -> bool {
        let Some(frames) = &self.during_day_time_frames else {
            return true;
        };
        let mut hour = cx.w.hour_of_day / cx.w.hours_per_day * 24.0;
        if initial_randomness {
            hour += self.day_time_frame_inaccuracy as f64 * (cx.w.rng.next_double() * 2.0 - 1.0);
        }
        frames.iter().any(|f| f.matches(hour))
    }

    /// `AiTaskBase.StartExecute`.
    pub fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        if let Some(meta) = &self.anim_meta {
            cx.me.anims.start(meta);
        }
        if let Some(sound) = self.sound.clone() {
            if cx.w.rng.next_double() <= self.sound_chance as f64 {
                if self.sound_start_ms > 0 {
                    self.pending_sound_at_ms = Some(cx.w.elapsed_ms + self.sound_start_ms as i64);
                } else {
                    cx.play_sound(&sound, self.sound_range, true);
                    self.last_sound_total_ms = cx.w.elapsed_ms;
                }
            }
        }
        self.execution_start_ms = cx.w.elapsed_ms;
    }

    /// `AiTaskBase.ContinueExecute`.
    pub fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, _dt: f32) -> bool {
        if let Some(sound) = self.sound.clone() {
            if self.sound_repeat_ms > 0
                && cx.w.elapsed_ms > self.last_sound_total_ms + self.sound_repeat_ms as i64
            {
                cx.play_sound(&sound, self.sound_range, true);
                self.last_sound_total_ms = cx.w.elapsed_ms;
            }
        }
        self.is_in_valid_day_time_hours(cx, false)
    }

    /// Fire `RegisterCallback` delayed sounds (independent of task state).
    pub fn tick_delayed_sound(&mut self, cx: &mut Cx<'_, '_>) {
        if let Some(at) = self.pending_sound_at_ms {
            if cx.w.elapsed_ms >= at {
                self.pending_sound_at_ms = None;
                if let Some(sound) = self.sound.clone() {
                    cx.play_sound(&sound, self.sound_range, true);
                    self.last_sound_total_ms = cx.w.elapsed_ms;
                }
            }
        }
    }

    /// `AiTaskBase.FinishExecute`.
    pub fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, _cancelled: bool) {
        self.reset_cooldown(cx);
        if let Some(meta) = &self.anim_meta {
            if meta.code != "attack" && meta.code != "idle" {
                cx.me.anims.stop(&meta.code);
            }
        }
        if let Some(sound) = self.finish_sound.clone() {
            cx.play_sound(&sound, self.sound_range, true);
        }
    }

    /// `AiTaskBase.OnStateChanged` (to Active).
    pub fn on_state_changed(&mut self, cx: &mut Cx<'_, '_>) {
        if cx.me.active {
            self.cooldown_until_ms = cx.w.elapsed_ms
                + self.min_cooldown_ms as i64
                + cx.w
                    .rng
                    .next_int(self.max_cooldown_ms - self.min_cooldown_ms) as i64;
        }
    }

    pub fn timeout_exceeded(&self, cx: &Cx<'_, '_>) -> bool {
        (cx.w.elapsed_ms - self.execution_start_ms) as f64 > self.timeout_ms
    }
}

/// `IAiTask`.
pub trait AiTask: Send {
    fn base(&self) -> &TaskBase;
    fn base_mut(&mut self) -> &mut TaskBase;
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool;
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base_mut().start_execute(cx);
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        self.base_mut().continue_execute(cx, dt)
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        self.base_mut().finish_execute(cx, cancelled);
    }
    fn can_continue_execute(&mut self, _cx: &mut Cx<'_, '_>) -> bool {
        true
    }
    fn on_entity_hurt(&mut self, _cx: &mut Cx<'_, '_>, _source: &DamageSource, _damage: f32) {}
    fn on_entity_spawn(&mut self, _cx: &mut Cx<'_, '_>) {}
    fn on_entity_loaded(&mut self, _cx: &mut Cx<'_, '_>) {}
    fn on_state_changed(&mut self, cx: &mut Cx<'_, '_>) {
        self.base_mut().on_state_changed(cx);
    }
    /// `Notify(key, data)`; returns true when the task wants to start.
    fn notify_seek_entity(&mut self, _cx: &mut Cx<'_, '_>, _target: i64) -> bool {
        false
    }
    fn on_traverser_event(&mut self, _cx: &mut Cx<'_, '_>, _ev: TraverserEvent) {}
    fn on_sibling_request(&mut self, _cx: &mut Cx<'_, '_>, _req: &SiblingRequest) {}
    /// Persisted per-task state (e.g. `Wander` spawn position).
    fn after_initialize(&mut self, _cx: &mut Cx<'_, '_>) {}
    /// `AiTaskButterflyChase` set up and started by another butterfly.
    fn force_chase(&mut self, _cx: &mut Cx<'_, '_>, _chaser: i64, _time: f32) -> bool {
        false
    }
    /// `TargetEntity` of an `AiTaskBaseTargetable` with `AggressiveTargeting`.
    fn aggressive_target(&self) -> Option<i64> {
        None
    }
    /// `AiTaskFireFeathersAttack.Enabled` / `AiTaskFlyDiveAttack.Enabled`.
    fn set_enabled(&mut self, _enabled: bool) {}
    /// `AiTaskFlyLeave.AllowExecute`.
    fn set_allow_execute(&mut self, _allow: bool) {}
    /// Base min/max cooldown, used by the erel tower boss mode.
    fn attack_cooldowns(&self) -> Option<(i32, i32)> {
        None
    }
    fn set_attack_cooldowns(&mut self, _min: i32, _max: i32) {}
}

pub const ACTIVE_TASK_SLOTS: usize = 8;

/// `AiTaskManager`.
pub struct TaskManager {
    pub tasks: Vec<Box<dyn AiTask>>,
    pub active: [Option<usize>; ACTIVE_TASK_SLOTS],
    pub shuffle: bool,
    /// Shuffled execution order (indices into `tasks`) when `shuffle`.
    order: Vec<usize>,
}

impl TaskManager {
    pub fn new(tasks: Vec<Box<dyn AiTask>>, shuffle: bool) -> Self {
        let order = (0..tasks.len()).collect();
        Self {
            tasks,
            active: [None; ACTIVE_TASK_SLOTS],
            shuffle,
            order,
        }
    }

    /// Owner token used for traverser callbacks (task index + 1).
    pub fn owner(index: usize) -> u32 {
        index as u32 + 1
    }

    /// `OnGameTick`: StartNewTasks + ProcessRunningTasks.
    pub fn on_game_tick(&mut self, cx: &mut Cx<'_, '_>, dt: f32) {
        for task in self.tasks.iter_mut() {
            task.base_mut().tick_delayed_sound(cx);
        }
        cx.me.listening = self
            .active
            .iter()
            .flatten()
            .any(|&i| self.tasks[i].base().id.as_deref() == Some("listen"));
        if self.order.len() != self.tasks.len() {
            self.order = (0..self.tasks.len()).collect();
        }
        if self.shuffle {
            // `List.Shuffle(rand)` (Fisher-Yates).
            let n = self.order.len();
            for i in (1..n).rev() {
                let j = cx.w.rng.next_int(i as i32 + 1) as usize;
                self.order.swap(i, j);
            }
        }
        // StartNewTasks
        for oi in 0..self.order.len() {
            let i = self.order[oi];
            let (priority, slot) = {
                let b = self.tasks[i].base();
                (b.priority, b.slot)
            };
            if priority < 0.0 {
                continue;
            }
            let old = self.active[slot];
            let beats = match old {
                None => true,
                Some(o) => priority > self.tasks[o].base().priority_for_cancel(),
            };
            if beats && self.tasks[i].should_execute(cx) {
                if let Some(o) = old {
                    self.tasks[o].finish_execute(cx, true);
                }
                self.active[slot] = Some(i);
                self.tasks[i].start_execute(cx);
            }
            self.dispatch(cx);
        }
        // ProcessRunningTasks
        for slot in 0..ACTIVE_TASK_SLOTS {
            let Some(i) = self.active[slot] else { continue };
            if self.tasks[i].can_continue_execute(cx) && !self.tasks[i].continue_execute(cx, dt) {
                self.tasks[i].finish_execute(cx, false);
                if self.active[slot] == Some(i) {
                    self.active[slot] = None;
                }
            }
            self.dispatch(cx);
        }
    }

    /// Deliver traverser callbacks and sibling requests queued by tasks.
    pub fn dispatch(&mut self, cx: &mut Cx<'_, '_>) {
        loop {
            let events = std::mem::take(&mut cx.me.traverser.events);
            let siblings = std::mem::take(&mut cx.sibling);
            if events.is_empty() && siblings.is_empty() {
                break;
            }
            for (owner, ev) in events {
                if owner == 0 {
                    continue;
                }
                if let Some(task) = self.tasks.get_mut(owner as usize - 1) {
                    task.on_traverser_event(cx, ev);
                }
            }
            for req in siblings {
                for task in self.tasks.iter_mut() {
                    task.on_sibling_request(cx, &req);
                }
                if let SiblingRequest::StayInRangeOf(_) = req {
                    if let Some(i) =
                        (0..self.tasks.len()).find(|&i| self.tasks[i].base().code == "stayinrange")
                    {
                        let slot = self.tasks[i].base().slot;
                        if let Some(a) = self.active[slot] {
                            self.tasks[a].finish_execute(cx, true);
                        }
                        self.tasks[i].start_execute(cx);
                        self.active[slot] = Some(i);
                    }
                }
            }
        }
    }

    pub fn is_task_id_active(&self, id: &str) -> bool {
        self.active
            .iter()
            .flatten()
            .any(|&i| self.tasks[i].base().id.as_deref() == Some(id))
    }

    pub fn execute_task_id(&mut self, cx: &mut Cx<'_, '_>, id: &str) -> bool {
        let Some(index) = self
            .tasks
            .iter()
            .position(|task| task.base().id.as_deref() == Some(id))
        else {
            return false;
        };
        self.execute_task(cx, index);
        true
    }

    pub fn stop_task_id(&mut self, cx: &mut Cx<'_, '_>, id: &str) {
        for slot in 0..ACTIVE_TASK_SLOTS {
            let Some(index) = self.active[slot] else {
                continue;
            };
            if self.tasks[index].base().id.as_deref() != Some(id) {
                continue;
            }
            self.tasks[index].finish_execute(cx, true);
            self.active[slot] = None;
        }
        self.dispatch(cx);
    }

    pub fn stop_task_code(&mut self, cx: &mut Cx<'_, '_>, code: &str) {
        for slot in 0..ACTIVE_TASK_SLOTS {
            let Some(index) = self.active[slot] else {
                continue;
            };
            if self.tasks[index].base().code != code {
                continue;
            }
            self.tasks[index].finish_execute(cx, true);
            self.active[slot] = None;
        }
        self.dispatch(cx);
    }

    pub fn set_task_enabled(&mut self, code: &str, enabled: bool) {
        for task in self.tasks.iter_mut() {
            if task.base().code == code {
                task.set_enabled(enabled);
            }
        }
    }

    pub fn set_task_id_enabled(&mut self, id: &str, enabled: bool) {
        for task in self.tasks.iter_mut() {
            if task.base().id.as_deref() == Some(id) {
                task.set_enabled(enabled);
            }
        }
    }

    pub fn set_task_allow_execute(&mut self, code: &str, allow: bool) {
        for task in self.tasks.iter_mut() {
            if task.base().code == code {
                task.set_allow_execute(allow);
            }
        }
    }

    pub fn task_cooldowns(&self, code: &str) -> Option<(i32, i32)> {
        self.tasks
            .iter()
            .find(|task| task.base().code == code)
            .and_then(|task| task.attack_cooldowns())
    }

    pub fn set_task_cooldowns(&mut self, code: &str, min: i32, max: i32) {
        for task in self.tasks.iter_mut() {
            if task.base().code == code {
                task.set_attack_cooldowns(min, max);
            }
        }
    }

    pub fn is_task_active(&self, code: &str) -> bool {
        self.active
            .iter()
            .flatten()
            .any(|&i| self.tasks[i].base().code == code)
    }

    pub fn active_codes(&self) -> Vec<String> {
        self.active
            .iter()
            .flatten()
            .map(|&i| self.tasks[i].base().code.clone())
            .collect()
    }

    /// `StopTasks`.
    pub fn stop_tasks(&mut self, cx: &mut Cx<'_, '_>) {
        for slot in 0..ACTIVE_TASK_SLOTS {
            if let Some(i) = self.active[slot].take() {
                self.tasks[i].finish_execute(cx, true);
            }
        }
        self.dispatch(cx);
    }

    /// `OnEntityHurt`.
    pub fn on_entity_hurt(&mut self, cx: &mut Cx<'_, '_>, source: &DamageSource, damage: f32) {
        for task in self.tasks.iter_mut() {
            task.on_entity_hurt(cx, source, damage);
        }
        self.dispatch(cx);
    }

    pub fn on_entity_spawn(&mut self, cx: &mut Cx<'_, '_>) {
        for task in self.tasks.iter_mut() {
            task.on_entity_spawn(cx);
        }
    }

    pub fn on_entity_loaded(&mut self, cx: &mut Cx<'_, '_>) {
        for task in self.tasks.iter_mut() {
            task.on_entity_loaded(cx);
        }
    }

    pub fn after_initialize(&mut self, cx: &mut Cx<'_, '_>) {
        for task in self.tasks.iter_mut() {
            task.after_initialize(cx);
        }
    }

    pub fn on_state_changed(&mut self, cx: &mut Cx<'_, '_>) {
        for task in self.tasks.iter_mut() {
            task.on_state_changed(cx);
        }
    }

    /// `ExecuteTask(task, slot)`.
    pub fn execute_task(&mut self, cx: &mut Cx<'_, '_>, i: usize) {
        let slot = self.tasks[i].base().slot;
        if let Some(a) = self.active[slot] {
            self.tasks[a].finish_execute(cx, true);
        }
        self.tasks[i].start_execute(cx);
        self.active[slot] = Some(i);
        self.dispatch(cx);
    }

    /// Butterfly chase initiated by another butterfly.
    pub fn force_chase(&mut self, cx: &mut Cx<'_, '_>, chaser: i64, time: f32) {
        if let Some(i) =
            (0..self.tasks.len()).find(|&i| self.tasks[i].base().code == "butterflychase")
        {
            if self.tasks[i].force_chase(cx, chaser, time) {
                self.execute_task(cx, i);
            }
        }
    }

    /// `Notify("seekEntity", target)`.
    pub fn notify_seek_entity(&mut self, cx: &mut Cx<'_, '_>, target: i64) {
        for i in 0..self.tasks.len() {
            if !self.tasks[i].notify_seek_entity(cx, target) {
                continue;
            }
            let (slot, priority) = {
                let b = self.tasks[i].base();
                (b.slot, b.priority)
            };
            let start = match self.active[slot] {
                None => true,
                Some(a) => priority > self.tasks[a].base().priority_for_cancel(),
            };
            if start {
                if let Some(a) = self.active[slot] {
                    self.tasks[a].finish_execute(cx, true);
                }
                self.active[slot] = Some(i);
                self.tasks[i].start_execute(cx);
            }
        }
        self.dispatch(cx);
    }
}

/// `EntityPos.Dimension = dim` on a copy: the same local Y in `dim`.
pub fn project_to_dimension(pos: Vec3d, dim: i32) -> Vec3d {
    Vec3d::new(
        pos.x,
        crate::dimensions::local_y(pos.y) + dim as f64 * crate::dimensions::DIMENSION_HEIGHT,
        pos.z,
    )
}

/// `AiTaskBaseTargetable` shared state and helpers.
#[derive(Debug, Clone)]
pub struct Targetable {
    pub min_target_weight: f32,
    pub max_target_weight: f32,
    pub min_target_injury: f32,
    pub max_target_injury: f32,
    pub codes_exact: Vec<String>,
    pub codes_begins_with: Vec<String>,
    pub first_letters: String,
    pub skip_entity_codes: Vec<String>,
    pub entity_tags: Option<TagCondition>,
    pub friendly_target: bool,
    pub target_entity: Option<i64>,
    pub attacked_by_entity: Option<i64>,
    pub attacked_by_entity_ms: i64,
    pub retaliate_attacks: bool,
    pub trigger_emotion_state: Option<String>,
    pub taming_generations: f32,
    pub target_only_interactable: bool,
    pub step_height: f32,
    /// `AiTaskFlyCircleTarget` overrides `CanSensePlayer` and
    /// `hasDirectContact` to measure against the target moved into this
    /// entity's dimension (`correctedToDimensionPos`).
    pub dimension_corrected: bool,
}

/// `ComplexTagCondition<TagSetFast>` reduced to the forms used by vanilla
/// assets: a list of alternatives, each a set of required tags.
#[derive(Debug, Clone)]
pub struct TagCondition {
    pub any_of: Vec<Vec<String>>,
}

impl TagCondition {
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        let mut any_of = Vec::new();
        match v {
            serde_json::Value::Array(arr) => {
                for alt in arr {
                    match alt {
                        serde_json::Value::Array(all) => any_of.push(
                            all.iter()
                                .filter_map(|t| t.as_str().map(str::to_string))
                                .collect(),
                        ),
                        serde_json::Value::String(s) => any_of.push(vec![s.clone()]),
                        _ => {}
                    }
                }
            }
            serde_json::Value::String(s) => any_of.push(vec![s.clone()]),
            _ => return None,
        }
        (!any_of.is_empty()).then_some(Self { any_of })
    }

    pub fn matches(&self, tags: &[String]) -> bool {
        self.any_of
            .iter()
            .any(|req| req.iter().all(|t| tags.contains(t)))
    }
}

impl Targetable {
    pub fn new(c: &Cfg<'_>, default_flee_style: bool) -> Self {
        let codes = c
            .strings("entityCodes")
            .unwrap_or_else(|| vec!["player".to_string()]);
        let mut exact = Vec::new();
        let mut begins = Vec::new();
        for code in codes {
            if let Some(prefix) = code.strip_suffix('*') {
                begins.push(prefix.to_string());
            } else {
                exact.push(code);
            }
        }
        let mut first = String::new();
        for code in &exact {
            if let Some(ch) = code.chars().next() {
                if !first.contains(ch) {
                    first.push(ch);
                }
            }
        }
        for code in &begins {
            match code.chars().next() {
                None => {
                    first.clear();
                    break;
                }
                Some(ch) => {
                    if !first.contains(ch) {
                        first.push(ch);
                    }
                }
            }
        }
        Self {
            min_target_weight: c.f32("minTargetWeight", 0.0),
            max_target_weight: c.f32("maxTargetWeight", f32::MAX),
            min_target_injury: c.f32("minTargetInjury", 0.0),
            max_target_injury: c.f32("maxTargetInjury", 1.0),
            codes_exact: exact,
            codes_begins_with: begins,
            first_letters: first,
            skip_entity_codes: c.strings("skipEntityCodes").unwrap_or_default(),
            entity_tags: c.get("entityTags").and_then(TagCondition::from_json),
            friendly_target: c.bool("friendlyTarget", false),
            target_entity: None,
            attacked_by_entity: None,
            attacked_by_entity_ms: 0,
            retaliate_attacks: c.bool("retaliateAttacks", true),
            trigger_emotion_state: c.str("triggerEmotionState").map(str::to_string),
            taming_generations: c.f32("tamingGenerations", 10.0),
            target_only_interactable: c.bool("targetOnlyInteractableEntities", !default_flee_style),
            step_height: 0.6,
            dimension_corrected: false,
        }
    }

    pub fn no_entity_codes(&self) -> bool {
        self.codes_exact.is_empty() && self.codes_begins_with.is_empty()
    }

    pub fn recently_attacked(&self, cx: &Cx<'_, '_>) -> bool {
        cx.w.elapsed_ms - self.attacked_by_entity_ms < 30000
    }

    /// `AiTaskBaseTargetable.StartExecute` additions.
    pub fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.step_height = cx.me.cfg.step_height;
        if let Some(state) = self.trigger_emotion_state.clone() {
            let src = self.target_entity.unwrap_or(0);
            cx.trigger_emotion_with(&state, 1.0, src);
        }
    }

    pub fn is_target_entity(&self, path: &str) -> bool {
        let Some(c0) = path.chars().next() else {
            return false;
        };
        if !self.first_letters.contains(c0) {
            return false;
        }
        self.codes_exact.iter().any(|c| c == path)
            || self
                .codes_begins_with
                .iter()
                .any(|c| path.starts_with(c.as_str()))
    }

    fn check_target_weight(&self, cx: &Cx<'_, '_>, weight: f32) -> bool {
        let own = cx.me.ty.weight;
        let frac = if own > 0.0 { weight / own } else { f32::MAX };
        if self.min_target_weight > 0.0 && frac < self.min_target_weight {
            return false;
        }
        if self.max_target_weight > 0.0 && frac > self.max_target_weight {
            return false;
        }
        true
    }

    pub fn is_targetable_no_tags_no_all(
        &self,
        cx: &Cx<'_, '_>,
        e: &EntityView,
        range: f32,
        aggressive: bool,
    ) -> bool {
        self.is_target_entity(&e.code) && e.alive && self.can_sense(cx, e, range as f64, aggressive)
    }

    pub fn is_targetable_no_tags_all(
        &self,
        cx: &Cx<'_, '_>,
        e: &EntityView,
        range: f32,
        aggressive: bool,
    ) -> bool {
        e.alive && self.can_sense(cx, e, range as f64, aggressive)
    }

    /// `IsTargetableEntity`.
    pub fn is_targetable(
        &self,
        cx: &Cx<'_, '_>,
        e: &EntityView,
        range: f32,
        aggressive: bool,
    ) -> bool {
        if !e.alive {
            return false;
        }
        if self.min_target_injury > 0.0 || self.max_target_injury < 1.0 {
            let injury = if e.max_health > 0.0 {
                1.0 - e.health / e.max_health
            } else {
                0.0
            };
            if injury < self.min_target_injury || injury > self.max_target_injury {
                return false;
            }
        }
        if let Some(tags) = &self.entity_tags {
            if tags.matches(&e.tags) && self.check_target_weight(cx, e.weight) {
                return self.can_sense(cx, e, range as f64, aggressive);
            }
        }
        if self.first_letters.is_empty() || self.is_target_entity(&e.code) {
            return self.can_sense(cx, e, range as f64, aggressive);
        }
        false
    }

    /// The target position used for sensing: unchanged, or moved into this
    /// entity's dimension when `dimension_corrected` is set.
    pub fn sensed_pos(&self, cx: &Cx<'_, '_>, pos: Vec3d) -> Vec3d {
        if !self.dimension_corrected {
            return pos;
        }
        project_to_dimension(pos, crate::dimensions::dimension_of_y(cx.me.phys.pos.y))
    }

    /// `CanSense`.
    pub fn can_sense(&self, cx: &Cx<'_, '_>, e: &EntityView, range: f64, aggressive: bool) -> bool {
        if e.id == cx.me.id || (self.target_only_interactable && !e.interactable) {
            return false;
        }
        if e.is_player() {
            return self.can_sense_player(cx, e, range, aggressive);
        }
        !self
            .skip_entity_codes
            .iter()
            .any(|p| super::wildcard(p.strip_prefix("game:").unwrap_or(p), &e.code))
    }

    /// `CanSensePlayer`.
    pub fn can_sense_player(
        &self,
        cx: &Cx<'_, '_>,
        e: &EntityView,
        range: f64,
        aggressive: bool,
    ) -> bool {
        let ViewKind::Player {
            invulnerable_mode,
            playing,
            sneaking,
            animal_seeking_range,
            ..
        } = &e.kind
        else {
            return false;
        };
        if !self.friendly_target && aggressive {
            match cx.w.env.creature_hostility() {
                Hostility::NeverHostile => return false,
                Hostility::Passive => {
                    if !(cx.me.emotions.is_in("aggressiveondamage")
                        || cx.me.emotions.is_in("aggressivearoundentities"))
                    {
                        return false;
                    }
                }
                Hostility::Aggressive => {}
            }
        }
        let mut range_mul = *animal_seeking_range;
        if *sneaking && e.on_ground {
            range_mul *= 0.6;
        }
        let dist = cx.me.phys.pos.distance_to(self.sensed_pos(cx, e.pos));
        (range_mul == 1.0 || dist < range * range_mul as f64) && !*invulnerable_mode && *playing
    }

    /// `hasDirectContact`.
    pub fn has_direct_contact(
        &self,
        cx: &Cx<'_, '_>,
        target: &EntityView,
        min_dist: f32,
        min_ver_dist: f32,
    ) -> bool {
        let target_pos = self.sensed_pos(cx, target.pos);
        let tb = Cuboidd::from_rel(&target.selection_box, target_pos);
        let sel = cx.me.cfg.selection_box;
        let p = cx
            .me
            .phys
            .pos
            .offset(0.0, (sel.y2 / 2.0) as f64, 0.0)
            .ahead((sel.x_size() / 2.0) as f64, 0.0, cx.me.phys.yaw);
        let dist = tb.shortest_distance_from_point(p);
        let vert = tb.shortest_vertical_distance_from(p.y).abs();
        if dist >= min_dist as f64 || vert >= min_ver_dist as f64 {
            return false;
        }
        let mut from = cx.me.phys.pos.offset(0.0, 1.0 / 32.0, 0.0);
        let mut to = target_pos.offset(0.0, 1.0 / 32.0, 0.0);
        if !cx.ray_hits_block(from, to) {
            return true;
        }
        from.y += (sel.y2 * 7.0 / 16.0) as f64;
        to.y += (target.selection_box.y2 * 7.0 / 16.0) as f64;
        if !cx.ray_hits_block(from, to) {
            return true;
        }
        from.y += (sel.y2 * 7.0 / 16.0) as f64;
        to.y += (target.selection_box.y2 * 7.0 / 16.0) as f64;
        !cx.ray_hits_block(from, to)
    }

    /// `updateTargetPosFleeMode`.
    pub fn update_target_pos_flee_mode(&self, cx: &Cx<'_, '_>, yaw: f32) -> Vec3d {
        let pos = cx.me.phys.pos;
        use std::f32::consts::PI;
        for off in [0.0, -PI / 2.0, PI / 2.0] {
            let probe = pos.ahead(0.9, 0.0, yaw + off);
            if self.traversable(cx, probe) {
                return pos.ahead(10.0, 0.0, yaw + off);
            }
        }
        pos.ahead(10.0, 0.0, yaw + PI)
    }

    fn traversable(&self, cx: &Cx<'_, '_>, p: Vec3d) -> bool {
        let sel = cx.me.cfg.selection_box;
        if cx.is_colliding(&sel, p, false) {
            return !cx.is_colliding(
                &sel,
                p.offset(0.0, self.step_height.min(1.0) as f64, 0.0),
                false,
            );
        }
        true
    }

    /// `GetOwnGeneration`.
    pub fn own_generation(cx: &Cx<'_, '_>) -> i32 {
        cx.me.generation + if cx.me.ty.tamed { 10 } else { 0 }
    }

    /// `isNonAttackingPlayer`.
    pub fn is_non_attacking_player(&self, e: &EntityView) -> bool {
        if self.attacked_by_entity.map_or(true, |a| a != e.id) {
            return e.is_player();
        }
        false
    }

    /// `OnEntityHurt`.
    pub fn on_entity_hurt(&mut self, cx: &Cx<'_, '_>, source: &DamageSource) {
        self.attacked_by_entity = source.cause_entity;
        self.attacked_by_entity_ms = cx.w.elapsed_ms;
    }

    pub fn clear_attacker(&mut self) {
        self.attacked_by_entity = None;
        self.attacked_by_entity_ms = -9999;
    }

    /// `ShouldRetaliateForRange`.
    pub fn should_retaliate_for_range(
        &self,
        cx: &Cx<'_, '_>,
        range: f32,
        aggressive: bool,
    ) -> bool {
        if !self.retaliate_attacks {
            return false;
        }
        let Some(att) = self.attacked_by_entity.and_then(|id| cx.w.view(id)) else {
            return false;
        };
        att.alive
            && att.interactable
            && self.can_sense(cx, att, range as f64, aggressive)
            && !cx.me.tolerates_damage_from(Some(att))
    }
}

/// Guarded-entity task variants (`*TargetingEntity`, `Jealous*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardKind {
    None,
    TargetingEntity,
    Jealous,
}

#[derive(Debug, Clone)]
pub struct Guard {
    pub kind: GuardKind,
    pub guarded: Option<i64>,
    pub last_attacking: Option<i64>,
    pub last_attacking_found_ms: i64,
}

impl Guard {
    pub fn new(kind: GuardKind) -> Self {
        Self {
            kind,
            guarded: None,
            last_attacking: None,
            last_attacking_found_ms: 0,
        }
    }

    /// Shared prefix of the variants' `ShouldExecute`.
    pub fn refresh(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if self.kind == GuardKind::None {
            return true;
        }
        if cx.w.rng.next_double() < 0.1 {
            self.guarded = cx.me.guarded_entity;
        }
        self.guarded.is_some()
    }

    /// Extra `CanSense` filter of the variants.
    pub fn can_sense(&self, e: &EntityView) -> bool {
        match self.kind {
            GuardKind::None => true,
            GuardKind::TargetingEntity => {
                if Some(e.id) == self.guarded {
                    return false;
                }
                if Some(e.id) == self.last_attacking && e.alive {
                    return true;
                }
                self.guarded
                    .is_some_and(|g| e.aggressive_targets.contains(&g))
            }
            GuardKind::Jealous => e.guards.is_some() && e.guards == self.guarded,
        }
    }
}

