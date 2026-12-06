//! `AiTaskFlyWander`, `AiTaskFlyCircle` and `AiTaskFlyCircleIfEntity`.
//!
//! These are the erel's flight primitives: they write `Controls.WalkVector`
//! and yaw directly (vanilla flying agents have `ApplyGravity == false` but
//! `IsFlying == false`, so `PModuleInAir` integrates the walk vector).

use crate::ai::geom::{angle_rad_distance, Vec3d};
use crate::ai::pathfind::Callbacks;
use crate::ai::{Distribution, NatFloat};
use crate::ai::task::{project_to_dimension, AiAction, AiTask, Cfg, Cx, Targetable, TaskBase};
use crate::dimensions::{dimension_of_y, local_y, DIMENSION_BLOCKS};

/// `entity.Pos.Dimension`.
fn dimension(cx: &Cx<'_, '_>) -> i32 {
    dimension_of_y(cx.me.phys.pos.y)
}

/// `EntityPos.XYZ`: the dimension-less position vanilla does its maths on.
fn local(pos: Vec3d) -> Vec3d {
    Vec3d::new(pos.x, local_y(pos.y), pos.z)
}

/// `EntityErel.ChangeDimension(dim)` + `ChangeEntityDimensionOnClient`.
fn change_dimension(cx: &mut Cx<'_, '_>, dim: i32) {
    let from = cx.me.phys.pos;
    cx.me.phys.pos = project_to_dimension(from, dim);
    cx.w.emit(cx.me.id, AiAction::ChangeDimension { from, dimension: dim });
}

/// `AiTaskFlyWander`.
pub struct FlyWander {
    pub base: TaskBase,
    stay_near_spawn: bool,
    radius: f32,
    height: f32,
    min_distance: f32,
    move_speed: f32,
    target_range: f32,
    desired_y: f64,
    spawn_pos: Option<Vec3d>,
    target_pos: Vec3d,
}

impl FlyWander {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        Self {
            base,
            stay_near_spawn: c.bool("stayNearSpawn", false),
            radius: c.f32("radius", 10.0),
            height: c.f32("height", 5.0),
            min_distance: c.f32("minDistance", 10.0),
            move_speed: c.f32("moveSpeed", 0.04),
            target_range: c.f32("targetTolerangeRange", 15.0),
            desired_y: 0.0,
            spawn_pos: None,
            target_pos: Vec3d::ZERO,
        }
    }

    fn load_spawn(&mut self, cx: &mut Cx<'_, '_>) {
        if let Some(pos) = self.spawn_pos {
            return;
        }
        let pos = cx.me.spawn_pos.unwrap_or(cx.me.phys.pos);
        self.spawn_pos = Some(pos);
        if cx.me.spawn_pos.is_none() {
            cx.me.spawn_pos = Some(pos);
        }
    }

    fn readjust_height(&mut self, cx: &mut Cx<'_, '_>) {
        let pos = cx.me.phys.pos;
        let mut terrain = cx.w.env.terrain_height(pos.x as i32, pos.z as i32);
        let mut tries = 10;
        while tries > 0 && cx.w.ba.block(pos.x as i32, terrain, pos.z as i32, crate::ai::blocks::Layer::FluidOrSolid).is_liquid {
            terrain += 1;
            tries -= 1;
        }
        // Vanilla compares this with the dimension-less `Pos.Y`; the body
        // keeps internal Y.
        self.desired_y = f64::from(terrain) + f64::from(self.height)
            + f64::from(DIMENSION_BLOCKS * dimension(cx));
    }

    /// Shared with `AiTaskFlyLeave`.
    pub fn allow_execute(&self) -> bool {
        true
    }
}

impl AiTask for FlyWander {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }

    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        self.base.cooldown_until_ms < cx.w.elapsed_ms
    }

    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.load_spawn(cx);
        let from = if self.stay_near_spawn {
            self.spawn_pos.unwrap_or(cx.me.phys.pos)
        } else {
            cx.me.phys.pos
        };
        let mut dx = 0.0;
        let mut dz = 0.0;
        for _ in 0..10 {
            let yaw = cx.w.rng.next_f32() * std::f32::consts::TAU;
            dx = f64::from(self.radius) * f64::from(yaw.sin());
            dz = f64::from(self.radius) * f64::from(yaw.cos());
            let candidate = Vec3d::new(from.x + dx, from.y, from.z + dz);
            let ex = candidate.x - cx.me.phys.pos.x;
            let ez = candidate.z - cx.me.phys.pos.z;
            if ex * ex + ez * ez > f64::from(self.min_distance * self.min_distance) {
                break;
            }
        }
        self.target_pos = Vec3d::new(from.x + dx, from.y, from.z + dz);
        self.readjust_height(cx);
    }

    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        if cx.me.phys.on_ground || cx.w.rng.next_double() < 0.03 {
            self.readjust_height(cx);
        }
        let y_mot = (self.desired_y - cx.me.phys.pos.y).clamp(-0.2, 0.2);
        let dx = self.target_pos.x - cx.me.phys.pos.x;
        let dz = self.target_pos.z - cx.me.phys.pos.z;
        let target_yaw = (dx.atan2(dz)) as f32;
        cx.me.phys.yaw += angle_rad_distance(cx.me.phys.yaw, target_yaw) * dt;
        // `WalkVector.Set(sinYaw, yMot, cosYaw)` then `Mul(moveSpeed)`.
        let mut v = Vec3d::new(
            f64::from(cx.me.phys.yaw.sin()),
            y_mot,
            f64::from(cx.me.phys.yaw.cos()),
        ) * f64::from(self.move_speed);
        if y_mot < 0.0 {
            v = v * 0.5;
        }
        if cx.me.phys.swimming {
            v.y = f64::from(2.0 * self.move_speed);
            cx.me.phys.controls.fly_vector.y = f64::from(2.0 * self.move_speed);
        }
        cx.me.phys.controls.walk_vector = v;
        cx.me.phys.alive && dx * dx + dz * dz > f64::from(self.target_range * self.target_range)
    }
}

/// `AiTaskFlyCircle`.
pub struct FlyCircle {
    pub base: TaskBase,
    stay_near_spawn: bool,
    min_radius: f32,
    max_radius: f32,
    height: f32,
    move_speed: f32,
    direction: f32,
    direction_change_cooldown: f32,
    desired_radius: f64,
    desired_y: f64,
    center: Vec3d,
}

impl FlyCircle {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        Self {
            base,
            stay_near_spawn: c.bool("stayNearSpawn", false),
            min_radius: c.f32("minRadius", 10.0),
            max_radius: c.f32("maxRadius", 20.0),
            height: c.f32("height", 5.0),
            move_speed: c.f32("moveSpeed", 0.04),
            direction: if c.str("direction").unwrap_or("left") == "left" {
                1.0
            } else {
                -1.0
            },
            direction_change_cooldown: 60.0,
            desired_radius: 0.0,
            desired_y: 0.0,
            center: Vec3d::ZERO,
        }
    }

    fn update_fly_height(&mut self, cx: &mut Cx<'_, '_>) {
        let pos = cx.me.phys.pos;
        let mut terrain = cx.w.env.terrain_height(pos.x as i32, pos.z as i32);
        let mut tries = 10;
        // `dim = 32768 * entity.Pos.Dimension` on the liquid probe.
        let dim = DIMENSION_BLOCKS * dimension(cx);
        while tries > 0 && cx.w.ba.block(pos.x as i32, terrain + dim, pos.z as i32, crate::ai::blocks::Layer::FluidOrSolid).is_liquid {
            terrain += 1;
            tries -= 1;
        }
        // `desiredYPos` is compared with the dimension-less `Pos.Y`; the
        // body keeps internal Y, so the target height carries the offset.
        self.desired_y = f64::from(terrain) + f64::from(self.height) + f64::from(dim);
    }

    pub fn set_center(&mut self, center: Vec3d) {
        self.center = center;
    }

    pub fn center(&self) -> Vec3d {
        self.center
    }
}

impl AiTask for FlyCircle {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }

    fn should_execute(&mut self, _cx: &mut Cx<'_, '_>) -> bool {
        true
    }

    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.desired_radius = f64::from(
            self.min_radius + cx.w.rng.next_f32() * (self.max_radius - self.min_radius),
        );
        if self.stay_near_spawn {
            self.center = cx.me.spawn_pos.unwrap_or(cx.me.phys.pos);
        } else {
            let yaw = cx.w.rng.next_f32() * std::f32::consts::TAU;
            self.center = Vec3d::new(
                cx.me.phys.pos.x + self.desired_radius * f64::from(yaw.sin()),
                cx.me.phys.pos.y,
                cx.me.phys.pos.z + self.desired_radius * f64::from(yaw.cos()),
            );
        }
        self.update_fly_height(cx);
    }

    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        // `(int)CenterPos.Y / 32768 != entity.Pos.Dimension`.
        if (self.center.y as i32) / DIMENSION_BLOCKS != dimension(cx) {
            return false;
        }
        if cx.me.phys.on_ground || cx.w.rng.next_double() < 0.03 {
            self.update_fly_height(cx);
        }
        let y_mot = (self.desired_y - cx.me.phys.pos.y).clamp(-0.33, 0.33);
        let dx = cx.me.phys.pos.x - self.center.x;
        let dz = cx.me.phys.pos.z - self.center.z;
        let current_radius = (dx * dx + dz * dz).sqrt();
        let offs = self.desired_radius - current_radius;
        let mut target_yaw =
            (dx.atan2(dz)) as f32 + std::f32::consts::FRAC_PI_2 + 0.1 * self.direction;
        if offs < -1.0 {
            target_yaw += ((0.0 - offs) / 13.0).clamp(0.0, std::f64::consts::FRAC_PI_2) as f32;
        }
        if offs > 1.0 {
            target_yaw -= (offs / 13.0).clamp(0.0, std::f64::consts::FRAC_PI_2) as f32;
        }
        cx.me.phys.yaw = target_yaw;
        let bla = (offs / 20.0).clamp(-1.0, 1.0) as f32;
        let cos = f64::from((cx.me.phys.yaw - bla).cos());
        let sin = f64::from((cx.me.phys.yaw - bla).sin());
        let mut v = Vec3d::new(sin, y_mot, cos) * f64::from(self.move_speed);
        if y_mot < 0.0 {
            v = v * 0.5;
        }
        if cx.me.phys.swimming {
            v.y = f64::from(2.0 * self.move_speed);
            cx.me.phys.controls.fly_vector.y = f64::from(2.0 * self.move_speed);
        }
        cx.me.phys.controls.walk_vector = v;
        let speed = cx.me.phys.motion.length();
        if speed > 0.01 {
            cx.me.phys.roll = (-cx.me.phys.motion.y / speed).clamp(-1.0, 1.0).asin() as f32;
        }
        self.direction_change_cooldown = (self.direction_change_cooldown - dt).max(0.0);
        if cx.me.phys.collided_horizontally && self.direction_change_cooldown <= 0.0 {
            self.direction_change_cooldown = 2.0;
            self.direction *= -1.0;
        }
        cx.me.phys.alive
    }
}

/// `AiTaskFlyCircleIfEntity`: circle the spawn while a targetable player is
/// within the horizontal/vertical seeking ranges of it.
pub struct FlyCircleIfEntity {
    pub circle: FlyCircle,
    pub t: Targetable,
    seeking_range_hor: f32,
    seeking_range_ver: f32,
    last_check_ms: i64,
}

impl FlyCircleIfEntity {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        Self {
            circle: FlyCircle::new(base, c),
            t: Targetable::new(c, false),
            seeking_range_hor: c.f32("seekingRangeHor", 25.0),
            seeking_range_ver: c.f32("seekingRangeVer", 25.0),
            last_check_ms: 0,
        }
    }
}

impl AiTask for FlyCircleIfEntity {
    fn base(&self) -> &TaskBase {
        self.circle.base()
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        self.circle.base_mut()
    }

    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        let center = cx.me.spawn_pos.unwrap_or(cx.me.phys.pos);
        self.circle.set_center(center);
        let now = cx.w.elapsed_ms;
        if self.circle.base().cooldown_until_ms > now {
            return false;
        }
        self.circle.base_mut().cooldown_until_ms = now + 1000;
        if !self.circle.base().preconditions_satisfied(cx) {
            return false;
        }
        let cxr: &Cx<'_, '_> = cx;
        let found = cxr.w.nearest_entity_around(
            center,
            self.seeking_range_hor,
            self.seeking_range_ver,
            |view| view.is_player() && view.interactable && view.alive,
        );
        self.t.target_entity = found;
        found.is_some()
    }

    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        // Vanilla `AiTaskFlyCircle.ShouldExecute` always returns true, and
        // `StartExecute` uses `CenterPos` set by the subclass.
        self.circle.start_execute(cx);
    }

    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.circle.continue_execute(cx, dt) {
            return false;
        }
        let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        let center = self.circle.center();
        let dx = target.pos.x - center.x;
        let dz = target.pos.z - center.z;
        dx * dx + dz * dz <= f64::from(self.seeking_range_hor * self.seeking_range_hor)
            && dimension_of_y(target.pos.y) == dimension(cx)
    }
}

/// `AiTaskFlyLeave`: only runs when the erel has been annoyed.
pub struct FlyLeave {
    pub wander: FlyWander,
    allow_execute: bool,
}

impl FlyLeave {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        Self {
            wander: FlyWander::new(base, c),
            allow_execute: false,
        }
    }
}

impl AiTask for FlyLeave {
    fn base(&self) -> &TaskBase {
        self.wander.base()
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        self.wander.base_mut()
    }

    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        self.allow_execute && self.wander.should_execute(cx)
    }

    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.wander.start_execute(cx);
    }

    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        self.wander.continue_execute(cx, dt)
    }

    fn set_allow_execute(&mut self, allow: bool) {
        self.allow_execute = allow;
    }
}


/// `AiTaskFlyCircleTarget`: circles the current target.
pub struct FlyCircleTarget {
    pub circle: FlyCircle,
    pub t: Targetable,
    seeking_range_hor: f32,
    seeking_range_ver: f32,
    cooldown_ms: i64,
    retention_ms: i64,
}

impl FlyCircleTarget {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        let mut t = Targetable::new(c, false);
        t.dimension_corrected = true;
        Self {
            circle: FlyCircle::new(base, c),
            t,
            seeking_range_hor: c.f32("seekingRangeHor", 25.0),
            seeking_range_ver: c.f32("seekingRangeVer", 25.0),
            cooldown_ms: i64::from(c.i32("cooldownMs", 1000)),
            retention_ms: i64::from(c.i32("targetRetentionTimeSec", 30)) * 1000,
        }
    }

    fn search(&mut self, cx: &mut Cx<'_, '_>) {
        let sel = cx.me.cfg.selection_box;
        let pos = cx
            .me
            .phys
            .pos
            .offset(0.0, (sel.y2 / 2.0) as f64, 0.0)
            .ahead((sel.x_size() / 2.0) as f64, 0.0, cx.me.phys.yaw);
        let range = self.seeking_range_hor;
        let cxr: &Cx<'_, '_> = cx;
        let find = |pos: Vec3d| {
            cxr.w.nearest_entity_around(pos, range, self.seeking_range_ver, |view| {
                self.t.is_targetable(cxr, view, range, true)
                    && self
                        .t
                        .has_direct_contact(cxr, view, range, self.seeking_range_ver)
            })
        };
        let mut found = find(pos);
        if found.is_none() {
            // `pos.Y += dimensionOffset(CurrentDimension, OtherDimension)`.
            let current = dimension(cxr);
            let other = if current != 0 { 0 } else { crate::dimensions::ALT_WORLD };
            found = find(pos.offset(0.0, f64::from((other - current) * DIMENSION_BLOCKS), 0.0));
        }
        self.t.target_entity = found;
    }
}

impl AiTask for FlyCircleTarget {
    fn base(&self) -> &TaskBase {
        self.circle.base()
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        self.circle.base_mut()
    }

    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        let now = cx.w.elapsed_ms;
        if self.circle.base().cooldown_until_ms > now {
            return false;
        }
        self.circle.base_mut().cooldown_until_ms = now + self.cooldown_ms;
        if !self.circle.base().preconditions_satisfied(cx) {
            return false;
        }
        if now - self.t.attacked_by_entity_ms > self.retention_ms {
            self.t.attacked_by_entity = None;
        }
        let cxr: &Cx<'_, '_> = cx;
        if self.t.should_retaliate_for_range(cxr, 15.0, true) {
            self.t.target_entity = self.t.attacked_by_entity;
        } else {
            self.search(cx);
        }
        self.t.target_entity.is_some()
    }

    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        // `timeSwitchToNormalWorld()`.
        if dimension(cx) != 0 {
            change_dimension(cx, 0);
        }
        let center = self
            .t
            .target_entity
            .and_then(|id| cx.w.view(id).cloned())
            .map(|target| target.pos);
        self.circle.start_execute(cx);
        if let Some(center) = center {
            // `CenterPos.Y += dimensionOffset(TargetDimension, CurrentDimension)`.
            self.circle.set_center(project_to_dimension(center, dimension(cx)));
        }
    }

    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        self.circle
            .set_center(project_to_dimension(target.pos, dimension(cx)));
        self.circle.continue_execute(cx, dt)
    }
}

struct ProjectileConfig {
    code: String,
    damage: f32,
    damage_type: String,
    damage_tier: i32,
    quantity: NatFloat,
    left_to_fire: i32,
}

/// `AiTaskFireFeathersAttack`: circles the spawn and fires erel projectiles.
pub struct FireFeathersAttack {
    pub circle: FlyCircle,
    pub t: Targetable,
    enabled: bool,
    seeking_range_hor: f32,
    seeking_range_ver: f32,
    fire_after_ms: i32,
    duration_ms: i32,
    projectile_configs: Vec<ProjectileConfig>,
    accum: f32,
    projectiles_fired: bool,
    min_vertical_distance: f32,
    min_horizontal_distance: f32,
    global_attack_cooldown_ms: i64,
}

impl FireFeathersAttack {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        let mut projectile_configs = Vec::new();
        if let Some(serde_json::Value::Array(configs)) = c.get("projectileConfigs") {
            for config in configs {
                let cfg = Cfg(config);
                projectile_configs.push(ProjectileConfig {
                    code: cfg.str("code").unwrap_or("erelprojectile-small-usable").to_string(),
                    damage: cfg.f32("damage", 4.0),
                    damage_type: cfg.str("damageType").unwrap_or("PiercingAttack").to_string(),
                    damage_tier: cfg.i32("damageTier", 0),
                    quantity: NatFloat::from_json(cfg.get("quantity"), 1.0, 0.0),
                    left_to_fire: 0,
                });
            }
        }
        Self {
            circle: FlyCircle::new(base, c),
            t: Targetable::new(c, false),
            enabled: true,
            seeking_range_hor: c.f32("seekingRangeHor", 25.0),
            seeking_range_ver: c.f32("seekingRangeVer", 25.0),
            fire_after_ms: c.i32("fireAfterMs", 1000),
            duration_ms: c.i32("durationMs", 1000),
            projectile_configs,
            accum: 0.0,
            projectiles_fired: false,
            min_vertical_distance: c.f32("minVerticalDistance", 5.0),
            min_horizontal_distance: c.f32("minHorizontalDistance", 10.0),
            global_attack_cooldown_ms: i64::from(c.i32("globalAttackCooldownMs", 3000)),
        }
    }

    fn fire(&mut self, cx: &mut Cx<'_, '_>) {
        let me = cx.me.id;
        let pos = cx.me.phys.pos;
        if !self.projectiles_fired {
            for config in &mut self.projectile_configs {
                let quantity = config.quantity.next_float(1.0, &mut cx.w.rng);
                config.left_to_fire = round_random(&mut cx.w.rng, quantity);
            }
            cx.w.emit(
                me,
                AiAction::Sound {
                    path: "sounds/creature/erel/fire".into(),
                    pos,
                    range: 100.0,
                    randomize_pitch: false,
                },
            );
        }
        let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return;
        };
        // Shuffle the configs, then fire the first one with ammo left.
        let count = self.projectile_configs.len();
        for index in (1..count).rev() {
            let swap = (cx.w.rng.next_double() * (index + 1) as f64) as usize;
            self.projectile_configs.swap(index, swap.min(index));
        }
        for config in &mut self.projectile_configs {
            if config.left_to_fire <= 0 {
                continue;
            }
            config.left_to_fire -= 1;
            let spawn = pos
                + Vec3d::new(
                    cx.w.rng.next_double() * 6.0 - 3.0,
                    cx.w.rng.next_double() * 5.0,
                    cx.w.rng.next_double() * 6.0 - 3.0,
                );
            let target_pos =
                target.pos.offset(0.0, target.selection_box.y2 as f64, 0.0) + target.motion * 8.0;
            let dist = spawn.distance_to(target_pos);
            let distf = dist.powf(0.2);
            let mut velocity =
                (target_pos - spawn).normalized() * (distf - 1.0).clamp(0.1, 1.0);
            velocity.y += (dist - 10.0) / 150.0;
            velocity.x *= 1.0 + (cx.w.rng.next_double() - 0.5) / 3.0;
            velocity.y *= 1.0 + (cx.w.rng.next_double() - 0.5) / 5.0;
            velocity.z *= 1.0 + (cx.w.rng.next_double() - 0.5) / 3.0;
            cx.w.emit(
                me,
                AiAction::Projectile {
                    code: config.code.clone(),
                    pos: spawn,
                    velocity,
                    damage: config.damage,
                    damage_tier: config.damage_tier,
                    damage_type: config.damage_type.clone(),
                },
            );
            break;
        }
    }
}

fn round_random(rng: &mut crate::ai::Rng, value: f32) -> i32 {
    let base = value as i32;
    base + i32::from(rng.next_double() < f64::from(value - value.floor()))
}

impl AiTask for FireFeathersAttack {
    fn base(&self) -> &TaskBase {
        self.circle.base()
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        self.circle.base_mut()
    }
    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }
    fn attack_cooldowns(&self) -> Option<(i32, i32)> {
        Some((self.circle.base().min_cooldown_ms, self.circle.base().max_cooldown_ms))
    }
    fn set_attack_cooldowns(&mut self, min: i32, max: i32) {
        let base = self.circle.base_mut();
        base.min_cooldown_ms = min;
        base.max_cooldown_ms = max;
    }

    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if !self.enabled {
            return false;
        }
        let now = cx.w.elapsed_ms;
        if self.circle.base().cooldown_until_ms > now {
            return false;
        }
        self.circle.base_mut().cooldown_until_ms = now + 1500;
        let center = cx.me.spawn_pos.unwrap_or(cx.me.phys.pos);
        self.circle.set_center(center);
        if !self.circle.base().preconditions_satisfied(cx) {
            return false;
        }
        if now - cx.me.last_attack_ms <= self.global_attack_cooldown_ms {
            return false;
        }
        if now - self.t.attacked_by_entity_ms > 30_000 {
            self.t.attacked_by_entity = None;
        }
        let cxr: &Cx<'_, '_> = cx;
        if self.t.should_retaliate_for_range(cxr, 15.0, true) {
            self.t.target_entity = self.t.attacked_by_entity;
        } else {
            let range = self.seeking_range_hor;
            self.t.target_entity = cxr.w.nearest_entity_around(
                center,
                range,
                self.seeking_range_ver,
                |view| {
                    self.t.is_targetable(cxr, view, range, true)
                        && self.t.has_direct_contact(cxr, view, range, self.seeking_range_ver)
                },
            );
        }
        let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        cx.me.phys.pos.y - target.pos.y > f64::from(self.min_vertical_distance)
            && cx
                .me
                .phys
                .pos
                .horizontal_square_distance_to(target.pos.x, target.pos.z)
                .sqrt()
                > f64::from(self.min_horizontal_distance)
    }

    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        let center = cx.me.spawn_pos.unwrap_or(cx.me.phys.pos);
        self.circle.start_execute(cx);
        self.circle.set_center(center);
        self.accum = 0.0;
        self.projectiles_fired = false;
    }

    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.circle.base().is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        self.accum += dt;
        if self.accum * 1000.0 > self.fire_after_ms as f32 {
            self.fire(cx);
            self.projectiles_fired = true;
        }
        let alive = self.circle.continue_execute(cx, dt);
        if let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) {
            let dx = target.pos.x - cx.me.phys.pos.x;
            let dz = target.pos.z - cx.me.phys.pos.z;
            cx.me.phys.yaw = dx.atan2(dz) as f32;
        }
        alive && self.accum * 1000.0 < self.duration_ms as f32
    }

    fn on_entity_hurt(&mut self, cx: &mut Cx<'_, '_>, source: &crate::ai::task::DamageSource, _damage: f32) {
        self.t.on_entity_hurt(cx, source);
    }

    fn aggressive_target(&self) -> Option<i64> {
        self.t.target_entity
    }

    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, _cancelled: bool) {
        cx.me.last_attack_ms = cx.w.elapsed_ms;
    }
}


fn erel_attack(cx: &mut Cx<'_, '_>, t: &Targetable, damage: f32, damage_type: &str, tier: i32, knockback: f32, range: f32) -> bool {
    let me = cx.me.id;
    let pos = cx.me.phys.pos;
    let mut targets: Vec<i64> = Vec::new();
    {
        let cxr: &Cx<'_, '_> = cx;
        for view in cxr.w.views.iter() {
            if view.id == me || !view.is_creature() || !view.interactable || !view.alive {
                continue;
            }
            if view.pos.square_distance_to(pos.x, pos.y, pos.z) > f64::from((range + 1.0) * (range + 1.0)) {
                continue;
            }
            if t.is_targetable(cxr, view, range, true)
                && t.has_direct_contact(cxr, view, range, range)
            {
                targets.push(view.id);
            }
        }
    }
    for target in &targets {
        let mut src = crate::ai::task::DamageSource::new(
            crate::ai::task::DamageSourceKind::Entity,
            damage_type,
        );
        src.source_entity = Some(me);
        src.cause_entity = Some(me);
        src.damage_tier = tier;
        src.knockback_strength = knockback;
        src.source_pos = Some(pos);
        cx.w.emit(
            me,
            AiAction::Damage {
                target: *target,
                source: src,
                damage,
            },
        );
    }
    !targets.is_empty()
}

fn swoop_path(
    from: Vec3d,
    begin: Vec3d,
    target: Vec3d,
    its: usize,
    simplified_out: bool,
) -> Vec<Vec3d> {
    let start1 = from;
    let start2 = Vec3d::new(start1.x, target.y + 10.0, start1.z);
    let delta1 = start2 - start1;
    let delta2 = target - start2;
    let outits = if simplified_out { (its / 3).max(1) } else { its };
    let mut points = Vec::with_capacity(its + outits);
    for i in 0..its {
        let p = i as f64 / its as f64;
        let mid1 = start1 + delta1 * p;
        let mid2 = start2 + delta2 * p;
        points.push(mid1 * (1.0 - p) + mid2 * p);
    }
    let start1 = *points.last().unwrap_or(&from);
    let offs = target - from;
    let start2 = Vec3d::new(target.x + offs.x, target.y, target.z + offs.z);
    let end2 = Vec3d::new(
        target.x + offs.x * 1.3,
        target.y + (begin.y - target.y) * 0.5,
        target.z + offs.z * 1.3,
    );
    let delta1 = start2 - start1;
    let delta2 = end2 - start2;
    for j in 0..outits {
        let p = j as f64 / outits as f64;
        let mid3 = start1 + delta1 * p;
        let mid4 = start2 + delta2 * p;
        points.push(mid3 * (1.0 - p) + mid4 * p);
    }
    points
}

fn path_clear(cx: &Cx<'_, '_>, path: &[Vec3d]) -> bool {
    for point in path.iter().step_by(2) {
        let x = point.x.floor() as i32;
        let y = (point.y - 1.0).floor() as i32;
        let z = point.z.floor() as i32;
        if !cx.w.ba.block(x, y, z, crate::ai::blocks::Layer::Solid).collision_boxes.is_empty() {
            return false;
        }
    }
    true
}

/// `AiTaskFlySwoopAttack`.
pub struct FlySwoopAttack {
    pub base: TaskBase,
    pub t: Targetable,
    damage: f32,
    damage_type: String,
    damage_tier: i32,
    knockback: f32,
    seeking_range_hor: f32,
    seeking_range_ver: f32,
    damage_range: f32,
    move_speed: f32,
    attempt_cooldown_ms: i64,
    retention_ms: i64,
    min_vertical_distance: f32,
    min_horizontal_distance: f32,
    path_length: usize,
    speed_threshold: f32,
    global_attack_cooldown_ms: i64,
    begin_attack_pos: Vec3d,
    swoop_path: Vec<Vec3d>,
    path_refresh_accum: f32,
    path_stop_refresh_accum: f32,
    damage_accum: f32,
    did_damage: bool,
}

impl FlySwoopAttack {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        let damage = c.f32("damage", 2.0);
        Self {
            base,
            t: Targetable::new(c, true),
            damage,
            damage_type: c.str("damageType").unwrap_or("BluntAttack").to_string(),
            damage_tier: c.i32("damageTier", 0),
            knockback: c.f32("knockbackStrength", (damage / 2.0).sqrt()),
            seeking_range_hor: c.f32("seekingRangeHor", 25.0),
            seeking_range_ver: c.f32("seekingRangeVer", 25.0),
            damage_range: c.f32("damageRange", 2.0),
            move_speed: c.f32("moveSpeed", 0.04),
            attempt_cooldown_ms: i64::from(c.i32("attemptToExecuteCooldownMs", 1500)),
            retention_ms: i64::from(c.i32("targetRetentionTimeSec", 30)) * 1000,
            min_vertical_distance: c.f32("minVerticalDistance", 9.0),
            min_horizontal_distance: c.f32("minHorizontalDistance", 25.0),
            path_length: c.i32("pathLength", 35).max(3) as usize,
            speed_threshold: c.f32("speedThresholdForDamage", 0.3),
            global_attack_cooldown_ms: i64::from(c.i32("globalAttackCooldownMs", 3000)),
            begin_attack_pos: Vec3d::ZERO,
            swoop_path: Vec::new(),
            path_refresh_accum: 0.0,
            path_stop_refresh_accum: 0.0,
            damage_accum: 0.0,
            did_damage: false,
        }
    }

    fn target_pos(target: &crate::ai::task::EntityView) -> Vec3d {
        target
            .pos
            .offset(0.0, target.selection_box.y2 as f64, 0.0)
    }

    /// `getSwoopPath`: vanilla sets `Dimension = 0` on a copy of the
    /// target's position and on `entity.Pos` itself (not a copy), so
    /// computing a path also moves the erel into the normal world.
    fn path(
        &self,
        cx: &mut Cx<'_, '_>,
        target: &crate::ai::task::EntityView,
        simplified_out: bool,
    ) -> Vec<Vec3d> {
        cx.me.phys.pos = project_to_dimension(cx.me.phys.pos, 0);
        swoop_path(
            cx.me.phys.pos,
            self.begin_attack_pos,
            project_to_dimension(Self::target_pos(target), 0),
            self.path_length,
            simplified_out,
        )
    }
}

impl AiTask for FlySwoopAttack {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn attack_cooldowns(&self) -> Option<(i32, i32)> {
        Some((self.base.min_cooldown_ms, self.base.max_cooldown_ms))
    }
    fn set_attack_cooldowns(&mut self, min: i32, max: i32) {
        self.base.min_cooldown_ms = min;
        self.base.max_cooldown_ms = max;
    }

    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        let now = cx.w.elapsed_ms;
        if self.base.cooldown_until_ms > now {
            return false;
        }
        self.base.cooldown_until_ms = now + self.attempt_cooldown_ms;
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if now - cx.me.last_attack_ms <= self.global_attack_cooldown_ms {
            return false;
        }
        if now - self.t.attacked_by_entity_ms > self.retention_ms {
            self.t.attacked_by_entity = None;
        }
        let sel = cx.me.cfg.selection_box;
        let pos = cx
            .me
            .phys
            .pos
            .offset(0.0, (sel.y2 / 2.0) as f64, 0.0)
            .ahead((sel.x_size() / 2.0) as f64, 0.0, cx.me.phys.yaw);
        let cxr: &Cx<'_, '_> = cx;
        if self.t.should_retaliate_for_range(cxr, 15.0, true) {
            self.t.target_entity = self.t.attacked_by_entity;
        } else {
            self.t.target_entity = cxr.w.nearest_entity_around(
                pos,
                self.seeking_range_hor,
                self.seeking_range_ver,
                |view| {
                    self.t.is_targetable(cxr, view, self.seeking_range_hor, true)
                        && self.t.has_direct_contact(
                            cxr,
                            view,
                            self.seeking_range_hor,
                            self.seeking_range_ver,
                        )
                },
            );
        }
        let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        if local_y(cx.me.phys.pos.y) - local_y(target.pos.y) <= f64::from(self.min_vertical_distance)
            || cx
                .me
                .phys
                .pos
                .horizontal_square_distance_to(target.pos.x, target.pos.z)
                .sqrt()
                <= f64::from(self.min_horizontal_distance)
        {
            return false;
        }
        self.begin_attack_pos = cx.me.phys.pos;
        let path = self.path(cx, &target, false);
        path_clear(cx, &path)
    }

    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.did_damage = false;
        let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return;
        };
        self.begin_attack_pos = cx.me.phys.pos;
        self.swoop_path = self.path(cx, &target, true);
        cx.me.traverser.follow_route(
            &mut cx.me.phys,
            &mut cx.w.rng,
            cx.w.elapsed_ms,
            self.swoop_path.clone(),
            self.move_speed,
            8.0,
            Callbacks::default(),
        );
        self.path_refresh_accum = 0.0;
        self.path_stop_refresh_accum = 0.0;
        self.damage_accum = 0.0;
        self.base.start_execute(cx);
        self.t.start_execute(cx);
    }

    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) || self.base.timeout_exceeded(cx) {
            return false;
        }
        self.path_refresh_accum += dt;
        self.path_stop_refresh_accum += dt;
        let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        if self.path_refresh_accum > 1.0
            && self.path_stop_refresh_accum < 5.0
            && dimension_of_y(target.pos.y) == dimension(cx)
        {
            let path = self.path(cx, &target, true);
            if path_clear(cx, &path) {
                self.swoop_path = path.clone();
                cx.me.traverser.follow_route(
                    &mut cx.me.phys,
                    &mut cx.w.rng,
                    cx.w.elapsed_ms,
                    path,
                    self.move_speed,
                    8.0,
                    Callbacks::default(),
                );
            }
            self.path_refresh_accum = 0.0;
        }
        // `distanceToTarget()` uses the dimension-less `Pos.Y`.
        let distance = local(cx.me.phys.pos).distance_to(local(target.pos));
        if distance > f64::from(self.seeking_range_hor.max(self.seeking_range_ver) * 2.0) {
            return false;
        }
        self.damage_accum += dt;
        if self.damage_accum > 0.2 && cx.me.phys.motion.length() > f64::from(self.speed_threshold)
            && !self.did_damage
        {
            self.damage_accum = 0.0;
            erel_attack(
                cx,
                &self.t,
                self.damage,
                &self.damage_type,
                self.damage_tier,
                self.knockback,
                self.damage_range,
            );
            // Vanilla adds the erel's own id to `didDamageEntity`, so a swoop
            // only damages once per execution.
            self.did_damage = true;
        }
        let speed = cx.me.phys.motion.length();
        if speed > 0.01 {
            cx.me.phys.roll = (-cx.me.phys.motion.y / speed).clamp(-1.0, 1.0).asin() as f32;
        }
        cx.me.traverser.active
    }

    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        cx.me.traverser.stop(&mut cx.me.phys);
        cx.me.last_attack_ms = cx.w.elapsed_ms;
        self.base.finish_execute(cx, cancelled);
    }

    fn on_entity_hurt(&mut self, cx: &mut Cx<'_, '_>, source: &crate::ai::task::DamageSource, _damage: f32) {
        self.t.on_entity_hurt(cx, source);
    }

    fn aggressive_target(&self) -> Option<i64> {
        self.t.target_entity
    }
}

/// `AiTaskFlyDiveAttack`.
pub struct FlyDiveAttack {
    pub base: TaskBase,
    pub t: Targetable,
    enabled: bool,
    damage: f32,
    damage_type: String,
    damage_tier: i32,
    knockback: f32,
    seeking_range_hor: f32,
    seeking_range_ver: f32,
    damage_range: f32,
    move_speed: f32,
    attempt_cooldown_ms: i64,
    retention_ms: i64,
    dive_height: f32,
    global_attack_cooldown_ms: i64,
    target_pos: Vec3d,
    damage_accum: f32,
    diving: bool,
    impacted: bool,
    impact_seconds: f32,
}

impl FlyDiveAttack {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        let damage = c.f32("damage", 2.0);
        Self {
            base,
            t: Targetable::new(c, true),
            enabled: true,
            damage,
            damage_type: c.str("damageType").unwrap_or("BluntAttack").to_string(),
            damage_tier: c.i32("damageTier", 0),
            knockback: c.f32("knockbackStrength", (damage / 2.0).sqrt()),
            seeking_range_hor: c.f32("seekingRangeHor", 25.0),
            seeking_range_ver: c.f32("seekingRangeVer", 25.0),
            damage_range: c.f32("damageRange", 5.0),
            move_speed: c.f32("moveSpeed", 0.04),
            attempt_cooldown_ms: i64::from(c.i32("attemptToExecuteCooldownMs", 1500)),
            retention_ms: i64::from(c.i32("targetRetentionTimeSec", 30)) * 1000,
            dive_height: c.f32("diveHeight", 30.0),
            global_attack_cooldown_ms: i64::from(c.i32("globalAttackCooldownMs", 3000)),
            target_pos: Vec3d::ZERO,
            damage_accum: 0.0,
            diving: false,
            impacted: false,
            impact_seconds: 0.0,
        }
    }

    fn attack(&mut self, cx: &mut Cx<'_, '_>) {
        erel_attack(
            cx,
            &self.t,
            self.damage,
            &self.damage_type,
            self.damage_tier,
            self.knockback,
            self.damage_range,
        );
    }
}

impl AiTask for FlyDiveAttack {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }
    fn attack_cooldowns(&self) -> Option<(i32, i32)> {
        Some((self.base.min_cooldown_ms, self.base.max_cooldown_ms))
    }
    fn set_attack_cooldowns(&mut self, min: i32, max: i32) {
        self.base.min_cooldown_ms = min;
        self.base.max_cooldown_ms = max;
    }

    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if !self.enabled {
            return false;
        }
        let now = cx.w.elapsed_ms;
        if self.base.cooldown_until_ms > now {
            return false;
        }
        self.base.cooldown_until_ms = now + self.attempt_cooldown_ms;
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if now - cx.me.last_attack_ms <= self.global_attack_cooldown_ms {
            return false;
        }
        if now - self.t.attacked_by_entity_ms > self.retention_ms {
            self.t.attacked_by_entity = None;
        }
        let sel = cx.me.cfg.selection_box;
        let pos = cx
            .me
            .phys
            .pos
            .offset(0.0, (sel.y2 / 2.0) as f64, 0.0)
            .ahead((sel.x_size() / 2.0) as f64, 0.0, cx.me.phys.yaw);
        let cxr: &Cx<'_, '_> = cx;
        if self.t.should_retaliate_for_range(cxr, 15.0, true) {
            self.t.target_entity = self.t.attacked_by_entity;
        } else {
            self.t.target_entity = cxr.w.nearest_entity_around(
                pos,
                self.seeking_range_hor,
                self.seeking_range_ver,
                |view| {
                    self.t.is_targetable(cxr, view, self.seeking_range_hor, true)
                        && self.t.has_direct_contact(
                            cxr,
                            view,
                            self.seeking_range_hor,
                            self.seeking_range_ver,
                        )
                },
            );
        }
        let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        local_y(cx.me.phys.pos.y) - local_y(target.pos.y) > 9.0
            && cx
                .me
                .phys
                .pos
                .horizontal_square_distance_to(target.pos.x, target.pos.z)
                .sqrt()
                > 20.0
    }

    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        if let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) {
            // `targetPos.SetFrom(targetEntity.Pos)` keeps the dimension-less
            // Y, which vanilla compares with the erel's own `Pos.Y`.
            self.target_pos = project_to_dimension(target.pos, dimension(cx));
        }
        self.diving = false;
        self.impacted = false;
        self.impact_seconds = 0.0;
        self.base.start_execute(cx);
        self.t.start_execute(cx);
    }

    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) || self.base.timeout_exceeded(cx) {
            return false;
        }
        let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        // `updateTargetPosition`: only while in the same dimension.
        if dimension_of_y(target.pos.y) == dimension(cx) {
            self.target_pos = target.pos;
        }
        if self.impacted {
            self.impact_seconds += dt;
            cx.me.phys.motion = Vec3d::ZERO;
            cx.me.phys.roll = 0.0;
            return self.impact_seconds < 1.0;
        }
        if !self.diving {
            if cx.me.phys.pos.y - self.target_pos.y < f64::from(self.dive_height) {
                cx.me.phys.motion.y = 0.15;
                cx.me.phys.motion.x *= 0.9;
                cx.me.phys.motion.z *= 0.9;
                let dx = self.target_pos.x - cx.me.phys.pos.x;
                let dz = self.target_pos.z - cx.me.phys.pos.z;
                cx.me.phys.roll = -(std::f32::consts::PI / 12.0);
                cx.me.phys.yaw = dx.atan2(dz) as f32;
                return true;
            }
            cx.me.anims.stop("fly-idle");
            cx.me.anims.stop("fly-flapactive");
            cx.me.anims.stop("fly-flapcruise");
            if let Some(meta) = self.base.anim_meta.as_ref() {
                let mut meta = meta.clone();
                meta.code = "dive".to_string();
                cx.me.anims.start(&meta);
            }
            self.diving = true;
        }
        let direction = (self.target_pos - cx.me.phys.pos).normalized();
        cx.me.phys.motion = direction * f64::from(self.move_speed * 10.0);
        let speed = cx.me.phys.motion.length();
        if speed > 0.01 {
            cx.me.phys.roll = (-direction.y / speed).clamp(-1.0, 1.0).asin() as f32;
        }
        let dx = self.target_pos.x - cx.me.phys.pos.x;
        let dz = self.target_pos.z - cx.me.phys.pos.z;
        cx.me.phys.yaw = dx.atan2(dz) as f32;
        if cx.me.phys.collided() {
            self.attack(cx);
            self.impacted = true;
            self.impact_seconds = 0.0;
            return true;
        }
        self.damage_accum += dt;
        if self.damage_accum > 0.2 {
            self.attack(cx);
            self.damage_accum = 0.0;
        }
        true
    }

    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        cx.me.traverser.stop(&mut cx.me.phys);
        cx.me.last_attack_ms = cx.w.elapsed_ms;
        self.base.finish_execute(cx, cancelled);
    }

    fn on_entity_hurt(&mut self, cx: &mut Cx<'_, '_>, source: &crate::ai::task::DamageSource, _damage: f32) {
        self.t.on_entity_hurt(cx, source);
    }

    fn aggressive_target(&self) -> Option<i64> {
        self.t.target_entity
    }
}


/// `AiTaskLookAtEntity`.
pub struct LookAtEntity {
    pub base: TaskBase,
    pub t: Targetable,
    seeking_range: f32,
    max_turn_angle_rad: f32,
    spawn_angle_rad: f32,
    cur_turn_rad_per_sec: f32,
}

impl LookAtEntity {
    pub fn new(base: TaskBase, c: &Cfg<'_>, cx: &mut Cx<'_, '_>) -> Self {
        Self {
            base,
            t: Targetable::new(c, false),
            seeking_range: c.f32("seekingRange", 25.0),
            max_turn_angle_rad: c.f32("maxTurnAngleDeg", 360.0).to_radians(),
            spawn_angle_rad: cx.me.spawn_angle_rad,
            cur_turn_rad_per_sec: 0.0,
        }
    }
}

impl AiTask for LookAtEntity {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }

    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if cx.w.rng.next_double() > self.base.execution_chance {
            return false;
        }
        let range = self.seeking_range;
        let cxr: &Cx<'_, '_> = cx;
        self.t.target_entity = cxr.w.nearest_creature(cxr.me.phys.pos, f64::from(range), |view| {
            self.t.is_targetable(cxr, view, range, true)
        });
        self.t.target_entity.is_some()
    }

    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        let (min, max) = (
            cx.me.ty.min_turn_angle_per_sec,
            cx.me.ty.max_turn_angle_per_sec,
        );
        self.cur_turn_rad_per_sec =
            (min + cx.w.rng.next_f32() * (max - min)).to_radians();
        self.base.start_execute(cx);
        self.t.start_execute(cx);
    }

    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        let Some(target) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        let dx = target.pos.x - cx.me.phys.pos.x;
        let dz = target.pos.z - cx.me.phys.pos.z;
        let mut desired_yaw = dx.atan2(dz) as f32;
        if self.max_turn_angle_rad < std::f32::consts::PI {
            desired_yaw = desired_yaw.clamp(
                self.spawn_angle_rad - self.max_turn_angle_rad,
                self.spawn_angle_rad + self.max_turn_angle_rad,
            );
        }
        let yaw_dist = angle_rad_distance(cx.me.phys.yaw, desired_yaw);
        let limit = self.cur_turn_rad_per_sec * dt;
        cx.me.phys.yaw = (cx.me.phys.yaw + yaw_dist.clamp(-limit, limit))
            % std::f32::consts::TAU;
        yaw_dist.abs() > 0.01
    }

    fn on_entity_hurt(&mut self, cx: &mut Cx<'_, '_>, source: &crate::ai::task::DamageSource, _damage: f32) {
        self.t.on_entity_hurt(cx, source);
    }

    fn aggressive_target(&self) -> Option<i64> {
        self.t.target_entity
    }
}
