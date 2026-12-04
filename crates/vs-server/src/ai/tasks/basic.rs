//! `AiTaskWander`, `AiTaskIdle`, `AiTaskLookAround`, `AiTaskGetOutOfWater`.

use crate::ai::blocks::Layer;
use crate::ai::geom::Vec3d;
use crate::ai::pathfind::TraverserEvent;
use crate::ai::physics::{Habitat, OVERALL_SPEED_MULTIPLIER};
use crate::ai::task::{AiTask, Cfg, Cx, DamageSource, LightKind, TaskBase, TaskManager};
use crate::ai::{Distribution, NatFloat};

pub struct Wander {
    pub base: TaskBase,
    owner: u32,
    main_target: Option<Vec3d>,
    done: bool,
    move_speed: f32,
    max_height: f32,
    preferred_light_level: Option<f32>,
    target_distance: f32,
    range_h: NatFloat,
    range_v: NatFloat,
    stay_close_to_spawn: bool,
    max_distance_to_spawn: f64,
    last_time_in_range_ms: i64,
    failed_wanders: i32,
    needs_to_tele: bool,
    try_start_anim_again: f32,
}

impl Wander {
    pub fn new(base: TaskBase, c: &Cfg<'_>, index: usize) -> Self {
        let min = c.f32("wanderRangeMin", 3.0);
        let max = c.f32("wanderRangeMax", 30.0);
        let pl = c.f32("preferredLightLevel", -99.0);
        Self {
            base,
            owner: TaskManager::owner(index),
            main_target: None,
            done: false,
            move_speed: c.f32("movespeed", 0.03),
            max_height: c.f32("maxHeight", 7.0),
            preferred_light_level: (pl >= 0.0).then_some(pl),
            target_distance: c.f32("targetDistance", 0.12),
            range_h: NatFloat::new(min, max, Distribution::InvExp),
            range_v: NatFloat::new(3.0, 10.0, Distribution::StrongerInvExp),
            stay_close_to_spawn: c.exists("maxDistanceToSpawn"),
            max_distance_to_spawn: c.f64("maxDistanceToSpawn", 10.0),
            last_time_in_range_ms: 0,
            failed_wanders: 0,
            needs_to_tele: false,
            try_start_anim_again: 0.1,
        }
    }

    fn move_down_to_floor(cx: &Cx<'_, '_>, x: i32, mut y: f64, z: i32) -> f64 {
        for _ in 0..5 {
            if cx.is_side_solid(x, y as i32, z, 4) {
                return y + 1.0;
            }
            y -= 1.0;
        }
        -1.0
    }

    /// `loadNextWanderTarget`.
    fn load_next_wander_target(&mut self, cx: &mut Cx<'_, '_>) -> Option<Vec3d> {
        let habitat = cx.me.cfg.habitat;
        if cx.me.failed_consecutive_pathfinds > 10 {
            cx.me.wander_range_mul = (cx.me.wander_range_mul * 0.9).max(0.1);
        } else {
            cx.me.wander_range_mul = (cx.me.wander_range_mul * 1.1).min(1.0);
            if cx.w.rng.next_double() < 0.05 {
                cx.me.wander_range_mul = (cx.me.wander_range_mul * 1.5).min(1.0);
            }
        }
        let mut wmul = cx.me.wander_range_mul;
        if cx.w.rng.next_double() < 0.05 {
            wmul *= 3.0;
        }
        let pos = cx.me.phys.pos;
        let mut best: Option<(Vec3d, f64)> = None;
        for _ in 0..9 {
            let s = |cx: &mut Cx<'_, '_>| (cx.w.rng.next_int(2) * 2 - 1) as f32;
            let dx = (self.range_h.next_float(1.0, &mut cx.w.rng) * s(cx) * wmul) as f64;
            let dy = (self.range_v.next_float(1.0, &mut cx.w.rng) * s(cx) * wmul) as f64;
            let dz = (self.range_h.next_float(1.0, &mut cx.w.rng) * s(cx) * wmul) as f64;
            let mut t = Vec3d::new(pos.x + dx, pos.y + dy, pos.z + dz);
            let mut w = 1.0f64;
            if self.stay_close_to_spawn {
                if let Some(sp) = cx.me.spawn_pos {
                    let d = (t.square_distance_to(sp.x, sp.y, sp.z) as f32) as f64
                        / (self.max_distance_to_spawn * self.max_distance_to_spawn);
                    w = 1.0 - d;
                }
            }
            let fluid_at = |cx: &Cx<'_, '_>, t: Vec3d| {
                cx.w.ba
                    .block(t.x as i32, t.y as i32, t.z as i32, Layer::Fluid)
                    .is_liquid
            };
            match habitat {
                Habitat::Air => {
                    let rain = cx.w.ba.rain_map_height(t.x as i32, t.z as i32);
                    t.y = t.y.min((rain as f32 + self.max_height) as f64);
                    if fluid_at(cx, t) {
                        w = 0.0;
                    }
                }
                Habitat::Land => {
                    t.y = Self::move_down_to_floor(cx, t.x as i32, t.y, t.z as i32);
                    if t.y < 0.0 {
                        w = 0.0;
                    } else {
                        if fluid_at(cx, t) {
                            w /= 2.0;
                        }
                        let angle = (dx.atan2(dz) as f32) + std::f32::consts::FRAC_PI_2;
                        let ahead_t = t.ahead(1.0, 0.0, angle);
                        let start = pos.ahead(1.0, 0.0, angle);
                        let mut prev_y = start.y as i32;
                        let mut stop = false;
                        let mut will_fall = false;
                        bresenham(
                            start.x as i32,
                            start.z as i32,
                            ahead_t.x as i32,
                            ahead_t.z as i32,
                            |x, z| {
                                if stop {
                                    return;
                                }
                                let y = Self::move_down_to_floor(cx, x, prev_y as f64, z);
                                if y < 0.0 || prev_y as f64 - y > 4.0 {
                                    will_fall = true;
                                    stop = true;
                                }
                                if y - prev_y as f64 > 2.0 {
                                    stop = true;
                                }
                                prev_y = y as i32;
                            },
                        );
                        if will_fall {
                            w = 0.0;
                        }
                    }
                }
                Habitat::Sea => {
                    if !fluid_at(cx, t) {
                        w = 0.0;
                    }
                }
                Habitat::Underwater => {
                    if !fluid_at(cx, t) {
                        w = 0.0;
                    } else {
                        w = 1.0 / (dy.abs() + 1.0);
                    }
                }
            }
            if w > 0.0 {
                // BlockFacing.HORIZONTALS N,E,S,W; opposite faces S,W,N,E.
                for (fx, fz, opp) in [(0, -1, 2usize), (1, 0, 3), (0, 1, 0), (-1, 0, 1)] {
                    if cx.is_side_solid(t.x as i32 + fx, t.y as i32, t.z as i32 + fz, opp) {
                        w *= 0.5;
                    }
                }
            }
            if let Some(pl) = self.preferred_light_level {
                if w != 0.0 {
                    let l = cx.light((t.x as i32, t.y as i32, t.z as i32), LightKind::MaxLight);
                    let diff = (pl as i32 - l).abs();
                    w /= diff.max(1) as f64;
                }
            }
            if best.map_or(true, |(_, bw)| w > bw) {
                best = Some((t, w));
                if w >= 1.0 {
                    break;
                }
            }
        }
        let (t, w) = best?;
        if w > 0.0 {
            cx.me.failed_consecutive_pathfinds = (cx.me.failed_consecutive_pathfinds - 3).max(0);
            Some(t)
        } else {
            cx.me.failed_consecutive_pathfinds += 1;
            None
        }
    }
}

/// `GameMath.BresenHamPlotLine2d`.
pub fn bresenham(x0: i32, y0: i32, x1: i32, y1: i32, mut plot: impl FnMut(i32, i32)) {
    let (mut x, mut y) = (x0, y0);
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        plot(x, y);
        if x == x1 && y == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

impl AiTask for Wander {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn on_entity_spawn(&mut self, cx: &mut Cx<'_, '_>) {
        cx.me.spawn_pos = Some(cx.me.phys.pos);
    }
    fn on_entity_loaded(&mut self, cx: &mut Cx<'_, '_>) {
        if self.stay_close_to_spawn && cx.me.spawn_pos.map_or(true, |p| p.x == 0.0 && p.z == 0.0) {
            cx.me.spawn_pos = Some(cx.me.phys.pos);
        }
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        let ec = self.base.execution_chance;
        let thr = if self.failed_wanders > 0 {
            1.0 - ec * 4.0 * self.failed_wanders as f64
        } else {
            ec
        };
        if cx.w.rng.next_double() > thr {
            self.failed_wanders = 0;
            return false;
        }
        self.needs_to_tele = false;
        if self.stay_close_to_spawn {
            if let Some(sp) = cx.me.spawn_pos {
                let d = cx.me.phys.pos.square_distance_to(sp.x, sp.y, sp.z);
                let now = cx.w.elapsed_ms;
                if d > self.max_distance_to_spawn * self.max_distance_to_spawn {
                    if now - self.last_time_in_range_ms > 120000
                        && cx
                            .w
                            .nearest_entity_around(cx.me.phys.pos, 15.0, 15.0, |e| e.is_player())
                            .is_none()
                    {
                        self.needs_to_tele = true;
                    }
                    self.main_target = Some(sp);
                    return true;
                }
                self.last_time_in_range_ms = now;
            }
        }
        self.main_target = self.load_next_wander_target(cx);
        self.main_target.is_some()
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        if self.needs_to_tele && self.stay_close_to_spawn {
            if let Some(sp) = cx.me.spawn_pos {
                cx.me.phys.pos = sp;
                cx.me.teleported = true;
            }
            self.done = true;
        } else {
            self.done = false;
            let t = self.main_target.unwrap_or(cx.me.phys.pos);
            cx.walk_towards(
                self.owner,
                t,
                self.move_speed,
                self.target_distance,
                true,
                true,
            );
            self.try_start_anim_again = 0.1;
        }
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        self.base.continue_execute(cx, dt);
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        if let Some(meta) = &self.base.anim_meta {
            if self.try_start_anim_again > 0.0 {
                self.try_start_anim_again -= dt;
                if self.try_start_anim_again <= 0.0 {
                    cx.me.anims.start(meta);
                }
            }
        }
        if cx.me.phys.controls.is_climbing && cx.me.ty.can_climb_anywhere {
            if let (Some(face), Some(mut ct)) = (
                cx.me.phys.climbing_into_face,
                cx.me.traverser.current_target(),
            ) {
                let n = crate::ai::geom::FACE_NORMALS[face];
                let p = cx.me.phys.pos;
                let sg = |v: f64| {
                    if v > 0.0 {
                        1
                    } else if v < 0.0 {
                        -1
                    } else {
                        0
                    }
                };
                if n.0.signum() == sg(ct.x - p.x) {
                    ct.x = p.x;
                }
                if n.1.signum() == sg(ct.y - p.y) {
                    ct.y = p.y;
                }
                if n.2.signum() == sg(ct.z - p.z) {
                    ct.z = p.z;
                }
                cx.me.traverser.set_desired_target(ct);
                // MainTarget is the same object as the traverser target.
                self.main_target = Some(ct);
            }
        }
        if let Some(t) = self.main_target {
            if t.horizontal_square_distance_to(cx.me.phys.pos.x, cx.me.phys.pos.z) < 0.5 {
                cx.stop_traverser();
                return false;
            }
        }
        !self.done
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        self.base.finish_execute(cx, cancelled);
        if cancelled {
            cx.stop_traverser();
        }
    }
    fn on_traverser_event(&mut self, _cx: &mut Cx<'_, '_>, ev: TraverserEvent) {
        match ev {
            TraverserEvent::Stuck => {
                self.done = true;
                self.failed_wanders += 1;
            }
            TraverserEvent::GoalReached => {
                self.done = true;
                self.failed_wanders = 0;
            }
            _ => {}
        }
    }
}

pub struct Idle {
    pub base: TaskBase,
    enabled: bool,
    min_duration: i32,
    max_duration: i32,
    on_block_below_code: Option<String>,
    idle_until_ms: i64,
    entity_was_in_range: bool,
    last_entity_in_range_test_ms: i64,
    stop_exact: Vec<String>,
    stop_begins: Vec<String>,
    first_letters: String,
    stop_range: f32,
    stop_on_hurt: bool,
    stop_now: bool,
}

impl Idle {
    pub fn new(base: TaskBase, c: &Cfg<'_>, cx: &mut Cx<'_, '_>) -> Self {
        let min = c.i32("minduration", 2000);
        let max = c.i32("maxduration", 4000);
        let taming = c.f32("tamingGenerations", 10.0);
        let codes = c
            .strings("stopOnNearbyEntityCodes")
            .unwrap_or_else(|| vec!["player".into()]);
        let (mut exact, mut begins) = (Vec::new(), Vec::new());
        for code in codes {
            match code.strip_suffix('*') {
                Some(p) => begins.push(p.to_string()),
                None => exact.push(code),
            }
        }
        let mut first = String::new();
        for c0 in exact
            .iter()
            .chain(begins.iter())
            .filter_map(|s| s.chars().next())
        {
            if !first.contains(c0) {
                first.push(c0);
            }
        }
        let idle_until_ms = if max < 0 {
            -1
        } else {
            cx.w.elapsed_ms + min as i64 + cx.w.rng.next_int(max - min) as i64
        };
        let mut fear = ((taming - cx.me.generation as f32) / taming).max(0.0);
        if base.when_in_emotion_states.is_some() {
            fear = 1.0;
        }
        let last_test = cx.w.elapsed_ms - cx.w.rng.next_int(1500) as i64;
        Self {
            enabled: true,
            min_duration: min,
            max_duration: max,
            on_block_below_code: c
                .str("onBlockBelowCode")
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            idle_until_ms,
            entity_was_in_range: false,
            last_entity_in_range_test_ms: last_test,
            stop_exact: exact,
            stop_begins: begins,
            first_letters: first,
            stop_range: c.f32("stopRange", 0.0) * fear,
            stop_on_hurt: c.bool("stopOnHurt", false),
            stop_now: false,
            base,
        }
    }

    fn entity_in_range(&self, cx: &Cx<'_, '_>) -> bool {
        if self.stop_range <= 0.0 {
            return false;
        }
        let mut found = false;
        let me = cx.me.id;
        cx.w.walk_entities(cx.me.phys.pos, self.stop_range as f64, false, |e| {
            if !e.alive || e.id == me || !e.interactable {
                return true;
            }
            let Some(c0) = e.code.chars().next() else {
                return true;
            };
            if !self.first_letters.contains(c0) {
                return true;
            }
            if self.stop_exact.iter().any(|c| *c == e.code) {
                if let crate::ai::task::ViewKind::Player {
                    invulnerable_mode, ..
                } = &e.kind
                {
                    if !*invulnerable_mode {
                        found = true;
                    }
                    return false;
                }
                found = true;
                return false;
            }
            if self
                .stop_begins
                .iter()
                .any(|p| e.code.starts_with(p.as_str()))
            {
                found = true;
                return false;
            }
            true
        });
        found
    }

    fn wildcard_block(code: &str, pattern: &str) -> bool {
        crate::ai::wildcard(pattern.strip_prefix("game:").unwrap_or(pattern), code)
    }
}

impl AiTask for Idle {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if !self.enabled {
            return false;
        }
        let now = cx.w.elapsed_ms;
        if !(self.base.cooldown_until_ms < now
            && cx.w.rng.next_double() < self.base.execution_chance)
        {
            return false;
        }
        if cx.me.cfg.habitat == Habitat::Land && cx.me.phys.feet_in_liquid {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if now - self.last_entity_in_range_test_ms > 2000 {
            self.entity_was_in_range = self.entity_in_range(cx);
            self.last_entity_in_range_test_ms = now;
        }
        if self.entity_was_in_range {
            return false;
        }
        let p = cx.me.phys.pos;
        let below =
            cx.w.ba
                .block(p.x as i32, p.y as i32 - 1, p.z as i32, Layer::Solid);
        if !below.side_solid[4] {
            return false;
        }
        let Some(pattern) = &self.on_block_below_code else {
            return true;
        };
        let here =
            cx.w.ba
                .block(p.x as i32, p.y as i32, p.z as i32, Layer::Default);
        if !Self::wildcard_block(&here.code, pattern) {
            if here.replaceable >= 6000 {
                return Self::wildcard_block(&below.code, pattern);
            }
            return false;
        }
        true
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.idle_until_ms = if self.max_duration < 0 {
            -1
        } else {
            cx.w.elapsed_ms
                + self.min_duration as i64
                + cx.w.rng.next_int(self.max_duration - self.min_duration) as i64
        };
        cx.me.idle_sound_chance_modifier = 0.0;
        self.stop_now = false;
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, _dt: f32) -> bool {
        if cx.w.rng.next_double() < 0.30000001192092896 {
            let now = cx.w.elapsed_ms;
            if now - self.last_entity_in_range_test_ms > 1500 {
                self.entity_was_in_range = self.entity_in_range(cx);
                self.last_entity_in_range_test_ms = now;
            }
            if self.entity_was_in_range {
                return false;
            }
            if !self.base.is_in_valid_day_time_hours(cx, false) {
                return false;
            }
        }
        if self.stop_now {
            return false;
        }
        if self.idle_until_ms >= 0 {
            cx.w.elapsed_ms < self.idle_until_ms
        } else {
            true
        }
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        self.base.finish_execute(cx, cancelled);
        cx.me.idle_sound_chance_modifier = 1.0;
    }
    fn on_entity_hurt(&mut self, _cx: &mut Cx<'_, '_>, _source: &DamageSource, _damage: f32) {
        if self.stop_on_hurt {
            self.stop_now = true;
        }
    }
}

pub struct LookAround {
    pub base: TaskBase,
    min_duration: i32,
    max_duration: i32,
    turn_speed_mul: f32,
    idle_until_ms: i64,
}

impl LookAround {
    pub fn new(base: TaskBase, c: &Cfg<'_>, cx: &mut Cx<'_, '_>) -> Self {
        let min = c.i32("minduration", 2000);
        let max = c.i32("maxduration", 4000);
        Self {
            base,
            min_duration: min,
            max_duration: max,
            turn_speed_mul: c.f32("turnSpeedMul", 0.5),
            idle_until_ms: cx.w.elapsed_ms + min as i64 + cx.w.rng.next_int(max - min) as i64,
        }
    }
}

impl AiTask for LookAround {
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
        self.idle_until_ms = cx.w.elapsed_ms
            + self.min_duration as i64
            + cx.w.rng.next_int(self.max_duration - self.min_duration) as i64;
        let yaw = cx.me.phys.yaw;
        let lim = std::f32::consts::FRAC_PI_4 * OVERALL_SPEED_MULTIPLIER * self.turn_speed_mul;
        let r = cx.w.rng.next_double() * 6.2831854820251465;
        cx.me.phys.yaw = r.clamp((yaw - lim) as f64, (yaw + lim) as f64) as f32;
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, _dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        cx.w.elapsed_ms < self.idle_until_ms
    }
}

pub struct GetOutOfWater {
    pub base: TaskBase,
    owner: u32,
    target: Vec3d,
    done: bool,
    move_speed: f32,
    search_attempts: i32,
}

impl GetOutOfWater {
    pub fn new(mut base: TaskBase, c: &Cfg<'_>, index: usize) -> Self {
        if !c.exists("whenSwimming") {
            base.when_swimming = Some(true);
        }
        Self {
            base,
            owner: TaskManager::owner(index),
            target: Vec3d::ZERO,
            done: false,
            move_speed: c.f32("movespeed", 0.06),
            search_attempts: 0,
        }
    }
}

impl AiTask for GetOutOfWater {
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
        let range = (30 + self.search_attempts * 2).min(50);
        self.target.y = cx.me.phys.pos.y;
        let px = cx.me.phys.pos.x as i32;
        let pz = cx.me.phys.pos.z as i32;
        let cbox = cx.me.cfg.collision_box;
        for _ in 0..10 {
            let x = px + cx.w.rng.next_int(range + 1) - range / 2;
            let z = pz + cx.w.rng.next_int(range + 1) - range / 2;
            let y = cx.w.env.terrain_height(x, z) + 1;
            if cx.w.ba.block(x, y, z, Layer::Fluid).is_liquid {
                continue;
            }
            let free = !cx.is_colliding(
                &cbox,
                Vec3d::new(x as f64 + 0.5, (y as f32 + 0.1) as f64, z as f64 + 0.5),
                true,
            );
            let ground = cx.is_colliding(
                &cbox,
                Vec3d::new(x as f64 + 0.5, (y as f32 - 0.1) as f64, z as f64 + 0.5),
                true,
            );
            if free && ground {
                self.target = Vec3d::new(x as f64 + 0.5, (y + 1) as f64, z as f64 + 0.5);
                return true;
            }
        }
        self.search_attempts += 1;
        false
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.search_attempts = 0;
        self.done = false;
        cx.walk_towards(self.owner, self.target, self.move_speed, 0.5, true, true);
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, _dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        if cx.w.rng.next_double() < 0.10000000149011612 && !cx.me.phys.feet_in_liquid {
            return false;
        }
        !self.done
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        self.base.finish_execute(cx, cancelled);
        cx.stop_traverser();
    }
    fn on_traverser_event(&mut self, _cx: &mut Cx<'_, '_>, ev: TraverserEvent) {
        if matches!(ev, TraverserEvent::Stuck | TraverserEvent::GoalReached) {
            self.done = true;
        }
    }
}
