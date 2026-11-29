//! `AiTaskButterflyWander`, `ButterflyRest`, `ButterflyChase`,
//! `ButterflyFlee`, `ButterflyFeedOnFlowers` (`EntityButterfly`).

use crate::ai::anim::AnimMeta;
use crate::ai::blocks::Layer;
use crate::ai::geom::{angle_rad_distance, Vec3d};
use crate::ai::pathfind::TraverserEvent;
use crate::ai::task::{AiAction, AiTask, Cfg, Cx, TaskBase, TaskManager, ViewKind};

/// Shared `AiTaskButterflyWander` state (also the base of chase/flee).
pub struct WanderCore {
    move_speed: f32,
    wander_duration: f32,
    desired_yaw: f32,
    desired_fly_height: f32,
    desired_y_pos: f64,
    min_turn: f32,
    max_turn: f32,
    cur_turn_rad_per_sec: f32,
}

impl WanderCore {
    fn new(c: &Cfg<'_>, cx: &Cx<'_, '_>) -> Self {
        Self {
            move_speed: c.f32("movespeed", 0.03),
            wander_duration: 0.0,
            desired_yaw: 0.0,
            desired_fly_height: 0.0,
            desired_y_pos: 0.0,
            min_turn: cx.me.ty.min_turn_angle_per_sec,
            max_turn: cx.me.ty.max_turn_angle_per_sec,
            cur_turn_rad_per_sec: 0.0,
        }
    }

    fn readjust_fly_height(&mut self, cx: &Cx<'_, '_>) {
        let p = cx.me.phys.pos;
        let mut terrain = cx.w.env.terrain_height(p.x as i32, p.z as i32);
        for _ in 0..10 {
            if !cx
                .w
                .ba
                .block(p.x as i32, terrain, p.z as i32, Layer::Fluid)
                .is_liquid
            {
                break;
            }
            terrain += 1;
        }
        self.desired_y_pos = (terrain as f32 + self.desired_fly_height) as f64;
    }

    fn start(&mut self, cx: &mut Cx<'_, '_>) {
        let r = &mut cx.w.rng;
        self.wander_duration = 0.5 + r.next_f32() * r.next_f32();
        self.desired_yaw =
            (cx.me.phys.yaw as f64 + 12.566370964050293 * (r.next_double() - 0.5)) as f32;
        self.desired_fly_height =
            1.0 + 4.0 * r.next_f32() + 4.0 * (r.next_double() * r.next_double()) as f32;
        self.readjust_fly_height(cx);
        cx.me.phys.controls.forward = true;
        self.cur_turn_rad_per_sec =
            self.min_turn + cx.w.rng.next_f32() * (self.max_turn - self.min_turn);
        self.cur_turn_rad_per_sec *= 0.87266463 * self.move_speed;
    }

    fn cont(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if cx.me.phys.on_ground || cx.w.rng.next_double() < 0.03 {
            self.readjust_fly_height(cx);
        }
        self.wander_duration -= dt;
        let y_mot = (self.desired_y_pos - cx.me.phys.pos.y).clamp(-1.0, 1.0);
        let yaw_dist = angle_rad_distance(self.desired_yaw, cx.me.phys.yaw);
        if !cx.me.phys.feet_in_liquid {
            let f = if y_mot < 0.0 { 0.25 } else { 1.0 };
            let lim = self.cur_turn_rad_per_sec * dt * f;
            cx.me.phys.yaw += yaw_dist.clamp(-lim, lim);
            cx.me.phys.yaw %= std::f32::consts::PI * 2.0;
        } else if cx.w.rng.next_double() < 0.001 {
            cx.me.phys.motion.y = 0.019999999552965164;
        }
        let yaw = cx.me.phys.yaw as f64;
        let mut walk = Vec3d::new(yaw.sin(), y_mot, yaw.cos()) * self.move_speed as f64;
        if y_mot < 0.0 {
            walk = walk * 0.75;
        }
        cx.me.phys.controls.walk_vector = walk;
        if cx.me.phys.swimming {
            cx.me.phys.controls.walk_vector.y = (2.0 * self.move_speed) as f64;
            cx.me.phys.controls.fly_vector.y = (2.0 * self.move_speed) as f64;
        }
        if cx.me.phys.collided_horizontally {
            self.wander_duration -= 10.0 * dt;
        }
        self.wander_duration > 0.0
    }
}

pub struct ButterflyWander {
    pub base: TaskBase,
    core: WanderCore,
}

impl ButterflyWander {
    pub fn new(base: TaskBase, c: &Cfg<'_>, cx: &Cx<'_, '_>) -> Self {
        Self {
            base,
            core: WanderCore::new(c, cx),
        }
    }
}

impl AiTask for ButterflyWander {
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
        self.core.start(cx);
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        self.core.cont(cx, dt)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RestReason {
    NoReason,
    Night,
    TakingABreak,
    Wind,
}

/// `ButterflyRest` and `ButterflyFeedOnFlowers` share this walker.
pub struct ButterflySit {
    pub base: TaskBase,
    owner: u32,
    feed: bool,
    main_target: Vec3d,
    task_state: i32,
    move_speed: f32,
    target_distance: f32,
    rest_until_total_hours: f64,
    reason: RestReason,
    feed_time: f64,
}

impl ButterflySit {
    pub fn new(
        mut base: TaskBase,
        c: &Cfg<'_>,
        index: usize,
        feed: bool,
        cx: &mut Cx<'_, '_>,
    ) -> Self {
        if let Some(v) = c.get("searchFrequency").and_then(|v| v.as_f64()) {
            base.execution_chance = v;
        }
        if !feed {
            // `ButterflyRest` constructor calls `ResetCooldown()`.
            base.reset_cooldown(cx);
        }
        Self {
            base,
            owner: TaskManager::owner(index),
            feed,
            main_target: Vec3d::ZERO,
            task_state: 0,
            move_speed: c.f32("movespeed", 0.03),
            target_distance: c.f32("targetDistance", 0.07),
            rest_until_total_hours: 0.0,
            reason: RestReason::NoReason,
            feed_time: 0.0,
        }
    }

    fn rest_should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        let p = cx.me.phys.pos;
        self.reason = if self.base.is_on_cooldown(cx) {
            RestReason::TakingABreak
        } else if (cx.w.env.daylight_strength(p.x, p.z) as f64) < 0.6 {
            RestReason::Night
        } else if cx.w.env.wind_strength(p) > 0.75 || cx.w.env.precipitation(p) > 0.1 {
            RestReason::Wind
        } else {
            RestReason::NoReason
        };
        if self.reason == RestReason::NoReason {
            return false;
        }
        let dx = cx.w.rng.next_double() * 4.0 - 2.0;
        let dz = cx.w.rng.next_double() * 4.0 - 2.0;
        for i in (0..=1).rev() {
            let x = (p.x + dx) as i32;
            let z = (p.z + dz) as i32;
            let y = cx.w.env.terrain_height(x, z) + i;
            if cx.w.ba.block_id(x, y, z, Layer::Fluid) != 0 {
                continue;
            }
            let block = cx.w.ba.block(x, y, z, Layer::Default);
            let weak = block.wind_mode == 1 || block.wind_mode == 5;
            let feed = block
                .attributes
                .as_ref()
                .and_then(|a| crate::ai::task::json_get(a, "butterflyFeed"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if feed {
                let top = block
                    .attributes
                    .as_ref()
                    .and_then(|a| crate::ai::task::json_get(a, "sitHeight"))
                    .and_then(|v| v.as_f64())
                    .unwrap_or(block.top_middle.y);
                self.main_target = Vec3d::new(
                    x as f64 + block.top_middle.x,
                    y as f64 + top,
                    z as f64 + block.top_middle.z,
                );
                return true;
            }
            if block.side_solid[4] {
                let up = cx.w.ba.block(x, y + 1, z, Layer::Default);
                if !up.is_liquid {
                    let top = up.top_middle.y;
                    self.main_target = Vec3d::new(
                        x as f64 + up.top_middle.x,
                        y as f64 + top - 1.0,
                        z as f64 + up.top_middle.z,
                    );
                    return true;
                }
            }
            let _ = weak;
        }
        false
    }

    fn feed_should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        let p = cx.me.phys.pos;
        let dx = cx.w.rng.next_double() * 4.0 - 2.0;
        let dz = cx.w.rng.next_double() * 4.0 - 2.0;
        let x = (p.x + dx) as i32;
        let z = (p.z + dz) as i32;
        let y = cx.w.env.terrain_height(x, z) + 1;
        let block = cx.w.ba.block(x, y, z, Layer::Default);
        let Some(attrs) = block.attributes.as_ref() else {
            return false;
        };
        if !crate::ai::task::json_get(attrs, "butterflyFeed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            return false;
        }
        if cx.w.ba.block_id(x, y, z, Layer::Fluid) != 0 {
            return false;
        }
        let top = crate::ai::task::json_get(attrs, "sitHeight")
            .and_then(|v| v.as_f64())
            .unwrap_or(block.top_middle.y);
        self.main_target = Vec3d::new(
            x as f64 + block.top_middle.x,
            y as f64 + top,
            z as f64 + block.top_middle.z,
        );
        true
    }
}

impl AiTask for ButterflySit {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if cx.w.rng.next_double() > self.base.execution_chance {
            return false;
        }
        if self.feed {
            self.feed_should_execute(cx)
        } else {
            self.rest_should_execute(cx)
        }
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.task_state = 0;
        cx.walk_towards(
            self.owner,
            self.main_target,
            self.move_speed,
            self.target_distance,
            true,
            true,
        );
        if self.feed {
            self.feed_time = 3.0 + cx.w.rng.next_double() * 10.0;
        }
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        let anim = if self.feed { "feed" } else { "rest" };
        if self.task_state == 1 {
            cx.me.phys.motion = Vec3d::ZERO;
            let meta = cx
                .me
                .ty
                .animation(anim)
                .cloned()
                .unwrap_or_else(|| AnimMeta::new(anim, 1.0));
            cx.me.anims.start(&meta);
            self.task_state = 2;
            if !self.feed {
                let hours = 0.5 + cx.w.rng.next_double() * 3.0;
                self.rest_until_total_hours = cx.w.total_hours + hours;
            }
        }
        if self.feed {
            if self.task_state == 2 {
                self.feed_time -= dt as f64;
            }
            if self.feed_time <= 0.0 {
                return false;
            }
            return self.task_state < 3;
        }
        if cx.w.rng.next_double() > 0.05 {
            return true;
        }
        let p = cx.me.phys.pos.as_block_pos();
        if !cx.w.ba.block(p.0, p.1 - 1, p.2, Layer::Default).side_solid[4] {
            return false;
        }
        if cx.w.ba.block(p.0, p.1, p.2, Layer::Default).is_liquid {
            return false;
        }
        let pos = cx.me.phys.pos;
        match self.reason {
            RestReason::Night => (cx.w.env.daylight_strength(pos.x, pos.z) as f64) < 0.8,
            RestReason::TakingABreak => {
                self.task_state == 0 || cx.w.total_hours < self.rest_until_total_hours
            }
            RestReason::Wind => {
                cx.w.env.wind_strength(pos) > 0.2 || cx.w.env.precipitation(pos) > 0.05
            }
            RestReason::NoReason => false,
        }
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        self.base.finish_execute(cx, cancelled);
        if cancelled {
            cx.stop_traverser();
        }
        cx.me.anims.stop(if self.feed { "feed" } else { "rest" });
    }
    fn on_traverser_event(&mut self, _cx: &mut Cx<'_, '_>, ev: TraverserEvent) {
        match ev {
            TraverserEvent::Stuck => self.task_state = 3,
            TraverserEvent::GoalReached => self.task_state = 1,
            _ => {}
        }
    }
}

/// `ButterflyChase` / `ButterflyFlee`.
pub struct ButterflyChaseFlee {
    pub base: TaskBase,
    owner: u32,
    core: WanderCore,
    flee: bool,
    target: Option<i64>,
    target_pos: Vec3d,
    time: f32,
    flee_state: bool,
    seeking_range: f32,
}

impl ButterflyChaseFlee {
    pub fn new(base: TaskBase, c: &Cfg<'_>, index: usize, flee: bool, cx: &Cx<'_, '_>) -> Self {
        Self {
            base,
            owner: TaskManager::owner(index),
            core: WanderCore::new(c, cx),
            flee,
            target: None,
            target_pos: Vec3d::ZERO,
            time: 0.0,
            flee_state: false,
            seeking_range: if flee { 5.0 } else { 3.0 },
        }
    }

    /// `AiTaskButterflyFlee.updateTargetPos`.
    fn update_flee_target(&mut self, cx: &Cx<'_, '_>) {
        let Some(from) = self.target.and_then(|id| cx.w.view(id)).map(|e| e.pos) else {
            return;
        };
        let p = cx.me.phys.pos;
        let yaw = ((from.x - p.x).atan2(from.z - p.z)) as f32;
        let sel = cx.me.cfg.selection_box;
        use std::f32::consts::PI;
        for y in [yaw + PI / 2.0, yaw + PI, yaw] {
            if !cx.is_colliding(&sel, p.ahead(0.9, 0.0, y), false) {
                self.target_pos = p.ahead(10.0, 3.0, y);
                return;
            }
        }
        self.target_pos = p.ahead(10.0, 0.0, -yaw);
    }
}

impl AiTask for ButterflyChaseFlee {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if cx.w.rng.next_double() > self.base.execution_chance {
            return false;
        }
        if self.base.cooldown_until_ms > cx.w.elapsed_ms {
            return false;
        }
        if !self.flee && cx.me.phys.feet_in_liquid {
            return false;
        }
        if self.base.cooldown_until_total_hours > cx.w.total_hours {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        let me = cx.me.id;
        let r = self.seeking_range;
        let flee = self.flee;
        self.target = cx.w.nearest_entity_around(cx.me.phys.pos, r, r, |e| {
            if !e.alive || e.id == me {
                return false;
            }
            if flee {
                matches!(
                    &e.kind,
                    ViewKind::Player {
                        sneaking: false,
                        invulnerable_mode: false,
                        ..
                    }
                )
            } else {
                e.code.starts_with("butterfly-")
            }
        });
        let Some(t) = self.target.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        if flee {
            self.time = cx.w.rng.next_f32() * 3.5 + 3.0;
            self.update_flee_target(cx);
        } else {
            self.time = cx.w.rng.next_f32() * 7.0 + 6.0;
            self.target_pos = t.pos;
            let chase_time = cx.w.rng.next_f32() * 7.0 + 6.0;
            cx.w.emit(
                me,
                AiAction::ForceChase {
                    target: t.id,
                    chaser: me,
                    chase_time,
                },
            );
        }
        true
    }
    fn force_chase(&mut self, cx: &mut Cx<'_, '_>, chaser: i64, time: f32) -> bool {
        if self.flee {
            return false;
        }
        self.target = Some(chaser);
        if let Some(v) = cx.w.view(chaser) {
            self.target_pos = v.pos;
        }
        self.time = time;
        true
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.core.start(cx);
        cx.walk_towards(
            self.owner,
            self.target_pos,
            self.core.move_speed,
            0.0001,
            true,
            true,
        );
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        let Some(t) = self.target.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        if self.flee {
            if cx.w.rng.next_double() < 0.2 {
                self.update_flee_target(cx);
                cx.me.traverser.set_desired_target(self.target_pos);
            }
            if cx.me.phys.pos.square_distance_to(t.pos.x, t.pos.y, t.pos.z) > 25.0 {
                return false;
            }
        } else {
            self.target_pos = t
                .pos
                .offset(0.0, if self.flee_state { 1.0 } else { 0.0 }, 0.0);
            cx.me.traverser.set_desired_target(self.target_pos);
        }
        self.time -= dt;
        self.time >= 0.0
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        cx.stop_traverser();
        self.base.finish_execute(cx, cancelled);
    }
    fn on_traverser_event(&mut self, cx: &mut Cx<'_, '_>, ev: TraverserEvent) {
        if ev != TraverserEvent::GoalReached {
            return;
        }
        self.flee_state = !self.flee_state;
        if self.flee_state {
            self.target_pos.y += 1.0;
        }
        cx.walk_towards(
            self.owner,
            self.target_pos,
            self.core.move_speed,
            1.0,
            true,
            true,
        );
    }
}
