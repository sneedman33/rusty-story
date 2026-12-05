//! Port of `EntityBehaviorControlledPhysics` with its physics modules
//! (`PModuleWind`, `PModuleOnGround`, `PModuleInLiquid`, `PModuleInAir`,
//! `PModuleGravity`, `PModuleMotionDrag`, `PModuleKnockback`) and
//! `CollisionTester.ApplyTerrainCollision`.
//!
//! Units follow vanilla: `motion` is blocks per 1/60 s frame and every
//! physics tick integrates with `dtFactor = dt * 60`. The server physics
//! manager ticks at a fixed 1/30 s (`PhysicsManager.tickInterval`).

use super::blocks::{BlockAccess, Layer};
use super::geom::{
    aabb_intersect, facing_from_vector, Cuboidd, Cuboidf, Intersect, PushDirection, Vec3d,
};

/// `GlobalConstants`.
pub const GRAVITY_PER_SECOND: f64 = 0.37;
pub const BASE_JUMP_FORCE: f32 = 8.2;
pub const AIR_DRAG_ALWAYS: f32 = 0.983;
pub const AIR_DRAG_FLYING: f32 = 0.8;
pub const WATER_DRAG: f32 = 0.92;
pub const OVERALL_SPEED_MULTIPLIER: f32 = 1.0;
pub const BASE_MOVE_SPEED: f32 = 1.5;
pub const SNEAK_SPEED_MULTIPLIER: f64 = 0.35;
pub const SPRINT_SPEED_MULTIPLIER: f64 = 2.0;
/// `PhysicsManager.tickInterval`.
pub const PHYSICS_TICK: f32 = 1.0 / 30.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Habitat {
    #[default]
    Land,
    Sea,
    Underwater,
    Air,
}

impl Habitat {
    pub fn parse(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "sea" => Self::Sea,
            "underwater" => Self::Underwater,
            "air" => Self::Air,
            _ => Self::Land,
        }
    }
}

/// `EntityControls` subset used by creatures.
#[derive(Debug, Clone, Default)]
pub struct Controls {
    pub walk_vector: Vec3d,
    pub fly_vector: Vec3d,
    pub forward: bool,
    pub backward: bool,
    pub left: bool,
    pub right: bool,
    pub jump: bool,
    pub sneak: bool,
    pub sprint: bool,
    pub is_climbing: bool,
    pub is_stepping: bool,
    pub is_flying: bool,
    pub gliding: bool,
    pub glide_speed: f64,
    pub up: bool,
    pub down: bool,
    pub movespeed_multiplier: f32,
}

impl Controls {
    pub fn tries_to_move(&self) -> bool {
        self.forward || self.backward || self.left || self.right
    }

    /// `EntityControls.ToInt()` (position packet control flags).
    pub fn to_int(&self) -> i32 {
        (self.forward as i32)
            | (self.backward as i32) << 1
            | (self.left as i32) << 2
            | (self.right as i32) << 3
            | (self.jump as i32) << 4
            | (self.sneak as i32) << 5
            | (self.sprint as i32) << 6
            | (self.up as i32) << 7
            | (self.down as i32) << 8
            | (self.is_flying as i32) << 9
            | (self.is_climbing as i32) << 13
    }
}

/// Per-entity physics configuration resolved from the entity type.
#[derive(Debug, Clone)]
pub struct PhysicsConfig {
    pub collision_box: Cuboidf,
    pub selection_box: Cuboidf,
    pub step_height: f32,
    pub step_up_speed: f32,
    pub climb_up_speed: f32,
    pub climb_down_speed: f32,
    pub climb_anywhere_step_threshold: f32,
    pub ground_drag_factor: f64,
    pub wall_drag_factor: f64,
    pub air_moving_strength: f32,
    pub gravity_per_second: f64,
    pub water_drag: f32,
    pub air_drag: f32,
    pub habitat: Habitat,
    pub can_climb: bool,
    pub can_climb_anywhere: bool,
    pub climb_touch_distance: f32,
    /// `creatureSwimSpeed` world config.
    pub swim_speed: f32,
    /// `windAffectedEntityMovement` world config.
    pub wind_affected: bool,
    pub collision_y_extra: f32,
}

impl PhysicsConfig {
    /// `SetProperties` + `PModule.Initialize`.
    pub fn new(
        collision_box: Cuboidf,
        selection_box: Cuboidf,
        behavior: Option<&serde_json::Value>,
        physics_attrs: Option<&serde_json::Value>,
        habitat: Habitat,
        can_climb: bool,
        can_climb_anywhere: bool,
        climb_touch_distance: f32,
        swim_speed: f32,
        wind_affected: bool,
    ) -> Self {
        let f = |key: &str, def: f32| {
            behavior
                .and_then(|b| b.get(key))
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .unwrap_or(def)
        };
        let p = |key: &str| {
            physics_attrs
                .and_then(|b| b.get(key))
                .and_then(|v| v.as_f64())
        };
        Self {
            collision_box,
            selection_box,
            step_height: f("stepHeight", 0.6),
            step_up_speed: f("stepUpSpeed", 0.07),
            climb_up_speed: f("climbUpSpeed", 0.07),
            climb_down_speed: f("climbDownSpeed", 0.035),
            climb_anywhere_step_threshold: f("climbAnywhereStepThreshold", 0.375),
            ground_drag_factor: 0.3
                * p("groundDragFactor")
                    .map(|v| v as f32 as f64)
                    .unwrap_or(1.0),
            wall_drag_factor: 0.3 * p("wallDragFactor").map(|v| v as f32 as f64).unwrap_or(1.0),
            air_moving_strength: p("airMovingStrength").unwrap_or(0.05) as f32,
            gravity_per_second: GRAVITY_PER_SECOND
                * p("gravityFactor").map(|v| v as f32 as f64).unwrap_or(1.0),
            water_drag: 1.0 - (1.0 - WATER_DRAG) * p("waterDragFactor").unwrap_or(1.0) as f32,
            air_drag: 1.0
                - (1.0 - AIR_DRAG_ALWAYS) * p("airDragFallingFactor").unwrap_or(1.0) as f32,
            habitat,
            can_climb,
            can_climb_anywhere,
            climb_touch_distance,
            swim_speed,
            wind_affected,
            collision_y_extra: 1.0,
        }
    }

    /// `Entity.SwimmingOffsetY`.
    pub fn swimming_offset_y(&self) -> f64 {
        self.selection_box.y1 as f64 + self.selection_box.y2 as f64 * 0.66
    }
}

/// Mutable physics state of one entity (`Entity`/`EntityAgent` fields plus
/// the behavior/module private fields).
#[derive(Debug, Clone)]
pub struct PhysicsState {
    pub pos: Vec3d,
    pub yaw: f32,
    pub pitch: f32,
    pub roll: f32,
    pub motion: Vec3d,
    pub controls: Controls,
    pub on_ground: bool,
    pub collided_horizontally: bool,
    pub collided_vertically: bool,
    pub feet_in_liquid: bool,
    pub swimming: bool,
    pub in_lava: bool,
    pub alive: bool,
    pub apply_gravity: bool,
    pub position_before_falling: Vec3d,
    pub climbing_on_face: Option<usize>,
    pub climbing_into_face: Option<usize>,
    /// `Attributes["dmgkb"]` and watched `kbdir*`.
    pub pending_knockback: Option<Vec3d>,
    pub dmgkb: bool,
    // EntityBehaviorControlledPhysics private state.
    prev_pos: Vec3d,
    prev_y_motion: f64,
    prev_prev_y_motion: f64,
    on_ground_before: bool,
    feet_in_liquid_before: bool,
    swimming_before: bool,
    first_tick: bool,
    // PModuleOnGround.
    og_last_jump_ms: i64,
    og_accum: f32,
    og_coyote: f32,
    og_anti_coyote: f32,
    og_motion_delta_x: f64,
    og_motion_delta_z: f64,
    // PModuleWind.
    wind_accum: f32,
    wind_force: Vec3d,
    // PModuleInLiquid.
    liquid_push: f32,
}

impl PhysicsState {
    pub fn new(pos: Vec3d, yaw: f32) -> Self {
        Self {
            pos,
            yaw,
            pitch: 0.0,
            roll: 0.0,
            motion: Vec3d::ZERO,
            controls: Controls {
                movespeed_multiplier: 1.0,
                ..Controls::default()
            },
            on_ground: false,
            collided_horizontally: false,
            collided_vertically: false,
            feet_in_liquid: false,
            swimming: false,
            in_lava: false,
            alive: true,
            apply_gravity: true,
            position_before_falling: pos,
            climbing_on_face: None,
            climbing_into_face: None,
            pending_knockback: None,
            dmgkb: false,
            prev_pos: Vec3d::ZERO,
            prev_y_motion: 0.0,
            prev_prev_y_motion: 0.0,
            on_ground_before: false,
            feet_in_liquid_before: false,
            swimming_before: false,
            first_tick: true,
            og_last_jump_ms: i64::MIN / 2,
            og_accum: 0.0,
            og_coyote: 0.0,
            og_anti_coyote: 0.0,
            og_motion_delta_x: 0.0,
            og_motion_delta_z: 0.0,
            wind_accum: 0.0,
            wind_force: Vec3d::ZERO,
            liquid_push: 0.0,
        }
    }

    pub fn collided(&self) -> bool {
        self.collided_horizontally || self.collided_vertically
    }

    /// `EntityAgent.ReceiveDamage` knockback: sets `dmgkb` and `kbdir*`.
    pub fn apply_knockback(&mut self, dir: Vec3d) {
        self.pending_knockback = Some(dir);
        self.dmgkb = true;
    }
}

/// Things the physics tick reports back to the entity.
#[derive(Debug, Default)]
pub struct PhysicsEvents {
    /// `OnFallToGround(PositionBeforeFalling, motionY)`.
    pub fell_to_ground: Option<(Vec3d, f64)>,
    pub collided_with_liquid: bool,
    pub exited_liquid: bool,
    /// Blocks the entity box overlapped (`traversed`), for `OnEntityInside`.
    pub traversed: Vec<((i32, i32, i32), i32)>,
    /// A jump was performed (`PlayEntitySound("jump")`).
    pub jumped: bool,
    /// `Block.OnEntityCollide` calls from `CollisionTester`, in call order:
    /// one per collision box that pushed the entity out.
    pub collided: Vec<super::collide::Collide>,
}

/// Environment providers the physics modules need.
pub trait PhysicsEnv {
    fn elapsed_ms(&self) -> i64;
    fn wind_speed_at(&self, pos: Vec3d) -> Vec3d;
}

/// Collision box list of `CollisionTester`: cuboids with their block.
#[derive(Default)]
pub struct CollisionList {
    pub cuboids: Vec<Cuboidd>,
    pub positions: Vec<(i32, i32, i32)>,
    pub blocks: Vec<i32>,
}

impl CollisionList {
    fn clear(&mut self) {
        self.cuboids.clear();
        self.positions.clear();
        self.blocks.clear();
    }
}

/// `CollisionTester` (non-caching; the vanilla cache only skips identical
/// regeneration within one thread).
#[derive(Default)]
pub struct CollisionTester {
    pub list: CollisionList,
    pub entity_box: Cuboidd,
    /// `OnEntityCollide` dispatches recorded by `apply_terrain_collision`.
    pub collided: Vec<super::collide::Collide>,
}

pub struct TerrainCollision {
    pub new_pos: Vec3d,
    pub collided_vertically: bool,
    pub collided_horizontally: bool,
}

impl CollisionTester {
    /// `CollisionTester.ApplyTerrainCollision`.
    pub fn apply_terrain_collision(
        &mut self,
        ba: &BlockAccess<'_>,
        collision_box: &Cuboidf,
        pos: Vec3d,
        motion: Vec3d,
        dt_factor: f32,
        step_height: f32,
        y_extra: f32,
        collided_vertically_before: bool,
    ) -> TerrainCollision {
        let mut entity_box = Cuboidd::from_rel(collision_box, pos);
        let mut motion_x = motion.x * dt_factor as f64;
        let mut motion_y = motion.y * dt_factor as f64;
        let mut motion_z = motion.z * dt_factor as f64;
        let epsilon = 0.0001;
        let mot_eps = |m: f64| {
            if m > epsilon {
                epsilon
            } else if m < -epsilon {
                -epsilon
            } else {
                0.0
            }
        };
        let mot_eps_x = mot_eps(motion_x);
        let mot_eps_y = mot_eps(motion_y);
        let mot_eps_z = mot_eps(motion_z);
        motion_x += mot_eps_x;
        motion_y += mot_eps_y;
        motion_z += mot_eps_z;
        self.entity_box = entity_box;
        self.generate_collision_box_list(ba, motion_x, motion_y, motion_z, step_height, y_extra);
        let mut dir = PushDirection::None;
        let mut collided = false;
        let pre = motion_y;
        for (i, cuboid) in self.list.cuboids.iter().enumerate() {
            motion_y = cuboid.push_out_y(&entity_box, motion_y, &mut dir);
            if dir != PushDirection::None {
                collided = true;
                self.collided.push(super::collide::Collide {
                    pos: self.list.positions[i],
                    block: self.list.blocks[i],
                    axis: 1,
                    speed: Vec3d::new(motion_x, motion_y, motion_z),
                    is_impact: !collided_vertically_before,
                });
            }
        }
        entity_box.translate(0.0, motion_y, 0.0);
        let collided_vertically = collided;
        if collided && (motion_y - pre).abs() > epsilon {
            motion_y += mot_eps_y;
        }
        let mut horizontally_blocked = false;
        entity_box.translate(motion_x, 0.0, motion_z);
        for cuboid in &self.list.cuboids {
            if cuboid.intersects(&entity_box) {
                horizontally_blocked = true;
                break;
            }
        }
        entity_box.translate(-motion_x, 0.0, -motion_z);
        collided = false;
        if horizontally_blocked {
            for (i, cuboid) in self.list.cuboids.iter().enumerate() {
                motion_x = cuboid.push_out_x(&entity_box, motion_x, &mut dir);
                if dir != PushDirection::None {
                    collided = true;
                    // `isImpact` on the horizontal axes reads
                    // `CollidedHorizontally`; no ported handler uses it.
                    self.collided.push(super::collide::Collide {
                        pos: self.list.positions[i],
                        block: self.list.blocks[i],
                        axis: 0,
                        speed: Vec3d::new(motion_x, motion_y, motion_z),
                        is_impact: false,
                    });
                }
            }
            entity_box.translate(motion_x, 0.0, 0.0);
            for (i, cuboid) in self.list.cuboids.iter().enumerate() {
                motion_z = cuboid.push_out_z(&entity_box, motion_z, &mut dir);
                if dir != PushDirection::None {
                    collided = true;
                    self.collided.push(super::collide::Collide {
                        pos: self.list.positions[i],
                        block: self.list.blocks[i],
                        axis: 2,
                        speed: Vec3d::new(motion_x, motion_y, motion_z),
                        is_impact: false,
                    });
                }
            }
        }
        let collided_horizontally = collided;
        // `LadderFixDelta` is 0 for every non-player entity.
        motion_x -= mot_eps_x;
        motion_y -= mot_eps_y;
        motion_z -= mot_eps_z;
        TerrainCollision {
            new_pos: Vec3d::new(pos.x + motion_x, pos.y + motion_y, pos.z + motion_z),
            collided_vertically,
            collided_horizontally,
        }
    }

    /// `CollisionTester.GenerateCollisionBoxList` (walks both block layers).
    fn generate_collision_box_list(
        &mut self,
        ba: &BlockAccess<'_>,
        motion_x: f64,
        motion_y: f64,
        motion_z: f64,
        step_height: f32,
        y_extra: f32,
    ) {
        let b = self.entity_box;
        let min = (
            (b.x1 + motion_x.min(0.0)) as i32,
            (b.y1 + motion_y.min(0.0) - y_extra as f64) as i32,
            (b.z1 + motion_z.min(0.0)) as i32,
        );
        let y2 = (b.y1 + step_height as f64).max(b.y2);
        let max = (
            (b.x2 + motion_x.max(0.0)) as i32,
            (y2 + motion_y.max(0.0)) as i32,
            (b.z2 + motion_z.max(0.0)) as i32,
        );
        self.list.clear();
        // A physics step never spans more than a few blocks; refuse absurd
        // ranges from corrupt motion instead of walking millions of cells.
        if (max.0 - min.0).abs() > 64 || (max.1 - min.1).abs() > 64 || (max.2 - min.2).abs() > 64 {
            return;
        }
        let min_y = min.1.max(0);
        let max_y = max.1.min(ba.map_height);
        for x in min.0.min(max.0)..=max.0.max(min.0) {
            for y in min_y..=max_y {
                for z in min.2.min(max.2)..=max.2.max(min.2) {
                    let fluid = ba.block_id(x, y, z, Layer::Fluid);
                    if fluid != 0 {
                        self.push_boxes(ba, x, y, z, fluid);
                    }
                    let solid = ba.block_id(x, y, z, Layer::Solid);
                    self.push_boxes(ba, x, y, z, solid);
                }
            }
        }
    }

    fn push_boxes(&mut self, ba: &BlockAccess<'_>, x: i32, y: i32, z: i32, id: i32) {
        for cuboid in ba.collision_boxes(x, y, z, id) {
            self.list
                .cuboids
                .push(cuboid.offset_copy_double(x as f64, y as f64, z as f64));
            self.list.positions.push((x, y, z));
            self.list.blocks.push(id);
        }
    }

    /// `CollisionTester.GetCollidingBlock` != null (`IsColliding`).
    pub fn is_colliding(
        ba: &BlockAccess<'_>,
        rel: &Cuboidf,
        pos: Vec3d,
        also_check_touch: bool,
    ) -> bool {
        let mut b = Cuboidd::from_rel(rel, pos);
        let min_x = b.x1 as i32;
        let min_y = b.y1 as i32 - 1;
        let min_z = b.z1 as i32;
        let max_x = b.x2 as i32;
        let max_y = b.y2 as i32;
        let max_z = b.z2 as i32;
        b.y1 = super::geom::round5(b.y1);
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                for z in min_z..=max_z {
                    let id = ba.block_id(x, y, z, Layer::MostSolid);
                    if id == 0 {
                        continue;
                    }
                    for cb in ba.collision_boxes(x, y, z, id) {
                        let hit = if also_check_touch {
                            b.intersects_or_touches_offset(&cb, x as f64, y as f64, z as f64)
                        } else {
                            b.intersects_offset(&cb, x as f64, y as f64, z as f64)
                        };
                        if hit {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// `CollisionTester.GetCollidingCollisionBox(..., ref Cuboidd intoCuboid, ...)`.
    pub fn get_colliding_collision_box(
        ba: &BlockAccess<'_>,
        rel: &Cuboidf,
        pos: Vec3d,
        also_check_touch: bool,
    ) -> Option<Cuboidd> {
        let mut b = rel.to_double();
        b.translate(pos.x, pos.y, pos.z);
        b.y1 = super::geom::round5(b.y1);
        let min_x = (rel.x1 as f64 + pos.x) as i32;
        let min_y = (rel.y1 as f64 + pos.y - 1.0) as i32;
        let min_z = (rel.z1 as f64 + pos.z) as i32;
        let max_x = (rel.x2 as f64 + pos.x).ceil() as i32;
        let max_y = (rel.y2 as f64 + pos.y).ceil() as i32;
        let max_z = (rel.z2 as f64 + pos.z).ceil() as i32;
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                for z in min_z..=max_z {
                    let id = ba.block_id(x, y, z, Layer::MostSolid);
                    if id == 0 {
                        continue;
                    }
                    for cb in ba.collision_boxes(x, y, z, id) {
                        let hit = if also_check_touch {
                            b.intersects_or_touches_offset(&cb, x as f64, y as f64, z as f64)
                        } else {
                            b.intersects_offset(&cb, x as f64, y as f64, z as f64)
                        };
                        if hit {
                            return Some(cb.offset_copy_double(x as f64, y as f64, z as f64));
                        }
                    }
                }
            }
        }
        None
    }
}

/// `BlockPos.IterateHorizontalOffsets(i)` applied cumulatively.
fn iterate_horizontal_offsets(pos: &mut (i32, i32, i32), i: i32) {
    pos.2 += ((i + 1) & 2) - 1;
    pos.0 += ((i % 3) & 1) - i / 2;
}

/// One `OnPhysicsTick(dt)` of `EntityBehaviorControlledPhysics`.
pub fn physics_tick(
    cfg: &PhysicsConfig,
    st: &mut PhysicsState,
    ba: &BlockAccess<'_>,
    env: &dyn PhysicsEnv,
    tester: &mut CollisionTester,
    dt: f32,
) -> PhysicsEvents {
    let mut events = PhysicsEvents::default();
    // `ApplyTests` throws on NaN position/motion; the server tick catches it
    // and the entity simply does not move this tick.
    let finite = |v: Vec3d| v.x.is_finite() && v.y.is_finite() && v.z.is_finite();
    if !finite(st.pos) || !finite(st.motion) || !finite(st.controls.walk_vector) || !finite(st.controls.fly_vector) {
        st.motion = Vec3d::ZERO;
        st.controls.walk_vector = Vec3d::ZERO;
        st.controls.fly_vector = Vec3d::ZERO;
        return events;
    }
    // SetState
    st.prev_pos = st.pos;
    st.prev_prev_y_motion = st.prev_y_motion;
    st.prev_y_motion = st.motion.y;
    st.on_ground_before = st.on_ground;
    st.feet_in_liquid_before = st.feet_in_liquid;
    st.swimming_before = st.swimming;
    // MotionAndCollision
    apply_modules(cfg, st, ba, env, dt, &mut events);
    // ApplyTests
    tester.collided.clear();
    apply_tests(cfg, st, ba, tester, dt, &mut events);
    events.collided = std::mem::take(&mut tester.collided);
    st.first_tick = false;
    events
}

fn apply_modules(
    cfg: &PhysicsConfig,
    st: &mut PhysicsState,
    ba: &BlockAccess<'_>,
    env: &dyn PhysicsEnv,
    dt: f32,
    events: &mut PhysicsEvents,
) {
    // PModuleWind
    if st.controls.tries_to_move() && st.on_ground && !st.swimming {
        st.wind_accum += dt;
        if st.wind_accum > 5.0 {
            st.wind_accum = 0.0;
            update_wind_force(cfg, st, ba, env);
        }
        st.motion = st.motion + st.wind_force;
    }

    // PModuleOnGround
    let on_ground = st.on_ground && !st.swimming;
    if on_ground && st.og_anti_coyote <= 0.0 {
        st.og_coyote = 0.15;
    }
    let og_applicable = if st.og_coyote > 0.0 {
        if st.dmgkb {
            st.og_coyote = 0.0;
            st.og_anti_coyote = 0.16;
            on_ground
        } else {
            true
        }
    } else {
        on_ground
    };
    if og_applicable {
        st.og_coyote -= dt;
        if st.og_anti_coyote > 0.0 {
            st.og_anti_coyote = (st.og_anti_coyote - dt).max(0.0);
        }
        let below = ba.block(
            st.pos.x as i32,
            (st.pos.y - 0.05000000074505806) as i32,
            st.pos.z as i32,
            Layer::Default,
        );
        let below_drag = below.drag_multiplier as f64;
        let mut accum = (st.og_accum + dt).min(1.0);
        let frame_time = 1.0 / 60.0f32;
        let multiplier = walk_speed_multiplier(st, ba);
        let walk_x = st.controls.walk_vector.x * multiplier;
        let walk_z = st.controls.walk_vector.z * multiplier;
        let ground_drag = 1.0 - cfg.ground_drag_factor;
        while accum > frame_time {
            accum -= frame_time;
            if st.alive {
                st.og_motion_delta_x += (walk_x - st.og_motion_delta_x) * below_drag;
                st.og_motion_delta_z += (walk_z - st.og_motion_delta_z) * below_drag;
                st.motion.x += st.og_motion_delta_x;
                st.motion.z += st.og_motion_delta_z;
            }
            st.motion.x *= ground_drag;
            st.motion.z *= ground_drag;
        }
        st.og_accum = accum;
        if st.controls.jump && env.elapsed_ms() - st.og_last_jump_ms > 500 && st.alive {
            st.og_last_jump_ms = env.elapsed_ms();
            st.motion.y = (BASE_JUMP_FORCE * 1.0 / 60.0) as f64;
            events.jumped = true;
        }
    }

    // PModuleInLiquid
    if st.feet_in_liquid {
        if st.swimming && st.alive {
            handle_swimming(cfg, st, ba, dt);
        }
        // Flowing-liquid push vectors (`IBlockFlowing.GetPushVector`).
        let fluid = ba.block(
            st.pos.x as i32,
            st.pos.y as i32,
            st.pos.z as i32,
            Layer::Fluid,
        );
        if let Some(push) = super::liquid_push_vector(&fluid) {
            let below_solid_up = ba
                .block(
                    st.pos.x as i32,
                    st.pos.y as i32 - 1,
                    st.pos.z as i32,
                    Layer::Default,
                )
                .side_solid[4];
            if push.y >= 0.0 || !below_solid_up {
                st.motion = st.motion + push;
            }
        }
    }

    // PModuleInAir
    if ((!st.collided() && !st.feet_in_liquid) || st.controls.is_flying) && st.alive {
        if st.controls.is_flying {
            let fly = st.controls.fly_vector;
            let mut delta_y = fly.y;
            if st.controls.up || st.controls.down {
                let move_speed =
                    dt.min(0.2) * BASE_MOVE_SPEED * st.controls.movespeed_multiplier / 2.0;
                delta_y = (if st.controls.up { move_speed } else { 0.0 }
                    + if st.controls.down { -move_speed } else { 0.0 })
                    as f64;
            }
            if delta_y > 0.0 && st.pos.y % 32768.0 > 24576.0 {
                delta_y = 0.0;
            }
            st.motion = st.motion + Vec3d::new(fly.x, delta_y, fly.z);
        } else if st.controls.is_climbing {
            st.motion = st.motion + st.controls.walk_vector;
            st.motion
                .scale((1.0 - cfg.wall_drag_factor).powf((dt * 60.0) as f64));
        } else {
            let strength = (cfg.air_moving_strength * dt * 60.0) as f64;
            let w = st.controls.walk_vector;
            st.motion = st.motion + Vec3d::new(w.x * strength, w.y * strength, w.z * strength);
        }
    }

    // PModuleGravity
    let gravity_applicable = match cfg.habitat {
        Habitat::Air => false,
        Habitat::Sea | Habitat::Underwater if st.swimming => false,
        _ => {
            !(st.controls.is_flying && !st.controls.gliding)
                && !st.controls.is_climbing
                && st.apply_gravity
        }
    };
    if gravity_applicable
        && (!st.swimming || !st.controls.tries_to_move() || !st.alive)
        && st.pos.y > -100.0
    {
        let gravity = (cfg.gravity_per_second + (-0.014999999664723873 * st.motion.y).max(0.0))
            * if st.feet_in_liquid {
                0.33f32 as f64
            } else {
                1.0
            }
            * dt as f64;
        let glide = st.controls.glide_speed;
        st.motion.y -= gravity * (1.0 - 50.0 * glide * glide).clamp(0.0, 1.0);
    }

    // PModuleMotionDrag
    if st.feet_in_liquid || st.swimming {
        st.motion.scale(cfg.water_drag.powf(dt * 33.0) as f64);
    } else {
        st.motion.scale(cfg.air_drag.powf(dt * 33.0) as f64);
    }
    if st.controls.is_flying && !st.controls.gliding {
        st.motion.scale(AIR_DRAG_FLYING.powf(dt * 33.0) as f64);
    }

    // PModuleKnockback
    if st.dmgkb {
        if let Some(kb) = st.pending_knockback.take() {
            st.motion = st.motion + kb;
        }
        st.dmgkb = false;
    }
}

fn update_wind_force(
    cfg: &PhysicsConfig,
    st: &mut PhysicsState,
    ba: &BlockAccess<'_>,
    env: &dyn PhysicsEnv,
) {
    if !st.alive || !cfg.wind_affected {
        st.wind_force = Vec3d::ZERO;
        return;
    }
    if ba.rain_map_height(st.pos.x as i32, st.pos.z as i32) as f64 > st.pos.y {
        st.wind_force = Vec3d::ZERO;
        return;
    }
    let w = env.wind_speed_at(st.pos);
    let f =
        |v: f64| (v.abs() - 0.8).max(0.0) / 40.0 * v.signum() * if v == 0.0 { 0.0 } else { 1.0 };
    st.wind_force = Vec3d::new(f(w.x), f(w.y), f(w.z));
}

/// `PModuleInLiquid.HandleSwimming`.
fn handle_swimming(cfg: &PhysicsConfig, st: &mut PhysicsState, ba: &BlockAccess<'_>, dt: f32) {
    st.liquid_push = (st.liquid_push - 0.1 * dt * 60.0).max(1.0);
    let x = st.pos.x as i32;
    let y = st.pos.y as i32;
    let z = st.pos.z as i32;
    let in_block = ba.block(x, y, z, Layer::Fluid);
    let above = ba.block(x, y + 1, z, Layer::Fluid);
    let two_above = ba.block(x, y + 2, z, Layer::Fluid);
    let mut sub = ((st.pos.y as i32) as f32
        + in_block.liquid_level as f32 / 8.0
        + if above.is_liquid { 1.125 } else { 0.0 }
        + if two_above.is_liquid { 1.125 } else { 0.0 }
        - st.pos.y as f32
        - cfg.swimming_offset_y() as f32)
        .clamp(0.0, 1.0);
    sub = (sub + 0.075).min(1.0);
    let push = st.liquid_push;
    let fly = st.controls.fly_vector;
    let mut y_motion = if !st.controls.jump {
        fly.y * (1.0 + push) as f64 * 0.029999999329447746 * sub as f64
    } else {
        (0.005 * sub * dt * 60.0) as f64
    };
    if cfg.habitat == Habitat::Underwater && in_block.is_liquid && !above.is_liquid {
        let max_y =
            (st.pos.y as i32) as f32 + in_block.liquid_level as f32 / 8.0 - cfg.collision_box.y2;
        if st.pos.y > max_y as f64 {
            y_motion = -(st.pos.y - max_y as f64).clamp(0.0, 0.05);
        }
    }
    let s = cfg.swim_speed as f64;
    st.motion = st.motion
        + Vec3d::new(
            s * fly.x * (1.0 + push) as f64 * 0.029999999329447746,
            s * y_motion,
            s * fly.z * (1.0 + push) as f64 * 0.029999999329447746,
        );
}

/// `EntityAgent.GetWalkSpeedMultiplier(groundDragFactor)`.
fn walk_speed_multiplier(st: &PhysicsState, ba: &BlockAccess<'_>) -> f64 {
    let y1 = (st.pos.y - 0.05000000074505806) as i32;
    let y2 = (st.pos.y + 0.009999999776482582) as i32;
    let below = ba.block(st.pos.x as i32, y1, st.pos.z as i32, Layer::Default);
    let inside = ba.block(st.pos.x as i32, y2, st.pos.z as i32, Layer::Default);
    let mut multiplier = (if st.controls.sneak {
        SNEAK_SPEED_MULTIPLIER
    } else {
        1.0
    }) * if st.controls.sprint {
        SPRINT_SPEED_MULTIPLIER
    } else {
        1.0
    };
    if st.feet_in_liquid {
        multiplier /= 2.5;
    }
    multiplier
        * (below.walk_speed_multiplier
            * if y1 == y2 {
                1.0
            } else {
                inside.walk_speed_multiplier
            }) as f64
}

fn apply_tests(
    cfg: &PhysicsConfig,
    st: &mut PhysicsState,
    ba: &BlockAccess<'_>,
    tester: &mut CollisionTester,
    dt: f32,
    events: &mut PhysicsEvents,
) {
    let dt_factor = dt * 60.0;
    let cbox = cfg.collision_box;
    st.controls.is_climbing = false;
    st.climbing_on_face = None;
    st.climbing_into_face = None;

    if cfg.can_climb {
        let can_climb_anywhere = cfg.can_climb_anywhere && st.alive;
        let layer = if can_climb_anywhere {
            Layer::Default
        } else {
            Layer::Solid
        };
        let height = (cbox.y2 as f64).ceil() as i32;
        let entity_box = Cuboidd::from_rel(&cbox, st.pos);
        let mut tmp = (st.pos.x as i32, 0, st.pos.z as i32);
        for dy in 0..height {
            tmp.1 = st.pos.y as i32 + dy;
            let in_block = ba.block(tmp.0, tmp.1, tmp.2, layer);
            if !in_block.climbable && !can_climb_anywhere {
                continue;
            }
            for cb in ba.collision_boxes(tmp.0, tmp.1, tmp.2, in_block.id) {
                let distance = entity_box.shortest_distance_from_block_box(&cb, tmp);
                st.controls.is_climbing |= distance < cfg.climb_touch_distance as f64;
                if st.controls.is_climbing {
                    st.climbing_on_face = None;
                    break;
                }
            }
        }
        let walk = st.controls.walk_vector;
        if can_climb_anywhere && walk.length_sq() > 1e-5 {
            if let Some(face) = facing_from_vector(walk.x, walk.y, walk.z) {
                let n = super::geom::FACE_NORMALS[face];
                let selfy = st.pos.y + n.1 as f64;
                let p = (
                    st.pos.x as i32 + n.0,
                    st.pos.y as i32 + n.1,
                    st.pos.z as i32 + n.2,
                );
                let id = ba.block_id(p.0, p.1, p.2, Layer::Default);
                let boxes = ba.collision_boxes(p.0, p.1, p.2, id);
                if boxes.is_empty() {
                    st.climbing_into_face = None;
                } else {
                    let max_y2 = boxes.iter().map(|b| b.y2).fold(f32::MIN, f32::max) as f64;
                    st.climbing_into_face = if !st.on_ground
                        || max_y2
                            > cfg.climb_anywhere_step_threshold as f64 + selfy
                                - (selfy as i32) as f64
                    {
                        Some(face)
                    } else {
                        None
                    };
                }
            }
        }
        if !st.controls.is_climbing && !st.controls.is_stepping {
            let touch = cfg.climb_touch_distance as f64;
            let base_y = st.pos.y as i32;
            'outer: for i2 in 0..4 {
                iterate_horizontal_offsets(&mut tmp, i2);
                for dy2 in 0..height {
                    tmp.1 = base_y + dy2;
                    let in_block = ba.block(tmp.0, tmp.1, tmp.2, layer);
                    if !in_block.climbable && !can_climb_anywhere {
                        continue;
                    }
                    for cb in ba.collision_boxes(tmp.0, tmp.1, tmp.2, in_block.id) {
                        let distance = entity_box.shortest_distance_from_block_box(&cb, tmp);
                        let low = !(cb.y2 as f64
                            > cfg.climb_anywhere_step_threshold as f64 + st.pos.y
                                - (st.pos.y as i32) as f64)
                            && st.on_ground;
                        if low || !(distance < touch) {
                            continue;
                        }
                        st.controls.is_climbing = true;
                        // `BlockFacing.HORIZONTALS` = N, E, S, W.
                        st.climbing_on_face = Some(i2 as usize);
                        break 'outer;
                    }
                }
            }
        }
    }

    // Non-remote integration.
    if st.controls.is_climbing && st.controls.walk_vector.y == 0.0 {
        st.motion.y = if st.controls.sneak {
            (-cfg.climb_up_speed as f64).max(st.motion.y - cfg.climb_up_speed as f64)
        } else {
            st.motion.y
        };
        if st.controls.jump {
            st.motion.y = (cfg.climb_down_speed * dt * 60.0) as f64;
        }
    }
    let next_x = st.motion.x * dt_factor as f64 + st.pos.x;
    let next_y = st.motion.y * dt_factor as f64 + st.pos.y;
    let next_z = st.motion.z * dt_factor as f64 + st.pos.z;
    let move_delta = Vec3d::new(
        st.motion.x * dt_factor as f64,
        st.prev_y_motion * dt_factor as f64,
        st.motion.z * dt_factor as f64,
    );
    let col = tester.apply_terrain_collision(
        ba,
        &cbox,
        st.pos,
        st.motion,
        dt_factor,
        0.0,
        cfg.collision_y_extra,
        st.collided_vertically,
    );
    st.collided_vertically = col.collided_vertically;
    st.collided_horizontally = col.collided_horizontally;
    let mut new_pos = col.new_pos;
    st.controls.is_stepping =
        handle_stepping(cfg, st, ba, tester, move_delta, dt_factor, &mut new_pos);
    // HandleSneaking: creatures never sneak.
    let x = st.pos.x as i32;
    let y = st.pos.y as i32;
    let z = st.pos.z as i32;
    if st.collided_horizontally
        && !st.controls.is_climbing
        && !st.controls.is_stepping
        && cfg.habitat != Habitat::Underwater
    {
        let lvl = |yy: f64| ba.block(x, yy as i32, z, Layer::Fluid).liquid_level;
        if lvl(st.pos.y + 0.5) >= 7 || lvl(st.pos.y) >= 7 || lvl(st.pos.y - 0.05) >= 7 {
            st.motion.y += 0.2 * dt as f64;
            st.controls.is_stepping = true;
        } else {
            let abs_x = st.motion.x.abs();
            let abs_z = st.motion.z.abs();
            if abs_x > abs_z {
                if abs_z < 0.001 {
                    st.motion.z += if st.motion.z < 0.0 { -0.0025 } else { 0.0025 };
                }
            } else if abs_x < 0.001 {
                st.motion.x += if st.motion.x < 0.0 { -0.0025 } else { 0.0025 };
            }
        }
    }
    let half_width = cbox.width() / 2.0;
    let sign = |v: f64| {
        if v > 0.0 {
            1.0f32
        } else if v < 0.0 {
            -1.0
        } else {
            0.0
        }
    };
    if ba.is_not_traversable(
        next_x + (half_width * sign(st.motion.x)) as f64,
        y as f64,
        z as f64,
    ) {
        new_pos.x = st.pos.x;
    }
    if ba.is_not_traversable(x as f64, next_y, z as f64) {
        new_pos.y = st.pos.y;
    }
    if ba.is_not_traversable(
        x as f64,
        y as f64,
        next_z + (half_width * sign(st.motion.z)) as f64,
    ) {
        new_pos.z = st.pos.z;
    }
    st.pos = new_pos;
    if (next_x < new_pos.x && st.motion.x < 0.0) || (next_x > new_pos.x && st.motion.x > 0.0) {
        st.motion.x = 0.0;
    }
    if (next_y < new_pos.y && st.motion.y < 0.0) || (next_y > new_pos.y && st.motion.y > 0.0) {
        st.motion.y = 0.0;
    }
    if (next_z < new_pos.z && st.motion.z < 0.0) || (next_z > new_pos.z && st.motion.z > 0.0) {
        st.motion.z = 0.0;
    }

    let falling = st.prev_y_motion <= 0.0;
    let pos_x = st.pos.x as i32;
    let pos_y = st.pos.y as i32;
    let pos_z = st.pos.z as i32;
    let swimming_y = (st.pos.y + cfg.swimming_offset_y()) as i32;
    let block_fluid = ba.block(pos_x, pos_y, pos_z, Layer::Fluid);
    let middle = if swimming_y == pos_y {
        std::sync::Arc::clone(&block_fluid)
    } else {
        ba.block(pos_x, swimming_y, pos_z, Layer::Fluid)
    };
    st.swimming = middle.is_liquid;
    st.on_ground =
        (st.collided_vertically && falling && !st.controls.is_climbing) || st.controls.is_stepping;
    if block_fluid.is_liquid {
        let above = ba.block(pos_x, pos_y + 1, pos_z, Layer::Fluid);
        st.feet_in_liquid = ((block_fluid.liquid_level + if above.liquid_level > 0 { 1 } else { 0 })
            as f32
            / 8.0) as f64
            >= st.pos.y - (st.pos.y as i32) as f64;
        st.in_lava = block_fluid.liquid_code.as_deref() == Some("lava");
        if !st.feet_in_liquid_before && st.feet_in_liquid && !st.first_tick {
            events.collided_with_liquid = true;
        }
    } else {
        st.feet_in_liquid = false;
        st.in_lava = false;
    }
    if !st.on_ground_before && st.on_ground {
        events.fell_to_ground = Some((
            st.position_before_falling,
            st.prev_prev_y_motion.min(st.prev_y_motion),
        ));
    }
    if (st.swimming_before || st.feet_in_liquid_before) && !st.swimming && !st.feet_in_liquid {
        events.exited_liquid = true;
    }
    if !falling || st.on_ground || st.controls.is_climbing {
        st.position_before_falling = st.pos;
    }

    // Traversed blocks for OnEntityInside (uses the tester's last box).
    events.traversed = traversed_blocks(ba, &tester.entity_box);
}

/// Blocks inside an entity box (`ApplyTests` traversed set), sorted by
/// position, for `Block.OnEntityInside`.
pub fn traversed_blocks(ba: &BlockAccess<'_>, b: &Cuboidd) -> Vec<((i32, i32, i32), i32)> {
    let mut out = Vec::new();
    let x_max = (b.x2 - 0.009) as i32;
    let y_max = (b.y2 - 0.009) as i32;
    let z_max = (b.z2 - 0.009) as i32;
    let x_min = (b.x1 + 0.009) as i32;
    let z_min = (b.z1 + 0.009) as i32;
    for y2 in ((b.y1 + 0.009) as i32)..=y_max {
        for x2 in x_min..=x_max {
            for z2 in z_min..=z_max {
                let id = ba.block_id(x2, y2, z2, Layer::Default);
                if id != 0 {
                    out.push(((x2, y2, z2), id));
                }
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// `HandleSteppingOnBlocks`.
fn handle_stepping(
    cfg: &PhysicsConfig,
    st: &mut PhysicsState,
    ba: &BlockAccess<'_>,
    tester: &mut CollisionTester,
    move_delta: Vec3d,
    dt_fac: f32,
    new_pos: &mut Vec3d,
) -> bool {
    let walk = st.controls.walk_vector;
    if walk.x == 0.0 && walk.z == 0.0 {
        return false;
    }
    if (!st.on_ground && !st.swimming) || cfg.habitat == Habitat::Underwater {
        return false;
    }
    let mut stepping_box = Cuboidd::from_rel(&cfg.collision_box, st.pos);
    stepping_box.y2 = (stepping_box.y1 + cfg.step_height as f64).max(stepping_box.y2);
    let Some(steppable) =
        find_steppable_collision_box(cfg, ba, tester, &stepping_box, move_delta.y, walk)
    else {
        return false;
    };
    let mut test_motion = move_delta;
    if try_step(
        cfg,
        st,
        ba,
        tester,
        test_motion,
        dt_fac,
        Some(steppable),
        &stepping_box,
        new_pos,
    ) {
        return true;
    }
    test_motion.z = 0.0;
    let s2 = find_steppable_collision_box(
        cfg,
        ba,
        tester,
        &stepping_box,
        move_delta.y,
        Vec3d::new(walk.x, walk.y, 0.0),
    );
    if try_step(
        cfg,
        st,
        ba,
        tester,
        test_motion,
        dt_fac,
        s2,
        &stepping_box,
        new_pos,
    ) {
        return true;
    }
    test_motion = Vec3d::new(0.0, move_delta.y, move_delta.z);
    let s3 = find_steppable_collision_box(
        cfg,
        ba,
        tester,
        &stepping_box,
        move_delta.y,
        Vec3d::new(0.0, walk.y, walk.z),
    );
    try_step(
        cfg,
        st,
        ba,
        tester,
        test_motion,
        dt_fac,
        s3,
        &stepping_box,
        new_pos,
    )
}

#[allow(clippy::too_many_arguments)]
fn try_step(
    cfg: &PhysicsConfig,
    st: &mut PhysicsState,
    ba: &BlockAccess<'_>,
    tester: &mut CollisionTester,
    move_delta: Vec3d,
    dt_fac: f32,
    steppable: Option<Cuboidd>,
    entity_box: &Cuboidd,
    new_pos: &mut Vec3d,
) -> bool {
    let Some(steppable) = steppable else {
        return false;
    };
    let height_diff = steppable.y2 - entity_box.y1 + 0.03;
    let step_pos = new_pos.offset(move_delta.x, height_diff, move_delta.z);
    if !CollisionTester::is_colliding(ba, &cfg.collision_box, step_pos, false) {
        st.pos.y += (cfg.step_up_speed * dt_fac) as f64;
        let col = tester.apply_terrain_collision(
            ba,
            &cfg.collision_box,
            st.pos,
            st.motion,
            dt_fac,
            1.0,
            1.0,
            st.collided_vertically,
        );
        st.collided_vertically = col.collided_vertically;
        st.collided_horizontally = col.collided_horizontally;
        *new_pos = col.new_pos;
        return true;
    }
    false
}

/// `FindSteppableCollisionBox` over the tester's current box list.
fn find_steppable_collision_box(
    cfg: &PhysicsConfig,
    ba: &BlockAccess<'_>,
    tester: &CollisionTester,
    entity_box: &Cuboidd,
    motion_y: f64,
    walk: Vec3d,
) -> Option<Cuboidd> {
    let mut steppable: Option<Cuboidd> = None;
    let entity_height = cfg.collision_box.height();
    for i in 0..tester.list.cuboids.len() {
        let block = ba.table.get(tester.list.blocks[i]);
        if let Some(first) = block.collision_boxes.first() {
            if !block.can_step && entity_height < 5.0 * first.height() {
                continue;
            }
        }
        let pos = tester.list.positions[i];
        if !block.side_solid[4] && !block.side_solid[5] {
            let below = ba.block(pos.0, pos.1 - 1, pos.2, Layer::MostSolid);
            if let Some(first) = below.collision_boxes.first() {
                if !below.can_step && entity_height < 5.0 * first.height() {
                    continue;
                }
            }
        }
        let cb = tester.list.cuboids[i];
        let intersect = aabb_intersect(&cb, entity_box, walk);
        if intersect != Intersect::NoIntersect {
            if (intersect == Intersect::Stuck && !block.allow_step_when_stuck)
                || (intersect == Intersect::IntersectY && motion_y > 0.0)
            {
                return None;
            }
            let height_diff = cb.y2 - entity_box.y1;
            if height_diff > 0.0
                && height_diff <= cfg.step_height as f64
                && steppable.map_or(true, |s| s.y2 < cb.y2)
            {
                steppable = Some(cb);
            }
        }
    }
    steppable
}
