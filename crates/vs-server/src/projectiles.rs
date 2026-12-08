//! Server-authoritative projectiles, ported from vanilla:
//!
//! - `EntityProjectile` (arrows, spears): sticks into blocks and stays there
//!   as a collectible entity;
//! - `EntityThrownStone` (sling and creature-thrown stones): bounces and
//!   breaks on walls;
//! - `EntityThrownItem` (`CollectibleBehaviorThrowable`, e.g. hand-thrown
//!   stones): bounces, may break on walls and entity hits.
//!
//! Flight is `EntityBehaviorPassivePhysics` stepped at the vanilla server
//! physics rate (`PhysicsManager.tickInterval` = 1/30 s, ten substeps while
//! faster than 0.1 blocks/frame) with `CollisionTester.ApplyTerrainCollision`,
//! per-type air drag and gravity factors. Motion uses vanilla units: blocks
//! per 1/60 s frame, exactly what the client reads from `EntityPos.Motion`.
//!
//! Networking follows `PhysicsManager.SendPrioritySpawn`: the spawn packet,
//! then two 1/15 s first physics ticks and an `EntityPosition` with tick 1;
//! afterwards one position per physics tick in which the entity moved, with
//! a per-entity tick counter (`Attributes.GetIntAndIncrement("tick")`). The
//! client's `EntityBehaviorInterpolatePosition` derives its playback interval
//! from that per-entity tick difference.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::ai::blocks::{BlockAccess, BlockTable, Layer, NoBlockEntityState};
use crate::ai::geom::{Cuboidd, Cuboidf, Vec3d};
use crate::ai::physics::{CollisionTester, AIR_DRAG_ALWAYS, GRAVITY_PER_SECOND, WATER_DRAG};
use crate::ai::Rng;
use crate::collision::{self, Collision};
use crate::mobs::MobManager;
use crate::packets;
use crate::persistence::{SavedProjectile, SavedStack};
use crate::survival::PhysicalDamage;
use crate::treeattr::{self, Attr, Tree};
use crate::world::{Position, World};

const SIMULATION_RANGE: i32 = 128;
/// `PhysicsManager.tickInterval`.
pub const PHYSICS_DT: f32 = 1.0 / 30.0;
/// `PhysicsManager.SendPrioritySpawn` → `DoFirstPhysicsTick(entity, 1/15)`.
const FIRST_TICK_DT: f32 = 1.0 / 15.0;
/// `EntityProjectileBase` defaults.
const MAX_STUCK_SPEED: f64 = 0.2;
const MIN_ATTACK_SPEED: f64 = 0.01;
const SELF_HIT_DELAY_MS: f64 = 500.0;
const COLLECT_DELAY_MS: f64 = 1000.0;
const COLLISION_CHECK_RADIUS: f64 = 5.0;
/// `EntityBehaviorCollectEntities`: `GetEntitiesAround(center, 1.5, 1.5)`.
const COLLECT_RANGE: f64 = 1.5;
/// `entities/humanoid/player.json` hitbox and eye height.
const PLAYER_BOX: (f32, f32) = (0.6, 1.85);
pub const PLAYER_EYE_HEIGHT: f64 = 1.7;
/// `EntityType` box sizes are serialized as `size * 10_240_000`.
const BOX_SCALE: f64 = 10_240_000.0;
const POSITION_SCALE: f64 = 16_384.0;
const ANGLE_SCALE: f32 = 1024.0;
/// `EnumDespawnReason`.
pub const DESPAWN_DEATH: i32 = 0;
pub const DESPAWN_PICKED_UP: i32 = 3;
pub const DESPAWN_EXPIRE: i32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// `EntityProjectile`.
    Projectile,
    /// `EntityThrownStone`.
    ThrownStone,
    /// `EntityThrownItem`.
    ThrownItem,
}

impl Kind {
    fn from_class(class: &str) -> Self {
        match class {
            "EntityThrownStone" | "EntityThrownSnowball" | "EntityThrownBeenade" => {
                Kind::ThrownStone
            }
            "EntityThrownItem" => Kind::ThrownItem,
            _ => Kind::Projectile,
        }
    }

    fn class_name(self) -> &'static str {
        match self {
            Kind::Projectile => "EntityProjectile",
            Kind::ThrownStone => "EntityThrownStone",
            Kind::ThrownItem => "EntityThrownItem",
        }
    }
}

/// `EntityBehaviorPassivePhysics.SetProperties` plus the entity boxes.
#[derive(Clone, Copy, Debug)]
struct PhysicsParams {
    air_drag: f64,
    water_drag: f64,
    ground_drag: f64,
    gravity_per_second: f64,
    /// `EntityBehaviorPassivePhysics.BoyancyMul`.
    boyancy_mul: f64,
    collision_box: Cuboidf,
    selection_box: Cuboidf,
    /// `despawn` behavior `minSeconds`.
    despawn_seconds: f64,
}

impl PhysicsParams {
    fn new(assets: Option<&AssetRegistry>, entity_type: &str, kind: Kind) -> Self {
        let entity = assets.and_then(|assets| assets.entity_by_code(entity_type));
        let physics = entity.and_then(|entity| {
            entity.behaviors.iter().find_map(|behavior| {
                let json: serde_json::Value =
                    serde_json::from_str(behavior.attributes.as_deref()?).ok()?;
                (json.get("code")?.as_str()? == "passivephysics").then_some(json)
            })
        });
        let factor = |key: &str| {
            physics
                .as_ref()
                .and_then(|json| json.get(key))
                .and_then(serde_json::Value::as_f64)
        };
        let air_drag_factor = factor("airDragFactor")
            .or_else(|| factor("airDragFallingFactor"))
            .unwrap_or(1.0);
        let size = |length: Option<i32>, height: Option<i32>, default: f32| {
            let length = length.map_or(default, |v| (v as f64 / BOX_SCALE) as f32);
            let height = height.map_or(default, |v| (v as f64 / BOX_SCALE) as f32);
            Cuboidf::entity_box(length, height)
        };
        let collision_box = size(
            entity.and_then(|e| e.collision_box_length),
            entity.and_then(|e| e.collision_box_height),
            0.125,
        );
        let selection_box = entity
            .and_then(|e| e.selection_box_length.zip(e.selection_box_height))
            .map(|(l, h)| Cuboidf::entity_box(l as f32 / 1024.0, h as f32 / 1024.0))
            .unwrap_or(collision_box);
        Self {
            water_drag: 1.0 - (1.0 - WATER_DRAG as f64) * factor("waterDragFactor").unwrap_or(1.0),
            air_drag: 1.0 - (1.0 - AIR_DRAG_ALWAYS as f64) * air_drag_factor,
            ground_drag: 0.3 * factor("groundDragFactor").unwrap_or(1.0),
            gravity_per_second: GRAVITY_PER_SECOND * factor("gravityFactor").unwrap_or(1.0),
            boyancy_mul: factor("boyancyMul").unwrap_or(1.0),
            collision_box,
            selection_box,
            despawn_seconds: match kind {
                Kind::Projectile => 600.0,
                Kind::ThrownStone | Kind::ThrownItem => {
                    if entity_type.starts_with("thrownsnowball") {
                        100.0
                    } else {
                        300.0
                    }
                }
            },
        }
    }
}

/// Everything a caller needs to launch one projectile. `motion` is in
/// vanilla units (blocks per 1/60 s).
#[derive(Clone, Debug)]
pub struct ProjectileSpawn {
    pub owner_client_id: i32,
    pub owner_entity_id: i64,
    pub entity_type: String,
    pub stack: proto::ItemStack,
    pub position: Position,
    pub motion: (f64, f64, f64),
    pub damage: f32,
    pub damage_tier: i32,
    /// `IProjectile.DropOnImpactChance`.
    pub drop_on_impact_chance: f32,
    /// `IProjectile.DamageStackOnImpact`.
    pub damage_stack_on_impact: bool,
    /// `IProjectile.Collectible`.
    pub collectible: bool,
    /// `IProjectile.Weight` (knockback only).
    pub weight: f32,
    /// `IProjectile.IgnoreInvFrames`.
    pub ignore_inv_frames: bool,
}

impl ProjectileSpawn {
    fn motion_length(&self) -> f64 {
        let (x, y, z) = self.motion;
        (x * x + y * y + z * z).sqrt()
    }

    pub fn new(
        owner_client_id: i32,
        owner_entity_id: i64,
        entity_type: &str,
        stack: proto::ItemStack,
        position: Position,
        motion: (f64, f64, f64),
        damage: f32,
    ) -> Self {
        Self {
            owner_client_id,
            owner_entity_id,
            entity_type: entity_type.to_string(),
            stack,
            position,
            motion,
            damage,
            damage_tier: 0,
            drop_on_impact_chance: 0.0,
            damage_stack_on_impact: false,
            collectible: true,
            weight: 0.1,
            ignore_inv_frames: false,
        }
    }
}

/// `EntityProjectileBase.GetProjectileDirection` + `SpawnProjectile`:
/// returns the launch position and motion for a projectile thrown by a
/// player standing at `pos` (feet position, yaw/pitch of the view).
///
/// Aim dispersion (`aimingRandPitch/Yaw`) is taken as zero: the server does
/// not simulate `EntityBehaviorAimingAccuracy`.
pub fn launch_from_player(
    pos: Position,
    eye_height: f64,
    speed: f64,
    aim: crate::aiming::AimOffset,
    vertical_offset: f64,
    horizontal_offset: f64,
    forward_offset: f64,
    parallax_distance: f64,
) -> (Position, (f64, f64, f64)) {
    let yaw = pos.yaw as f64;
    let pitch = pos.pitch as f64;
    let yaw_f = pos.yaw;
    // `EntityPos.BehindCopy` uses float trigonometry.
    let behind_x = pos.x + yaw_f.sin() as f64 * forward_offset;
    let behind_z = pos.z + yaw_f.cos() as f64 * forward_offset;
    let offset = (
        -(yaw_f.cos() as f64) * horizontal_offset,
        vertical_offset,
        yaw_f.sin() as f64 * horizontal_offset,
    );
    let start = (
        behind_x + offset.0,
        pos.y + eye_height + offset.1,
        behind_z + offset.2,
    );
    // `aimingRandYaw * dispersion`, then `ParallaxCorrection` of that yaw.
    let mut rand_yaw = aim.yaw;
    if horizontal_offset != 0.0 && parallax_distance != 0.0 {
        rand_yaw = parallax_correction(rand_yaw, parallax_distance, horizontal_offset);
    }
    let direction = ahead_direction(pitch + aim.pitch, yaw + rand_yaw);
    (
        Position {
            x: start.0,
            y: start.1,
            z: start.2,
            yaw: pos.yaw,
            pitch: pos.pitch,
        },
        (
            direction.0 * speed,
            direction.1 * speed,
            direction.2 * speed,
        ),
    )
}

/// `ItemBow.OnHeldInteractStop`: `BehindCopy(0.21) + LocalEyePos`, velocity
/// `(AheadCopy(1, pitch + rndpitch, yaw + rndyaw) - pos) * bowDrawingStrength`.
pub fn launch_arrow_from_player(
    pos: Position,
    eye_height: f64,
    draw_strength: f64,
    aim: crate::aiming::AimOffset,
) -> (Position, (f64, f64, f64)) {
    let direction = ahead_direction(pos.pitch as f64 + aim.pitch, pos.yaw as f64 + aim.yaw);
    (
        Position {
            x: pos.x + pos.yaw.sin() as f64 * 0.21,
            y: pos.y + eye_height,
            z: pos.z + pos.yaw.cos() as f64 * 0.21,
            yaw: pos.yaw,
            pitch: pos.pitch,
        },
        (
            direction.0 * draw_strength,
            direction.1 * draw_strength,
            direction.2 * draw_strength,
        ),
    )
}

/// `FastVec3d.AheadCopy(1, pitch, yaw) - pos`, normalized.
fn ahead_direction(pitch: f64, yaw: f64) -> (f64, f64, f64) {
    let (x, y, z) = (
        -pitch.cos() * yaw.sin(),
        pitch.sin(),
        -pitch.cos() * yaw.cos(),
    );
    let len = (x * x + y * y + z * z).sqrt().max(f64::EPSILON);
    (x / len, y / len, z / len)
}

/// `EntityProjectileBase.ParallaxCorrection`.
fn parallax_correction(yaw: f64, distance: f64, offset: f64) -> f64 {
    let target = (yaw.cos() * distance, yaw.sin() * distance);
    let start = (yaw.sin() * offset, -yaw.cos() * offset);
    let corrected = (target.0 - start.0, target.1 - start.1);
    corrected.1.atan2(corrected.0)
}

/// Mutable simulation state (`Entity` + `EntityPos` + projectile fields).
#[derive(Clone, Debug)]
struct Body {
    pos: Vec3d,
    yaw: f32,
    pitch: f32,
    roll: f32,
    motion: Vec3d,
    stack: proto::ItemStack,
    on_ground: bool,
    collided_horizontally: bool,
    collided_vertically: bool,
    feet_in_liquid: bool,
    swimming: bool,
    /// `Stuck` / `stuck` field.
    stuck: bool,
    /// `WatchedAttributes["stuck"]` (EntityProjectile only).
    stuck_attr: bool,
    before_collided: bool,
    motion_before_collide: Vec3d,
    /// `World.ElapsedMilliseconds - msLaunch`.
    age_ms: f64,
    /// `msCollide - msLaunch`.
    ms_collide: f64,
    entities_hit: Vec<i64>,
    collided_accum: f32,
    x_dir: f32,
    z_dir: f32,
    alive: bool,
    death_reason: i32,
    /// `Attributes["tick"]`.
    tick: i32,
    sent: Option<(Vec3d, Vec3d, f32, f32, f32)>,
    attributes_dirty: bool,
    claimed: bool,
}

impl Body {
    fn collided(&self) -> bool {
        self.collided_horizontally || self.collided_vertically
    }

    fn position(&self) -> Position {
        Position {
            x: self.pos.x,
            y: self.pos.y,
            z: self.pos.z,
            yaw: self.yaw,
            pitch: self.pitch,
        }
    }

    fn die(&mut self) {
        if self.alive {
            self.alive = false;
            self.death_reason = DESPAWN_DEATH;
        }
    }
}

pub struct Projectile {
    pub entity_id: i64,
    pub owner_client_id: i32,
    pub damage: f32,
    entity_type: String,
    kind: Kind,
    owner_entity_id: i64,
    damage_type: PhysicalDamage,
    damage_tier: i32,
    drop_on_impact_chance: f32,
    damage_stack_on_impact: bool,
    collectible: bool,
    weight: f32,
    ignore_inv_frames: bool,
    physics: PhysicsParams,
    body: Mutex<Body>,
}

/// An entity a projectile can hit (`EnumEntitySearchType.Creatures`).
#[derive(Clone, Copy, Debug)]
struct Target {
    entity_id: i64,
    /// `Some(client_id)` for players, `None` for creatures.
    client_id: Option<i32>,
    pos: Vec3d,
    collision: Cuboidd,
    selection: Cuboidd,
}

/// A damage event produced by a projectile (`DamageSource` with the
/// projectile as `SourceEntity`).
#[derive(Clone, Copy, Debug)]
struct HitEvent {
    target: Target,
    damage: f32,
    knockback: f32,
    y_dir_knockback_div: f32,
    /// Projectile position at impact (`GetSourcePosition()`).
    source: Vec3d,
}

pub struct SpawnedProjectile {
    pub entity_id: i64,
    pub position: Position,
    /// Spawn packet followed by the first `EntityPosition` (tick 1).
    pub frame: Arc<[u8]>,
}

/// A sound or particle effect produced by a projectile.
#[derive(Clone, Debug)]
pub enum ProjectileEffect {
    /// `World.PlaySoundAt(location, this, null, randomizePitch: false,
    /// range, volume)`.
    Sound {
        path: &'static str,
        position: Position,
        range: f32,
        volume: f32,
    },
    /// `World.SpawnCubeParticles(pos, ProjectileStack, radius, quantity,
    /// scale, null, velocity)` (`StackCubeParticles`).
    CubeParticles {
        position: Position,
        stack: proto::ItemStack,
        radius: f32,
        quantity: i32,
        scale: f32,
        velocity: Option<(f32, f32, f32)>,
    },
}

#[derive(Default)]
pub struct ProjectileStep {
    /// Sounds and particles, in vanilla order.
    pub effects: Vec<ProjectileEffect>,
    /// `(projectile, position, EntityPosition payload)`.
    pub positions: Vec<(i64, Position, Arc<[u8]>)>,
    /// Player hits: `(projectile, victim client, attacker client, damage
    /// type, hit)`.
    pub hits: Vec<(i64, i32, i32, PhysicalDamage, crate::mobs::EntityHit)>,
    /// Creature hits: `(projectile, mob, attacker_client, owner_entity, hit)`.
    pub mob_hits: Vec<(i64, i64, i32, i64, crate::mobs::EntityHit)>,
    /// `(projectile, position, EnumDespawnReason)`; already removed.
    pub despawned: Vec<(i64, Position, i32)>,
    /// Full entity attribute blobs after an impact (`MarkAllDirty`).
    pub attributes: Vec<(i64, Position, Vec<u8>)>,
    /// `(projectile, collector client, stack)`. Call
    /// [`ProjectileManager::finish_collect`] with the delivery result.
    pub collect: Vec<(i64, i32, proto::ItemStack)>,
}

pub struct ProjectileManager {
    world: Arc<World>,
    assets: Option<Arc<AssetRegistry>>,
    table: Arc<BlockTable>,
    next_id: AtomicI64,
    projectiles: RwLock<HashMap<i64, Arc<Projectile>>>,
    rng: Mutex<Rng>,
    /// Hits produced by the first physics ticks inside `spawn`.
    pending_hits: Mutex<Vec<(Arc<Projectile>, Vec<HitEvent>, Vec<ProjectileEffect>)>>,
    /// Server clock for the spinning thrown-stone rotation.
    clock_ms: AtomicI64,
    ticks: AtomicI64,
    compress: bool,
    flat: bool,
    replay: bool,
    ground_y: i32,
}

struct Env<'a> {
    ba: BlockAccess<'a>,
    tester: CollisionTester,
    targets: Vec<Target>,
    rng: &'a mut Rng,
    hits: Vec<HitEvent>,
    effects: Vec<ProjectileEffect>,
    clock_ms: i64,
    assets: Option<&'a AssetRegistry>,
}

impl ProjectileManager {
    pub fn new(
        world: Arc<World>,
        assets: Option<Arc<AssetRegistry>>,
        compress: bool,
        flat: bool,
        replay: bool,
        ground_y: i32,
    ) -> Self {
        let table = BlockTable::shared(assets.as_deref());
        Self {
            world,
            assets,
            table,
            next_id: AtomicI64::new(2_000_000_000),
            projectiles: RwLock::new(HashMap::new()),
            rng: Mutex::new(Rng::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(7, |d| d.as_nanos() as u64),
            )),
            pending_hits: Mutex::new(Vec::new()),
            clock_ms: AtomicI64::new(0),
            ticks: AtomicI64::new(0),
            compress,
            flat,
            replay,
            ground_y,
        }
    }

    fn map_height(&self) -> i32 {
        self.world
            .official()
            .map(|o| o.info().map_size_y)
            .unwrap_or(256)
    }

    fn make_projectile(&self, entity_id: i64, spawn: &ProjectileSpawn) -> Projectile {
        let class = self
            .assets
            .as_ref()
            .and_then(|assets| assets.entity_by_code(&spawn.entity_type))
            .and_then(|entity| entity.class.clone())
            .unwrap_or_else(|| guess_class(&spawn.entity_type).to_string());
        let kind = Kind::from_class(&class);
        let physics = PhysicsParams::new(self.assets.as_deref(), &spawn.entity_type, kind);
        let motion = Vec3d::new(spawn.motion.0, spawn.motion.1, spawn.motion.2);
        let mut body = Body {
            pos: Vec3d::new(spawn.position.x, spawn.position.y, spawn.position.z),
            yaw: spawn.position.yaw,
            pitch: 0.0,
            roll: 0.0,
            motion,
            stack: spawn.stack.clone(),
            on_ground: false,
            collided_horizontally: false,
            collided_vertically: false,
            feet_in_liquid: false,
            swimming: false,
            stuck: false,
            stuck_attr: false,
            before_collided: false,
            motion_before_collide: Vec3d::ZERO,
            age_ms: 0.0,
            ms_collide: f64::NEG_INFINITY,
            entities_hit: Vec::new(),
            collided_accum: 0.0,
            x_dir: 0.0,
            z_dir: 0.0,
            alive: true,
            death_reason: DESPAWN_DEATH,
            tick: 1,
            sent: None,
            attributes_dirty: false,
            claimed: false,
        };
        if kind == Kind::Projectile {
            // `EntityProjectile.PreInitialize` → `SetInitialRotation`.
            set_rotation_from_motion(&mut body, false);
        }
        Projectile {
            entity_id,
            owner_client_id: spawn.owner_client_id,
            damage: spawn.damage,
            entity_type: spawn.entity_type.clone(),
            kind,
            owner_entity_id: spawn.owner_entity_id,
            damage_type: projectile_damage_type(&spawn.entity_type),
            damage_tier: spawn.damage_tier,
            drop_on_impact_chance: spawn.drop_on_impact_chance,
            damage_stack_on_impact: spawn.damage_stack_on_impact,
            collectible: spawn.collectible,
            weight: spawn.weight,
            // `EntityThrownStone.IgnoreInvFrames = true`; nothing that spawns
            // one overrides it.
            ignore_inv_frames: spawn.ignore_inv_frames || kind == Kind::ThrownStone,
            physics,
            body: Mutex::new(body),
        }
    }

    fn collision(&self) -> Collision<'_> {
        Collision::from_parts(
            &self.world,
            self.assets.as_deref(),
            self.flat,
            self.replay,
            self.ground_y,
            collision::surface_block(self.assets.as_deref()),
        )
    }

    /// `World.SpawnPriorityEntity`. The returned frame carries the spawn
    /// packet and the first position update; projectile hits during the two
    /// first physics ticks are applied on the next [`step`](Self::step).
    /// `mobs` must be given in-game: the first ticks already cover several
    /// blocks, so creatures close to the thrower are only hit here.
    pub fn spawn(&self, spawn: ProjectileSpawn, mobs: Option<&MobManager>) -> SpawnedProjectile {
        let entity_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let projectile = self.make_projectile(entity_id, &spawn);
        let (data, start) = {
            let body = projectile.body.lock().expect("projectile body lock");
            (build_projectile_data(&projectile, &body), body.position())
        };
        let mut frame = packets::frame(
            &packets::entity_spawn(vec![proto::Entity {
                entity_type: Some(spawn.entity_type.clone()),
                entity_id: Some(entity_id),
                simulation_range: Some(SIMULATION_RANGE),
                data: Some(data),
            }]),
            self.compress,
        );
        // `DoFirstPhysicsTick(entity, 1/15)`: two physics ticks, then the
        // `EntityPosition` packet with tick 1; `Attributes["tick"] = 2`.
        let collision = self.collision();
        let mut rng = self.rng.lock().expect("projectile rng lock");
        let mut env = Env {
            ba: BlockAccess::new(
                &collision,
                &self.table,
                &NoBlockEntityState,
                self.map_height(),
            ),
            tester: CollisionTester::default(),
            // Two 1/15 s ticks move `motion * 8` blocks.
            targets: self.gather_targets(
                start,
                COLLISION_CHECK_RADIUS + 1.0 + spawn.motion_length() * 8.0,
                mobs,
            ),
            rng: &mut rng,
            hits: Vec::new(),
            effects: Vec::new(),
            clock_ms: self.clock_ms.load(Ordering::Relaxed),
            assets: self.assets.as_deref(),
        };
        let position = {
            let mut body = projectile.body.lock().expect("projectile body lock");
            if !self.replay {
                physics_tick(&projectile, &mut body, &mut env, FIRST_TICK_DT);
                physics_tick(&projectile, &mut body, &mut env, FIRST_TICK_DT);
            }
            let payload = position_payload(entity_id, &body, 1);
            body.tick = 2;
            body.sent = Some(sent_state(&body));
            frame.extend_from_slice(&packets::entity_position_payload_frame(&payload));
            body.position()
        };
        let pending = std::mem::take(&mut env.hits);
        let effects = std::mem::take(&mut env.effects);
        drop(env);
        drop(rng);
        let projectile = Arc::new(projectile);
        if !pending.is_empty() || !effects.is_empty() {
            // Keep the hits for the next step so damage goes through the
            // normal application path.
            self.pending_hits.lock().expect("pending hits lock").push((
                Arc::clone(&projectile),
                pending,
                effects,
            ));
        }
        self.projectiles
            .write()
            .expect("projectiles lock")
            .insert(entity_id, projectile);
        SpawnedProjectile {
            entity_id,
            position,
            frame: frame.into(),
        }
    }
}

impl ProjectileManager {
    /// Players and creatures around `center` that a projectile could hit.
    fn gather_targets(
        &self,
        center: Position,
        radius: f64,
        mobs: Option<&MobManager>,
    ) -> Vec<Target> {
        let mut targets = Vec::new();
        let radius_sq = radius * radius;
        let player_box = Cuboidf::entity_box(PLAYER_BOX.0, PLAYER_BOX.1);
        for player in self.world.players() {
            if !player.is_ready()
                || !player.alive.load(Ordering::Acquire)
                || player.game_mode() == 3
            {
                continue;
            }
            let p = player.position();
            let dx = p.x - center.x;
            let dy = p.y - center.y;
            let dz = p.z - center.z;
            if dx * dx + dy * dy + dz * dz > radius_sq {
                continue;
            }
            let pos = Vec3d::new(p.x, p.y, p.z);
            targets.push(Target {
                entity_id: player.entity_id,
                client_id: Some(player.client_id),
                pos,
                collision: player_box.offset_copy_double(p.x, p.y, p.z),
                selection: player_box.offset_copy_double(p.x, p.y, p.z),
            });
        }
        if let Some(mobs) = mobs {
            for (entity_id, p, length, height) in
                mobs.projectile_targets((center.x, center.y, center.z), radius)
            {
                let rel = Cuboidf::entity_box(length as f32, height as f32);
                targets.push(Target {
                    entity_id,
                    client_id: None,
                    pos: Vec3d::new(p.x, p.y, p.z),
                    collision: rel.offset_copy_double(p.x, p.y, p.z),
                    selection: rel.offset_copy_double(p.x, p.y, p.z),
                });
            }
        }
        targets
    }

    /// One server physics frame (1/30 s) for every projectile.
    pub fn step(&self, mobs: Option<&MobManager>) -> ProjectileStep {
        let mut result = ProjectileStep::default();
        let tick_number = self.ticks.fetch_add(1, Ordering::Relaxed);
        let clock_ms = self
            .clock_ms
            .fetch_add((PHYSICS_DT * 1000.0) as i64, Ordering::Relaxed);
        let collision = self.collision();
        let ba = BlockAccess::new(
            &collision,
            &self.table,
            &NoBlockEntityState,
            self.map_height(),
        );
        let mut rng = self.rng.lock().expect("projectile rng lock");
        let mut env = Env {
            ba,
            tester: CollisionTester::default(),
            targets: Vec::new(),
            rng: &mut rng,
            hits: Vec::new(),
            effects: Vec::new(),
            clock_ms,
            assets: self.assets.as_deref(),
        };
        let pending: Vec<(Arc<Projectile>, Vec<HitEvent>, Vec<ProjectileEffect>)> =
            std::mem::take(&mut *self.pending_hits.lock().expect("pending hits lock"));
        for (projectile, hits, mut effects) in pending {
            result.effects.append(&mut effects);
            let position = projectile
                .body
                .lock()
                .expect("projectile body lock")
                .position();
            push_hits(&projectile, position, hits, &mut result);
        }
        let projectiles: Vec<Arc<Projectile>> = self
            .projectiles
            .read()
            .expect("projectiles lock")
            .values()
            .cloned()
            .collect();
        let players = self.world.players();
        // `PhysicsManager`: force a position update every 30 ticks.
        let force_update = tick_number % 30 == 0;
        for projectile in projectiles {
            let mut body = projectile.body.lock().expect("projectile body lock");
            if !body.alive {
                // Died during the first physics ticks inside `spawn`.
                result
                    .despawned
                    .push((projectile.entity_id, body.position(), body.death_reason));
                continue;
            }
            body.age_ms += PHYSICS_DT as f64 * 1000.0;
            let moving = body.motion.length_sq() > 0.0 || !body.stuck;
            env.targets = if moving {
                let reach = 4.0 + body.motion.length() * 2.0;
                self.gather_targets(body.position(), COLLISION_CHECK_RADIUS + reach, mobs)
            } else {
                Vec::new()
            };
            if !self.replay {
                physics_tick(&projectile, &mut body, &mut env, PHYSICS_DT);
            }
            if body.alive {
                game_tick(&projectile, &mut body, &mut env, PHYSICS_DT);
            }
            let hits = std::mem::take(&mut env.hits);
            push_hits(&projectile, body.position(), hits, &mut result);
            result.effects.append(&mut env.effects);

            if body.alive && body.age_ms / 1000.0 > projectile.physics.despawn_seconds {
                body.alive = false;
                body.death_reason = DESPAWN_EXPIRE;
            }
            if !body.alive {
                result
                    .despawned
                    .push((projectile.entity_id, body.position(), body.death_reason));
                continue;
            }
            if body.attributes_dirty {
                body.attributes_dirty = false;
                result.attributes.push((
                    projectile.entity_id,
                    body.position(),
                    build_projectile_data(&projectile, &body),
                ));
            }
            let state = sent_state(&body);
            if force_update || body.sent.is_none_or(|sent| !basically_same(sent, state)) {
                let tick = body.tick;
                body.tick += 1;
                body.sent = Some(state);
                result.positions.push((
                    projectile.entity_id,
                    body.position(),
                    position_payload(projectile.entity_id, &body, tick).into(),
                ));
            }
            if !body.claimed && can_collect(&projectile, &body) {
                if let Some(client_id) = collector(&players, body.pos) {
                    body.claimed = true;
                    result
                        .collect
                        .push((projectile.entity_id, client_id, body.stack.clone()));
                }
            }
        }
        drop(env);
        if !result.despawned.is_empty() {
            let mut map = self.projectiles.write().expect("projectiles lock");
            for (id, _, _) in &result.despawned {
                map.remove(id);
            }
        }
        result
    }

    /// Finish a collection started by [`step`](Self::step). On success the
    /// projectile is removed and its despawn position is returned.
    pub fn finish_collect(&self, entity_id: i64, delivered: bool) -> Option<Position> {
        if delivered {
            let projectile = self
                .projectiles
                .write()
                .expect("projectiles lock")
                .remove(&entity_id)?;
            let body = projectile.body.lock().expect("projectile body lock");
            return Some(body.position());
        }
        if let Some(projectile) = self
            .projectiles
            .read()
            .expect("projectiles lock")
            .get(&entity_id)
        {
            projectile
                .body
                .lock()
                .expect("projectile body lock")
                .claimed = false;
        }
        None
    }

    pub fn remove(&self, entity_id: i64) {
        self.projectiles
            .write()
            .expect("projectiles lock")
            .remove(&entity_id);
    }

    /// Live projectiles in the form needed by the vanilla save writer.
    /// Motion is in vanilla units.
    #[allow(clippy::type_complexity)]
    pub fn save_entities(
        &self,
    ) -> Vec<(
        i64,
        String,
        String,
        proto::ItemStack,
        Position,
        (f64, f64, f64),
    )> {
        self.all()
            .iter()
            .map(|projectile| {
                let body = projectile.body.lock().expect("projectile body lock");
                (
                    projectile.entity_id,
                    projectile.kind.class_name().to_string(),
                    projectile.entity_type.clone(),
                    body.stack.clone(),
                    body.position(),
                    (body.motion.x, body.motion.y, body.motion.z),
                )
            })
            .collect()
    }

    fn all(&self) -> Vec<Arc<Projectile>> {
        self.projectiles
            .read()
            .expect("projectiles lock")
            .values()
            .cloned()
            .collect()
    }

    pub fn count(&self) -> usize {
        self.projectiles.read().expect("projectiles lock").len()
    }

    pub fn snapshot(&self) -> Vec<SavedProjectile> {
        self.all()
            .iter()
            .map(|projectile| {
                let body = projectile.body.lock().expect("projectile body lock");
                SavedProjectile {
                    entity_type: projectile.entity_type.clone(),
                    stack: SavedStack::from(&body.stack),
                    position: body.position(),
                    motion: [body.motion.x, body.motion.y, body.motion.z],
                    damage: projectile.damage,
                    damage_tier: projectile.damage_tier,
                    owner_client_id: projectile.owner_client_id,
                    owner_entity_id: projectile.owner_entity_id,
                    drop_on_impact: projectile.drop_on_impact_chance > 0.0,
                    age_seconds: body.age_ms / 1000.0,
                    vanilla_motion: true,
                    stuck: body.stuck || body.stuck_attr,
                    drop_on_impact_chance: Some(projectile.drop_on_impact_chance),
                    damage_stack_on_impact: projectile.damage_stack_on_impact,
                    collectible: Some(projectile.collectible),
                    ignore_inv_frames: projectile.ignore_inv_frames,
                }
            })
            .collect()
    }

    /// Restore projectiles that were in the world when the server stopped.
    pub fn restore(&self, saved: &[SavedProjectile]) {
        let mut restored = 0usize;
        for projectile in saved {
            if !projectile.position.x.is_finite()
                || !projectile.position.y.is_finite()
                || !projectile.position.z.is_finite()
            {
                continue;
            }
            let stack: proto::ItemStack = (&projectile.stack).into();
            if stack.item_id.unwrap_or(0) <= 0 {
                continue;
            }
            // Older snapshots stored motion in blocks per second.
            let unit = if projectile.vanilla_motion {
                1.0
            } else {
                1.0 / 60.0
            };
            let finite_or_zero = |value: f64| {
                if value.is_finite() {
                    (value * unit).clamp(-10.0, 10.0)
                } else {
                    0.0
                }
            };
            let mut spawn = ProjectileSpawn::new(
                // Client and entity ids are reassigned on reconnect/restore;
                // stale ids must not grant immunity to a new entity.
                0,
                0,
                &projectile.entity_type,
                stack,
                projectile.position,
                (
                    finite_or_zero(projectile.motion[0]),
                    finite_or_zero(projectile.motion[1]),
                    finite_or_zero(projectile.motion[2]),
                ),
                projectile.damage.max(0.0),
            );
            spawn.damage_tier = projectile.damage_tier;
            spawn.drop_on_impact_chance = projectile
                .drop_on_impact_chance
                .unwrap_or(if projectile.drop_on_impact { 1.0 } else { 0.0 });
            spawn.damage_stack_on_impact = projectile.damage_stack_on_impact;
            spawn.collectible = projectile.collectible.unwrap_or(true);
            spawn.ignore_inv_frames = projectile.ignore_inv_frames;
            let entity_id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let entity = self.make_projectile(entity_id, &spawn);
            {
                let mut body = entity.body.lock().expect("projectile body lock");
                body.yaw = projectile.position.yaw;
                body.age_ms = if projectile.age_seconds.is_finite() {
                    projectile.age_seconds.max(0.0) * 1000.0
                } else {
                    0.0
                };
                if projectile.stuck {
                    body.stuck = true;
                    body.stuck_attr = entity.kind == Kind::Projectile;
                    body.motion = Vec3d::ZERO;
                }
            }
            self.projectiles
                .write()
                .expect("projectiles lock")
                .insert(entity_id, Arc::new(entity));
            restored += 1;
        }
        if restored > 0 {
            tracing::info!("restored {restored} projectile(s)");
        }
    }

    /// Spawn frames for projectiles near a joining player.
    pub fn nearby_spawn_frame(&self, position: Position, radius: f64) -> Option<Arc<[u8]>> {
        let radius_sq = radius * radius;
        let entities: Vec<proto::Entity> = self
            .all()
            .iter()
            .filter_map(|projectile| {
                let body = projectile.body.lock().expect("projectile body lock");
                let dx = body.pos.x - position.x;
                let dy = body.pos.y - position.y;
                let dz = body.pos.z - position.z;
                if dx * dx + dy * dy + dz * dz > radius_sq {
                    return None;
                }
                Some(proto::Entity {
                    entity_type: Some(projectile.entity_type.clone()),
                    entity_id: Some(projectile.entity_id),
                    simulation_range: Some(SIMULATION_RANGE),
                    data: Some(build_projectile_data(projectile, &body)),
                })
            })
            .collect();
        if entities.is_empty() {
            return None;
        }
        Some(packets::frame(&packets::entity_spawn(entities), self.compress).into())
    }

    pub fn network_snapshots(&self) -> Vec<crate::positions::EntitySnapshot> {
        self.all()
            .iter()
            .map(|projectile| {
                let body = projectile.body.lock().expect("projectile body lock");
                crate::positions::EntitySnapshot {
                    entity_id: projectile.entity_id,
                    position: Position {
                        x: body.pos.x,
                        y: body.pos.y,
                        z: body.pos.z,
                        yaw: body.yaw,
                        pitch: body.pitch,
                    },
                    range: crate::positions::TRACKING_RANGE,
                    kind: crate::positions::EntityKind::Projectile,
                    spawn_already_broadcast: true,
                }
            })
            .collect()
    }

    pub fn spawn_frame(&self, entity_id: i64) -> Option<Arc<[u8]>> {
        let projectile = self
            .projectiles
            .read()
            .expect("projectiles lock")
            .get(&entity_id)
            .cloned()?;
        let body = projectile.body.lock().expect("projectile body lock");
        let entity = proto::Entity {
            entity_type: Some(projectile.entity_type.clone()),
            entity_id: Some(projectile.entity_id),
            simulation_range: Some(SIMULATION_RANGE),
            data: Some(build_projectile_data(&projectile, &body)),
        };
        Some(packets::frame(&packets::entity_spawn(vec![entity]), self.compress).into())
    }

    pub fn ids(&self) -> Vec<i64> {
        let mut ids: Vec<_> = self
            .projectiles
            .read()
            .expect("projectiles lock")
            .keys()
            .copied()
            .collect();
        ids.sort_unstable();
        ids
    }

    pub fn position(&self, entity_id: i64) -> Option<Position> {
        let projectile = self
            .projectiles
            .read()
            .expect("projectiles lock")
            .get(&entity_id)
            .cloned()?;
        let body = projectile.body.lock().expect("projectile body lock");
        Some(body.position())
    }
}

fn guess_class(entity_type: &str) -> &'static str {
    if entity_type.starts_with("thrownstone") {
        "EntityThrownStone"
    } else if entity_type.starts_with("thrownitem") {
        "EntityThrownItem"
    } else {
        "EntityProjectile"
    }
}

fn push_hits(
    projectile: &Projectile,
    position: Position,
    hits: Vec<HitEvent>,
    result: &mut ProjectileStep,
) {
    for hit in hits {
        let source = Position {
            x: hit.source.x,
            y: hit.source.y,
            z: hit.source.z,
            yaw: position.yaw,
            pitch: position.pitch,
        };
        let entity_hit = crate::mobs::EntityHit {
            damage: hit.damage,
            damage_type: match projectile.damage_type {
                PhysicalDamage::Piercing => "PiercingAttack",
                _ => "BluntAttack",
            },
            damage_tier: projectile.damage_tier,
            source_pos: Some(source),
            knockback_strength: hit.knockback,
            y_dir_knockback_div: hit.y_dir_knockback_div,
            ignore_inv_frames: projectile.ignore_inv_frames,
            thrown_boulder: projectile.entity_type.starts_with("thrownboulder"),
        };
        match hit.target.client_id {
            Some(victim) => result.hits.push((
                projectile.entity_id,
                victim,
                projectile.owner_client_id,
                projectile.damage_type,
                entity_hit,
            )),
            None => result.mob_hits.push((
                projectile.entity_id,
                hit.target.entity_id,
                projectile.owner_client_id,
                projectile.owner_entity_id,
                entity_hit,
            )),
        }
    }
}

/// `EntityBehaviorPassivePhysics.OnPhysicsTick(dt)`.
fn physics_tick(projectile: &Projectile, body: &mut Body, env: &mut Env<'_>, dt: f32) {
    let loops = if body.motion.length() > 0.1 { 10 } else { 1 };
    let new_dt = dt / loops as f32;
    for _ in 0..loops {
        if !body.alive {
            return;
        }
        let before = (
            body.motion.y,
            body.on_ground,
            body.feet_in_liquid,
            body.collided(),
            body.swimming,
        );
        motion_and_collision(projectile, body, env, new_dt, before.1, before.2, before.4);
        apply_tests(projectile, body, env, before.0, before.2, before.3);
    }
}

fn apply_gravity(projectile: &Projectile, body: &Body) -> bool {
    match projectile.kind {
        // `EntityProjectile`/`EntityProjectileBase.ApplyGravity => !Stuck`.
        Kind::Projectile | Kind::ThrownItem => !body.stuck,
        Kind::ThrownStone => true,
    }
}

/// `EntityBehaviorPassivePhysics.MotionAndCollision`.
fn motion_and_collision(
    projectile: &Projectile,
    body: &mut Body,
    env: &mut Env<'_>,
    dt: f32,
    on_ground_before: bool,
    feet_in_liquid_before: bool,
    swimming_before: bool,
) {
    let params = &projectile.physics;
    let dt_factor = 60.0 * dt;
    let pos = body.pos;
    if on_ground_before {
        if horizontal_length(body.motion) < 1e-5 {
            body.motion.x = 0.0;
            body.motion.z = 0.0;
        } else if !feet_in_liquid_before {
            let below = env.ba.block(
                pos.x as i32,
                (pos.y - 0.05000000074505806) as i32,
                pos.z as i32,
                Layer::Solid,
            );
            let friction = 1.0 - params.ground_drag * below.drag_multiplier as f64;
            body.motion.x *= friction;
            body.motion.z *= friction;
        }
    }
    let mut inside_fluid = None;
    if feet_in_liquid_before || swimming_before {
        body.motion
            .scale(params.water_drag.powf((dt * 33.0) as f64));
        let fluid = env
            .ba
            .block(pos.x as i32, pos.y as i32, pos.z as i32, Layer::Fluid);
        // Flowing liquid (`IBlockFlowing { IsStill: false }`) pushes the
        // entity: `300 / clamp(MaterialDensity, 750, 2500) * dtFactor`.
        if feet_in_liquid_before {
            if let Some(push) = fluid.push_vector {
                let strength =
                    300.0 / ENTITY_MATERIAL_DENSITY.clamp(750.0, 2500.0) * dt_factor as f64;
                body.motion.x += push.x * strength;
                body.motion.y += push.y * strength;
                body.motion.z += push.z * strength;
            }
        }
        inside_fluid = Some(fluid);
    } else {
        body.motion
            .scale(params.air_drag.powf((dt * 33.0) as f64) as f32 as f64);
    }
    if apply_gravity(projectile, body) {
        let gravity = params.gravity_per_second / 60.0 * dt_factor as f64;
        match inside_fluid.as_ref().filter(|_| body.swimming) {
            Some(fluid) => {
                // Buoyancy: `clamp(1 - entity / fluid density, -1, 1)`.
                let boyancy = (1.0
                    - ENTITY_MATERIAL_DENSITY as f32 / fluid.material_density.max(1) as f32)
                    .clamp(-1.0, 1.0);
                let above = env.ba.block(
                    pos.x as i32,
                    (pos.y + 1.0) as i32,
                    pos.z as i32,
                    Layer::Fluid,
                );
                let submerged =
                    swim_line(params, pos, fluid.liquid_level, above.is_liquid).clamp(0.0, 1.0);
                let boyancy_strength = ((60.0 * boyancy * submerged).clamp(-0.5, 1.5) - 1.0) as f64;
                let water_drag = (10.0 * (body.motion.length() * dt_factor as f64).abs()
                    - 0.019999999552965164)
                    .clamp(1.0, 1.25);
                body.motion.y += gravity * boyancy_strength * params.boyancy_mul;
                body.motion.scale(1.0 / water_drag);
            }
            None => body.motion.y -= gravity,
        }
    }
    let next = Vec3d::new(
        body.motion.x * dt_factor as f64 + pos.x,
        body.motion.y * dt_factor as f64 + pos.y,
        body.motion.z * dt_factor as f64 + pos.z,
    );
    let collided = env.tester.apply_terrain_collision(
        &env.ba,
        &params.collision_box,
        pos,
        body.motion,
        dt_factor,
        0.0,
        0.0,
        body.collided_vertically,
    );
    body.collided_vertically = collided.collided_vertically;
    body.collided_horizontally = collided.collided_horizontally;
    let mut new_pos = collided.new_pos;
    if env.ba.is_not_traversable(next.x, pos.y, pos.z) {
        new_pos.x = pos.x;
    }
    if env.ba.is_not_traversable(pos.x, next.y, pos.z) {
        new_pos.y = pos.y;
    }
    if env.ba.is_not_traversable(pos.x, pos.y, next.z) {
        new_pos.z = pos.z;
    }
    body.pos = new_pos;
    if (next.x < new_pos.x && body.motion.x < 0.0) || (next.x > new_pos.x && body.motion.x > 0.0) {
        body.motion.x = 0.0;
    }
    if (next.y < new_pos.y && body.motion.y < 0.0) || (next.y > new_pos.y && body.motion.y > 0.0) {
        body.motion.y = 0.0;
    }
    if (next.z < new_pos.z && body.motion.z < 0.0) || (next.z > new_pos.z && body.motion.z > 0.0) {
        body.motion.z = 0.0;
    }
}

/// `EntityBehaviorPassivePhysics.ApplyTests`.
fn apply_tests(
    projectile: &Projectile,
    body: &mut Body,
    env: &mut Env<'_>,
    _motion_before_y: f64,
    feet_in_liquid_before: bool,
    collided_before: bool,
) {
    body.on_ground = body.collided_vertically && body.motion.y <= 0.0;
    let fluid = env.ba.block(
        body.pos.x as i32,
        body.pos.y as i32,
        body.pos.z as i32,
        Layer::Fluid,
    );
    body.feet_in_liquid = fluid.is_liquid;
    if body.feet_in_liquid {
        let above = env.ba.block(
            body.pos.x as i32,
            (body.pos.y + 1.0) as i32,
            body.pos.z as i32,
            Layer::Fluid,
        );
        body.swimming = swim_line(
            &projectile.physics,
            body.pos,
            fluid.liquid_level,
            above.is_liquid,
        ) > 0.0;
        if !feet_in_liquid_before {
            on_collide_with_liquid(projectile, body);
        }
    } else {
        body.swimming = false;
    }
    if !collided_before && body.collided() {
        on_collided(projectile, body, env);
    }
    // `GlobalConstants.OutsideWorld`.
    if body.pos.y < -30.0 {
        body.die();
        return;
    }
    if matches!(projectile.kind, Kind::Projectile | Kind::ThrownItem) {
        on_physics_tick_callback(projectile, body, env);
    }
}

/// `Entity.MaterialDensity` (projectiles do not override it).
const ENTITY_MATERIAL_DENSITY: f64 = 3000.0;

/// Swim-line submersion of `EntityBehaviorPassivePhysics`:
/// `(int)y + liquidLevel / 8 + (liquid above ? 1.125 : 0) - y -
/// (SelectionBox.Y2 - SwimmingOffsetY)`, where `SwimmingOffsetY =
/// SelectionBox.Y1 + SelectionBox.Y2 * 0.66`.
fn swim_line(params: &PhysicsParams, pos: Vec3d, liquid_level: i32, liquid_above: bool) -> f32 {
    let selection = params.selection_box;
    let swimming_offset_y = selection.y1 + selection.y2 * 0.66;
    (pos.y as i32) as f32 + liquid_level as f32 / 8.0 + if liquid_above { 1.125 } else { 0.0 }
        - pos.y as f32
        - (selection.y2 - swimming_offset_y)
}

fn horizontal_length(v: Vec3d) -> f64 {
    (v.x * v.x + v.z * v.z).sqrt()
}

/// `Entity.OnCollideWithLiquid` overrides.
fn on_collide_with_liquid(projectile: &Projectile, body: &mut Body) {
    let before = body.motion_before_collide;
    match projectile.kind {
        Kind::ThrownStone => {
            if before.y <= 0.0 {
                body.motion.y = (before.y * -0.5).clamp(-0.10000000149011612, 0.10000000149011612);
            }
        }
        Kind::ThrownItem => {
            if before.y < 0.0 && before.y > -0.30000001192092896 {
                body.motion.y = (before.y * -0.5).clamp(-0.10000000149011612, 0.10000000149011612);
            }
        }
        Kind::Projectile => {}
    }
}

/// `World.PlaySoundAt(path, this, ...)`: at the entity, raised by half
/// its selection box.
fn sound(
    projectile: &Projectile,
    body: &Body,
    path: &'static str,
    range: f32,
    volume: f32,
) -> ProjectileEffect {
    ProjectileEffect::Sound {
        path,
        position: Position {
            x: body.pos.x,
            y: body.pos.y + projectile.physics.selection_box.y2 as f64 / 2.0,
            z: body.pos.z,
            yaw: 0.0,
            pitch: 0.0,
        },
        range,
        volume,
    }
}

/// `World.SpawnCubeParticles(pos, ProjectileStack, ...)`.
fn cube_particles(
    body: &Body,
    at: Vec3d,
    radius: f32,
    velocity: Option<(f32, f32, f32)>,
) -> ProjectileEffect {
    ProjectileEffect::CubeParticles {
        position: Position {
            x: at.x,
            y: at.y,
            z: at.z,
            yaw: 0.0,
            pitch: 0.0,
        },
        stack: body.stack.clone(),
        radius,
        // `ImpactParticleCount = 20`, `ImpactParticleSize = 1`.
        quantity: 20,
        scale: 1.0,
        velocity,
    }
}

/// `Die()`, including `EntityThrownItem.Die`'s break particles.
fn kill(projectile: &Projectile, body: &mut Body, env: &mut Env<'_>) {
    if !body.alive {
        return;
    }
    if projectile.kind == Kind::ThrownItem {
        let before = body.motion_before_collide;
        env.effects.push(cube_particles(
            body,
            body.pos.offset(0.0, 0.2, 0.0),
            0.5,
            Some((
                body.x_dir * before.x as f32 * 8.0,
                0.0,
                body.z_dir * before.z as f32 * 8.0,
            )),
        ));
    }
    body.die();
}

/// `Entity.OnCollided` overrides.
fn on_collided(projectile: &Projectile, body: &mut Body, env: &mut Env<'_>) {
    match projectile.kind {
        Kind::Projectile => {
            let impact = body
                .motion_before_collide
                .length()
                .max(body.motion.length());
            is_colliding(projectile, body, env, impact);
            body.motion_before_collide = body.motion;
        }
        Kind::ThrownStone => {
            if !body.before_collided {
                let before = body.motion_before_collide;
                let strength = ((before.length() * 4.0) as f32).clamp(0.0, 1.0);
                if body.collided_horizontally {
                    let x_dir = if body.motion.x != 0.0 { 1.0 } else { -1.0 };
                    let z_dir = if body.motion.z != 0.0 { 1.0 } else { -1.0 };
                    body.motion.x = x_dir * before.x * 0.4000000059604645;
                    body.motion.z = z_dir * before.z * 0.4000000059604645;
                    // `HorizontalImpactBreakChance = 0.8`.
                    if strength > 0.1 && env.rng.next_double() > (1.0 - 0.8f32) as f64 {
                        env.effects.push(cube_particles(
                            body,
                            body.pos.offset(0.0, 0.2, 0.0),
                            0.5,
                            Some((
                                x_dir as f32 * before.x as f32 * 8.0,
                                0.0,
                                z_dir as f32 * before.z as f32 * 8.0,
                            )),
                        ));
                        kill(projectile, body, env);
                    }
                }
                if body.collided_vertically && before.y <= 0.0 {
                    body.motion.y = (before.y * -0.30000001192092896)
                        .clamp(-0.10000000149011612, 0.10000000149011612);
                    // `VerticalImpactBreakChance = 0`: never breaks.
                }
                env.effects
                    .push(sound(projectile, body, "sounds/thud", 32.0, strength));
                body.attributes_dirty = true;
            }
            body.before_collided = true;
        }
        Kind::ThrownItem => {
            let current = body.motion.length();
            if current == 0.0 {
                return;
            }
            if !body.before_collided {
                let before = body.motion_before_collide;
                let mut motion_strength = before.length();
                if motion_strength == 0.0 {
                    motion_strength = current;
                }
                let strength = ((motion_strength * 4.0) as f32).clamp(0.0, 1.0);
                body.x_dir = 0.0;
                body.z_dir = 0.0;
                if body.collided_horizontally {
                    body.x_dir = if body.motion.x != 0.0 { 1.0 } else { -1.0 };
                    body.z_dir = if body.motion.z != 0.0 { 1.0 } else { -1.0 };
                    body.motion.x = body.x_dir as f64 * before.x * 0.4000000059604645;
                    body.motion.z = body.z_dir as f64 * before.z * 0.4000000059604645;
                    if strength > 0.1
                        && env.rng.next_double() > projectile.drop_on_impact_chance as f64
                    {
                        kill(projectile, body, env);
                    }
                }
                if body.collided_vertically {
                    let mut bounce_or_stop = false;
                    if before.y <= -0.01 {
                        body.motion.y = (before.y * -0.30000001192092896)
                            .clamp(-0.10000000149011612, 0.10000000149011612);
                        bounce_or_stop = true;
                    }
                    if !bounce_or_stop && body.motion.y >= 0.0 && body.motion.y <= 1e-7 {
                        body.motion.x = 0.0;
                        body.motion.z = 0.0;
                    }
                    // `VerticalImpactBreakChance = 0`: never breaks.
                }
                if strength > 0.0 {
                    env.effects
                        .push(sound(projectile, body, "sounds/thud", 32.0, strength));
                }
                body.attributes_dirty = true;
            }
            body.before_collided = true;
        }
    }
}

/// `EntityProjectile.IsColliding`.
fn is_colliding(projectile: &Projectile, body: &mut Body, env: &mut Env<'_>, impact_speed: f64) {
    body.motion = Vec3d::ZERO;
    if body.before_collided || body.age_ms <= body.ms_collide + 500.0 {
        return;
    }
    if impact_speed >= 0.07 {
        // `PlaySoundAt(impactSound, this, null, false)`: range 32.
        env.effects
            .push(sound(projectile, body, "sounds/arrow-impact", 32.0, 1.0));
        body.attributes_dirty = true;
        if projectile.damage_stack_on_impact && damage_stack(env.assets, &mut body.stack) <= 0 {
            kill(projectile, body, env);
        }
    }
    try_attack_entity(projectile, body, env, impact_speed);
    body.ms_collide = body.age_ms;
    body.before_collided = true;
}

/// `CollectibleObject.DamageItem(..., amount 1)` on the projectile stack.
/// Returns the remaining durability, or 1 for stacks without durability.
fn damage_stack(assets: Option<&AssetRegistry>, stack: &mut proto::ItemStack) -> i32 {
    let max = crate::crafting::max_durability_for_stack(assets, stack);
    if max <= 0 {
        return 1;
    }
    let attributes = stack.attributes.clone().unwrap_or_else(|| vec![0]);
    let current = treeattr::get_int_attribute(&attributes, "durability").unwrap_or(max);
    let next = (current - 1).max(0);
    if let Some(patched) = treeattr::set_int_attribute(&attributes, "durability", next) {
        stack.attributes = Some(patched);
    }
    next
}

/// `EntityProjectileBase.CanHitTarget`.
fn can_hit_target(projectile: &Projectile, body: &Body, target: &Target) -> bool {
    target.entity_id != projectile.entity_id
        && (projectile.owner_entity_id == 0
            || target.entity_id != projectile.owner_entity_id
            || body.age_ms >= SELF_HIT_DELAY_MS)
}

/// `Cuboidd.IntersectsOrTouches`.
fn intersects_or_touches(a: &Cuboidd, b: &Cuboidd) -> bool {
    a.x2 >= b.x1 && a.x1 <= b.x2 && a.y2 >= b.y1 && a.y1 <= b.y2 && a.z2 >= b.z1 && a.z1 <= b.z2
}

/// `EntityProjectileBase.AdjustCollisionBox`.
fn adjusted_box(rel: &Cuboidf, pos: Vec3d, motion: Vec3d, dt: f64) -> Cuboidd {
    let mut b = rel.offset_copy_double(pos.x, pos.y, pos.z);
    if motion.x < 0.0 {
        b.x1 += motion.x * dt;
    } else {
        b.x2 += motion.x * dt;
    }
    if motion.y < 0.0 {
        b.y1 += motion.y * dt;
    } else {
        b.y2 += motion.y * dt;
    }
    if motion.z < 0.0 {
        b.z1 += motion.z * dt;
    } else {
        b.z2 += motion.z * dt;
    }
    b
}

/// `EntityProjectileBase.OnPhysicsTickCallback` (called from `ApplyTests`
/// with `dtFac = 0`).
fn on_physics_tick_callback(projectile: &Projectile, body: &mut Body, env: &mut Env<'_>) {
    if !body.alive || body.age_ms <= body.ms_collide + 500.0 {
        return;
    }
    if body.motion.length_sq() < MAX_STUCK_SPEED * MAX_STUCK_SPEED {
        return;
    }
    let own = adjusted_box(
        &projectile.physics.collision_box,
        body.pos,
        body.motion,
        0.0,
    );
    let center = body.pos;
    let target = env
        .targets
        .iter()
        .filter(|t| t.pos.distance_to(center) <= COLLISION_CHECK_RADIUS)
        .find(|t| {
            can_hit_target(projectile, body, t)
                && !body.entities_hit.contains(&t.entity_id)
                && intersects_or_touches(&t.collision, &own)
        })
        .copied();
    if let Some(target) = target {
        impact_on_entity(projectile, body, env, target);
    }
}

/// `EntityProjectileBase.TryAttackEntity`.
fn try_attack_entity(
    projectile: &Projectile,
    body: &mut Body,
    env: &mut Env<'_>,
    impact_speed: f64,
) -> bool {
    if body.age_ms <= body.ms_collide + 250.0 || impact_speed <= MIN_ATTACK_SPEED {
        return false;
    }
    let own = adjusted_box(
        &projectile.physics.collision_box,
        body.pos,
        body.motion,
        1.5,
    );
    let center = body.pos;
    let target = env
        .targets
        .iter()
        .filter(|t| t.pos.distance_to(center) <= COLLISION_CHECK_RADIUS)
        .filter(|t| {
            can_hit_target(projectile, body, t)
                && !body.entities_hit.contains(&t.entity_id)
                && intersects_or_touches(&t.collision, &own)
        })
        .min_by(|a, b| {
            a.pos
                .square_distance_to(center.x, center.y, center.z)
                .total_cmp(&b.pos.square_distance_to(center.x, center.y, center.z))
        })
        .copied();
    if let Some(target) = target {
        body.entities_hit.push(target.entity_id);
        impact_on_entity(projectile, body, env, target);
        return true;
    }
    false
}

/// `EntityProjectileBase.ImpactOnEntity` (+ `DealDamage`, `DamageProjectile`).
fn impact_on_entity(projectile: &Projectile, body: &mut Body, env: &mut Env<'_>, target: Target) {
    if !body.alive {
        return;
    }
    env.effects
        .push(sound(projectile, body, "sounds/arrow-impact", 24.0, 1.0));
    // `DealDamage`: `KnockbackStrength = Weight * |Motion| * knockbackFactor`.
    env.hits.push(HitEvent {
        target,
        damage: projectile.damage,
        knockback: projectile.weight * body.motion.length() as f32 * 10.0,
        y_dir_knockback_div: 1.0,
        source: body.pos,
    });
    let mut left = 1;
    if projectile.damage_stack_on_impact {
        left = damage_stack(env.assets, &mut body.stack);
    }
    if left <= 0 || env.rng.next_double() >= projectile.drop_on_impact_chance as f64 {
        kill(projectile, body, env);
    }
    body.ms_collide = body.age_ms;
    body.motion = Vec3d::ZERO;
}

/// `EntityProjectile.SetInitialRotation` / `SetRotationFromMotion`.
fn set_rotation_from_motion(body: &mut Body, wobble: bool) {
    let speed = body.motion.length();
    if speed <= 0.01 {
        return;
    }
    let t = (body.age_ms / 200.0) as f32;
    let (yaw_wobble, roll_wobble) = if wobble {
        (t.cos() * 0.03, t.sin() * 0.03)
    } else {
        (0.0, 0.0)
    };
    body.pitch = 0.0;
    body.yaw = std::f32::consts::PI
        + (body.motion.x / speed).atan2(body.motion.z / speed) as f32
        + yaw_wobble;
    body.roll = -((-body.motion.y / speed).clamp(-1.0, 1.0).asin() as f32) + roll_wobble;
}

/// The entity's own `OnGameTick` (once per server frame, after physics).
fn game_tick(projectile: &Projectile, body: &mut Body, env: &mut Env<'_>, dt: f32) {
    match projectile.kind {
        Kind::Projectile => {
            let grown = omni_grow_by(projectile.physics.selection_box, 0.05);
            body.stuck = body.collided()
                || CollisionTester::is_colliding(&env.ba, &grown, body.pos, true)
                || body.stuck_attr;
            if body.stuck != body.stuck_attr {
                body.stuck_attr = body.stuck;
                body.attributes_dirty = true;
            }
            let impact = body
                .motion_before_collide
                .length()
                .max(body.motion.length());
            if body.stuck {
                is_colliding(projectile, body, env, impact);
                body.entities_hit.clear();
                return;
            }
            set_rotation_from_motion(body, true);
            if !try_attack_entity(projectile, body, env, impact) {
                body.before_collided = false;
                body.motion_before_collide = body.motion;
            }
        }
        Kind::ThrownStone => {
            body.stuck = body.collided();
            if body.stuck {
                body.pitch = 0.0;
                body.roll = 0.0;
                body.collided_accum += dt;
                if !projectile.collectible && body.collided_accum > 1.0 {
                    kill(projectile, body, env);
                    return;
                }
            } else {
                spin(body, env.clock_ms);
            }
            if let Some(target) = nearest_by_selection(projectile, body, env, 0.5) {
                // `DamageSource { YDirKnockbackDiv = 3 }`, default strength.
                env.hits.push(HitEvent {
                    target,
                    damage: projectile.damage,
                    knockback: 1.0,
                    y_dir_knockback_div: 3.0,
                    source: body.pos,
                });
                env.effects
                    .push(sound(projectile, body, "sounds/thud", 32.0, 1.0));
                env.effects.push(cube_particles(
                    body,
                    target.pos.offset(0.0, 0.2, 0.0),
                    0.2,
                    None,
                ));
                kill(projectile, body, env);
                return;
            }
            body.before_collided = false;
            body.motion_before_collide = body.motion;
        }
        Kind::ThrownItem => {
            body.stuck = body.motion.length_sq() < 0.0001
                && CollisionTester::is_colliding(
                    &env.ba,
                    &projectile.physics.collision_box,
                    body.pos,
                    true,
                );
            if body.stuck {
                body.pitch = 0.0;
                body.roll = 0.0;
                body.motion.x = 0.0;
                body.motion.z = 0.0;
                body.collided_accum += dt;
                if !projectile.collectible && body.collided_accum > 1.0 {
                    kill(projectile, body, env);
                    return;
                }
            } else {
                spin(body, env.clock_ms);
            }
            if !body.stuck || body.motion.length() * 4.0 > 0.10000000149011612 {
                if let Some(target) =
                    nearest_by_selection(projectile, body, env, 0.4000000059604645)
                {
                    env.hits.push(HitEvent {
                        target,
                        damage: projectile.damage,
                        knockback: 1.0,
                        y_dir_knockback_div: 3.0,
                        source: body.pos,
                    });
                    env.effects
                        .push(sound(projectile, body, "sounds/thud", 32.0, 1.0));
                    env.effects.push(cube_particles(
                        body,
                        target.pos.offset(0.0, 0.2, 0.0),
                        0.2,
                        None,
                    ));
                    if env.rng.next_double() > projectile.drop_on_impact_chance as f64 {
                        kill(projectile, body, env);
                    }
                    return;
                }
            }
            body.before_collided = false;
            body.motion_before_collide = body.motion;
        }
    }
}

/// `Cuboidf.OmniGrowBy(size)`.
fn omni_grow_by(mut b: Cuboidf, size: f32) -> Cuboidf {
    b.x1 -= size;
    b.y1 -= size;
    b.z1 -= size;
    b.x2 += size;
    b.y2 += size;
    b.z2 += size;
    b
}

/// Thrown stones spin with the world clock while airborne.
fn spin(body: &mut Body, clock_ms: i64) {
    let tau = std::f32::consts::PI * 2.0;
    body.pitch = (clock_ms as f32 / 300.0) % tau;
    body.roll = 0.0;
    body.yaw = (clock_ms as f32 / 400.0) % tau;
}

/// `World.GetNearestEntity(pos, 5, 5, e => ... SelectionBox
/// .ShortestDistanceFrom(pos) < range)` used by thrown stones and items.
fn nearest_by_selection(
    projectile: &Projectile,
    body: &Body,
    env: &Env<'_>,
    range: f64,
) -> Option<Target> {
    let p = body.pos;
    env.targets
        .iter()
        .filter(|t| t.pos.distance_to(p) <= COLLISION_CHECK_RADIUS)
        .filter(|t| {
            (projectile.owner_entity_id == 0
                || t.entity_id != projectile.owner_entity_id
                || body.age_ms >= SELF_HIT_DELAY_MS)
                && t.selection.shortest_distance_from_point(p) < range
        })
        .min_by(|a, b| {
            a.pos
                .square_distance_to(p.x, p.y, p.z)
                .total_cmp(&b.pos.square_distance_to(p.x, p.y, p.z))
        })
        .copied()
}

/// `Entity.CanCollect` overrides.
fn can_collect(projectile: &Projectile, body: &Body) -> bool {
    if !body.alive || !projectile.collectible || body.age_ms <= COLLECT_DELAY_MS {
        return false;
    }
    match projectile.kind {
        Kind::ThrownStone => body.motion.length() < 0.01,
        Kind::Projectile | Kind::ThrownItem => body.motion.length() < MAX_STUCK_SPEED,
    }
}

/// `EntityBehaviorCollectEntities`: the nearest eligible player whose
/// selection box centre is within 1.5 blocks horizontally and vertically.
fn collector(players: &[Arc<crate::world::PlayerHandle>], pos: Vec3d) -> Option<i32> {
    let mut best: Option<(f64, i32)> = None;
    for player in players {
        if !player.is_ready() || !player.alive.load(Ordering::Acquire) || player.game_mode() == 3 {
            continue;
        }
        if player.item_collect_mode() == 1 && !player.sneak() {
            continue;
        }
        let p = player.position();
        let center_y = p.y + PLAYER_BOX.1 as f64 / 2.0;
        let dx = p.x - pos.x;
        let dy = center_y - pos.y;
        let dz = p.z - pos.z;
        if dx.abs() > COLLECT_RANGE || dz.abs() > COLLECT_RANGE || dy.abs() > COLLECT_RANGE {
            continue;
        }
        let horizontal_sq = dx * dx + dz * dz;
        if horizontal_sq > COLLECT_RANGE * COLLECT_RANGE {
            continue;
        }
        let distance = horizontal_sq + dy * dy;
        if best.is_none_or(|(d, _)| distance < d) {
            best = Some((distance, player.client_id));
        }
    }
    best.map(|(_, client_id)| client_id)
}

type SentState = (Vec3d, Vec3d, f32, f32, f32);

fn sent_state(body: &Body) -> SentState {
    (body.pos, body.motion, body.yaw, body.pitch, body.roll)
}

/// `EntityPos.BasicallySameAs(PreviousServerPos)` (epsilon 0.0001).
fn basically_same(a: SentState, b: SentState) -> bool {
    const E: f64 = 0.0001;
    let near = |x: f64, y: f64| (x - y).abs() < E;
    near(a.0.x, b.0.x)
        && near(a.0.y, b.0.y)
        && near(a.0.z, b.0.z)
        && near(a.1.x, b.1.x)
        && near(a.1.y, b.1.y)
        && near(a.1.z, b.1.z)
        && near(a.2 as f64, b.2 as f64)
        && near(a.3 as f64, b.3 as f64)
        && near(a.4 as f64, b.4 as f64)
}

/// `ServerPackets.getEntityPositionPacket`.
fn position_payload(entity_id: i64, body: &Body, tick: i32) -> Vec<u8> {
    let extra = packets::PositionExtra {
        roll: (body.roll * ANGLE_SCALE) as i32,
        motion_x: (body.motion.x * POSITION_SCALE) as i64,
        motion_y: (body.motion.y * POSITION_SCALE) as i64,
        motion_z: (body.motion.z * POSITION_SCALE) as i64,
        ..Default::default()
    };
    packets::position_entry_payload(
        entity_id,
        (body.pos.x * POSITION_SCALE) as i64,
        (body.pos.y * POSITION_SCALE) as i64,
        (body.pos.z * POSITION_SCALE) as i64,
        (body.yaw * ANGLE_SCALE) as i32,
        (body.pitch * ANGLE_SCALE) as i32,
        tick,
        0,
        &extra,
    )
}

/// `Entity.ToBytes(forClient)` + `EntityProjectileBase.ToBytes` /
/// `EntityThrownStone.ToBytes`.
fn build_projectile_data(projectile: &Projectile, body: &Body) -> Vec<u8> {
    let mut tree = Tree::new();
    tree.push((
        "firedBy".to_string(),
        Attr::Long(projectile.owner_entity_id),
    ));
    tree.push(("entityDead".to_string(), Attr::Int(i32::from(!body.alive))));
    if projectile.kind == Kind::Projectile {
        tree.push(("stuck".to_string(), Attr::Bool(body.stuck_attr)));
    }
    let mut out = Vec::with_capacity(320);
    out.extend_from_slice(&projectile.entity_id.to_le_bytes());
    out.extend_from_slice(&treeattr::encode(&tree));
    // EntityPos.ToBytes
    out.extend_from_slice(&body.pos.x.to_le_bytes());
    out.extend_from_slice(&body.pos.y.to_le_bytes());
    out.extend_from_slice(&body.pos.z.to_le_bytes());
    out.extend_from_slice(&body.roll.to_le_bytes());
    out.extend_from_slice(&body.yaw.to_le_bytes());
    out.extend_from_slice(&body.pitch.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&body.motion.x.to_le_bytes());
    out.extend_from_slice(&body.motion.y.to_le_bytes());
    out.extend_from_slice(&body.motion.z.to_le_bytes());
    // PositionBeforeFalling
    out.extend_from_slice(&body.pos.x.to_le_bytes());
    out.extend_from_slice(&body.pos.y.to_le_bytes());
    out.extend_from_slice(&body.pos.z.to_le_bytes());
    treeattr::write_dotnet_string(&mut out, &projectile.entity_type);
    // Empty animation tree.
    out.push(0);
    // Tags + mount controls.
    out.extend_from_slice(&[0u8; 32]);
    out.extend_from_slice(&0i32.to_le_bytes());
    // beforeCollided + optional ProjectileStack. `ProjectileStack?.ToBytes`
    // writes nothing when there is no stack, and FromBytes catches the EOF.
    out.push(u8::from(body.before_collided));
    let stack = &body.stack;
    if stack.item_id.unwrap_or(0) > 0 && stack.stack_size.unwrap_or(0) > 0 {
        write_stack(&mut out, stack);
    }
    out
}

/// `StackCubeParticles.ToBytes` (`ClassRegistry` name `stackcubes`).
pub fn stack_cube_particles_data(
    position: Position,
    stack: &proto::ItemStack,
    radius: f32,
    quantity: i32,
    scale: f32,
    velocity: Option<(f32, f32, f32)>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(80);
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    write_stack(&mut out, stack);
    out.extend_from_slice(&quantity.to_le_bytes());
    out.extend_from_slice(&radius.to_le_bytes());
    out.extend_from_slice(&scale.to_le_bytes());
    out.push(u8::from(velocity.is_some()));
    if let Some((x, y, z)) = velocity {
        out.extend_from_slice(&x.to_le_bytes());
        out.extend_from_slice(&y.to_le_bytes());
        out.extend_from_slice(&z.to_le_bytes());
    }
    out
}

/// `ItemStack.ToBytes`: class, id, size, attribute tree.
fn write_stack(out: &mut Vec<u8>, stack: &proto::ItemStack) {
    out.extend_from_slice(&stack.item_class.unwrap_or(1).to_le_bytes());
    out.extend_from_slice(&stack.item_id.unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&stack.stack_size.unwrap_or(1).to_le_bytes());
    match stack.attributes.as_deref() {
        Some(attributes) if !attributes.is_empty() => out.extend_from_slice(attributes),
        _ => out.extend_from_slice(&treeattr::encode(&Vec::new())),
    }
}

fn projectile_damage_type(entity_type: &str) -> PhysicalDamage {
    if entity_type.starts_with("arrow-")
        || entity_type.starts_with("spear-")
        || entity_type.starts_with("thrownspear")
    {
        PhysicalDamage::Piercing
    } else {
        PhysicalDamage::Blunt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assets() -> Arc<AssetRegistry> {
        Arc::new(
            AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| AssetRegistry::load(std::path::Path::new("data/serverassets.frame")))
                .expect("server assets"),
        )
    }

    fn manager(tag: &str) -> (ProjectileManager, Arc<AssetRegistry>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("vs-projectile-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let world = Arc::new(World::load(&dir, false));
        let assets = assets();
        let manager =
            ProjectileManager::new(world, Some(Arc::clone(&assets)), false, true, false, 100);
        (manager, assets, dir)
    }

    fn stack(assets: &AssetRegistry, code: &str) -> proto::ItemStack {
        proto::ItemStack {
            item_class: Some(1),
            item_id: assets.item_by_code(code).and_then(|item| item.item_id),
            stack_size: Some(1),
            attributes: None,
        }
    }

    /// Player standing on the flat ground (y = 100) looking along +X.
    /// Vanilla truncates coordinates with `(int)`, which is only valid in the
    /// positive world range, so the scene sits at x/z >= 100.
    fn thrower() -> Position {
        Position {
            x: 100.5,
            y: 100.0,
            z: 100.5,
            yaw: -std::f32::consts::FRAC_PI_2,
            pitch: 0.0,
        }
    }

    fn spear_spawn(assets: &AssetRegistry) -> ProjectileSpawn {
        let (position, motion) = launch_from_player(
            thrower(),
            PLAYER_EYE_HEIGHT,
            0.65,
            crate::aiming::AimOffset::default(),
            0.0,
            0.3,
            -0.15,
            20.0,
        );
        let mut spawn = ProjectileSpawn::new(
            1,
            11,
            "spear-generic-copper",
            stack(assets, "spear-generic-copper"),
            position,
            motion,
            5.0,
        );
        spawn.drop_on_impact_chance = 1.1;
        spawn.damage_stack_on_impact = true;
        spawn.weight = 0.3;
        spawn
    }

    fn body(manager: &ProjectileManager, id: i64) -> Body {
        manager.projectiles.read().unwrap()[&id]
            .body
            .lock()
            .unwrap()
            .clone()
    }

    #[test]
    fn spear_launch_matches_vanilla_spawn_projectile() {
        let (position, motion) = launch_from_player(
            thrower(),
            PLAYER_EYE_HEIGHT,
            0.65,
            crate::aiming::AimOffset::default(),
            0.0,
            0.3,
            -0.15,
            20.0,
        );
        // BehindCopy(-0.15) moves 0.15 forward (+X); the horizontal offset
        // moves 0.3 to the right (+Z when facing +X).
        assert!((position.x - 100.65).abs() < 1e-6, "{position:?}");
        assert!((position.y - 101.7).abs() < 1e-6);
        // Horizontal offset: (-cos(yaw), 0, sin(yaw)) * 0.3.
        assert!((position.z - 100.2).abs() < 1e-6, "{position:?}");
        let speed = (motion.0 * motion.0 + motion.1 * motion.1 + motion.2 * motion.2).sqrt();
        assert!((speed - 0.65).abs() < 1e-9);
        assert!(motion.0 > 0.64 && motion.1.abs() < 1e-9);
        // `ParallaxCorrection(0, 20, 0.3)` adds atan2(0.3, 20) to the yaw.
        let expected = -(0.3f64.atan2(20.0)).sin() * 0.65;
        assert!((motion.2 - expected).abs() < 1e-6, "{motion:?}");
    }

    #[test]
    fn thrown_spear_flies_like_vanilla_and_sticks_in_the_ground() {
        let (manager, assets, dir) = manager("spear-flight");
        let spawn = spear_spawn(&assets);
        let start = spawn.position;
        let spawned = manager.spawn(spawn, None);
        let mut ticks = Vec::new();
        for _ in 0..90 {
            let step = manager.step(None);
            assert!(
                step.despawned.is_empty(),
                "a stuck spear must stay in the world"
            );
            ticks.extend(step.positions.iter().map(|(_, _, payload)| payload.len()));
            if body(&manager, spawned.entity_id).stuck {
                break;
            }
        }
        let landed = body(&manager, spawned.entity_id);
        assert!(landed.stuck && landed.stuck_attr);
        assert_eq!(landed.motion, Vec3d::ZERO);
        let distance = landed.pos.x - start.x;
        // Vanilla: 0.65 blocks/frame, gravity 0.75 * 0.37, from 1.7 blocks:
        // about 17 blocks on flat ground.
        assert!(
            (14.0..20.0).contains(&distance),
            "spear travelled {distance:.2} blocks"
        );
        assert!(
            (landed.pos.y - 100.0).abs() < 0.2,
            "landed at {:?}",
            landed.pos
        );
        // Hitting the ground costs one durability point.
        let max = crate::crafting::max_durability_for_stack(Some(&assets), &landed.stack);
        assert_eq!(
            crate::crafting::remaining_durability(&landed.stack, max),
            max - 1
        );
        assert!(!ticks.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn positions_use_a_per_entity_tick_counter() {
        let (manager, assets, dir) = manager("spear-ticks");
        let spawned = manager.spawn(spear_spawn(&assets), None);
        assert_eq!(body(&manager, spawned.entity_id).tick, 2);
        for expected in 2..6 {
            let step = manager.step(None);
            assert_eq!(step.positions.len(), 1);
            assert_eq!(body(&manager, spawned.entity_id).tick, expected + 1);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn spear_hits_a_player_in_its_path() {
        let (manager, assets, dir) = manager("spear-player");
        let frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let victim = Arc::new(crate::world::PlayerHandle::new(
            2,
            22,
            "Target".to_string(),
            "target-uid".to_string(),
            Arc::new(crate::outbound::OutboundQueue::new(64 * 1024)),
            Arc::clone(&frame),
            Arc::clone(&frame),
            None,
            // In the flight line: the spear starts 0.3 right of the view.
            Position {
                x: 108.5,
                y: 100.0,
                z: 100.1,
                yaw: 0.0,
                pitch: 0.0,
            },
            crate::world::PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        victim.mark_ready();
        manager.world.add_player(Arc::clone(&victim));
        let spawned = manager.spawn(spear_spawn(&assets), None);
        let mut hit = None;
        for _ in 0..30 {
            let step = manager.step(None);
            if let Some(h) = step.hits.first() {
                hit = Some(*h);
                break;
            }
        }
        let hit = hit.expect("spear must hit the player");
        assert_eq!(hit.1, 2);
        assert_eq!(hit.4.damage, 5.0);
        // Spear knockback: Weight 0.3 * |motion| * 10.
        assert!(hit.4.knockback_strength > 1.5, "{:?}", hit.4);
        // DropOnImpactChance 1.1: the spear survives and falls down.
        let after = body(&manager, spawned.entity_id);
        assert!(after.alive);
        assert_eq!(after.motion.x, 0.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stuck_spear_is_collected_by_a_nearby_player() {
        let (manager, assets, dir) = manager("spear-collect");
        let spawned = manager.spawn(spear_spawn(&assets), None);
        for _ in 0..60 {
            manager.step(None);
        }
        let landed = body(&manager, spawned.entity_id);
        assert!(landed.stuck);
        let frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let player = Arc::new(crate::world::PlayerHandle::new(
            1,
            11,
            "Thrower".to_string(),
            "thrower-uid".to_string(),
            Arc::new(crate::outbound::OutboundQueue::new(64 * 1024)),
            Arc::clone(&frame),
            Arc::clone(&frame),
            None,
            Position {
                x: landed.pos.x,
                y: 100.0,
                z: landed.pos.z,
                yaw: 0.0,
                pitch: 0.0,
            },
            crate::world::PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        player.mark_ready();
        manager.world.add_player(player);
        let collect = (0..10)
            .find_map(|_| manager.step(None).collect.first().cloned())
            .expect("stuck spear must be collectible");
        assert_eq!(collect.0, spawned.entity_id);
        assert_eq!(collect.1, 1);
        assert!(manager.finish_collect(collect.0, true).is_some());
        assert_eq!(manager.count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sling_stone_bounces_and_comes_to_rest() {
        let (manager, assets, dir) = manager("sling-stone");
        let (position, motion) = launch_from_player(
            thrower(),
            PLAYER_EYE_HEIGHT,
            0.8,
            crate::aiming::AimOffset::default(),
            -0.2,
            0.1,
            0.4,
            20.0,
        );
        let spawned = manager.spawn(
            ProjectileSpawn::new(
                1,
                11,
                "thrownstone-granite",
                stack(&assets, "stone-granite"),
                position,
                motion,
                3.0,
            ),
            None,
        );
        let mut max_x: f64 = 0.0;
        let mut bounced = false;
        let mut descending = false;
        for _ in 0..600 {
            let step = manager.step(None);
            if !step.despawned.is_empty() {
                // HorizontalImpactBreakChance only applies to walls; flat
                // ground never breaks a thrown stone.
                panic!("stone broke on flat ground");
            }
            let b = body(&manager, spawned.entity_id);
            max_x = max_x.max(b.pos.x);
            // Rising again after the first descent: bounced off the ground.
            descending |= b.motion.y < 0.0;
            bounced |= descending && b.motion.y > 0.0;
            if b.age_ms > 2000.0 && b.motion.length() < 0.01 {
                break;
            }
        }
        let rest = body(&manager, spawned.entity_id);
        assert!(
            rest.motion.length() < 0.01,
            "stone still moving: {:?}",
            rest.motion
        );
        assert!(bounced, "stone should bounce on landing");
        assert!(
            max_x - 100.5 > 15.0,
            "stone flew only {:.2} blocks",
            max_x - 100.5
        );
        assert!(can_collect(
            &manager.projectiles.read().unwrap()[&spawned.entity_id],
            &rest
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn projectiles_sink_slowly_in_water() {
        let (manager, assets, dir) = manager("water");
        let water = assets
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .expect("water");
        for y in 100..=110 {
            manager.world.set_liquid_block((120, y, 120), water);
        }
        let drop = |x: f64| {
            let mut spawn = ProjectileSpawn::new(
                1,
                11,
                "thrownstone-granite",
                stack(&assets, "stone-granite"),
                Position {
                    x,
                    y: 110.5,
                    z: 120.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                (0.0, 0.0, 0.0),
                1.0,
            );
            spawn.collectible = true;
            manager.spawn(spawn, None).entity_id
        };
        let in_water = drop(120.5);
        let in_air = drop(130.5);
        for _ in 0..15 {
            manager.step(None);
        }
        let water_body = body(&manager, in_water);
        let air_body = body(&manager, in_air);
        assert!(water_body.feet_in_liquid && water_body.swimming);
        // Density 3000 vs water 1000: sinks (buoyancy -1 -> 1.5x gravity),
        // but water drag keeps it far slower than free fall.
        assert!(water_body.pos.y < 110.5, "{:?}", water_body.pos);
        assert!(
            water_body.pos.y > air_body.pos.y + 1.0,
            "water {:.2} vs air {:.2}",
            water_body.pos.y,
            air_body.pos.y
        );
        assert!(water_body.motion.y.abs() < air_body.motion.y.abs());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn arrow_impact_plays_vanilla_sounds() {
        let (manager, assets, dir) = manager("impact-sound");
        manager.spawn(spear_spawn(&assets), None);
        let mut sounds = Vec::new();
        for _ in 0..30 {
            for effect in manager.step(None).effects {
                if let ProjectileEffect::Sound { path, range, .. } = effect {
                    sounds.push((path, range));
                }
            }
        }
        assert_eq!(sounds, vec![("sounds/arrow-impact", 32.0)]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stack_cube_particles_match_the_vanilla_layout() {
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(42),
            stack_size: Some(1),
            attributes: None,
        };
        let data = stack_cube_particles_data(
            Position {
                x: 1.0,
                y: 2.0,
                z: 3.0,
                yaw: 0.0,
                pitch: 0.0,
            },
            &stack,
            0.5,
            20,
            1.0,
            Some((1.0, 0.0, -1.0)),
        );
        // Vec3d + (class, id, size, empty tree) + quantity, radius, scale,
        // hasVelocity + Vec3f.
        let tree = treeattr::encode(&Vec::new());
        assert_eq!(data.len(), 24 + 12 + tree.len() + 12 + 1 + 12);
        assert_eq!(&data[24..28], &1i32.to_le_bytes());
        assert_eq!(&data[28..32], &42i32.to_le_bytes());
        let tail = 24 + 12 + tree.len();
        assert_eq!(&data[tail..tail + 4], &20i32.to_le_bytes());
        assert_eq!(data[tail + 12], 1);
    }

    #[test]
    fn creature_stone_disappears_after_resting() {
        let (manager, assets, dir) = manager("mob-stone");
        let mut spawn = ProjectileSpawn::new(
            0,
            99,
            "thrownstone-granite",
            stack(&assets, "stone-granite"),
            Position {
                x: 100.5,
                y: 100.5,
                z: 100.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            (0.0, -0.1, 0.0),
            2.0,
        );
        spawn.collectible = false;
        manager.spawn(spawn, None);
        let despawned = (0..200).any(|_| {
            manager
                .step(None)
                .despawned
                .iter()
                .any(|(_, _, reason)| *reason == DESPAWN_DEATH)
        });
        assert!(despawned);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn projectile_snapshot_restores_flight_state() {
        let (manager, assets, dir) = manager("snapshot");
        manager.spawn(spear_spawn(&assets), None);
        assert!(manager.nearby_spawn_frame(thrower(), 8.0).is_some());
        let tracked = manager.network_snapshots();
        assert_eq!(tracked.len(), 1);
        assert!(
            tracked[0].spawn_already_broadcast,
            "projectiles already send the combined spawn + first physics position"
        );
        let saved = manager.snapshot();
        assert_eq!(saved.len(), 1);
        assert!(saved[0].vanilla_motion);

        let restored = ProjectileManager::new(
            Arc::clone(&manager.world),
            Some(Arc::clone(&assets)),
            false,
            true,
            false,
            100,
        );
        restored.restore(&saved);
        assert_eq!(restored.count(), 1);
        let id = restored.ids()[0];
        let projectile = Arc::clone(&restored.projectiles.read().unwrap()[&id]);
        assert_eq!(projectile.entity_type, "spear-generic-copper");
        assert_eq!(projectile.kind, Kind::Projectile);
        assert!(projectile.damage_stack_on_impact);
        assert_eq!(projectile.drop_on_impact_chance, 1.1);
        let body = projectile.body.lock().unwrap();
        assert!((body.motion.x - saved[0].motion[0]).abs() < 1e-9);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn projectile_blob_contains_fired_by_stuck_and_stack() {
        let (manager, assets, dir) = manager("blob");
        let spawned = manager.spawn(spear_spawn(&assets), None);
        let projectile = Arc::clone(&manager.projectiles.read().unwrap()[&spawned.entity_id]);
        let data = build_projectile_data(&projectile, &projectile.body.lock().unwrap());
        let (entity_id, tree, suffix) = crate::treeattr::split_entity_data(&data).unwrap();
        assert_eq!(entity_id, spawned.entity_id);
        assert!(tree
            .iter()
            .any(|(key, value)| key == "firedBy" && matches!(value, Attr::Long(11))));
        assert!(tree.iter().any(|(key, _)| key == "stuck"));
        assert!(suffix
            .windows(b"spear-generic-copper".len())
            .any(|part| part == b"spear-generic-copper"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
