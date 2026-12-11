//! Bridge between the mob manager and the vanilla AI/physics port in
//! [`crate::ai`].
//!
//! Per server frame (`ServerConfig.TickTime` = 33.3 ms) every active mob
//! runs, in vanilla order: `EntityBehaviorEmotionStates.OnGameTick`,
//! `EntityBehaviorTaskAI.OnGameTick` (path traverser, then task manager)
//! and one `PhysicsManager` 1/30 s `EntityBehaviorControlledPhysics` tick.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use vs_assets::AssetRegistry;

use super::{Mob, MobDefinition, MobManager, MobRuntime, MobStep, TargetRef};
use crate::ai::anim::AnimMeta;
use crate::ai::blocks::{BlockAccess, BlockEntityState, BlockTable, CreatureType, Layer};
use crate::ai::emotion::{EmotionStateDef, EmotionStates};
use crate::ai::geom::{Cuboidf, Vec3d};
use crate::ai::pathfind::{AStar, StraightLineTraverser, TraverserEntity, WaypointsTraverser};
use crate::ai::physics::{self, CollisionTester, Habitat, PhysicsConfig, PhysicsEnv, PhysicsState};
use crate::ai::task::{
    AiAction, AiEnv, Body, Cx, DamageSource, DamageSourceKind, Diet, EntityType, EntityView,
    FoodPoi, Hostility, LightKind, TaskManager, ViewKind, World,
};
use crate::ai::Rng;
use crate::world::{PlayerHandle, Position};

/// `GlobalConstants.DefaultSimulationRange`.
pub const SIMULATION_RANGE: f64 = 128.0;
/// `ServerConfig.TickTime` in seconds.
pub const FRAME_DT: f32 = 1.0 / 30.0;

/// Task codes with a port. Entities using any other task stay on the
/// legacy engine (bosses are intentionally not ported).
pub const SUPPORTED_TASKS: &[&str] = &[
    "wander",
    "idle",
    "lookaround",
    "getoutofwater",
    "fleeentity",
    "seekentity",
    "seektargetingentity",
    "jealousseekentity",
    "meleeattack",
    "meleeattacktargetingentity",
    "jealousmeleeattack",
    "stayclosetoentity",
    "followleadholder",
    "stayclosetoguardedentity",
    "seekfoodandeat",
    "butterflywander",
    "butterflyrest",
    "butterflyfeedonflowers",
    "butterflychase",
    "butterflyflee",
    "fishmovefast",
    "fishoutofwater",
    "seekbobber",
    "cometoowner",
    "useinventory",
    "throwatentity",
    "stayinrange",
    "turretmode",
    "bellalarm",
    "seekblockandlay",
    "lookatentity",
    "eidolonmeleeattack",
    "eidolonslam",
    "flywander",
    "flyleave",
    "flycircle",
    "flycircleifentity",
    "flycircletarget",
    "firefeathersattack",
    "flyswoopattack",
    "flydiveattack",
];

pub struct VanillaAi {
    pub body: Body,
    pub tasks: TaskManager,
    pub tester: CollisionTester,
    pub pending_hurts: Vec<(DamageSource, f32)>,
    pub last_anim: Vec<(u32, i32)>,
    pub pending_notify: Vec<i64>,
    pub pending_chase: Option<(i64, f32)>,
    /// `EntityFish.TryFleeAway` requested by a player attack.
    pub pending_flee_away: bool,
    /// `EntityBehaviorFloatUpWhenStuck` (counter, stuckInBlock).
    pub float_up: (i32, bool),
    pub pending_emotions: Vec<(String, i64)>,
    /// `/entity starttask|stoptask` and scripted task notifications.
    pub pending_task_notify: Vec<(bool, String)>,
    /// Active attack tasks stopped by the erel tower-range check.
    pub pending_stop_codes: Vec<String>,
    /// Original erel attack cooldowns (swoop, dive, feathers).
    pub erel_base_cooldowns: Option<[(i32, i32); 3]>,
    /// Wake the dormant eidolon on the next task tick.
    pub pending_eidolon_wake: bool,
}

/// Climate/weather values at a position.
#[derive(Debug, Clone, Copy)]
pub struct ClimateAt {
    pub temperature: f32,
    pub wind_speed: f32,
    pub precipitation: f32,
}

/// State shared by all vanilla-AI mobs.
pub struct VanillaShared {
    pub table: Arc<BlockTable>,
    spawn_cap_player_scaling: f32,
    types: Mutex<HashMap<String, (Arc<EntityType>, Arc<PhysicsConfig>)>>,
    /// `World.ElapsedMilliseconds` advanced by the mob frame clock.
    pub elapsed_ms: AtomicI64,
    /// Pathfinder scratch buffers, one per concurrently ticking mob.
    astar: Mutex<Vec<AStar>>,
    rng: Mutex<Rng>,
    climate: OnceLock<Arc<dyn Fn(Position) -> ClimateAt + Send + Sync>>,
    farmland: OnceLock<Arc<dyn Fn((i32, i32, i32), i32) -> Vec<(i32, i32, i32)> + Send + Sync>>,
    /// Block-entity state for traversal costs: (burning, mold temperature).
    block_state: OnceLock<Arc<dyn Fn((i32, i32, i32), f64) -> Option<(bool, f32)> + Send + Sync>>,
    /// The spawner runs on its own thread (`SpawnerOffthread`).
    pub spawner_offthread: std::sync::atomic::AtomicBool,
    /// `PathfindingAsync` worker queue (`ai-pathfinding` thread).
    path_tx: OnceLock<Mutex<std::sync::mpsc::Sender<Arc<crate::ai::pathfind::PathfinderTask>>>>,
    /// `GameCalendar.GetDayLightStrength(x, z)`.
    daylight: OnceLock<Arc<dyn Fn(f64, f64) -> f32 + Send + Sync>>,
    pending_crop_eats: Mutex<Vec<(i64, (i32, i32, i32))>>,
    /// Server-side remote player physics state for block contact:
    /// client id -> (last position, `CollidedVertically`, `lastCoalBurnTick`).
    player_contact: Mutex<HashMap<i32, (Vec3d, bool, i64)>>,
    spawner: Mutex<Option<(crate::ai::spawner::EntitySpawner, f32)>>,
    /// (frames, mobs ticked, mobs simulated) since the last summary log.
    stats: Mutex<(u64, u64, u64)>,
    /// Per-phase nanoseconds: setup, inactive, emotions, traverser, tasks,
    /// repulse/float-up, physics, finish.
    pub prof: Mutex<[u64; 8]>,
    /// `prof` at the last stats line, so the log reports deltas.
    pub prof_logged: Mutex<[u64; 8]>,
    /// Accumulated (step, spawner) wall time in microseconds.
    pub timing: Mutex<(u64, u64)>,
}

impl VanillaShared {
    /// Vanilla `GameCalendar.GetDayLightStrength` at a horizontal position.
    pub fn daylight_strength(&self, x: f64, z: f64) -> f32 {
        match self.daylight.get() {
            Some(f) => f(x, z),
            None => 0.5,
        }
    }

    pub fn new(assets: Option<&AssetRegistry>, spawn_cap_player_scaling: f32) -> Self {
        Self {
            table: BlockTable::shared(assets),
            spawn_cap_player_scaling,
            types: Mutex::new(HashMap::new()),
            elapsed_ms: AtomicI64::new(0),
            astar: Mutex::new(Vec::new()),
            rng: Mutex::new(Rng::new(0x5eed_1234)),
            climate: OnceLock::new(),
            farmland: OnceLock::new(),
            daylight: OnceLock::new(),
            path_tx: OnceLock::new(),
            spawner_offthread: std::sync::atomic::AtomicBool::new(false),
            player_contact: Mutex::new(HashMap::new()),
            block_state: OnceLock::new(),
            pending_crop_eats: Mutex::new(Vec::new()),
            spawner: Mutex::new(None),
            stats: Mutex::new((0, 0, 0)),
            timing: Mutex::new((0, 0)),
            prof: Mutex::new([0; 8]),
            prof_logged: Mutex::new([0; 8]),
        }
    }
}

pub fn supported(def: &MobDefinition) -> bool {
    if matches!(def.class.as_str(), "EntityVillager" | "EntityTrader") {
        return false;
    }
    if crate::npc::is_bot_class(&def.class) {
        // `EntityAnimalBot`: no task AI, its own traversers and command queue.
        return def.has_behavior("controlledphysics");
    }
    def.has_behavior("taskai")
        && def.has_behavior("controlledphysics")
        && def
            .tasks
            .iter()
            .all(|t| SUPPORTED_TASKS.contains(&t.code.as_str()))
}

fn jnum(v: &serde_json::Value, k: &str) -> Option<f64> {
    crate::ai::task::json_get(v, k).and_then(|x| x.as_f64())
}

fn jbool(v: &serde_json::Value, k: &str) -> bool {
    crate::ai::task::json_get(v, k)
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
}

fn box_size(props: &serde_json::Value, key: &str, def: (f64, f64)) -> (f32, f32) {
    crate::ai::task::json_get(props, key)
        .map(|v| {
            (
                jnum(v, "x").unwrap_or(def.0) as f32,
                jnum(v, "y").unwrap_or(def.1) as f32,
            )
        })
        .unwrap_or((def.0 as f32, def.1 as f32))
}

fn build_type(def: &MobDefinition) -> (Arc<EntityType>, Arc<PhysicsConfig>) {
    let props = &def.props;
    let coll = box_size(props, "collisionBoxSize", (def.hitbox_x, def.hitbox_y));
    let sel = box_size(props, "selectionBoxSize", (coll.0 as f64, coll.1 as f64));
    let habitat = props
        .get("habitat")
        .and_then(|v| v.as_str())
        .map(Habitat::parse)
        .unwrap_or(match def.habitat {
            0 => Habitat::Sea,
            2 => Habitat::Air,
            3 => Habitat::Underwater,
            _ => Habitat::Land,
        });
    let attrs = &def.attributes;
    let physics_attrs = crate::ai::task::json_get(attrs, "physics");
    let cfg = PhysicsConfig::new(
        Cuboidf::entity_box(coll.0, coll.1),
        Cuboidf::entity_box(sel.0, sel.1),
        def.behavior("controlledphysics"),
        physics_attrs,
        habitat,
        jbool(props, "canClimb") || def.can_climb,
        jbool(props, "canClimbAnywhere"),
        jnum(props, "climbTouchDistance").unwrap_or(0.5) as f32,
        1.0,
        false,
    );
    let animations = def
        .client_animations
        .iter()
        .filter_map(|a| {
            let code = a.get("code")?.as_str()?.to_ascii_lowercase();
            Some(AnimMeta {
                animation: a
                    .get("animation")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&code)
                    .to_ascii_lowercase(),
                code,
                animation_speed: jnum(a, "animationSpeed").unwrap_or(1.0) as f32,
                ease_in_speed: jnum(a, "easeInSpeed").unwrap_or(10.0) as f32,
                ease_out_speed: jnum(a, "easeOutSpeed").unwrap_or(10.0) as f32,
                default_anim: a
                    .get("triggeredBy")
                    .and_then(|t| t.get("defaultAnim"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            })
        })
        .collect();
    let fdm =
        jnum(props, "fallDamageMultiplier").unwrap_or(def.fall_damage_multiplier as f64) as f32;
    let creature_type = def
        .behavior("taskai")
        .and_then(|b| crate::ai::task::json_get(b, "aiCreatureType"))
        .and_then(|v| v.as_str())
        .map(CreatureType::parse)
        .unwrap_or_default();
    let pf = crate::ai::task::json_get(&def.server_attributes, "pathfinder");
    let ty = EntityType {
        code: def.code.clone(),
        weight: jnum(props, "weight").unwrap_or(def.weight as f64) as f32,
        tags: Arc::new(def.tags.clone()),
        collision_box: cfg.collision_box,
        selection_box: cfg.selection_box,
        fall_damage: fdm > 0.0,
        fall_damage_multiplier: fdm,
        can_climb_anywhere: jbool(props, "canClimbAnywhere"),
        rotate_model_on_climb: jbool(props, "rotateModelOnClimb"),
        reckless: jbool(attrs, "reckless"),
        tamed: jbool(attrs, "tamed"),
        spawn_closer_low_stability: jbool(attrs, "spawnCloserDuringLowStability"),
        diet: Diet::from_json(crate::ai::task::json_get(attrs, "creatureDiet")),
        animations,
        shape_anims: def
            .shape_animations
            .iter()
            .map(|(code, v)| {
                use crate::ai::anim::{AnimEnd, ShapeAnim};
                let end = match v
                    .get("onAnimationEnd")
                    .and_then(|e| e.as_str())
                    .unwrap_or("Repeat")
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "stop" => AnimEnd::Stop,
                    "hold" => AnimEnd::Hold,
                    "easeout" => AnimEnd::EaseOut,
                    _ => AnimEnd::Repeat,
                };
                (
                    code.to_ascii_lowercase(),
                    ShapeAnim {
                        quantity_frames: jnum(v, "quantityFrames").unwrap_or(1.0) as f32,
                        on_end: end,
                    },
                )
            })
            .collect(),
        creature_type,
        min_turn_angle_per_sec: pf
            .and_then(|p| jnum(p, "minTurnAnglePerSec"))
            .unwrap_or(def.pathfinder.min_turn_angle_per_sec as f64)
            as f32,
        max_turn_angle_per_sec: pf
            .and_then(|p| jnum(p, "maxTurnAnglePerSec"))
            .unwrap_or(def.pathfinder.max_turn_angle_per_sec as f64)
            as f32,
    };
    (Arc::new(ty), Arc::new(cfg))
}

fn vec3(p: Position) -> Vec3d {
    Vec3d::new(p.x, p.y, p.z)
}

/// Block-entity state for traversal costs (burning hearths, hot molds).
pub(super) struct WorldBeState<'a>(pub(super) &'a MobManager);

impl BlockEntityState for WorldBeState<'_> {
    fn is_burning(&self, pos: (i32, i32, i32)) -> bool {
        self.0
            .vanilla
            .block_state
            .get()
            .and_then(|f| f(pos, self.0.total_hours()))
            .is_some_and(|(burning, _)| burning)
    }
    fn mold_temperature(&self, pos: (i32, i32, i32)) -> f32 {
        self.0
            .vanilla
            .block_state
            .get()
            .and_then(|f| f(pos, self.0.total_hours()))
            .map_or(20.0, |(_, t)| t)
    }
}

/// `AiEnv`/`PhysicsEnv` over the mob manager.
struct Env<'a> {
    mgr: &'a MobManager,
    players: &'a [Arc<PlayerHandle>],
    ba: &'a BlockAccess<'a>,
    elapsed_ms: i64,
    memo: &'a FrameMemo,
}

/// Lookups that are constant within one frame, shared by all mobs.
#[derive(Default)]
pub struct FrameMemo {
    /// Block light by position.
    block_light: Mutex<HashMap<(i32, i32, i32), i32>>,
    /// `GetDayLightStrength` by z (latitude depends on z only).
    daylight: Mutex<HashMap<u64, f32>>,
}

impl Env<'_> {
    fn sun_light(&self, pos: (i32, i32, i32)) -> i32 {
        if let Some(level) = self.mgr.world.saved_sunlight_at(pos) {
            return level as i32;
        }
        let h = self.ba.rain_map_height(pos.0, pos.2);
        if pos.1 >= h {
            24
        } else {
            0
        }
    }

    fn daylight_strength_at(&self, x: f64, z: f64) -> f32 {
        let key = z.to_bits();
        if let Some(v) = self.memo.daylight.lock().expect("daylight memo").get(&key) {
            return *v;
        }
        let v = match self.mgr.vanilla.daylight.get() {
            Some(f) => f(x, z),
            None => super::day_light_level(self.mgr.total_hours(), self.mgr.hours_per_day()) as f32,
        };
        self.memo
            .daylight
            .lock()
            .expect("daylight memo")
            .insert(key, v);
        v
    }

    fn block_light_at(&self, pos: (i32, i32, i32)) -> i32 {
        if let Some(v) = self.memo.block_light.lock().expect("light memo").get(&pos) {
            return *v;
        }
        let v = self.mgr.block_light(Position {
            x: pos.0 as f64 + 0.5,
            y: pos.1 as f64,
            z: pos.2 as f64 + 0.5,
            yaw: 0.0,
            pitch: 0.0,
        });
        self.memo
            .block_light
            .lock()
            .expect("light memo")
            .insert(pos, v);
        v
    }
}

impl Env<'_> {
    fn climate(&self, p: Position) -> Option<ClimateAt> {
        self.mgr.vanilla.climate.get().map(|f| f(p))
    }
}

impl PhysicsEnv for Env<'_> {
    fn elapsed_ms(&self) -> i64 {
        self.elapsed_ms
    }
    fn wind_speed_at(&self, _pos: Vec3d) -> Vec3d {
        Vec3d::ZERO
    }
}

impl AiEnv for Env<'_> {
    fn light_level(&self, pos: (i32, i32, i32), kind: LightKind) -> i32 {
        let strength = || self.daylight_strength_at(pos.0 as f64, pos.2 as f64);
        match kind {
            LightKind::OnlySunLight => self.sun_light(pos),
            LightKind::OnlyBlockLight => self.block_light_at(pos),
            LightKind::MaxLight => self.sun_light(pos).max(self.block_light_at(pos)),
            LightKind::MaxTimeOfDayLight => {
                ((self.sun_light(pos) as f32 * strength()) as i32).max(self.block_light_at(pos))
            }
            LightKind::TimeOfDaySunLight => (self.sun_light(pos) as f32 * strength()) as i32,
            LightKind::Sunbrightness => (32.0 * strength()) as i32,
        }
    }
    fn temperature(&self, pos: (i32, i32, i32)) -> f32 {
        let p = Position {
            x: pos.0 as f64,
            y: pos.1 as f64,
            z: pos.2 as f64,
            yaw: 0.0,
            pitch: 0.0,
        };
        self.climate(p).map(|c| c.temperature).unwrap_or(15.0)
    }
    fn wind_strength(&self, pos: Vec3d) -> f32 {
        self.climate(Position {
            x: pos.x,
            y: pos.y,
            z: pos.z,
            yaw: 0.0,
            pitch: 0.0,
        })
        .map(|c| c.wind_speed)
        .unwrap_or(0.0)
    }
    fn precipitation(&self, pos: Vec3d) -> f32 {
        self.climate(Position {
            x: pos.x,
            y: pos.y,
            z: pos.z,
            yaw: 0.0,
            pitch: 0.0,
        })
        .map(|c| c.precipitation)
        .unwrap_or(0.0)
    }
    fn daylight_strength(&self, x: f64, z: f64) -> f32 {
        self.daylight_strength_at(x, z)
    }
    fn sea_level(&self) -> i32 {
        self.mgr.sea_level
    }
    fn sun_brightness(&self) -> i32 {
        24
    }
    fn terrain_height(&self, x: i32, z: i32) -> i32 {
        self.mgr
            .world
            .terrain_height_at(x, z)
            .unwrap_or_else(|| self.ba.rain_map_height(x, z))
    }
    fn creature_hostility(&self) -> Hostility {
        Hostility::Aggressive
    }
    fn nearest_food_poi(
        &self,
        pos: Vec3d,
        range: f32,
        diet: &Diet,
        exclude: &dyn Fn(&FoodPoi) -> bool,
    ) -> Option<FoodPoi> {
        // Farmland crops (`BlockEntityFarmland : IAnimalFoodSource`).
        let assets = self.mgr.assets.as_deref()?;
        let center = (
            pos.x.floor() as i32,
            pos.y.floor() as i32,
            pos.z.floor() as i32,
        );
        let r = (range as i32).min(48);
        let mut best: Option<(f64, FoodPoi)> = None;
        let farmland = self.mgr.vanilla.farmland.get()?;
        for f in farmland(center, r) {
            let p = (f.0, f.1 + 1, f.2);
            let id = self.ba.block_id(p.0, p.1, p.2, Layer::Solid);
            let Some(block) = assets.block(id) else {
                continue;
            };
            let Some(mdiet) = diet_to_mob(diet) else {
                continue;
            };
            if !super::diet_matches_crop(&mdiet, block) {
                continue;
            }
            let below = self.ba.block(p.0, p.1 - 1, p.2, Layer::Solid);
            if below.class != "BlockFarmland" {
                continue;
            }
            let poi = FoodPoi::Block {
                kind: "farmland".into(),
                pos: (p.0, p.1 - 1, p.2),
                center: Vec3d::new(p.0 as f64 + 0.5, (p.1 - 1) as f64 + 0.5, p.2 as f64 + 0.5),
            };
            if exclude(&poi) {
                continue;
            }
            let d = poi.position().square_distance_to(pos.x, pos.y, pos.z);
            if d <= (range * range) as f64 && best.as_ref().map_or(true, |(bd, _)| d < *bd) {
                best = Some((d, poi));
            }
        }
        best.map(|(_, p)| p)
    }
    fn food_poi_suitable(&self, poi: &FoodPoi, diet: &Diet) -> bool {
        let FoodPoi::Block { pos, .. } = poi else {
            return true;
        };
        let Some(assets) = self.mgr.assets.as_deref() else {
            return false;
        };
        let id = self.ba.block_id(pos.0, pos.1 + 1, pos.2, Layer::Solid);
        let (Some(block), Some(mdiet)) = (assets.block(id), diet_to_mob(diet)) else {
            return false;
        };
        block.blockclass.as_deref() == Some("BlockCrop") && super::diet_matches_crop(&mdiet, block)
    }
    fn consume_food_poi(&self, poi: &FoodPoi, eater: i64) -> f32 {
        if let FoodPoi::Block { pos, .. } = poi {
            self.mgr
                .vanilla
                .pending_crop_eats
                .lock()
                .expect("crop eats lock")
                .push((eater, (pos.0, pos.1 + 1, pos.2)));
        }
        1.0
    }
    fn item_food(&self, item_class: i32, item_id: i32) -> (Option<String>, Vec<String>) {
        let Some(assets) = self.mgr.assets.as_deref() else {
            return (None, Vec::new());
        };
        let attrs = if item_class == 0 {
            assets.block(item_id).and_then(|b| b.attributes.clone())
        } else {
            assets.item(item_id).and_then(|i| i.attributes.clone())
        };
        let Some(v) = attrs.and_then(|a| serde_json::from_str::<serde_json::Value>(&a).ok()) else {
            return (None, Vec::new());
        };
        let tags = v
            .get("foodTags")
            .and_then(|t| t.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let cat = v
            .get("nutritionProps")
            .or_else(|| v.get("nutritionPropsWhenInMeal"))
            .and_then(|p| p.get("foodcategory").or_else(|| p.get("foodCategory")))
            .and_then(|c| c.as_str())
            .map(str::to_string);
        (cat, tags)
    }
    fn lead_holder(&self, entity_id: i64) -> Option<i64> {
        let client = self
            .mgr
            .ropes
            .lock()
            .expect("ropes lock")
            .values()
            .find(|(e, _)| *e == entity_id)
            .map(|(_, c)| *c)?;
        self.players
            .iter()
            .find(|p| p.client_id == client)
            .map(|p| p.entity_id)
    }
    fn wind_speed(&self, _pos: Vec3d) -> Vec3d {
        Vec3d::ZERO
    }
    fn nearest_nest(
        &self,
        pos: Vec3d,
        radius: f32,
        nest_types: &[String],
        exclude: &dyn Fn((i32, i32, i32)) -> bool,
    ) -> Option<((i32, i32, i32), Vec3d)> {
        // `POIRegistry.GetWeightedNearestPoi("nest")`: henbox block entities.
        let center = pos.as_block_pos();
        let r = radius as i32;
        let mut best: Option<(f64, (i32, i32, i32))> = None;
        for dx in -r..=r {
            for dz in -r..=r {
                if dx * dx + dz * dz > r * r {
                    continue;
                }
                for dy in -4..=4 {
                    let p = (center.0 + dx, center.1 + dy, center.2 + dz);
                    let Some(kind) = self.mgr.henbox_at(p) else {
                        continue;
                    };
                    if !nest_types.is_empty()
                        && !nest_types
                            .iter()
                            .any(|t| kind.contains(t.as_str()) || t == "henbox")
                    {
                        continue;
                    }
                    if exclude(p) || !self.nest_suitable(p) {
                        continue;
                    }
                    let c = Vec3d::new(p.0 as f64 + 0.5, p.1 as f64 + 0.1, p.2 as f64 + 0.5);
                    let d = c.square_distance_to(pos.x, pos.y, pos.z);
                    if best.map_or(true, |(bd, _)| d < bd) {
                        best = Some((d, p));
                    }
                }
            }
        }
        best.map(|(_, p)| {
            (
                p,
                Vec3d::new(p.0 as f64 + 0.5, p.1 as f64 + 0.1, p.2 as f64 + 0.5),
            )
        })
    }
    fn nest_occupied(&self, nest: (i32, i32, i32), _by: i64) -> bool {
        self.mgr
            .nests
            .lock()
            .expect("nests lock")
            .get(&nest)
            .is_some_and(|n| n.occupied)
    }
    fn set_nest_occupier(&self, nest: (i32, i32, i32), by: Option<i64>) {
        if let Some(n) = self.mgr.nests.lock().expect("nests lock").get_mut(&nest) {
            n.occupied = by.is_some();
        }
    }
    fn nest_suitable(&self, nest: (i32, i32, i32)) -> bool {
        self.mgr.henbox_at(nest).is_some()
            && self
                .mgr
                .nests
                .lock()
                .expect("nests lock")
                .get(&nest)
                .map_or(true, |n| n.eggs.len() < 3)
    }
    fn rock_type(&self, x: i32, z: i32) -> String {
        // `MapChunk.TopRockIdMap`: the first rock block below the surface.
        let top = self.ba.rain_map_height(x, z);
        for y in (0..=top).rev().take(96) {
            let b = self.ba.block(x, y, z, Layer::Solid);
            if let Some(rock) = b.code.strip_prefix("rock-") {
                return rock.to_string();
            }
        }
        "granite".into()
    }
    fn stack_code_and_category(
        &self,
        item_class: i32,
        item_id: i32,
    ) -> (Option<String>, Option<String>) {
        let Some(assets) = self.mgr.assets.as_deref() else {
            return (None, None);
        };
        let (code, attrs) = if item_class == 0 {
            let b = assets.block(item_id);
            (
                b.and_then(|b| b.code.clone()),
                b.and_then(|b| b.attributes.clone()),
            )
        } else {
            let i = assets.item(item_id);
            (
                i.and_then(|i| i.code.clone()),
                i.and_then(|i| i.attributes.clone()),
            )
        };
        let cat = attrs
            .and_then(|a| serde_json::from_str::<serde_json::Value>(&a).ok())
            .and_then(|v| {
                v.get("nutritionProps")
                    .and_then(|p| p.get("foodcategory").or_else(|| p.get("foodCategory")))
                    .and_then(|c| c.as_str())
                    .map(str::to_string)
            });
        (code, cat)
    }
    fn entity_type_exists(&self, code: &str) -> bool {
        self.mgr.definition(code).is_some()
            || self
                .mgr
                .assets
                .as_deref()
                .is_some_and(|a| a.entity_by_code(code).is_some())
    }
}

fn diet_to_mob(d: &Diet) -> Option<super::MobDiet> {
    Some(super::MobDiet {
        food_categories: d.food_categories.clone(),
        weighted_food_tags: d
            .weighted_food_tags
            .iter()
            .map(|(c, w)| super::WeightedFoodTag {
                code: c.clone(),
                weight: *w,
            })
            .collect(),
        skip_food_tags: d.skip_food_tags.clone(),
    })
}

/// `SpawnWorld` over the mob manager.
struct SpawnEnv<'a> {
    mgr: &'a MobManager,
    players: &'a [Arc<PlayerHandle>],
    ba: &'a BlockAccess<'a>,
    env: &'a Env<'a>,
}

impl crate::ai::spawner::SpawnWorld for SpawnEnv<'_> {
    fn players(&self) -> Vec<Vec3d> {
        self.players
            .iter()
            .filter(|p| p.is_ready())
            .map(|p| vec3(p.position()))
            .collect()
    }
    fn chunk_loaded(&self, cx: i32, cy: i32, cz: i32) -> bool {
        if cy < 0 || cy * 32 >= self.ba.map_height {
            return false;
        }
        self.mgr.flat || self.mgr.world.official_chunk_blocks((cx, cy, cz)).is_some()
    }
    fn entities_by_chunk(&self) -> HashMap<(i32, i32, i32), Vec<String>> {
        let mut by_chunk: HashMap<(i32, i32, i32), Vec<String>> = HashMap::new();
        for m in self.mgr.mobs.read().expect("mobs lock").values() {
            let p = m.position();
            by_chunk
                .entry((
                    (p.x as i32).div_euclid(32),
                    (p.y as i32).div_euclid(32),
                    (p.z as i32).div_euclid(32),
                ))
                .or_default()
                .push(m.def.code.clone());
        }
        by_chunk
    }
    fn loaded_entity_codes(&self) -> Vec<String> {
        self.mgr
            .mobs
            .read()
            .expect("mobs lock")
            .values()
            .map(|m| m.def.code.clone())
            .collect()
    }
    fn terrain_height(&self, x: i32, z: i32) -> Option<i32> {
        if self.mgr.flat && self.mgr.world.official().is_none() {
            return Some(self.mgr.ground_y - 1);
        }
        if let Some(h) = self.mgr.world.terrain_height_at(x, z) {
            return Some(h);
        }
        // No map chunk: approximate `WorldGenTerrainHeightMap` by walking the
        // rain heightmap down through leaves, logs and plants.
        let mut y = self.mgr.world.rain_height_at(x, z)?;
        for _ in 0..40 {
            let b = self.ba.block(x, y, z, Layer::Solid);
            use crate::ai::blocks::material;
            if matches!(
                b.material,
                material::LEAVES | material::WOOD | material::PLANT
            ) || b.id == 0
            {
                y -= 1;
            } else {
                break;
            }
        }
        Some(y)
    }
    fn climate(
        &self,
        x: i32,
        _y: i32,
        z: i32,
        worldgen: bool,
    ) -> Option<crate::ai::spawner::SpawnClimate> {
        let probe_y = (self.mgr.sea_level as f64 * 1.09) as i32;
        let Some(official) = self.mgr.world.official() else {
            return Some(crate::ai::spawner::SpawnClimate {
                temperature: 15.0,
                rainfall: 0.5,
                forest: 0.5,
                shrubs: 0.5,
            });
        };
        let c = official.climate_at(x, probe_y, z)?;
        let mut out = crate::ai::spawner::SpawnClimate {
            temperature: c.worldgen_temperature,
            rainfall: c.rainfall,
            forest: official.forest_at(x, z).unwrap_or(0.0),
            shrubs: official.shrub_at(x, z).unwrap_or(0.0),
        };
        if !worldgen {
            out.temperature = self.env.temperature((x, probe_y, z));
        }
        Some(out)
    }
    fn light(&self, x: i32, y: i32, z: i32, kind: LightKind) -> i32 {
        self.env.light_level((x, y, z), kind)
    }
    fn player_stability(&self, _player: Vec3d) -> f64 {
        1.0
    }
    fn total_days(&self) -> f64 {
        self.mgr.total_days()
    }
}

/// Everything one vanilla frame needs that is shared by all mobs.
pub struct Frame {
    pub memo: FrameMemo,
    pub views: Vec<EntityView>,
    pub players: Vec<Arc<PlayerHandle>>,
    pub elapsed_ms: i64,
    /// Indices into `views` of the entities `EntityBehaviorRepulseAgents`
    /// pushes away, bucketed by `REPULSE_CELL` cells, so each mob only
    /// checks its neighbors instead of every entity in the frame.
    pub repulse_grid: RepulseGrid,
}

const REPULSE_CELL: f64 = 4.0;

#[derive(Default)]
pub struct RepulseGrid {
    cells: rustc_hash::FxHashMap<(i32, i32, i32), Vec<u32>>,
    max_touch: f64,
}

impl RepulseGrid {
    fn build(views: &[EntityView]) -> Self {
        let mut grid = Self::default();
        for (idx, e) in views.iter().enumerate() {
            if !e.repulses || !e.interactable {
                continue;
            }
            grid.max_touch = grid.max_touch.max(e.touch_distance);
            grid.cells
                .entry(Self::cell(e.pos))
                .or_default()
                .push(idx as u32);
        }
        grid
    }

    fn cell(pos: Vec3d) -> (i32, i32, i32) {
        (
            (pos.x / REPULSE_CELL).floor() as i32,
            (pos.y / REPULSE_CELL).floor() as i32,
            (pos.z / REPULSE_CELL).floor() as i32,
        )
    }

    /// Every repulsing entity that could be within touch range of `pos`, in
    /// ascending `views` order (the order the full scan used, so the summed
    /// push is bit-identical).
    fn candidates(&self, pos: Vec3d, own_touch: f64, out: &mut Vec<u32>) {
        out.clear();
        if self.cells.is_empty() {
            return;
        }
        let reach = (own_touch * own_touch + self.max_touch * self.max_touch).sqrt();
        let lo = Self::cell(Vec3d::new(pos.x - reach, pos.y - reach, pos.z - reach));
        let hi = Self::cell(Vec3d::new(pos.x + reach, pos.y + reach, pos.z + reach));
        for cx in lo.0..=hi.0 {
            for cy in lo.1..=hi.1 {
                for cz in lo.2..=hi.2 {
                    if let Some(cell) = self.cells.get(&(cx, cy, cz)) {
                        out.extend_from_slice(cell);
                    }
                }
            }
        }
        out.sort_unstable();
    }
}

/// Cross-entity effects queued during a frame.
#[derive(Default)]
pub struct FrameOut {
    /// Damage dealt by mobs to other mobs, applied after the frame.
    pub mob_damage: Vec<(i64, i64, DamageSource, f32)>,
    pub notify: Vec<(i64, i64)>,
    pub chases: Vec<(i64, i64, f32)>,
    /// `TriggerEmotion` actions: (target, state, source).
    pub emotions: Vec<(i64, String, i64)>,
}

impl FrameOut {
    /// Append another mob's queued effects (merge in mob order).
    pub fn append(&mut self, other: &mut FrameOut) {
        self.mob_damage.append(&mut other.mob_damage);
        self.notify.append(&mut other.notify);
        self.chases.append(&mut other.chases);
        self.emotions.append(&mut other.emotions);
    }
}

/// Threads for the vanilla mob tick: `VS_MOB_THREADS`, else derived from
/// the CPU (`default_tick_workers`).
fn vanilla_tick_workers() -> usize {
    static WORKERS: OnceLock<usize> = OnceLock::new();
    *WORKERS.get_or_init(|| {
        let workers = std::env::var("VS_MOB_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| {
                default_tick_workers(std::thread::available_parallelism().map_or(1, |n| n.get()))
            })
            .max(1);
        tracing::info!("vanilla mob AI tick uses up to {workers} threads");
        workers
    })
}

/// Small CPUs use every hardware thread; larger ones leave two for the
/// network, visibility and worldgen threads. Capped at 16, past which the
/// per-frame hand-off costs more than the few mobs each thread would get.
fn default_tick_workers(cpus: usize) -> usize {
    cpus.saturating_sub(2).max(cpus.min(4)).clamp(1, 16)
}

/// SplitMix64 finalizer: spreads nearby seeds over the whole range.
fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

impl MobManager {
    pub fn set_climate_source(&self, f: Arc<dyn Fn(Position) -> ClimateAt + Send + Sync>) {
        let _ = self.vanilla.climate.set(f);
    }

    /// Run `ServerSystemEntitySpawner` on a dedicated thread every 250 ms
    /// (vanilla `SpawnerOffthread` + `SpawnReadyMobs`).
    pub fn start_spawner_thread(self: &Arc<Self>) {
        if !self.spawning || self.vanilla.spawner_offthread.swap(true, Ordering::AcqRel) {
            return;
        }
        let mgr = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("entity-spawner".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let Some(mgr) = mgr.upgrade() else { break };
                let players = mgr.world.players();
                let collision = crate::collision::Collision::from_parts(
                    &mgr.world,
                    mgr.assets.as_deref(),
                    mgr.flat,
                    mgr.replay,
                    mgr.ground_y,
                    crate::collision::surface_block(mgr.assets.as_deref()),
                );
                let mut unused = MobStep::default();
                mgr.vanilla_natural_spawn(&players, &collision, 0.25, &mut unused);
            })
            .expect("spawn entity-spawner thread");
    }

    /// Start the off-thread `PathfindingAsync` worker. Without it, async
    /// searches are solved inline on the next tick (tests).
    pub fn enable_async_pathfinding(&self) {
        if self.vanilla.path_tx.get().is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel::<Arc<crate::ai::pathfind::PathfinderTask>>();
        let world = Arc::clone(&self.world);
        let assets = self.assets.clone();
        let (flat, replay, ground_y) = (self.flat, self.replay, self.ground_y);
        let table = Arc::clone(&self.vanilla.table);
        let block_state = self.vanilla.block_state.get().cloned();
        let map_height = self.world_height();
        std::thread::Builder::new()
            .name("ai-pathfinding".into())
            .spawn(move || {
                struct Be(
                    Option<Arc<dyn Fn((i32, i32, i32), f64) -> Option<(bool, f32)> + Send + Sync>>,
                    f64,
                );
                impl BlockEntityState for Be {
                    fn is_burning(&self, pos: (i32, i32, i32)) -> bool {
                        self.0
                            .as_ref()
                            .and_then(|f| f(pos, self.1))
                            .is_some_and(|(b, _)| b)
                    }
                    fn mold_temperature(&self, pos: (i32, i32, i32)) -> f32 {
                        self.0
                            .as_ref()
                            .and_then(|f| f(pos, self.1))
                            .map_or(20.0, |(_, t)| t)
                    }
                }
                let mut astar = AStar::default();
                let mut rng = Rng::new(0xa57a_5eed);
                while let Ok(first) = rx.recv() {
                    let mut batch = vec![first];
                    while batch.len() < 100 {
                        match rx.try_recv() {
                            Ok(t) => batch.push(t),
                            Err(_) => break,
                        }
                    }
                    let collision = crate::collision::Collision::from_parts(
                        &world,
                        assets.as_deref(),
                        flat,
                        replay,
                        ground_y,
                        crate::collision::surface_block(assets.as_deref()),
                    );
                    let be = Be(block_state.clone(), world.total_seconds() as f64 / 3600.0);
                    let ba = BlockAccess::new(&collision, &table, &be, map_height);
                    for task in batch {
                        if Arc::strong_count(&task) > 1 {
                            task.solve(&mut astar, &ba, &mut rng);
                        }
                    }
                }
            })
            .expect("spawn ai-pathfinding thread");
        let _ = self.vanilla.path_tx.set(Mutex::new(tx));
    }

    pub fn set_block_state_source(
        &self,
        f: Arc<dyn Fn((i32, i32, i32), f64) -> Option<(bool, f32)> + Send + Sync>,
    ) {
        let _ = self.vanilla.block_state.set(f);
    }

    pub fn set_daylight_source(&self, f: Arc<dyn Fn(f64, f64) -> f32 + Send + Sync>) {
        let _ = self.vanilla.daylight.set(f);
    }

    pub fn set_farmland_source(
        &self,
        f: Arc<dyn Fn((i32, i32, i32), i32) -> Vec<(i32, i32, i32)> + Send + Sync>,
    ) {
        let _ = self.vanilla.farmland.set(f);
    }

    pub(super) fn world_height(&self) -> i32 {
        self.world
            .official()
            .map(|o| o.info().map_size_y)
            .unwrap_or(256)
            .max(self.sea_level + 1)
    }

    /// Damage dealt to a vanilla-AI mob by the simulation (other mobs, fall).
    pub(super) fn apply_damage_vanilla(
        &self,
        mob: &Arc<Mob>,
        damage: f32,
        attacker: Option<TargetRef>,
        source: DamageSource,
    ) {
        {
            let mut rt = mob.runtime.lock().expect("mob runtime lock");
            if let Some(ai) = rt.ai.as_mut() {
                ai.pending_hurts.push((source, damage));
            }
        }
        self.apply_damage_raw(mob, damage, attacker);
    }

    /// Record a hurt event for a vanilla-AI mob damaged by a player.
    pub(super) fn vanilla_note_player_hurt(
        &self,
        mob: &Arc<Mob>,
        rt: &mut MobRuntime,
        player_client: i32,
        damage: f32,
    ) {
        let Some(ai) = rt.ai.as_mut() else { return };
        if let Some(tx) = self.vanilla.path_tx.get() {
            let tx = tx.lock().expect("path queue lock");
            for task in ai.body.traverser.queued.drain(..) {
                let _ = tx.send(task);
            }
        }
        let player = self.world.player(player_client);
        let mut source = DamageSource::new(DamageSourceKind::Player, "BluntAttack");
        source.cause_entity = player.as_ref().map(|p| p.entity_id);
        source.source_entity = source.cause_entity;
        source.source_pos = player.as_ref().map(|p| vec3(p.position()));
        let _ = mob;
        ai.pending_hurts.push((source, damage));
    }

    fn vanilla_type(&self, def: &MobDefinition) -> (Arc<EntityType>, Arc<PhysicsConfig>) {
        let mut types = self.vanilla.types.lock().expect("ai types lock");
        types
            .entry(def.code.clone())
            .or_insert_with(|| build_type(def))
            .clone()
    }

    /// Build the per-frame perception snapshot.
    pub(super) fn vanilla_frame(&self, mobs: &[Arc<Mob>], players: &[Arc<PlayerHandle>]) -> Frame {
        let elapsed_ms = self
            .vanilla
            .elapsed_ms
            .fetch_add((FRAME_DT * 1000.0) as i64, Ordering::Relaxed)
            + (FRAME_DT * 1000.0) as i64;
        let mut views = Vec::with_capacity(mobs.len() + players.len());
        for p in players {
            let pos = p.position();
            let gm = p.game_mode();
            views.push(EntityView {
                id: p.entity_id,
                code: "player".into(),
                kind: ViewKind::Player {
                    client_id: p.client_id,
                    uid: p.uid.clone(),
                    invulnerable_mode: gm == 2 || gm == 3,
                    playing: p.is_ready(),
                    sneaking: p.sneak(),
                    animal_seeking_range: 1.0,
                    temporal_stability: p.survival_state().temporal_stability as f64,
                    tries_to_move: (0..4).any(|k| p.move_key(k)),
                },
                pos: vec3(pos),
                motion: Vec3d::ZERO,
                yaw: pos.yaw,
                alive: p.alive.load(Ordering::Acquire),
                interactable: true,
                should_despawn: false,
                on_ground: true,
                selection_box: Cuboidf::entity_box(0.6, 1.85),
                weight: 75.0,
                tags: Arc::new(Vec::new()),
                health: 15.0,
                max_health: 15.0,
                herd_id: 0,
                generation: 0,
                owner_uid: None,
                aggressive_targets: Vec::new(),
                guards: None,
                repulses: true,
                touch_distance: 0.3,
            });
        }
        for mob in mobs {
            let rt = mob.runtime.lock().expect("mob runtime lock");
            let pos = mob.position();
            let motion = mob.motion();
            let (aggressive_targets, guards, sel) = match &rt.ai {
                Some(ai) => (
                    ai.tasks
                        .active
                        .iter()
                        .flatten()
                        .filter_map(|&i| aggressive_target(ai, i))
                        .collect(),
                    ai.tasks
                        .tasks
                        .iter()
                        .any(|t| t.base().code == "stayclosetoguardedentity")
                        .then_some(ai.body.guarded_entity)
                        .flatten(),
                    ai.body.cfg.selection_box,
                ),
                None => (
                    Vec::new(),
                    None,
                    Cuboidf::entity_box(mob.def.hitbox_x as f32, mob.def.hitbox_y as f32),
                ),
            };
            views.push(EntityView {
                id: mob.entity_id,
                code: mob.def.code.clone(),
                kind: ViewKind::Creature,
                pos: vec3(pos),
                motion: Vec3d::new(motion.0, motion.1, motion.2),
                yaw: pos.yaw,
                alive: rt.alive,
                // `EntityButterfly.IsInteractable` is false.
                interactable: mob.def.class != "EntityButterfly",
                should_despawn: false,
                on_ground: rt.ai.as_ref().map_or(true, |a| a.body.phys.on_ground),
                selection_box: sel,
                weight: mob.def.weight,
                tags: Arc::new(mob.def.tags.clone()),
                health: rt.health,
                max_health: mob.def.max_health,
                herd_id: rt.behavior.herd_id,
                generation: rt.behavior.generation,
                owner_uid: rt.behavior.owner_uid.clone(),
                aggressive_targets,
                guards,
                repulses: mob.def.has_behavior("repulseagents") && rt.alive,
                touch_distance: (sel.x_size() / 2.0) as f64,
            });
        }
        if let Some(items) = self
            .item_entities
            .read()
            .expect("item entities lock")
            .as_ref()
        {
            let centers: Vec<Position> = players.iter().map(|p| p.position()).collect();
            for (id, item_class, item_id, stack_size, pos) in
                items.items_near_any(&centers, SIMULATION_RANGE)
            {
                views.push(EntityView {
                    id,
                    code: "item".into(),
                    kind: ViewKind::Item {
                        item_class,
                        item_id,
                        stack_size,
                    },
                    pos: vec3(pos),
                    motion: Vec3d::ZERO,
                    yaw: 0.0,
                    alive: true,
                    interactable: true,
                    should_despawn: false,
                    on_ground: true,
                    selection_box: Cuboidf::entity_box(0.25, 0.25),
                    weight: 1.0,
                    tags: Arc::new(Vec::new()),
                    health: 1.0,
                    max_health: 1.0,
                    herd_id: 0,
                    generation: 0,
                    owner_uid: None,
                    aggressive_targets: Vec::new(),
                    guards: None,
                    repulses: false,
                    touch_distance: 0.125,
                });
            }
        }
        {
            let mut stats = self.vanilla.stats.lock().expect("ai stats lock");
            stats.0 += 1;
            if stats.0 >= 150 {
                let mut timing = self.vanilla.timing.lock().expect("ai timing lock");
                tracing::info!(
                    "vanilla mob AI: {} frames, {:.1} mobs/frame, {:.1} simulated/frame, {:.2} ms/frame step, {:.2} ms/frame spawner",
                    stats.0,
                    stats.1 as f64 / stats.0 as f64,
                    stats.2 as f64 / stats.0 as f64,
                    timing.0 as f64 / 1000.0 / stats.0 as f64,
                    timing.1 as f64 / 1000.0 / stats.0 as f64
                );
                let now_prof = *self.vanilla.prof.lock().expect("ai prof lock");
                let mut logged = self.vanilla.prof_logged.lock().expect("ai prof lock");
                let mut prof = [0u64; 8];
                for i in 0..8 {
                    prof[i] = now_prof[i].saturating_sub(logged[i]);
                }
                *logged = now_prof;
                let per = |v: u64| v as f64 / 1e6 / stats.0 as f64;
                tracing::info!(
                    "vanilla mob AI phases (ms/frame): setup {:.2} inactive {:.2} emotions {:.2} traverser {:.2} tasks {:.2} repulse {:.2} physics {:.2} finish {:.2}",
                    per(prof[0]), per(prof[1]), per(prof[2]), per(prof[3]), per(prof[4]), per(prof[5]), per(prof[6]), per(prof[7])
                );
                *stats = (0, 0, 0);
                *timing = (0, 0);
            }
        }
        let repulse_grid = RepulseGrid::build(&views);
        Frame {
            memo: FrameMemo::default(),
            views,
            players: players.to_vec(),
            elapsed_ms,
            repulse_grid,
        }
    }

    /// Simulate one vanilla frame for one live mob. Returns false when the
    /// mob is outside the simulation range (vanilla `EnumEntityState.Inactive`).
    #[allow(clippy::too_many_arguments)]
    /// Tick every vanilla-AI mob of the frame, spread over worker threads.
    ///
    /// Each mob only mutates its own runtime and writes its effects into its
    /// own `MobStep`/`FrameOut` (with its own RNG stream); cross-mob effects
    /// are applied after the frame. The outputs are merged in `jobs` order,
    /// so the result does not depend on scheduling or thread count.
    pub(super) fn vanilla_tick_parallel(
        &self,
        mobs: &[Arc<Mob>],
        jobs: &[(usize, f64)],
        frame: &Frame,
        collision: &crate::collision::Collision<'_>,
        fout: &mut FrameOut,
        result: &mut MobStep,
    ) {
        /// Below this many mobs a single thread is cheaper than the hand-off.
        const PARALLEL_MIN_JOBS: usize = 24;
        /// Mobs claimed per grab; keeps a worker's block memo warm.
        const CHUNK: usize = 4;
        let workers = if jobs.len() < PARALLEL_MIN_JOBS {
            1
        } else {
            vanilla_tick_workers().min(jobs.len().div_ceil(CHUNK))
        };
        let next = std::sync::atomic::AtomicUsize::new(0);
        let height = self.world_height();
        let hours = self.total_hours();
        let run = || {
            // Block edits made by mobs are applied after the frame, so a
            // worker's block memo stays valid for the whole frame.
            let be = WorldBeState(self);
            let ba = BlockAccess::new(collision, &self.vanilla.table, &be, height);
            let mut done: Vec<(usize, MobStep, FrameOut)> = Vec::new();
            loop {
                let start = next.fetch_add(CHUNK, Ordering::Relaxed);
                if start >= jobs.len() {
                    break;
                }
                for (job, &(index, nearest)) in jobs.iter().enumerate().skip(start).take(CHUNK) {
                    let mob = &mobs[index];
                    let mut step = MobStep::default();
                    let mut out = FrameOut::default();
                    let mut runtime = mob.runtime.lock().expect("mob runtime lock");
                    let tick_started = std::time::Instant::now();
                    self.vanilla_tick(mob, &mut runtime, frame, &mut out, &ba, nearest, &mut step);
                    self.update_erel_boss_state(mob, &mut runtime);
                    let took = tick_started.elapsed();
                    if took > std::time::Duration::from_millis(40) {
                        tracing::warn!(
                            "slow vanilla mob tick {} ({}): {} ms, tasks {:?}",
                            mob.def.code,
                            mob.entity_id,
                            took.as_millis(),
                            runtime
                                .ai
                                .as_ref()
                                .map(|ai| ai.tasks.active_codes())
                                .unwrap_or_default()
                        );
                    }
                    if runtime.behavior_dirty {
                        runtime.behavior_dirty = false;
                        let data = super::build_mob_data(
                            mob.entity_id,
                            &mob.def,
                            mob.position(),
                            mob.motion(),
                            runtime.health,
                            runtime.alive,
                            runtime.harvested,
                            &runtime.harvest_inv,
                            &runtime.behavior,
                            hours,
                        );
                        step.attributes.push((mob.entity_id, mob.position(), data));
                    }
                    done.push((job, step, out));
                }
            }
            done
        };
        let mut slots: Vec<Option<(MobStep, FrameOut)>> = Vec::new();
        slots.resize_with(jobs.len(), || None);
        let mut place = |done: Vec<(usize, MobStep, FrameOut)>| {
            for (job, step, out) in done {
                slots[job] = Some((step, out));
            }
        };
        if workers <= 1 {
            place(run());
        } else {
            std::thread::scope(|scope| {
                let handles: Vec<_> = (1..workers).map(|_| scope.spawn(&run)).collect();
                place(run());
                for handle in handles {
                    match handle.join() {
                        Ok(done) => place(done),
                        Err(panic) => std::panic::resume_unwind(panic),
                    }
                }
            });
        }
        for (mut step, mut out) in slots.into_iter().flatten() {
            result.append(&mut step);
            fout.append(&mut out);
        }
    }

    pub(super) fn vanilla_tick(
        &self,
        mob: &Arc<Mob>,
        rt: &mut MobRuntime,
        frame: &Frame,
        fout: &mut FrameOut,
        ba: &BlockAccess<'_>,
        nearest_player_sq: f64,
        result: &mut MobStep,
    ) {
        let p0 = std::time::Instant::now();
        let (ty, cfg) = self.vanilla_type(&mob.def);
        let env = Env {
            mgr: self,
            players: &frame.players,
            ba,
            elapsed_ms: frame.elapsed_ms,
            memo: &frame.memo,
        };
        let mut astar = self
            .vanilla
            .astar
            .lock()
            .expect("astar lock")
            .pop()
            .unwrap_or_default();
        // Per-mob stream so mobs can tick in parallel with results that do
        // not depend on tick order or thread count.
        let rng = {
            Rng::new(mix64(
                0x5eed_1234
                    ^ (mob.entity_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
                    ^ (frame.elapsed_ms as u64).rotate_left(32),
            ))
        };
        let hours = self.total_hours();
        let hpd = self.hours_per_day();
        let mut w = World {
            ba,
            env: &env,
            views: &frame.views,
            elapsed_ms: frame.elapsed_ms,
            total_hours: hours,
            total_days: hours / hpd,
            hour_of_day: hours.rem_euclid(hpd),
            hours_per_day: hpd,
            rng,
            astar: AStar::default(),
            out: Vec::new(),
        };
        std::mem::swap(&mut w.astar, &mut astar);

        let active = mob.def.class == "EntityErel"
            || nearest_player_sq < SIMULATION_RANGE * SIMULATION_RANGE;
        {
            let mut stats = self.vanilla.stats.lock().expect("ai stats lock");
            stats.1 += 1;
            if active && rt.alive {
                stats.2 += 1;
            }
        }
        let position = mob.position();

        if rt.ai.is_none() {
            let fresh = rt.ai_fresh_spawn;
            let mut body = Body {
                id: mob.entity_id,
                ty: Arc::clone(&ty),
                cfg: Arc::clone(&cfg),
                phys: PhysicsState::new(vec3(position), position.yaw),
                traverser: WaypointsTraverser::new(
                    ty.min_turn_angle_per_sec,
                    ty.max_turn_angle_per_sec,
                    ty.creature_type,
                ),
                emotions: EmotionStates::default(),
                anims: Default::default(),
                health: rt.health,
                max_health: mob.def.max_health,
                herd_id: rt.behavior.herd_id,
                generation: rt.behavior.generation,
                owner_uid: rt.behavior.owner_uid.clone(),
                controller: None,
                idle_sound_chance_modifier: 1.0,
                active,
                stress_level: rt.behavior.stress_level,
                wander_range_mul: 1.0,
                failed_consecutive_pathfinds: 0,
                spawn_pos: if mob.def.class == "EntityErel" || !fresh {
                    Some(vec3(rt.home))
                } else {
                    None
                },
                ignore_daylight_flee: rt.behavior.ignore_daylight_flee,
                last_meal_total_hours: rt.behavior.last_meal_hours.unwrap_or(-9999.0),
                saturation: rt.behavior.saturation,
                should_eat: None,
                portions_left_to_eat: 0.0,
                pregnant: rt.behavior.pregnant,
                watched_dirty: false,
                teleported: false,
                guarded_entity: None,
                command_sit: rt.behavior.command_sit,
                last_attack_ms: 0,
                left_hand: None,
                eye_height: crate::ai::task::json_get(&mob.def.props, "eyeHeight")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(mob.def.eye_height),
                spawn_angle_rad: 0.0,
                last_coal_burn_ms: 0,
                last_good_path_ms: -9999,
                last_failed_path_ms: -99999,
                listening: false,
            };
            let states: Vec<EmotionStateDef> = mob
                .def
                .behavior("emotionstates")
                .and_then(|b| crate::ai::task::json_get(b, "states"))
                .and_then(|s| s.as_array())
                .map(|a| {
                    a.iter()
                        .filter(|s| s.get("enabled").and_then(|e| e.as_bool()) != Some(false))
                        .filter_map(EmotionStateDef::from_json)
                        .collect()
                })
                .unwrap_or_default();
            body.emotions = EmotionStates::new(states, &mut w.rng);
            let shuffle = mob
                .def
                .behavior("taskai")
                .and_then(|b| crate::ai::task::json_get(b, "shuffle"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut tasks = TaskManager::new(Vec::new(), shuffle);
            {
                let mut cx = Cx {
                    me: &mut body,
                    w: &mut w,
                    sibling: Vec::new(),
                };
                for (i, t) in mob.def.tasks.iter().enumerate() {
                    let raw = if t.params.is_object() {
                        t.params.clone()
                    } else {
                        serde_json::json!({ "code": t.code })
                    };
                    if let Some(task) = crate::ai::tasks::create_task(&t.code, &raw, i, &mut cx) {
                        tasks.tasks.push(task);
                    } else {
                        // Keep indices aligned with callback owners.
                        tasks.tasks.push(Box::new(NoopTask::new(&t.code, &mut cx)));
                    }
                }
                if fresh {
                    tasks.on_entity_spawn(&mut cx);
                } else {
                    tasks.on_entity_loaded(&mut cx);
                }
                tasks.after_initialize(&mut cx);
                if mob.def.class == "EntityEidolon" {
                    // `EntityEidolon.Initialize`: Notify("starttask","inactive").
                    if rt.behavior.eidolon_awake {
                        tasks.set_task_id_enabled("inactive", false);
                    } else {
                        tasks.execute_task_id(&mut cx, "inactive");
                    }
                }
            }
            let erel_base_cooldowns = if mob.def.class == "EntityErel" {
                let cooldowns = ["flyswoopattack", "flydiveattack", "firefeathersattack"]
                    .map(|code| tasks.task_cooldowns(code).unwrap_or((0, 0)));
                if rt.behavior.annoyed {
                    tasks.set_task_allow_execute("flyleave", true);
                }
                Some(cooldowns)
            } else {
                None
            };
            rt.ai = Some(Box::new(VanillaAi {
                body,
                tasks,
                erel_base_cooldowns,
                tester: CollisionTester::default(),
                pending_hurts: Vec::new(),
                last_anim: Vec::new(),
                pending_notify: Vec::new(),
                pending_chase: None,
                pending_flee_away: false,
                float_up: (((mob.entity_id / 10) % 10) as i32, false),
                pending_emotions: Vec::new(),
                pending_task_notify: Vec::new(),
                pending_stop_codes: Vec::new(),
                pending_eidolon_wake: false,
            }));
        }

        let ai = rt.ai.as_mut().expect("ai initialized");
        // Sync state that other subsystems may have changed.
        let body_pos = ai.body.phys.pos;
        if (body_pos.x - position.x).abs() > 1e-6
            || (body_pos.y - position.y).abs() > 1e-6
            || (body_pos.z - position.z).abs() > 1e-6
        {
            ai.body.phys.pos = vec3(position);
            ai.body.phys.yaw = position.yaw;
        }
        ai.body.health = rt.health;
        ai.body.emotions.health_rel = if mob.def.max_health > 0.0 {
            rt.health / mob.def.max_health
        } else {
            1.0
        };
        ai.body.generation = rt.behavior.generation;
        ai.body.herd_id = rt.behavior.herd_id;
        ai.body.owner_uid = rt.behavior.owner_uid.clone();
        ai.body.command_sit = rt.behavior.command_sit;
        ai.body.pregnant = rt.behavior.pregnant;
        ai.body.saturation = rt.behavior.saturation;
        ai.body.guarded_entity = rt
            .behavior
            .guarded_player_uid
            .as_ref()
            .and_then(|uid| {
                frame
                    .players
                    .iter()
                    .find(|p| &p.uid == uid)
                    .map(|p| p.entity_id)
            })
            .or((rt.behavior.guarded_entity_id != 0).then_some(rt.behavior.guarded_entity_id));
        ai.body.controller = rt.behavior.mounted_by.and_then(|c| {
            frame
                .players
                .iter()
                .find(|p| p.client_id == c)
                .map(|p| p.entity_id)
        });
        ai.body.phys.alive = rt.alive;
        ai.body.anims.now_ms = frame.elapsed_ms;
        ai.body.left_hand = rt
            .behavior
            .left_hand
            .as_ref()
            .filter(|s| s.stack_size > 0)
            .map(|s| (s.item_class, s.item_id, s.stack_size));

        let was_active = ai.body.active;
        ai.body.active = active;
        let VanillaAi {
            body,
            tasks,
            tester,
            pending_hurts,
            pending_notify,
            pending_emotions,
            pending_chase,
            float_up,
            pending_flee_away,
            pending_task_notify,
            pending_stop_codes,
            pending_eidolon_wake,
            ..
        } = &mut **ai;
        let mut cx = Cx {
            me: body,
            w: &mut w,
            sibling: Vec::new(),
        };
        if was_active != active {
            tasks.on_state_changed(&mut cx);
        }
        for (state, source) in std::mem::take(pending_emotions) {
            cx.trigger_emotion(&state, source);
        }
        for seek in std::mem::take(pending_notify) {
            tasks.notify_seek_entity(&mut cx, seek);
        }
        if let Some((chaser, time)) = pending_chase.take() {
            tasks.force_chase(&mut cx, chaser, time);
        }
        if std::mem::take(pending_flee_away) {
            // `taskManager.ExecuteTask<AiTaskFleeEntity>()`, then
            // `BoltForward(FleeAwaySpeed = 0.5)` when it is active.
            if let Some(i) =
                (0..tasks.tasks.len()).find(|&i| tasks.tasks[i].base().code == "fleeentity")
            {
                tasks.execute_task(&mut cx, i);
                if tasks.is_task_active("fleeentity") {
                    let yaw = cx.me.phys.yaw as f64;
                    cx.me.phys.motion.x = yaw.sin() * 0.5;
                    cx.me.phys.motion.z = yaw.cos() * 0.5;
                }
            }
        }

        // Damage received since the last frame (`OnEntityReceiveDamage` of
        // emotionstates then taskai, in behavior order).
        for (source, damage) in std::mem::take(pending_hurts) {
            let cause = source.cause_entity.unwrap_or(0);
            if !matches!(
                source.kind,
                DamageSourceKind::Fall | DamageSourceKind::Drown
            ) {
                let herd = cx.me.herd_id;
                let alarmed = cx.trigger_emotion("alarmherdondamage", cause);
                if alarmed && source.cause_entity.is_some() && herd > 0 {
                    let range = cx
                        .me
                        .emotions
                        .available
                        .iter()
                        .find(|s| s.code == "alarmherdondamage")
                        .map(|s| s.notify_range)
                        .unwrap_or(12.0);
                    let me = cx.me.id;
                    let mut herd_ids = Vec::new();
                    cx.w.nearest_entity_around(cx.me.phys.pos, range, range, |e| {
                        if e.id != me && e.is_agent() && e.alive && e.herd_id == herd {
                            herd_ids.push(e.id);
                        }
                        false
                    });
                    for id in herd_ids {
                        cx.w.emit(
                            me,
                            AiAction::TriggerEmotion {
                                target: id,
                                state: "aggressiveondamage".into(),
                                source: cause,
                            },
                        );
                    }
                }
                if cx.trigger_emotion("aggressiveondamage", cause) {
                    cx.trigger_emotion("aggressivealarmondamage", cause);
                }
                if cx.trigger_emotion("fleeondamage", cause) {
                    cx.trigger_emotion("fleealarmondamage", cause);
                }
            }
            tasks.on_entity_hurt(&mut cx, &source, damage);
            if damage > 0.05 {
                if let Some(meta) = cx.me.ty.animation("hurt").cloned() {
                    cx.me.anims.start(&meta);
                }
            }
            if let Some(src) = source.source_pos {
                let me = cx.me.phys.pos;
                let (kb, _) = super::vanilla_knockback(
                    (me.x, me.y, me.z),
                    (src.x, src.y, src.z),
                    source.knockback_strength,
                    source.y_dir_knockback_div,
                    super::knockback_resistance(&mob.def),
                );
                cx.me.phys.apply_knockback(Vec3d::new(kb[0], kb[1], kb[2]));
            }
        }

        if !active || !rt.alive {
            drop(cx);
            self.vanilla_finish(mob, rt, frame, fout, w, astar, result, false);
            self.vanilla.prof.lock().expect("ai prof lock")[1] += p0.elapsed().as_nanos() as u64;
            return;
        }

        let p1 = std::time::Instant::now();
        // EntityBehaviorEmotionStates.OnGameTick (path probe + decay).
        if let Some((_, source)) = cx.me.emotions.pending_path_probe {
            let target = cx.w.view(source).map(|v| v.pos);
            let found = target.is_some_and(|t| {
                let ent = TraverserEntity {
                    cfg: &cx.me.cfg,
                    fall_damage: cx.me.ty.fall_damage,
                    fall_damage_multiplier: cx.me.ty.fall_damage_multiplier,
                    reckless: cx.me.ty.reckless,
                    rotate_model_on_climb: false,
                    alive: true,
                };
                let max_fall = if ent.fall_damage && !ent.reckless {
                    4 - (cx.me.traverser.moving_speed() * 30.0) as i32
                } else {
                    12
                };
                let w = &mut *cx.w;
                w.astar
                    .find_path_as_waypoints(
                        w.ba,
                        &mut w.rng,
                        cx.me.phys.pos.as_block_pos(),
                        t.as_block_pos(),
                        -1.0,
                        max_fall,
                        ent.cfg.step_height,
                        &ent.cfg.collision_box,
                        999,
                        0,
                        cx.me.traverser.creature_type,
                    )
                    .is_some()
            });
            cx.emotion_ctx_eval(|em, _rng, ecx| em.resolve_path_probe(found, ecx));
        }
        let stress = cx.me.stress_level;
        let hostile = cx.w.env.creature_hostility() == Hostility::Aggressive;
        if let Some(level) =
            cx.emotion_ctx_eval(|em, rng, ecx| em.on_game_tick(FRAME_DT, hostile, stress, rng, ecx))
        {
            cx.me.stress_level = level;
        }

        let p2 = std::time::Instant::now();
        // EntityBehaviorTaskAI.OnGameTick: traverser, then tasks.
        {
            let me = &mut *cx.me;
            let ent = TraverserEntity {
                cfg: &me.cfg,
                fall_damage: me.ty.fall_damage,
                fall_damage_multiplier: me.ty.fall_damage_multiplier,
                reckless: me.ty.reckless,
                rotate_model_on_climb: me.ty.rotate_model_on_climb,
                alive: me.phys.alive,
            };
            let w = &mut *cx.w;
            me.traverser.on_game_tick(
                &mut me.phys,
                &ent,
                w.ba,
                &mut w.astar,
                &mut w.rng,
                w.elapsed_ms,
                FRAME_DT,
            );
        }
        if crate::npc::is_bot_class(&mob.def.class) {
            // `EntityAnimalBot.OnGameTick` (+ `EntityPlayerBot` overrides).
            let player_bot = (mob.def.class == "EntityPlayerBot").then(|| {
                let held = |slot: usize, left: bool| {
                    rt.behavior
                        .wearables
                        .get(slot)
                        .and_then(|s| s.as_ref())
                        .and_then(|s| self.held_tp_idle_animation(s, left))
                };
                (
                    held(crate::npc::GEAR_RIGHT_HAND, false),
                    held(crate::npc::GEAR_LEFT_HAND, true),
                )
            });
            let before = rt.behavior.npc.current_command.clone();
            npc_tick(&mut cx, &mut rt.npc, &mut rt.behavior.npc, player_bot);
            if rt.behavior.npc.current_command != before {
                rt.behavior_dirty = true;
            }
        }
        let p3 = std::time::Instant::now();
        for (start, id) in std::mem::take(pending_task_notify) {
            if start {
                tasks.set_task_id_enabled(&id, true);
                if !tasks.is_task_id_active(&id) {
                    tasks.execute_task_id(&mut cx, &id);
                }
            } else {
                tasks.set_task_id_enabled(&id, false);
                tasks.stop_task_id(&mut cx, &id);
            }
        }
        if std::mem::take(pending_eidolon_wake) {
            tasks.set_task_id_enabled("inactive", false);
            tasks.stop_task_id(&mut cx, "inactive");
        }
        for code in std::mem::take(pending_stop_codes) {
            tasks.stop_task_code(&mut cx, &code);
        }
        tasks.dispatch(&mut cx);
        tasks.on_game_tick(&mut cx, FRAME_DT);
        let p4 = std::time::Instant::now();

        // EntityBehaviorRepulseAgents.OnGameTick.
        if mob.def.has_behavior("repulseagents")
            && frame.elapsed_ms >= 2000
            && mob.def.class != "EntityButterfly"
            && mob
                .def
                .behavior("repulseagents")
                .and_then(|b| b.get("movable"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
        {
            let me = &mut *cx.me;
            let sel = me.cfg.selection_box;
            let my_size =
                sel.z_size() * sel.y_size() * if me.phys.controls.sneak { 2.0 } else { 1.0 };
            let own = me.phys.pos;
            let own_touch = (sel.x_size() / 2.0) as f64;
            let mut push = Vec3d::ZERO;
            let mut nearby = Vec::new();
            frame.repulse_grid.candidates(own, own_touch, &mut nearby);
            for e in nearby.iter().map(|&idx| &frame.views[idx as usize]) {
                if e.id == me.id || !e.repulses || !e.interactable {
                    continue;
                }
                let d = own - e.pos;
                let dist_sq = d.length_sq();
                let min_dist_sq = own_touch * own_touch + e.touch_distance * e.touch_distance;
                if dist_sq >= min_dist_sq {
                    continue;
                }
                let force =
                    (1.0 - dist_sq / min_dist_sq) / (dist_sq.sqrt() as f32).max(0.001) as f64;
                let mut diff =
                    (e.selection_box.z_size() * e.selection_box.y_size() / my_size).clamp(0.0, 1.0);
                if me.phys.on_ground {
                    diff *= 3.0;
                }
                push = push
                    + Vec3d::new(
                        d.x * force * diff as f64,
                        d.y * force * diff as f64 * 0.75,
                        d.z * force * diff as f64,
                    );
            }
            if push.x != 0.0 || push.y != 0.0 || push.z != 0.0 {
                me.phys.motion = me.phys.motion
                    + Vec3d::new(
                        push.x.clamp(-3.0, 3.0) / 30.0,
                        push.y.clamp(-3.0, 0.5) / 30.0,
                        push.z.clamp(-3.0, 3.0) / 30.0,
                    );
            }
        }

        // EntityBehaviorFloatUpWhenStuck.OnGameTick (alive entities).
        if let Some(cfgv) = mob.def.behavior("floatupwhenstuck") {
            let only_dead = cfgv
                .get("onlyWhenDead")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mul = cfgv
                .get("pushVelocityMul")
                .and_then(|v| v.as_f64())
                .unwrap_or(1.0) as f32;
            let st = &mut *float_up;
            st.0 += 1;
            if frame.elapsed_ms >= 2000 && !(st.0 <= 11 && (!st.1 || st.0 <= 1)) {
                st.0 = 0;
                if !only_dead && !cx.me.ty.can_climb_anywhere {
                    st.1 = false;
                    if !cx.me.phys.swimming {
                        let shrunk = {
                            let b = cx.me.cfg.collision_box;
                            Cuboidf::new(
                                b.x1 + 0.01,
                                b.y1 + 0.01,
                                b.z1 + 0.01,
                                b.x2 - 0.01,
                                b.y2 - 0.01,
                                b.z2 - 0.01,
                            )
                        };
                        let pos = cx.me.phys.pos;
                        if crate::ai::physics::CollisionTester::get_colliding_collision_box(
                            cx.w.ba, &shrunk, pos, false,
                        )
                        .is_some()
                        {
                            st.1 = true;
                            let cbox = cx.me.cfg.collision_box;
                            let mut push_dir: Option<(i32, i32, i32)> = None;
                            let mut shortest = 99.0f32;
                            for (cdx, cdz, diag) in [
                                (0, -1, false),
                                (1, -1, true),
                                (1, 0, false),
                                (1, 1, true),
                                (0, 1, false),
                                (-1, 1, true),
                                (-1, 0, false),
                                (-1, -1, true),
                            ] {
                                if shortest <= 0.25 {
                                    break;
                                }
                                for dist in 1..=4 {
                                    let r = dist as f32 / 4.0;
                                    let p = Vec3d::new(
                                        pos.x + (cdx as f32 * r) as f64,
                                        pos.y,
                                        pos.z + (cdz as f32 * r) as f64,
                                    );
                                    if !cx.is_colliding(&cbox, p, false) && r < shortest {
                                        shortest = r + if diag { 0.1 } else { 0.0 };
                                        push_dir = Some((cdx, 0, cdz));
                                        break;
                                    }
                                }
                            }
                            let d = push_dir.unwrap_or((0, 1, 0));
                            let dt = FRAME_DT.min(0.1);
                            let rx = (cx.w.rng.next_f32() - 0.5) / 600.0;
                            let rz = (cx.w.rng.next_f32() - 0.5) / 600.0;
                            let me = &mut cx.me.phys;
                            me.pos.x += (d.0 as f32 * dt * 0.4) as f64;
                            me.pos.y += (d.1 as f32 * dt * 0.4) as f64;
                            me.pos.z += (d.2 as f32 * dt * 0.4) as f64;
                            me.motion = Vec3d::new(
                                (mul * d.0 as f32 * dt + rx) as f64,
                                (mul * d.1 as f32 * dt * 2.0) as f64,
                                (mul * d.2 as f32 * dt + rz) as f64,
                            );
                        }
                    }
                }
            }
        }

        let p5 = std::time::Instant::now();
        // PhysicsManager: one 1/30 s controlled-physics tick.
        let events = {
            let me = &mut *cx.me;
            physics::physics_tick(
                &me.cfg,
                &mut me.phys,
                cx.w.ba,
                &env,
                tester,
                physics::PHYSICS_TICK,
            )
        };
        if let Some((before, motion_y)) = events.fell_to_ground {
            self.vanilla_fall_damage(mob, &mut cx, before, motion_y, fout);
        }
        if !events.collided.is_empty() || !events.traversed.is_empty() {
            self.vanilla_block_contact(mob, &mut cx, &events, fout);
        }
        drop(cx);
        let p6 = std::time::Instant::now();
        self.vanilla_finish(mob, rt, frame, fout, w, astar, result, true);
        let p7 = std::time::Instant::now();
        let mut prof = self.vanilla.prof.lock().expect("ai prof lock");
        for (i, (a, b)) in [
            (p0, p1),
            (p1, p2),
            (p2, p3),
            (p3, p4),
            (p4, p5),
            (p5, p6),
            (p6, p7),
        ]
        .into_iter()
        .enumerate()
        {
            let slot = if i == 0 { 0 } else { i + 1 };
            prof[slot] += (b - a).as_nanos() as u64;
        }
    }

    /// `ServerSystemEntitySpawner` driven at its 250 ms `SpawnReadyMobs`
    /// cadence. `mob_cap` stays as a hard safety bound on top of the
    /// vanilla per-type quantities.
    pub(super) fn vanilla_natural_spawn(
        &self,
        players: &[Arc<PlayerHandle>],
        collision: &crate::collision::Collision<'_>,
        dt: f32,
        _result: &mut MobStep,
    ) {
        let mut guard = self.vanilla.spawner.lock().expect("spawner lock");
        if guard.is_none() {
            let types = self
                .definitions
                .values()
                .filter(|d| !matches!(d.class.as_str(), "EntityErel" | "EntityEidolon"))
                .filter_map(|d| {
                    let runtime = d
                        .spawn_conditions
                        .get("runtime")
                        .filter(|v| v.is_object())?;
                    let climate = d.spawn_conditions.get("climate").filter(|v| v.is_object());
                    let (ty, cfg) = build_type(d);
                    Some(crate::ai::spawner::SpawnType {
                        code: d.code.clone(),
                        sc: Arc::new(crate::ai::spawner::RuntimeSpawnConditions::from_json(
                            runtime, climate,
                        )),
                        collision_box: cfg.collision_box,
                        habitat_water: matches!(cfg.habitat, Habitat::Sea | Habitat::Underwater),
                        spawn_closer_low_stability: ty.spawn_closer_low_stability,
                    })
                })
                .collect::<Vec<_>>();
            let mut types = types;
            types.sort_by(|a, b| a.code.cmp(&b.code));
            *guard = Some((
                crate::ai::spawner::EntitySpawner::new(
                    types,
                    5.0,
                    self.spawn_cap_player_scaling,
                    0x5a5a_1234,
                ),
                0.0,
            ));
        }
        let started = std::time::Instant::now();
        let _timer = scopeguard_spawn(self, started);
        let (spawner, accum) = guard.as_mut().expect("spawner");
        *accum += dt;
        if *accum < 0.25 {
            return;
        }
        let step_dt = std::mem::take(accum);
        let be_state = WorldBeState(self);
        let ba = BlockAccess::new(
            collision,
            &self.vanilla.table,
            &be_state,
            self.world_height(),
        );
        let memo = FrameMemo::default();
        let env = Env {
            mgr: self,
            players,
            ba: &ba,
            elapsed_ms: self.vanilla.elapsed_ms.load(Ordering::Relaxed),
            memo: &memo,
        };
        let world = SpawnEnv {
            mgr: self,
            players,
            ba: &ba,
            env: &env,
        };
        let groups = spawner.tick(step_dt, &world, &ba, self.sea_level);
        // `ModSystemDevastationEffects.Event_OnTrySpawnEntity`: only
        // `allowInDevastationArea` entities spawn within 800 blocks of the
        // devastation area.
        let deva = self
            .world
            .deva_location(0)
            .filter(|_| self.world.devastation_effects());
        let try_spawn = |code: &str, pos: crate::ai::geom::Vec3d| -> bool {
            let Some((dx, _, dz)) = deva else {
                return true;
            };
            let (ox, oz) = (pos.x - dx, pos.z - dz);
            if ox * ox + oz * oz >= 640_000.0 {
                return true;
            }
            self.definition(code).is_some_and(|def| {
                def.attributes
                    .get("allowInDevastationArea")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
            })
        };
        for group in groups {
            let entities = spawner.finalize(group, &ba, &try_spawn);
            if entities.is_empty() {
                continue;
            }
            let herd_id = {
                let mut rng = self.rng.lock().expect("mob rng lock");
                (super::next_u64(&mut rng) & 0x7fff_ffff_ffff_ffff).max(1) as i64
            };
            for (code, pos, yaw) in entities {
                if self.count() >= self.cap {
                    return;
                }
                let Some(def) = self.definition(&code) else {
                    continue;
                };
                let mut behavior = self.initial_behavior(&def);
                behavior.herd_id = herd_id;
                // `ServerMain.DelayedSpawnQueue` -> `SpawnEntity`.
                self.spawn_with_behavior(
                    &code,
                    Position {
                        x: pos.x,
                        y: pos.y,
                        z: pos.z,
                        yaw,
                        pitch: 0.0,
                    },
                    Some(behavior),
                );
            }
        }
    }

    /// The block-access half of `ModSystemDevastationEffects
    /// .trySpawnMobsForPlayer`: 15 tries per group, dropping each spot to
    /// the ground, and `DoSpawn` for the first spot without collisions.
    pub(super) fn vanilla_devastation_spawns(&self, collision: &crate::collision::Collision<'_>) {
        let requests = std::mem::take(
            &mut *self
                .devastation_spawns
                .lock()
                .expect("devastation spawn lock"),
        );
        if requests.is_empty() {
            return;
        }
        let be_state = WorldBeState(self);
        let ba = BlockAccess::new(
            collision,
            &self.vanilla.table,
            &be_state,
            self.world_height(),
        );
        let mut rnd = {
            let mut rng = self.rng.lock().expect("mob rng lock");
            crate::ai::Rng::new(super::next_u64(&mut rng))
        };
        const RANGE: i32 = 30;
        'requests: for request in requests {
            let (px, py, pz) = request.player;
            for group in &request.groups {
                if group.is_empty() {
                    continue;
                }
                for _ in 0..15 {
                    let typernd = (rnd.next_double() * group.len() as f64) as f32;
                    let index = typernd as i32
                        + i32::from(rnd.next_double() < f64::from(typernd - typernd.floor()));
                    let code = &group[index.clamp(0, group.len() as i32 - 1) as usize];
                    let rndx = (10 + rnd.next_int(RANGE - 10)) * (1 - 2 * rnd.next_int(2));
                    let rndy = rnd.next_int(RANGE - 10) * (1 - 2 * rnd.next_int(2));
                    let rndz = (10 + rnd.next_int(RANGE - 10)) * (1 - 2 * rnd.next_int(2));
                    let mut spawn = crate::ai::geom::Vec3d::new(
                        f64::from(px as i32 + rndx) + 0.5,
                        f64::from(py as i32 + rndy) + 0.001,
                        f64::from(pz as i32 + rndz) + 0.5,
                    );
                    let (bx, mut by, bz) = (spawn.x as i32, spawn.y as i32, spawn.z as i32);
                    while ba.block_id(bx, by - 1, bz, Layer::Default) == 0 && spawn.y > 0.0 {
                        by -= 1;
                        spawn.y -= 1.0;
                    }
                    // `IBlockAccessor.IsValidPos`.
                    if bx < 0 || bz < 0 || by < 0 || by >= ba.map_height {
                        continue;
                    }
                    let Some(def) = self.definition(code) else {
                        continue;
                    };
                    let (_, cfg) = build_type(&def);
                    let cbox = cfg.collision_box.omni_not_down_grow_by(0.1);
                    if crate::ai::physics::CollisionTester::is_colliding(&ba, &cbox, spawn, false) {
                        continue;
                    }
                    // `DoSpawn`.
                    let yaw = (rnd.next_double() * std::f64::consts::TAU) as f32;
                    let mut behavior = self.initial_behavior(&def);
                    behavior.origin = Some("devastation".to_string());
                    behavior.ignore_daylight_flee = true;
                    self.spawn_with_behavior(
                        code,
                        Position {
                            x: spawn.x,
                            y: spawn.y,
                            z: spawn.z,
                            yaw,
                            pitch: 0.0,
                        },
                        Some(behavior),
                    );
                    continue 'requests;
                }
            }
        }
    }

    /// `EntityBehaviorDespawn.OnGameTick`. Returns true when the entity
    /// expires (`Die(EnumDespawnReason.Expire)`).
    pub(super) fn vanilla_despawn(
        &self,
        mob: &Arc<Mob>,
        rt: &mut MobRuntime,
        players: &[Arc<PlayerHandle>],
        dt: f32,
    ) -> bool {
        let Some(cfg) = mob.def.behavior("despawn") else {
            return false;
        };
        if !rt.alive {
            return false;
        }
        let get = |k: &str| crate::ai::task::json_get(cfg, k).and_then(|v| v.as_f64());
        let min_player_distance = get("minPlayerDistance").unwrap_or(-1.0);
        let below_light = get("belowLightLevel").unwrap_or(-1.0);
        let base_min = get("minSeconds").unwrap_or(30.0) as f32;
        let min_seconds =
            base_min + ((mob.entity_id as f64 / 5.0) % (base_min / 20.0) as f64) as f32;
        let after_days = get("afterDays");
        // `Initialize`: despawnTotalDays present -> mode by afterDays.
        let has_total = rt.behavior.despawn_total_days > 0.0;
        let ignore_player = has_total && after_days.is_none();
        let accum_offset = 2.5 + ((mob.entity_id as f64 / 200.0) % 1.0) as f32;
        rt.despawn_accum += dt.min(0.2);
        if rt.despawn_accum <= accum_offset {
            return false;
        }
        let days = self.total_days();
        if ignore_player && days > rt.behavior.despawn_total_days {
            rt.despawn_accum = 0.0;
            return true;
        }
        let pos = mob.position();
        let nearest = players
            .iter()
            .filter(|p| p.is_ready())
            .map(|p| {
                let q = p.position();
                ((q.x - pos.x).powi(2) + (q.y - pos.y).powi(2) + (q.z - pos.z).powi(2)).sqrt()
            })
            .fold(f64::MAX, f64::min);
        let player_in_range = min_player_distance >= 0.0 && nearest < min_player_distance;
        // `playerInRange || LightLevelOk()` short-circuits. MaxLight is
        // max(sun, block), so block light is only needed when sun is short.
        let light_ok = || {
            below_light >= 0.0
                && (self.sun_light_at(pos) as f64 >= below_light
                    || self.block_light(pos) as f64 >= below_light)
        };
        if player_in_range || light_ok() {
            rt.despawn_accum = 0.0;
            rt.despawn_seconds = 0.0;
            return false;
        }
        if has_total && after_days.is_some() && days > rt.behavior.despawn_total_days {
            rt.despawn_accum = 0.0;
            return true;
        }
        rt.despawn_seconds += rt.despawn_accum;
        rt.despawn_accum = 0.0;
        rt.despawn_seconds > min_seconds
    }

    /// `EntityBehaviorHealth.OnFallToGround`.
    fn vanilla_fall_damage(
        &self,
        mob: &Arc<Mob>,
        cx: &mut Cx<'_, '_>,
        before: Vec3d,
        motion_y: f64,
        fout: &mut FrameOut,
    ) {
        if !cx.me.ty.fall_damage {
            return;
        }
        let y_distance = (before.y - cx.me.phys.pos.y).abs();
        let threshold = 3.5f32 as f64;
        if y_distance < threshold {
            return;
        }
        if motion_y > -0.19 {
            return;
        }
        let mut fall = (y_distance * cx.me.ty.fall_damage_multiplier as f64 - threshold).max(0.0);
        let expected = -0.04100000113248825 * fall.powf(0.75) - 0.2199999988079071;
        let loss = (-expected + motion_y).max(0.0);
        fall -= 20.0 * loss;
        if fall > 0.0 {
            let mut src = DamageSource::new(DamageSourceKind::Fall, "Gravity");
            src.ignore_inv_frames = true;
            fout.mob_damage.push((0, mob.entity_id, src, fall as f32));
        }
    }

    /// `EntityBehaviorPlayerPhysics` on the server for remote players: the
    /// box sweeps from the last server position to the received one with
    /// `ApplyTerrainCollision(.., stepHeight 0, yExtra 0)`, which fires
    /// `OnEntityCollide`, then `ApplyTests` fires `OnEntityInside`.
    /// Returns (client id, block code, damage) per hit.
    pub(super) fn vanilla_player_contacts(
        &self,
        players: &[Arc<PlayerHandle>],
        collision: &crate::collision::Collision<'_>,
    ) -> Vec<(i32, String, crate::ai::collide::ContactDamage)> {
        use crate::ai::collide::{on_entity_collide, on_entity_inside, ContactEntity};
        use crate::ai::geom::{Cuboidd, Cuboidf};
        let be_state = WorldBeState(self);
        let ba = BlockAccess::new(
            collision,
            &self.vanilla.table,
            &be_state,
            self.world_height(),
        );
        let now = self.vanilla.elapsed_ms.load(Ordering::Relaxed);
        let player_box = Cuboidf::entity_box(0.6, 1.85);
        let mut state = self
            .vanilla
            .player_contact
            .lock()
            .expect("player contact lock");
        state.retain(|id, _| players.iter().any(|p| p.client_id == *id));
        let mut rng = self.vanilla.rng.lock().expect("ai rng lock");
        let mut tester = CollisionTester::default();
        let mut out = Vec::new();
        for player in players {
            let p = player.position();
            let pos = Vec3d::new(p.x, p.y, p.z);
            let entry = state.entry(player.client_id).or_insert((pos, false, 0));
            let last_pos = entry.0;
            entry.0 = pos;
            // Spectators fly with `NoClip`; dead players do not tick physics.
            if player.game_mode() == 3 || player.health_value() <= 0.0 {
                continue;
            }
            let delta = Vec3d::new(pos.x - last_pos.x, pos.y - last_pos.y, pos.z - last_pos.z);
            if delta.x * delta.x + delta.y * delta.y + delta.z * delta.z > 400.0 {
                // `Motion.Length() > 20`: teleports are not swept.
                continue;
            }
            tester.collided.clear();
            let col = tester.apply_terrain_collision(
                &ba,
                &player_box,
                last_pos,
                delta,
                1.0,
                0.0,
                0.0,
                entry.1,
            );
            entry.1 = col.collided_vertically;
            let (_, _, _, _, _, motion) = player.rotation_and_motion();
            let mut last = entry.2;
            let mut entity = ContactEntity {
                code: "player",
                sprinting: Some(player.move_key(6)),
                motion_len_sq: motion.0 * motion.0 + motion.1 * motion.1 + motion.2 * motion.2,
                last_coal_burn_ms: &mut last,
            };
            for c in &tester.collided {
                let props = ba.table.get(c.block);
                if let Some(hit) =
                    on_entity_collide(&props, &be_state, c, &mut entity, now, &mut || {
                        rng.next_double()
                    })
                {
                    out.push((player.client_id, props.code.clone(), hit));
                }
            }
            let inside = physics::traversed_blocks(&ba, &Cuboidd::from_rel(&player_box, pos));
            for (bpos, id) in inside {
                let props = ba.table.get(id);
                if let Some(hit) =
                    on_entity_inside(&props, bpos, &entity, &mut || rng.next_double())
                {
                    out.push((player.client_id, props.code.clone(), hit));
                }
            }
            entry.2 = last;
        }
        out
    }

    /// Server-side `Block.OnEntityCollide` for the blocks the collision
    /// tester pushed the entity out of, then `Block.OnEntityInside` for the
    /// traversed blocks (`ai::collide`).
    fn vanilla_block_contact(
        &self,
        mob: &Arc<Mob>,
        cx: &mut Cx<'_, '_>,
        events: &physics::PhysicsEvents,
        fout: &mut FrameOut,
    ) {
        use crate::ai::collide::{on_entity_collide, on_entity_inside, ContactEntity};
        let now = self.vanilla.elapsed_ms.load(Ordering::Relaxed);
        let mut hits = Vec::new();
        {
            let me = &mut *cx.me;
            let motion = me.phys.motion;
            let mut last = me.last_coal_burn_ms;
            let mut entity = ContactEntity {
                code: &mob.def.code,
                sprinting: Some(me.phys.controls.sprint),
                motion_len_sq: motion.x * motion.x + motion.y * motion.y + motion.z * motion.z,
                last_coal_burn_ms: &mut last,
            };
            let rng = &mut cx.w.rng;
            for c in &events.collided {
                let props = cx.w.ba.table.get(c.block);
                if let Some(hit) =
                    on_entity_collide(&props, cx.w.ba.be_state, c, &mut entity, now, &mut || {
                        rng.next_double()
                    })
                {
                    hits.push(hit);
                }
            }
            for &(pos, id) in &events.traversed {
                let props = cx.w.ba.table.get(id);
                if let Some(hit) = on_entity_inside(&props, pos, &entity, &mut || rng.next_double())
                {
                    hits.push(hit);
                }
            }
            me.last_coal_burn_ms = last;
        }
        for hit in hits {
            if hit.stop_motion {
                cx.me.phys.motion = Vec3d::ZERO;
            }
            // `entity.Ignite()`: creatures have no fire state in this port.
            let mut src = DamageSource::new(DamageSourceKind::Block, &hit.damage_type);
            src.damage_tier = hit.tier;
            src.source_pos = Some(Vec3d::new(
                f64::from(hit.pos.0),
                f64::from(hit.pos.1),
                f64::from(hit.pos.2),
            ));
            fout.mob_damage.push((0, mob.entity_id, src, hit.amount));
        }
    }

    /// Write back position/animation state and apply queued actions.
    #[allow(clippy::too_many_arguments)]
    fn vanilla_finish(
        &self,
        mob: &Arc<Mob>,
        rt: &mut MobRuntime,
        frame: &Frame,
        fout: &mut FrameOut,
        mut w: World<'_>,
        mut astar: AStar,
        result: &mut MobStep,
        simulated: bool,
    ) {
        std::mem::swap(&mut w.astar, &mut astar);
        self.vanilla.astar.lock().expect("astar lock").push(astar);
        let out = std::mem::take(&mut w.out);
        let elapsed = w.elapsed_ms;
        drop(w);
        let Some(ai) = rt.ai.as_mut() else { return };
        tracing::trace!(
                "[ai] {} t={} pos=({:.2},{:.2},{:.2}) yaw={:.2} mot=({:.3},{:.3},{:.3}) og={} tasks={:?} emo={:?} trav={} out={:?}",
                mob.def.code,
                elapsed,
                ai.body.phys.pos.x,
                ai.body.phys.pos.y,
                ai.body.phys.pos.z,
                ai.body.phys.yaw,
                ai.body.phys.motion.x,
                ai.body.phys.motion.y,
                ai.body.phys.motion.z,
                ai.body.phys.on_ground,
                ai.tasks.active_codes(),
                ai.body.emotions.active.iter().map(|(c, _)| c.clone()).collect::<Vec<_>>(),
                ai.body.traverser.active,
                out.len()
            );
        let body = &mut ai.body;

        if simulated {
            let previous = mob.position();
            let next = Position {
                x: body.phys.pos.x,
                y: body.phys.pos.y,
                z: body.phys.pos.z,
                yaw: body.phys.yaw.rem_euclid(std::f32::consts::TAU),
                pitch: body.phys.pitch,
            };
            let m = body.phys.motion;
            mob.set_motion((m.x, m.y, m.z));
            mob.controls
                .store(body.phys.controls.to_int(), Ordering::Relaxed);
            let moved = (next.x - previous.x).abs() > 1e-5
                || (next.y - previous.y).abs() > 1e-5
                || (next.z - previous.z).abs() > 1e-5
                || (next.yaw - previous.yaw).abs() > 1e-4
                || body.teleported;
            body.teleported = false;
            if moved {
                mob.set_position(next);
                result
                    .moved
                    .push((mob.entity_id, previous, next, (m.x, m.y, m.z)));
            }
        }

        // `ServerAnimator`: one-iteration shape animations end on their own.
        body.anims.now_ms = elapsed;
        let shape = Arc::clone(&body.ty);
        body.anims
            .tick(&shape.shape_anims, (FRAME_DT * 1000.0) as i64);
        if shape.shape_anims.is_empty() {
            // No shape data for this variant: fixed fallbacks.
            if body.anims.running_seconds("hurt").is_some_and(|s| s >= 0.5) {
                body.anims.stop("hurt");
            }
            let codes: Vec<String> = body
                .anims
                .codes()
                .filter(|c| c.contains("attack"))
                .map(str::to_string)
                .collect();
            for code in codes {
                if body.anims.running_seconds(&code).is_some_and(|s| s >= 1.5) {
                    body.anims.stop(&code);
                }
            }
        }
        if body.anims.dirty {
            body.anims.dirty = false;
            let entries = body.anims.packet_entries();
            if entries != ai.last_anim {
                ai.last_anim = entries.clone();
                result.animations.push(super::MobAnimation {
                    entity_id: mob.entity_id,
                    position: mob.position(),
                    codes: entries,
                });
            }
        }
        if body.watched_dirty {
            body.watched_dirty = false;
            rt.behavior.saturation = body.saturation;
            if body.last_meal_total_hours > -9999.0 {
                rt.behavior.last_meal_hours = Some(body.last_meal_total_hours);
            }
            rt.behavior_dirty = true;
        }
        rt.behavior.stress_level = body.stress_level;
        let hand = body.left_hand;
        let saved_hand = rt
            .behavior
            .left_hand
            .as_ref()
            .map(|s| (s.item_class, s.item_id, s.stack_size));
        if hand != saved_hand {
            match hand {
                None => rt.behavior.left_hand = None,
                Some((_, _, size)) => {
                    if let Some(s) = rt.behavior.left_hand.as_mut() {
                        s.stack_size = size;
                    }
                }
            }
            rt.behavior_dirty = true;
        }
        if body.saturation != rt.behavior.saturation {
            rt.behavior.saturation = body.saturation;
        }

        for (from, action) in out {
            match action {
                AiAction::Damage {
                    target,
                    source,
                    damage,
                } => {
                    if let Some(p) = frame.players.iter().find(|p| p.entity_id == target) {
                        result.attacks.push(super::MobAttack {
                            mob_code: mob.def.code.clone(),
                            target_client_id: p.client_id,
                            damage,
                            source_pos: source.source_pos.map(|p| Position {
                                x: p.x,
                                y: p.y,
                                z: p.z,
                                yaw: 0.0,
                                pitch: 0.0,
                            }),
                            knockback_strength: source.knockback_strength,
                            ignore_inv_frames: source.ignore_inv_frames,
                        });
                    } else {
                        fout.mob_damage.push((from, target, source, damage));
                    }
                }
                AiAction::NotifySeekEntity { target, seek } => fout.notify.push((target, seek)),
                AiAction::TriggerEmotion {
                    target,
                    state,
                    source,
                } => fout.emotions.push((target, state, source)),
                AiAction::Sound {
                    path, pos, range, ..
                } => {
                    let p = Position {
                        x: pos.x,
                        y: pos.y,
                        z: pos.z,
                        yaw: 0.0,
                        pitch: 0.0,
                    };
                    self.play_sound_path(&path, p, range);
                }
                AiAction::ConsumeItem { item } => result.eaten_items.push((mob.entity_id, item)),
                AiAction::ForceChase {
                    target,
                    chaser,
                    chase_time,
                } => fout.chases.push((target, chaser, chase_time)),
                AiAction::Projectile {
                    code,
                    pos,
                    velocity,
                    damage,
                    ..
                } => {
                    let speed = velocity.length();
                    // A zero-velocity spawn is `EntityThrownStone` with only a
                    // position (`eidolonslam`); gravity does the rest.
                    let dir = if speed > 0.0 {
                        velocity.normalized()
                    } else {
                        Vec3d::new(0.0, -1.0, 0.0)
                    };
                    result.projectiles.push(super::MobProjectile {
                        owner_entity_id: mob.entity_id,
                        entity_type: code,
                        position: Position {
                            x: pos.x,
                            y: pos.y,
                            z: pos.z,
                            yaw: mob.position().yaw,
                            pitch: 0.0,
                        },
                        direction: (dir.x, dir.y, dir.z),
                        damage,
                        speed,
                    });
                }
                AiAction::EatParticles { .. } => {}
                AiAction::ChangeDimension { from, dimension } => {
                    self.erel_change_dimension(mob.entity_id, from, dimension)
                }
                AiAction::ScreenShake {
                    pos,
                    strength,
                    range,
                } => self.shake_screen(pos, strength, range),
                AiAction::SpawnEntity { code, pos, yaw } => {
                    if let Some(def) = self.definition(&code) {
                        let behavior = self.initial_behavior(&def);
                        result.spawned.push((
                            code,
                            Position {
                                x: pos.x,
                                y: pos.y,
                                z: pos.z,
                                yaw,
                                pitch: 0.0,
                            },
                            behavior,
                        ));
                    }
                }
                AiAction::PlaceBlock { pos, code } => result.block_changes.push((pos, code)),
                AiAction::LayEgg {
                    nest,
                    chick_code,
                    incubation_days,
                } => {
                    let chicks: Vec<String> = chick_code.into_iter().collect();
                    let fertile = !chicks.is_empty();
                    if let Some(egg) = self.egg_stack(
                        mob,
                        None,
                        &chicks,
                        incubation_days,
                        fertile,
                        rt.behavior.generation,
                        rt.behavior.herd_id,
                    ) {
                        self.add_egg_to_nest(nest, egg, incubation_days);
                    }
                }
                AiAction::EntityPacket { packet_id, data } => {
                    let frame: Arc<[u8]> = crate::packets::frame(
                        &crate::packets::entity_packet(mob.entity_id, packet_id, data),
                        self.compress,
                    )
                    .into();
                    self.world
                        .broadcast_around(mob.position(), 96.0, frame, None);
                }
                AiAction::DropLeftHand => {
                    if let Some(stack) = rt.behavior.left_hand.take() {
                        result
                            .loot
                            .push((vs_proto::ItemStack::from(&stack), mob.position()));
                        rt.behavior_dirty = true;
                    }
                }
            }
        }
        {
            // Only this mob's eats: other mobs may be ticking concurrently.
            let mut eats = self
                .vanilla
                .pending_crop_eats
                .lock()
                .expect("crop eats lock");
            if eats.iter().any(|(eater, _)| *eater == mob.entity_id) {
                eats.retain(|e| {
                    if e.0 == mob.entity_id {
                        result.eaten.push(*e);
                        false
                    } else {
                        true
                    }
                });
            }
        }
    }

    /// Apply cross-mob effects queued during the frame.
    pub(super) fn vanilla_after_frame(&self, frame: &mut FrameOut) {
        let mobs = self.mobs.read().expect("mobs lock").clone();
        for (from, target, source, damage) in std::mem::take(&mut frame.mob_damage) {
            if let Some(m) = mobs.get(&target) {
                let attacker = if from != 0 {
                    Some(TargetRef::Mob(from))
                } else {
                    None
                };
                let source_pos = mobs.get(&from).map(|a| vec3(a.position()));
                let mut source = source;
                if source.source_pos.is_none() {
                    source.source_pos = source_pos;
                }
                self.apply_damage_vanilla(m, damage, attacker, source);
            }
        }
        for (target, seek) in std::mem::take(&mut frame.notify) {
            if let Some(m) = mobs.get(&target) {
                let mut rt = m.runtime.lock().expect("mob runtime lock");
                if let Some(ai) = rt.ai.as_mut() {
                    ai.pending_notify.push(seek);
                }
            }
        }
        for (target, chaser, time) in std::mem::take(&mut frame.chases) {
            if let Some(m) = mobs.get(&target) {
                let mut rt = m.runtime.lock().expect("mob runtime lock");
                if let Some(ai) = rt.ai.as_mut() {
                    ai.pending_chase = Some((chaser, time));
                }
            }
        }
        for (target, state, source) in std::mem::take(&mut frame.emotions) {
            if let Some(m) = mobs.get(&target) {
                let mut rt = m.runtime.lock().expect("mob runtime lock");
                if let Some(ai) = rt.ai.as_mut() {
                    ai.pending_emotions.push((state, source));
                }
            }
        }
    }
}

/// Adds the elapsed spawner time to the stats when dropped.
struct SpawnTimer<'a>(&'a MobManager, std::time::Instant);

impl Drop for SpawnTimer<'_> {
    fn drop(&mut self) {
        self.0.vanilla.timing.lock().expect("ai timing lock").1 +=
            self.1.elapsed().as_micros() as u64;
    }
}

fn scopeguard_spawn(mgr: &MobManager, started: std::time::Instant) -> SpawnTimer<'_> {
    SpawnTimer(mgr, started)
}

fn aggressive_target(ai: &VanillaAi, index: usize) -> Option<i64> {
    let t = ai.tasks.tasks.get(index)?;
    t.aggressive_target()
}

/// Placeholder for tasks without a port (never executes).
struct NoopTask {
    base: crate::ai::task::TaskBase,
}

impl NoopTask {
    fn new(code: &str, cx: &mut Cx<'_, '_>) -> Self {
        let v = serde_json::json!({ "priority": -1.0 });
        Self {
            base: crate::ai::task::TaskBase::new(
                code,
                &crate::ai::task::Cfg(&v),
                &cx.me.ty,
                &mut cx.w.rng,
                0,
                0.0,
            ),
        }
    }
}

impl crate::ai::task::AiTask for NoopTask {
    fn base(&self) -> &crate::ai::task::TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut crate::ai::task::TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, _cx: &mut Cx<'_, '_>) -> bool {
        false
    }
}

/// `INpcCommand.Start()`.
fn npc_start(
    me: &mut Body,
    w: &mut World<'_>,
    npc: &mut crate::npc::NpcRuntime,
    cmd: &crate::npc::NpcCommand,
) {
    use crate::npc::NpcCommand;
    match cmd {
        NpcCommand::Tp { x, y, z } => {
            // `TeleportToDouble`.
            me.phys.pos = Vec3d::new(*x, *y, *z);
            me.teleported = true;
        }
        NpcCommand::Lookat { yaw } => me.phys.yaw = *yaw,
        NpcCommand::Goto {
            x,
            y,
            z,
            anim_code,
            goto_speed,
            anim_speed,
            astar,
        } => {
            let owner = crate::npc::OWNER_BASE + npc.next_owner;
            npc.next_owner = (npc.next_owner + 1) % 0x10_0000;
            npc.on_done.push((owner, anim_code.clone()));
            if npc.on_done.len() > 16 {
                npc.on_done.remove(0);
            }
            let callbacks = crate::ai::pathfind::Callbacks {
                owner,
                goal_reached: true,
                stuck: true,
                no_path: false,
            };
            let target = Vec3d::new(*x, *y, *z);
            if *astar {
                me.traverser.walk_towards(
                    &mut me.phys,
                    &mut w.rng,
                    w.elapsed_ms,
                    target,
                    *goto_speed,
                    0.2,
                    callbacks,
                );
            } else if let Some(line) = npc.line.as_mut() {
                // `NavigateTo`: target distance 0.12.
                line.walk_towards(
                    &mut me.phys,
                    &mut w.rng,
                    target,
                    *goto_speed,
                    0.12,
                    callbacks,
                );
            }
            // Vanilla compares the animation speed against 0.02 here.
            if *anim_speed != 0.02 {
                me.anims.start(&AnimMeta::new(anim_code, *anim_speed));
            } else if let Some(meta) = me.ty.animation(anim_code).cloned() {
                me.anims.start(&meta);
            } else {
                me.anims.start(&AnimMeta::new(anim_code, *anim_speed));
            }
            me.phys.controls.sprint = anim_code == "run" || anim_code == "sprint";
        }
        NpcCommand::Anim {
            anim_code,
            anim_speed,
        } => {
            let meta = me.ty.animation(anim_code).cloned();
            match meta {
                Some(meta) if *anim_speed == 1.0 => {
                    me.anims.start(&meta);
                }
                _ => {
                    me.anims.start(&AnimMeta::new(anim_code, *anim_speed));
                }
            }
        }
    }
}

/// `INpcCommand.Stop()`.
fn npc_stop(me: &mut Body, npc: &mut crate::npc::NpcRuntime, cmd: &crate::npc::NpcCommand) {
    use crate::npc::NpcCommand;
    match cmd {
        NpcCommand::Goto { anim_code, .. } => {
            if let Some(line) = npc.line.as_mut() {
                line.stop(&mut me.phys);
            }
            me.traverser.stop(&mut me.phys);
            me.anims.stop(anim_code);
            me.phys.controls.sprint = false;
        }
        NpcCommand::Anim { anim_code, .. } => {
            let code = me
                .ty
                .animation(anim_code)
                .map(|m| m.code.clone())
                .unwrap_or_else(|| anim_code.clone());
            me.anims.stop(&code);
        }
        NpcCommand::Tp { .. } | NpcCommand::Lookat { .. } => {}
    }
}

/// `INpcCommand.IsFinished()`.
fn npc_is_finished(me: &Body, npc: &crate::npc::NpcRuntime, cmd: &crate::npc::NpcCommand) -> bool {
    use crate::npc::NpcCommand;
    match cmd {
        NpcCommand::Tp { .. } | NpcCommand::Lookat { .. } => true,
        // Only the straight line traverser is checked, so an A* goto
        // finishes on the next tick (vanilla behavior).
        NpcCommand::Goto { .. } => !npc.line.as_ref().is_some_and(|l| l.active),
        NpcCommand::Anim { anim_code, .. } => {
            if me.anims.has_key(anim_code) {
                return false;
            }
            match me.ty.animation(anim_code) {
                Some(meta) => !me.anims.has_key(&meta.animation),
                None => true,
            }
        }
    }
}

fn npc_apply_effects(me: &mut Body, w: &mut World<'_>, npc: &mut crate::npc::NpcRuntime) {
    for effect in std::mem::take(&mut npc.effects) {
        match effect {
            crate::npc::NpcEffect::Start(cmd) => npc_start(me, w, npc, &cmd),
            crate::npc::NpcEffect::Stop(cmd) => npc_stop(me, npc, &cmd),
        }
    }
}

/// `EntityAnimalBot.OnGameTick` after `base.OnGameTick`, plus the
/// `EntityPlayerBot` idle stop and `HandleHandAnimations`.
fn npc_tick(
    cx: &mut Cx<'_, '_>,
    npc: &mut crate::npc::NpcRuntime,
    saved: &mut crate::npc::NpcSaved,
    player_bot: Option<(Option<String>, Option<String>)>,
) {
    let me = &mut *cx.me;
    let w = &mut *cx.w;
    if npc.line.is_none() {
        npc.line = Some(StraightLineTraverser::new(
            me.ty.min_turn_angle_per_sec,
            me.ty.max_turn_angle_per_sec,
        ));
    }
    // Commands started/stopped by `/npc` since the last tick.
    npc_apply_effects(me, w, npc);

    // `linepathTraverser.OnGameTick` (the waypoint traverser already ticked).
    {
        let ent = TraverserEntity {
            cfg: &me.cfg,
            fall_damage: me.ty.fall_damage,
            fall_damage_multiplier: me.ty.fall_damage_multiplier,
            reckless: me.ty.reckless,
            rotate_model_on_climb: me.ty.rotate_model_on_climb,
            alive: me.phys.alive,
        };
        if let Some(line) = npc.line.as_mut() {
            line.on_game_tick(&mut me.phys, &ent, w.ba, FRAME_DT);
        }
    }
    let mut done = npc
        .line
        .as_mut()
        .map(|l| std::mem::take(&mut l.events))
        .unwrap_or_default();
    me.traverser.events.retain(|(owner, ev)| {
        if *owner >= crate::npc::OWNER_BASE {
            done.push((*owner, *ev));
            false
        } else {
            true
        }
    });
    for (owner, _) in done {
        // `NpcGotoCommand.OnDone`.
        if let Some(i) = npc.on_done.iter().position(|(o, _)| *o == owner) {
            let (_, code) = npc.on_done.remove(i);
            me.anims.stop(&code);
            me.phys.controls.sprint = false;
        }
    }

    if npc.active {
        let finished = npc
            .executing
            .front()
            .map(|cmd| npc_is_finished(me, npc, cmd));
        match finished {
            Some(true) => {
                saved.current_command.clear();
                npc.executing.pop_front();
                if let Some(next) = npc.executing.front().cloned() {
                    npc_start(me, w, npc, &next);
                } else if saved.loop_commands {
                    crate::npc::start_execute(saved, npc, true);
                } else {
                    npc.active = false;
                }
            }
            Some(false) => {}
            None => {
                if saved.loop_commands {
                    crate::npc::start_execute(saved, npc, true);
                } else {
                    npc.active = false;
                }
            }
        }
        npc_apply_effects(me, w, npc);
    }

    let Some((right_idle, left_idle)) = player_bot else {
        return;
    };
    if !saved.current_command.is_empty() {
        for code in ["idle", "idle1"] {
            if me.anims.has_key(code) {
                me.anims.stop(code);
            }
        }
    }
    // `HandleHandAnimations` without any hand controls: only the held idle
    // animations can change.
    for (now, last) in [
        (right_idle, &mut npc.last_right_idle),
        (left_idle, &mut npc.last_left_idle),
    ] {
        let was = last.as_deref().is_some_and(|l| me.anims.is_active(l));
        if now.is_some() != was || (last.is_some() && now != *last) {
            if let Some(previous) = last.take() {
                me.anims.stop(&previous);
            }
            if let Some(code) = now {
                if let Some(meta) = me.ty.animation(&code).cloned() {
                    me.anims.start(&meta);
                }
                *last = Some(code);
            }
        }
    }
}

#[cfg(test)]
mod tick_worker_tests {
    #[test]
    fn tick_workers_scale_with_cpus() {
        let got = [1, 2, 4, 6, 8, 10, 16, 64].map(super::default_tick_workers);
        assert_eq!(got, [1, 2, 4, 4, 6, 8, 14, 16]);
    }
}
