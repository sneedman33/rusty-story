//! `AiTaskUseInventory`, `AiTaskThrowAtEntity`, `AiTaskStayInRange`,
//! `AiTaskTurretMode`, `AiTaskBellAlarm`, `AiTaskSeekBlockAndLay`.

use std::collections::HashMap;

use crate::ai::anim::AnimMeta;
use crate::ai::blocks::Layer;
use crate::ai::geom::{angle_rad_distance, Vec3d};
use crate::ai::pathfind::TraverserEvent;
use crate::ai::task::{
    AiAction, AiTask, Cfg, Cx, DamageSource, EntityView, Targetable, TaskBase, TaskManager,
    ViewKind,
};

pub struct UseInventory {
    pub base: TaskBase,
    use_sound: Option<String>,
    use_time: f32,
    use_time_now: f32,
    sound_played: bool,
    eat_categories: Vec<String>,
    eat_codes: Vec<String>,
    is_edible: bool,
}

impl UseInventory {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        Self {
            base,
            use_sound: c
                .str("useSound")
                .map(|s| format!("sounds/{}", s.strip_prefix("game:").unwrap_or(s))),
            use_time: c.f32("useTime", 1.5),
            use_time_now: 0.0,
            sound_played: false,
            eat_categories: c.strings("eatItemCategories").unwrap_or_default(),
            eat_codes: c
                .strings("eatItemCodes")
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.strip_prefix("game:").unwrap_or(&s).to_string())
                .collect(),
            is_edible: false,
        }
    }
}

impl AiTask for UseInventory {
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
        if self.base.cooldown_until_ms > cx.w.elapsed_ms
            || self.base.cooldown_until_total_hours > cx.w.total_hours
        {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if cx.me.should_eat == Some(false) && cx.w.rng.next_double() < 0.996 {
            return false;
        }
        let Some((class, id, _)) = cx.me.left_hand else {
            return false;
        };
        self.is_edible = false;
        let (code, cat) = cx.w.env.stack_code_and_category(class, id);
        if cat.is_some_and(|c| {
            self.eat_categories
                .iter()
                .any(|e| e.eq_ignore_ascii_case(&c))
        }) {
            self.is_edible = true;
            return true;
        }
        if code.is_some_and(|c| self.eat_codes.contains(&c)) {
            self.is_edible = true;
            return true;
        }
        cx.w.emit(cx.me.id, AiAction::DropLeftHand);
        cx.me.left_hand = None;
        false
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.sound_played = false;
        self.use_time_now = 0.0;
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        self.use_time_now += dt;
        if self.use_time_now > self.use_time * 0.75 && !self.sound_played {
            self.sound_played = true;
            if let Some(s) = self.use_sound.clone() {
                cx.play_sound(&s, 16.0, true);
            }
        }
        let Some((class, id, size)) = cx.me.left_hand else {
            return false;
        };
        if self.use_time_now >= self.use_time {
            if self.is_edible {
                cx.me.saturation += 1.0;
                cx.me.watched_dirty = true;
            }
            cx.me.left_hand = (size > 1).then_some((class, id, size - 1));
            cx.me.watched_dirty = true;
            return false;
        }
        true
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        self.base.finish_execute(cx, cancelled);
        if cancelled {
            self.base.cooldown_until_total_hours = 0.0;
        }
    }
}

fn aim_yaw(cx: &Cx<'_, '_>, e: &EntityView) -> f32 {
    let p = cx.me.phys.pos;
    ((e.pos.x - p.x) as f32).atan2((e.pos.z - p.z) as f32)
}

fn eye_height(e: &EntityView) -> f64 {
    match e.kind {
        ViewKind::Player { .. } => 1.7,
        _ => (e.selection_box.y2 * 0.9) as f64,
    }
}

fn projectile_code(code: &str, cx: &Cx<'_, '_>) -> String {
    if code.contains('{') {
        let p = cx.me.phys.pos;
        code.replace("{rock}", &cx.w.env.rock_type(p.x as i32, p.z as i32))
    } else {
        code.to_string()
    }
}

fn rotated_y(v: Vec3d, angle: f32) -> Vec3d {
    // `Vec3d.RotatedCopy(yaw)` rotates around the Y axis.
    let (s, c) = (angle.sin() as f64, angle.cos() as f64);
    Vec3d::new(v.x * c + v.z * s, v.y, -v.x * s + v.z * c)
}

pub struct ThrowAtEntity {
    pub base: TaskBase,
    pub t: Targetable,
    duration_ms: i32,
    release_at_ms: i32,
    last_search_ms: i64,
    max_dist: f32,
    search_wait_ms: i32,
    accum: f32,
    did_throw: bool,
    cur_turn_rad_per_sec: f32,
    projectile_damage: f32,
    projectile_damage_tier: i32,
    projectile_code: String,
    max_turn_angle_rad: f32,
    max_off_angle_throw_rad: f32,
    yaw_inaccuracy: f32,
    immobile: bool,
}

impl ThrowAtEntity {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        Self {
            base,
            t: Targetable::new(c, false),
            duration_ms: c.i32("durationMs", 1500),
            release_at_ms: c.i32("releaseAtMs", 1000),
            last_search_ms: 0,
            max_dist: c.f32("maxDist", 15.0),
            search_wait_ms: 2000,
            accum: 0.0,
            did_throw: false,
            cur_turn_rad_per_sec: 0.0,
            projectile_damage: c.f32("projectileDamage", 1.0),
            projectile_damage_tier: c.i32("projectileDamageTier", 0),
            projectile_code: c
                .str("projectileCode")
                .unwrap_or("thrownstone-{rock}")
                .to_string(),
            max_turn_angle_rad: c.f32("maxTurnAngleDeg", 360.0).to_radians(),
            max_off_angle_throw_rad: c.f32("maxOffAngleThrowDeg", 0.0).to_radians(),
            yaw_inaccuracy: c.f32("yawInaccuracy", 0.0),
            immobile: c.bool("immobile", false),
        }
    }

    fn aimable(&self, cx: &Cx<'_, '_>, e: &EntityView) -> bool {
        if !self.immobile {
            return true;
        }
        let a = aim_yaw(cx, e);
        let s = cx.me.spawn_angle_rad;
        let lim = self.max_turn_angle_rad + self.max_off_angle_throw_rad;
        a > s - lim && a < s + lim
    }
}

impl AiTask for ThrowAtEntity {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        let in_emo = self
            .base
            .when_in_emotion_states
            .as_ref()
            .is_some_and(|s| TaskBase::is_in_emotion_states(cx, s));
        if cx.w.rng.next_double() > self.base.execution_chance && !in_emo {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if self.last_search_ms + self.search_wait_ms as i64 > cx.w.elapsed_ms {
            return false;
        }
        if self.base.when_in_emotion_states.is_none() && cx.w.rng.next_double() > 0.5 {
            return false;
        }
        if self.base.cooldown_until_ms > cx.w.elapsed_ms {
            return false;
        }
        let range = self.max_dist;
        self.last_search_ms = cx.w.elapsed_ms;
        let cxr: &Cx<'_, '_> = cx;
        let found = cxr.w.nearest_creature(cxr.me.phys.pos, range as f64, |e| {
            self.t.is_targetable(cxr, e, range, true)
                && self.t.has_direct_contact(cxr, e, range, range / 2.0)
                && self.aimable(cxr, e)
        });
        self.t.target_entity = found;
        found.is_some()
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.t.start_execute(cx);
        self.accum = 0.0;
        self.did_throw = false;
        let (min, max) = (
            cx.me.ty.min_turn_angle_per_sec,
            cx.me.ty.max_turn_angle_per_sec,
        );
        self.cur_turn_rad_per_sec = (min + cx.w.rng.next_f32() * (max - min)).to_radians();
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        let Some(te) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        let s = cx.me.spawn_angle_rad;
        let desired =
            aim_yaw(cx, &te).clamp(s - self.max_turn_angle_rad, s + self.max_turn_angle_rad);
        let yaw_dist = angle_rad_distance(cx.me.phys.yaw, desired);
        let lim = self.cur_turn_rad_per_sec * dt;
        cx.me.phys.yaw =
            (cx.me.phys.yaw + yaw_dist.clamp(-lim, lim)) % (std::f32::consts::PI * 2.0);
        if let Some(m) = self.base.anim_meta.as_mut() {
            m.ease_in_speed = 1.0;
            m.ease_out_speed = 1.0;
            let m = m.clone();
            cx.me.anims.start(&m);
        }
        self.accum += dt;
        if self.accum > self.release_at_ms as f32 / 1000.0 && !self.did_throw {
            self.did_throw = true;
            let code = projectile_code(&self.projectile_code, cx);
            if cx.w.env.entity_type_exists(&code) {
                let pos = cx.me.phys.pos.offset(0.0, cx.me.eye_height, 0.0);
                let target = te.pos.offset(0.0, eye_height(&te), 0.0) + te.motion * 8.0;
                let distf = pos
                    .square_distance_to(target.x, target.y, target.z)
                    .powf(0.1);
                let mut vel =
                    (target - pos).normalized() * (distf - 1.0).clamp(0.10000000149011612, 1.0);
                if self.yaw_inaccuracy > 0.0 {
                    let r = cx.w.rng.next_double() * self.yaw_inaccuracy as f64
                        - self.yaw_inaccuracy as f64 / 2.0;
                    vel = rotated_y(vel, r as f32);
                }
                // `Pos.BehindCopy(0.21)`.
                let yaw = cx.me.phys.yaw;
                let spawn = cx.me.phys.pos.offset(
                    -(yaw.sin() as f64) * 0.21,
                    cx.me.eye_height,
                    -(yaw.cos() as f64) * 0.21,
                );
                cx.w.emit(
                    cx.me.id,
                    AiAction::Projectile {
                        code,
                        pos: spawn,
                        velocity: vel,
                        damage: self.projectile_damage,
                        damage_tier: self.projectile_damage_tier,
                        damage_type: "PiercingAttack".into(),
                    },
                );
            }
        }
        self.accum < self.duration_ms as f32 / 1000.0
    }
    fn on_entity_hurt(&mut self, cx: &mut Cx<'_, '_>, source: &DamageSource, _damage: f32) {
        self.t.on_entity_hurt(cx, source);
    }
    fn aggressive_target(&self) -> Option<i64> {
        self.t.target_entity
    }
}

/// `AiTaskTurretMode.RequireShortRangeAttacks`.
fn require_short_range_attacks(cx: &Cx<'_, '_>, target: &EntityView) -> bool {
    let now = cx.w.elapsed_ms;
    if now - cx.me.last_good_path_ms < 15000 {
        return false;
    }
    if now - cx.me.last_failed_path_ms < 15000 {
        return true;
    }
    matches!(target.kind, ViewKind::Player { temporal_stability, .. } if temporal_stability < 0.25)
}

pub struct StayInRange {
    pub base: TaskBase,
    pub t: Targetable,
    owner: u32,
    move_speed: f32,
    search_range: f32,
    target_range: f32,
    range_tolerance: f32,
    active: bool,
    last_search_ms: i64,
    last_hurt_by_target_ms: i64,
    search_wait_ms: i32,
}

impl StayInRange {
    pub fn new(base: TaskBase, c: &Cfg<'_>, index: usize) -> Self {
        Self {
            base,
            t: Targetable::new(c, false),
            owner: TaskManager::owner(index),
            move_speed: c.f32("movespeed", 0.02),
            search_range: c.f32("searchRange", 25.0),
            target_range: c.f32("targetRange", 15.0),
            range_tolerance: c.f32("targetRangeTolerance", 2.0),
            active: false,
            last_search_ms: 0,
            last_hurt_by_target_ms: 0,
            search_wait_ms: c.i32("searchWaitMs", 4000),
        }
    }

    fn range_state(&self, cx: &Cx<'_, '_>, e: &EntityView) -> (bool, bool) {
        let d = cx.me.phys.pos.square_distance_to(e.pos.x, e.pos.y, e.pos.z) as f32;
        let far = d > (self.target_range + self.range_tolerance).powi(2);
        let near = d < (self.target_range - self.range_tolerance).powi(2);
        (far, near)
    }

    fn can_step_towards(&self, cx: &Cx<'_, '_>, next: &mut Vec3d, target_y: f64) -> bool {
        let sel = cx.me.cfg.selection_box;
        let here = cx.is_colliding(&sel, *next, false);
        if here
            && !cx.is_colliding(
                &sel,
                next.offset(0.0, cx.me.cfg.step_height.min(1.0) as f64, 0.0),
                false,
            )
        {
            return true;
        }
        if here {
            return false;
        }
        let liquid = |p: Vec3d| {
            cx.w.ba
                .block(p.x as i32, p.y as i32, p.z as i32, Layer::Fluid)
                .is_liquid
        };
        if liquid(*next) {
            return false;
        }
        let b1 = next.offset(0.0, -1.1, 0.0);
        let below = cx.is_colliding(&sel, b1, false);
        if below {
            next.y -= 1.0;
            return true;
        }
        if liquid(b1) {
            return false;
        }
        let b2 = next.offset(0.0, -2.1, 0.0);
        let below2 = cx.is_colliding(&sel, b2, false);
        if below2 && cx.me.phys.pos.y - target_y >= 1.0 {
            next.y -= 2.0;
            return true;
        }
        if liquid(b2) {
            return false;
        }
        let below3 = cx.is_colliding(&sel, next.offset(0.0, -3.1, 0.0), false);
        if !below2 && below3 && cx.me.phys.pos.y - target_y >= 2.0 {
            next.y -= 3.0;
            return true;
        }
        false
    }

    fn walk_towards(&mut self, cx: &mut Cx<'_, '_>, te: &EntityView, sign: f64) -> bool {
        let p = cx.me.phys.pos;
        let dir = Vec3d::new(p.x - te.pos.x, 0.0, p.z - te.pos.z).normalized();
        let mut next = p + dir * sign;
        if self.can_step_towards(cx, &mut next, te.pos.y) {
            cx.walk_towards(self.owner, next, self.move_speed, 0.3, true, true);
            return true;
        }
        let rnds = (1 - cx.w.rng.next_int(2) * 2) as f32;
        for r in [rnds, -rnds] {
            let ldir = rotated_y(dir, r * std::f32::consts::FRAC_PI_2);
            let nxt = p + ldir;
            let mut test = Vec3d::new(
                (nxt.x as i32) as f64 + 0.5,
                (nxt.y as i32) as f64,
                (nxt.z as i32) as f64 + 0.5,
            );
            if self.can_step_towards(cx, &mut test, te.pos.y) {
                cx.walk_towards(self.owner, nxt, self.move_speed, 0.3, true, true);
                return true;
            }
        }
        false
    }

    /// `AiTaskTurretMode.abort`: set the target and start this task.
    pub fn set_target(&mut self, target: Option<i64>) {
        self.t.target_entity = target;
    }
}

impl AiTask for StayInRange {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if self.t.no_entity_codes()
            && (self.t.attacked_by_entity.is_none() || !self.t.retaliate_attacks)
        {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if let Some(te) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) {
            let (far, near) = self.range_state(cx, &te);
            if near && require_short_range_attacks(cx, &te) {
                return false;
            }
            if far || near {
                return true;
            }
        }
        if self.base.when_in_emotion_states.is_none() && cx.w.rng.next_double() > 0.5 {
            return false;
        }
        if self.last_search_ms + self.search_wait_ms as i64 > cx.w.elapsed_ms {
            return false;
        }
        let recently = self.t.recently_attacked(cx);
        if self.base.cooldown_until_ms > cx.w.elapsed_ms && !recently {
            return false;
        }
        let in_emo = self
            .base
            .when_in_emotion_states
            .as_ref()
            .is_some_and(|s| TaskBase::is_in_emotion_states(cx, s));
        if cx.w.rng.next_double() > self.base.execution_chance && !in_emo && !recently {
            return false;
        }
        self.last_search_ms = cx.w.elapsed_ms;
        if !recently {
            self.t.attacked_by_entity = None;
        }
        if self
            .t
            .should_retaliate_for_range(cx, self.search_range, true)
        {
            self.t.target_entity = self.t.attacked_by_entity;
            return true;
        }
        let r = self.search_range;
        let cxr: &Cx<'_, '_> = cx;
        self.t.target_entity = cxr.w.nearest_creature(cxr.me.phys.pos, r as f64, |e| {
            self.t.is_targetable(cxr, e, r, true)
        });
        let Some(te) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        let (far, near) = self.range_state(cx, &te);
        near || far
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.t.start_execute(cx);
        self.active = true;
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, _dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        if cx.me.traverser.active {
            return true;
        }
        let Some(te) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        let (far, near) = self.range_state(cx, &te);
        let walk = if far {
            self.walk_towards(cx, &te, -1.0)
        } else if near {
            self.walk_towards(cx, &te, 1.0)
        } else {
            false
        };
        walk && (far || near)
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        self.base.finish_execute(cx, cancelled);
        self.active = false;
    }
    fn on_entity_hurt(&mut self, cx: &mut Cx<'_, '_>, source: &DamageSource, _damage: f32) {
        self.t.on_entity_hurt(cx, source);
        if self.t.target_entity == source.cause_entity || !self.active {
            self.last_hurt_by_target_ms = cx.w.elapsed_ms;
        }
    }
    fn on_sibling_request(&mut self, _cx: &mut Cx<'_, '_>, req: &crate::ai::task::SiblingRequest) {
        if let crate::ai::task::SiblingRequest::StayInRangeOf(t) = req {
            self.t.target_entity = *t;
        }
    }
    fn aggressive_target(&self) -> Option<i64> {
        self.t.target_entity
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TurretState {
    Idle,
    TurretMode,
    TurretModeLoad,
    TurretModeHold,
    TurretModeFired,
    TurretModeReload,
    TurretModeUnload,
    Stop,
}

/// Server animator stand-in: nominal one-shot durations (seconds) of the
/// bowtorn animations (`isAnimDone` = progress >= 0.95).
fn turret_anim_seconds(code: &str) -> f32 {
    match code {
        "turret" => 0.8,
        "load" | "load-fromturretpose" => 1.0,
        "reload" => 1.2,
        "unload" => 0.8,
        "fire" => 0.4,
        _ => 1.0,
    }
}

pub struct TurretMode {
    pub base: TaskBase,
    pub t: Targetable,
    last_search_ms: i64,
    search_wait_ms: i32,
    cur_turn_rad_per_sec: f32,
    projectile_damage: f32,
    projectile_damage_tier: i32,
    projectile_code: String,
    max_turn_angle_rad: f32,
    max_off_angle_throw_rad: f32,
    immobile: bool,
    sensing_range: f32,
    firing_range_min: f32,
    firing_range_max: f32,
    abort_range: f32,
    state: TurretState,
    state_time: f32,
    executing: bool,
    anim_started: HashMap<&'static str, f32>,
    clock: f32,
    abort_requested: bool,
}

impl TurretMode {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        Self {
            base,
            t: Targetable::new(c, false),
            last_search_ms: 0,
            search_wait_ms: 2000,
            cur_turn_rad_per_sec: 0.0,
            projectile_damage: c.f32("projectileDamage", 1.0),
            projectile_damage_tier: c.i32("projectileDamageTier", 1),
            projectile_code: c
                .str("projectileCode")
                .unwrap_or("thrownstone-{rock}")
                .to_string(),
            max_turn_angle_rad: c.f32("maxTurnAngleDeg", 360.0).to_radians(),
            max_off_angle_throw_rad: c.f32("maxOffAngleThrowDeg", 0.0).to_radians(),
            immobile: c.bool("immobile", false),
            sensing_range: c.f32("sensingRange", 30.0),
            firing_range_min: c.f32("firingRangeMin", 14.0),
            firing_range_max: c.f32("firingRangeMax", 26.0),
            abort_range: c.f32("abortRange", 14.0),
            state: TurretState::Idle,
            state_time: 0.0,
            executing: false,
            anim_started: HashMap::new(),
            clock: 0.0,
            abort_requested: false,
        }
    }

    fn start_anim(&mut self, cx: &mut Cx<'_, '_>, code: &'static str) {
        let meta = cx
            .me
            .ty
            .animation(code)
            .cloned()
            .unwrap_or_else(|| AnimMeta::new(code, 1.0));
        cx.me.anims.start(&meta);
        self.anim_started.insert(code, self.clock);
    }

    fn stop_anim(&mut self, cx: &mut Cx<'_, '_>, code: &'static str) {
        cx.me.anims.stop(code);
        self.anim_started.remove(code);
    }

    /// `isAnimDone`: not running, or progress >= 0.95 of one iteration
    /// (shape `QuantityFrames` at 30 fps x speed).
    fn anim_done(&self, cx: &Cx<'_, '_>, code: &'static str) -> bool {
        match self.anim_started.get(code) {
            None => true,
            Some(start) => {
                let total = cx
                    .me
                    .ty
                    .shape_anims
                    .get(code)
                    .map(|a| {
                        let speed = cx.me.ty.animation(code).map_or(1.0, |m| m.animation_speed);
                        a.seconds(speed)
                    })
                    .unwrap_or_else(|| turret_anim_seconds(code));
                (self.clock - start) / total >= 0.95
            }
        }
    }

    fn dist(&self, cx: &Cx<'_, '_>, te: &EntityView) -> f64 {
        te.pos.distance_to(cx.me.phys.pos)
    }

    fn update_state(&mut self, cx: &mut Cx<'_, '_>, te: &EntityView) {
        let d = self.dist(cx, te);
        let short = require_short_range_attacks(cx, te);
        let in_firing =
            d >= if short {
                1.5
            } else {
                self.firing_range_min as f64
            } && d <= self.firing_range_max as f64;
        let in_sensing = d <= self.sensing_range as f64;
        let in_abort = d <= if short { 1.5 } else { self.abort_range as f64 };
        match self.state {
            TurretState::Idle => {
                if in_firing {
                    self.start_anim(cx, "load");
                    self.state = TurretState::TurretMode;
                    self.state_time = 0.0;
                } else if in_sensing {
                    self.start_anim(cx, "turret");
                    self.state = TurretState::TurretMode;
                    self.state_time = 0.0;
                }
            }
            TurretState::TurretMode => {
                if self.anim_done(cx, "turret") {
                    if in_abort {
                        self.abort(cx);
                    } else if in_firing {
                        self.state = TurretState::TurretModeLoad;
                        self.stop_anim(cx, "turret");
                        self.start_anim(cx, "load-fromturretpose");
                        cx.play_sound("sounds/creature/bowtorn/draw", 32.0, false);
                        self.state_time = 0.0;
                    } else if self.state_time > 5.0 {
                        self.state = TurretState::Stop;
                        self.stop_anim(cx, "turret");
                    }
                }
            }
            TurretState::TurretModeLoad => {
                if self.anim_done(cx, "load") {
                    self.start_anim(cx, "hold");
                    self.state = TurretState::TurretModeHold;
                    self.state_time = 0.0;
                }
            }
            TurretState::TurretModeHold => {
                if in_firing || in_abort {
                    if self.state_time as f64 > 1.25 {
                        self.fire(cx, te);
                        self.state = TurretState::TurretModeFired;
                        self.stop_anim(cx, "hold");
                        self.start_anim(cx, "fire");
                    }
                } else if self.state_time > 2.0 {
                    self.state = TurretState::TurretModeUnload;
                    self.stop_anim(cx, "hold");
                    self.start_anim(cx, "unload");
                }
            }
            TurretState::TurretModeUnload => {
                if self.anim_done(cx, "unload") {
                    self.state = TurretState::Stop;
                }
            }
            TurretState::TurretModeFired => {
                let r = self.sensing_range;
                let playable = match &te.kind {
                    ViewKind::Player {
                        invulnerable_mode,
                        playing,
                        ..
                    } => !invulnerable_mode && *playing,
                    _ => true,
                };
                if in_abort
                    || !te.alive
                    || !playable
                    || !self.t.has_direct_contact(cx, te, r, r / 2.0)
                {
                    self.abort(cx);
                } else if in_sensing {
                    self.state = TurretState::TurretModeReload;
                    self.start_anim(cx, "reload");
                    cx.play_sound("sounds/creature/bowtorn/reload", 32.0, false);
                }
            }
            TurretState::TurretModeReload => {
                if self.anim_done(cx, "reload") {
                    if in_abort {
                        self.abort(cx);
                    } else {
                        cx.play_sound("sounds/creature/bowtorn/draw", 32.0, false);
                        self.state = TurretState::TurretModeLoad;
                    }
                }
            }
            TurretState::Stop => {}
        }
    }

    fn abort(&mut self, cx: &mut Cx<'_, '_>) {
        self.state = TurretState::Stop;
        self.stop_anim(cx, "hold");
        self.stop_anim(cx, "turret");
        cx.sibling
            .push(crate::ai::task::SiblingRequest::StayInRangeOf(
                self.t.target_entity,
            ));
        self.abort_requested = true;
    }

    fn fire(&mut self, cx: &mut Cx<'_, '_>, te: &EntityView) {
        let code = projectile_code(&self.projectile_code, cx);
        if !cx.w.env.entity_type_exists(&code) {
            return;
        }
        let pos = cx.me.phys.pos.offset(0.0, cx.me.eye_height, 0.0);
        let target = te.pos.offset(0.0, eye_height(te), 0.0) + te.motion * 8.0;
        let dist = pos.distance_to(target);
        let distf = dist.powf(0.2);
        let mut vel = (target - pos).normalized() * (distf - 1.0).clamp(0.10000000149011612, 1.0);
        vel.y += (dist - 10.0) / 200.0;
        cx.w.emit(
            cx.me.id,
            AiAction::Projectile {
                code,
                pos,
                velocity: vel,
                damage: self.projectile_damage,
                damage_tier: self.projectile_damage_tier,
                damage_type: "PiercingAttack".into(),
            },
        );
        cx.play_sound("sounds/creature/bowtorn/release", 32.0, false);
    }

    /// True once `abort()` asked the manager to `ExecuteTask<StayInRange>`.
    pub fn take_abort(&mut self) -> bool {
        std::mem::take(&mut self.abort_requested)
    }
}

impl AiTask for TurretMode {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        let in_emo = self
            .base
            .when_in_emotion_states
            .as_ref()
            .is_some_and(|s| TaskBase::is_in_emotion_states(cx, s));
        if cx.w.rng.next_double() > self.base.execution_chance && !in_emo {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if self.last_search_ms + self.search_wait_ms as i64 > cx.w.elapsed_ms {
            return false;
        }
        if self.base.when_in_emotion_states.is_none() && cx.w.rng.next_double() > 0.5 {
            return false;
        }
        if self.base.cooldown_until_ms > cx.w.elapsed_ms {
            return false;
        }
        self.last_search_ms = cx.w.elapsed_ms;
        let r = self.sensing_range;
        let cxr: &Cx<'_, '_> = cx;
        let immobile = self.immobile;
        let (mt, mo) = (self.max_turn_angle_rad, self.max_off_angle_throw_rad);
        self.t.target_entity = cxr.w.nearest_creature(cxr.me.phys.pos, r as f64, |e| {
            let aimable = !immobile || {
                let a = aim_yaw(cxr, e);
                let s = cxr.me.spawn_angle_rad;
                a > s - mt - mo && a < s + mt + mo
            };
            self.t.is_targetable(cxr, e, r, true)
                && self.t.has_direct_contact(cxr, e, r, r / 2.0)
                && aimable
        });
        let Some(te) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        let short = require_short_range_attacks(cx, &te);
        !(self.dist(cx, &te) <= if short { 1.5 } else { self.abort_range as f64 })
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.t.start_execute(cx);
        let (min, max) = (
            cx.me.ty.min_turn_angle_per_sec,
            cx.me.ty.max_turn_angle_per_sec,
        );
        self.cur_turn_rad_per_sec = (min + cx.w.rng.next_f32() * (max - min)).to_radians();
        self.state = TurretState::Idle;
        self.state_time = 0.0;
        self.executing = true;
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        let Some(te) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        self.clock += dt;
        self.state_time += dt;
        self.update_state(cx, &te);
        let s = cx.me.spawn_angle_rad;
        let desired =
            aim_yaw(cx, &te).clamp(s - self.max_turn_angle_rad, s + self.max_turn_angle_rad);
        let yaw_dist = angle_rad_distance(cx.me.phys.yaw, desired);
        let lim = self.cur_turn_rad_per_sec * dt;
        cx.me.phys.yaw =
            (cx.me.phys.yaw + yaw_dist.clamp(-lim, lim)) % (std::f32::consts::PI * 2.0);
        self.state != TurretState::Stop
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        self.base.finish_execute(cx, cancelled);
        self.stop_anim(cx, "turret");
        self.stop_anim(cx, "hold");
        self.executing = false;
    }
    fn on_entity_hurt(&mut self, cx: &mut Cx<'_, '_>, source: &DamageSource, _damage: f32) {
        self.t.on_entity_hurt(cx, source);
    }
    fn aggressive_target(&self) -> Option<i64> {
        self.t.target_entity
    }
}

pub struct BellAlarm {
    pub base: TaskBase,
    exact: Vec<String>,
    begins: Vec<String>,
    spawn_range: i32,
    seeking_range: f32,
    spawn_mobs: Vec<String>,
    target: Option<i64>,
    repeat_sound: Option<String>,
    spawn_min: i32,
    spawn_max: i32,
    spawn_max_quantity: i32,
    next_spawn_ms: i32,
    spawned: Vec<i64>,
    spawn_accum: f32,
}

impl BellAlarm {
    pub fn new(mut base: TaskBase, c: &Cfg<'_>, cx: &mut Cx<'_, '_>) -> Self {
        let codes = c
            .strings("onNearbyEntityCodes")
            .unwrap_or_else(|| vec!["player".into()]);
        let (mut exact, mut begins) = (Vec::new(), Vec::new());
        for code in codes {
            match code.strip_suffix('*') {
                Some(p) => begins.push(p.to_string()),
                None => exact.push(code),
            }
        }
        base.cooldown_until_total_hours = cx.w.total_hours
            + base.min_cooldown_hours
            + cx.w.rng.next_double() * (base.max_cooldown_hours - base.min_cooldown_hours);
        let spawn_mobs = c
            .strings("spawnMobs")
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.strip_prefix("game:").unwrap_or(&s).to_string())
            .filter(|s| cx.w.env.entity_type_exists(s))
            .collect();
        Self {
            base,
            exact,
            begins,
            spawn_range: c.i32("spawnRange", 12),
            seeking_range: c.f32("seekingRange", 12.0),
            spawn_mobs,
            target: None,
            repeat_sound: c.str("repeatSound").map(|s| {
                format!(
                    "sounds/{}",
                    s.strip_prefix("game:")
                        .unwrap_or(s)
                        .trim_start_matches("sounds/")
                )
            }),
            spawn_min: c.i32("spawnIntervalMsMin", 2500),
            spawn_max: c.i32("spawnIntervalMsMax", 12000),
            spawn_max_quantity: c.i32("spawnMaxQuantity", 5),
            next_spawn_ms: 0,
            spawned: Vec::new(),
            spawn_accum: 0.0,
        }
    }

    /// `SerializerUtil.Serialize(AssetLocation)` (protobuf-net: domain=1, path=2).
    fn sound_bytes(&self) -> Option<Vec<u8>> {
        let path = self.repeat_sound.as_ref()?;
        let mut out = Vec::new();
        for (field, value) in [(1u8, "game"), (2u8, path.as_str())] {
            out.push((field << 3) | 2);
            let mut n = value.len();
            loop {
                let b = (n & 0x7f) as u8;
                n >>= 7;
                if n == 0 {
                    out.push(b);
                    break;
                }
                out.push(b | 0x80);
            }
            out.extend_from_slice(value.as_bytes());
        }
        Some(out)
    }

    fn try_spawn(&mut self, cx: &mut Cx<'_, '_>, max_quantity: i32) {
        let views = cx.w.views;
        self.spawned
            .retain(|id| views.iter().any(|v| v.id == *id && v.alive));
        if self.spawned.len() as i32 > max_quantity || self.spawn_mobs.is_empty() {
            return;
        }
        let range = self.spawn_range;
        let c = cx.me.phys.pos;
        for _ in 0..50 {
            let code =
                self.spawn_mobs[cx.w.rng.next_int(self.spawn_mobs.len() as i32) as usize].clone();
            let rx = cx.w.rng.next_int(2 * range) - range;
            let ry = cx.w.rng.next_int(2 * range) - range;
            let rz = cx.w.rng.next_int(2 * range) - range;
            let mut sp = Vec3d::new(
                (c.x as i32 + rx) as f64 + 0.5,
                (c.y as i32 + ry) as f64 + 0.001,
                (c.z as i32 + rz) as f64 + 0.5,
            );
            let mut bp = (sp.x as i32, sp.y as i32, sp.z as i32);
            while cx.w.ba.block_id(bp.0, bp.1 - 1, bp.2, Layer::Default) == 0 && sp.y > 0.0 {
                bp.1 -= 1;
                sp.y -= 1.0;
            }
            if !cx.w.ba.is_valid_pos(bp.0, bp.1, bp.2) {
                continue;
            }
            let b = cx.me.cfg.collision_box.omni_not_down_grow_by(0.1);
            if !cx.is_colliding(&b, sp, false) {
                let yaw = cx.w.rng.next_f32() * std::f32::consts::TAU;
                cx.w.emit(cx.me.id, AiAction::SpawnEntity { code, pos: sp, yaw });
                break;
            }
        }
    }
}

impl AiTask for BellAlarm {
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
        if self.base.is_on_cooldown(cx) {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        let listening = cx.me.listening;
        let range = if listening {
            self.seeking_range * 1.25
        } else {
            self.seeking_range / 3.0
        };
        let me = cx.me.id;
        let pos = cx.me.phys.pos;
        self.target = cx.w.nearest_entity_around(pos, range, range, |e| {
            if !e.alive || e.id == me {
                return false;
            }
            let ViewKind::Player {
                invulnerable_mode,
                tries_to_move,
                sneaking,
                ..
            } = &e.kind
            else {
                return false;
            };
            if *invulnerable_mode {
                return false;
            }
            let active = *tries_to_move || !e.on_ground;
            let sneaky = *tries_to_move && e.on_ground && *sneaking;
            let d = e.pos.distance_to(pos);
            if !active {
                if d >= (3 - listening as i32) as f64 {
                    return false;
                }
            } else if sneaky && d >= (6 - if listening { 3 } else { 0 }) as f64 {
                return false;
            }
            true
        });
        let _ = (&self.exact, &self.begins);
        self.target.is_some()
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        let data = self.sound_bytes();
        cx.w.emit(
            cx.me.id,
            AiAction::EntityPacket {
                packet_id: 1025,
                data,
            },
        );
        self.next_spawn_ms = self.spawn_min + cx.w.rng.next_int(self.spawn_max - self.spawn_min);
        self.base.start_execute(cx);
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        self.spawn_accum += dt;
        if self.spawn_accum > self.next_spawn_ms as f32 / 1000.0 {
            let pos = cx.me.phys.pos;
            let players =
                cx.w.views
                    .iter()
                    .filter(|v| v.is_player() && v.alive)
                    .filter(|v| {
                        v.pos.horizontal_square_distance_to(pos.x, pos.z) <= 225.0
                            && (v.pos.y - pos.y).abs() <= 10.0
                    })
                    .count() as f32;
            let q = self.spawn_max_quantity as f32 * players;
            let q = q.floor() as i32 + i32::from(cx.w.rng.next_f32() < q.fract());
            self.try_spawn(cx, q);
            self.next_spawn_ms =
                self.spawn_min + cx.w.rng.next_int(self.spawn_max - self.spawn_min);
            self.spawn_accum = 0.0;
        }
        let Some(t) = self.target.and_then(|id| cx.w.view(id)) else {
            return false;
        };
        t.pos
            .square_distance_to(cx.me.phys.pos.x, cx.me.phys.pos.y, cx.me.phys.pos.z)
            <= ((self.seeking_range + 5.0) as f64).powi(2)
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        cx.w.emit(
            cx.me.id,
            AiAction::EntityPacket {
                packet_id: 1026,
                data: None,
            },
        );
        self.base.finish_execute(cx, cancelled);
    }
}

#[derive(Default, Clone, Copy)]
struct Failed {
    count: i32,
    last_try_ms: i64,
}

pub struct SeekBlockAndLay {
    pub base: TaskBase,
    owner: u32,
    target: Option<((i32, i32, i32), Vec3d)>,
    move_speed: f32,
    now_stuck: bool,
    laid: bool,
    sit_days: f32,
    lay_time: f32,
    incubation_days: f64,
    chick_codes: Vec<String>,
    nest_types: Vec<String>,
    on_ground_chance: f64,
    fail_block_code: Option<String>,
    sit_time_now: f32,
    sit_end_day: f64,
    sit_anim_started: bool,
    portions_eaten_for_lay: f32,
    requires_nearby_entity_code: Option<String>,
    requires_nearby_entity_range: f32,
    sit_anim: Option<AnimMeta>,
    failed: HashMap<(i32, i32, i32), Failed>,
    last_poi_search_ms: i64,
    attempt_lay_egg_total_hours: f64,
}

impl SeekBlockAndLay {
    pub fn new(base: TaskBase, c: &Cfg<'_>, index: usize) -> Self {
        let chick_codes = c
            .strings("chickCodes")
            .or_else(|| c.str("chickCode").map(|s| vec![s.to_string()]))
            .unwrap_or_default();
        Self {
            base,
            owner: TaskManager::owner(index),
            target: None,
            move_speed: c.f32("movespeed", 0.02),
            now_stuck: false,
            laid: false,
            sit_days: c.f32("sitDays", 1.0),
            lay_time: c.f32("layTime", 1.5),
            incubation_days: c.f64("incubationDays", 5.0),
            chick_codes,
            nest_types: c.strings("nestTypes").unwrap_or_default(),
            on_ground_chance: 0.3,
            fail_block_code: c
                .str("failBlockCode")
                .map(|s| s.strip_prefix("game:").unwrap_or(s).to_string()),
            sit_time_now: 0.0,
            sit_end_day: 0.0,
            sit_anim_started: false,
            portions_eaten_for_lay: c.f32("portionsEatenForLay", 3.0),
            requires_nearby_entity_code: c.str("requiresNearbyEntityCode").map(str::to_string),
            requires_nearby_entity_range: c.f32("requiresNearbyEntityRange", 5.0),
            sit_anim: c
                .str("sitAnimation")
                .map(|s| AnimMeta::new(s, c.f32("sitAnimationSpeed", 1.0))),
            failed: HashMap::new(),
            last_poi_search_ms: 0,
            attempt_lay_egg_total_hours: 0.0,
        }
    }

    fn find_poi(&self, cx: &Cx<'_, '_>, radius: f32) -> Option<((i32, i32, i32), Vec3d)> {
        let now = cx.w.elapsed_ms;
        let me = cx.me.id;
        let env = cx.w.env;
        cx.w.env
            .nearest_nest(cx.me.phys.pos, radius, &self.nest_types, &|p| {
                if env.nest_occupied(p, me) {
                    return true;
                }
                self.failed
                    .get(&p)
                    .is_some_and(|f| !(f.count < 4 || f.last_try_ms < now - 60000))
            })
    }

    fn consume_food(&self, cx: &mut Cx<'_, '_>, portion: f32) -> bool {
        if cx.me.saturation >= portion {
            let eaten = if cx.w.rng.next_double() < 0.25 {
                portion
            } else {
                1.0
            };
            cx.me.saturation -= eaten;
            cx.me.watched_dirty = true;
            return true;
        }
        false
    }

    fn lay_egg_on_ground(&mut self, cx: &mut Cx<'_, '_>) {
        if cx.w.rng.next_double() > self.on_ground_chance {
            return;
        }
        let Some(code) = self.fail_block_code.clone() else {
            return;
        };
        let base = cx.me.phys.pos.as_block_pos();
        for (dx, dz) in [(0, 0), (1, 0), (0, -1), (-1, 0), (0, 1)] {
            let p = (base.0 + dx, base.1, base.2 + dz);
            if cx.w.ba.block(p.0, p.1, p.2, Layer::Fluid).is_liquid {
                continue;
            }
            if cx.w.ba.block(p.0, p.1, p.2, Layer::Default).replaceable < 6000 {
                continue;
            }
            if !cx
                .w
                .ba
                .block(p.0, p.1 - 1, p.2, Layer::MostSolid)
                .side_solid[4]
            {
                continue;
            }
            cx.w.emit(cx.me.id, AiAction::PlaceBlock { pos: p, code });
            let portion = self.portions_eaten_for_lay;
            self.consume_food(cx, portion);
            self.attempt_lay_egg_total_hours = -1.0;
            return;
        }
    }

    fn required_entity_nearby(&self, cx: &mut Cx<'_, '_>) -> bool {
        let Some(code) = self.requires_nearby_entity_code.clone() else {
            return false;
        };
        let r = self.requires_nearby_entity_range;
        let pattern = code.strip_prefix("game:").unwrap_or(&code).to_string();
        cx.w.nearest_entity_around(cx.me.phys.pos, r, r, |e| {
            e.alive && crate::ai::wildcard(&pattern, &e.code)
        })
        .is_some()
    }

    fn on_bad_target(&mut self, cx: &mut Cx<'_, '_>) {
        let mut new_target = None;
        if self.attempt_lay_egg_total_hours >= 0.0
            && cx.w.total_hours - self.attempt_lay_egg_total_hours > 12.0
        {
            self.lay_egg_on_ground(cx);
        } else if cx.w.rng.next_double() > 0.4 {
            new_target = self.find_poi(cx, 18.0);
        }
        if let Some((p, _)) = self.target {
            let f = self.failed.entry(p).or_default();
            f.count += 1;
            f.last_try_ms = cx.w.elapsed_ms;
        }
        if let Some(t) = new_target {
            self.target = Some(t);
            self.now_stuck = false;
            self.sit_time_now = 0.0;
            self.laid = false;
            cx.navigate_to_async(
                self.owner,
                t.1,
                self.move_speed,
                0.01 - 0.1,
                (true, true, false),
                1000,
                1,
                None,
            );
            self.sit_anim_started = false;
        }
    }
}

impl AiTask for SeekBlockAndLay {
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
        if self.last_poi_search_ms + 15000 > cx.w.elapsed_ms {
            return false;
        }
        if self.base.cooldown_until_ms > cx.w.elapsed_ms
            || self.base.cooldown_until_total_hours > cx.w.total_hours
        {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        self.portions_eaten_for_lay = 3.0;
        if cx.me.saturation < self.portions_eaten_for_lay {
            return false;
        }
        if self.attempt_lay_egg_total_hours <= 0.0 {
            self.attempt_lay_egg_total_hours = cx.w.total_hours;
        }
        self.last_poi_search_ms = cx.w.elapsed_ms;
        self.target = self.find_poi(cx, 42.0);
        if self.target.is_none() {
            self.lay_egg_on_ground(cx);
        }
        self.target.is_some()
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        if let Some(m) = self.base.anim_meta.as_mut() {
            m.ease_in_speed = 1.0;
            m.ease_out_speed = 1.0;
            let m = m.clone();
            cx.me.anims.start(&m);
        }
        self.now_stuck = false;
        self.sit_time_now = 0.0;
        self.laid = false;
        if let Some((_, c)) = self.target {
            cx.navigate_to_async(
                self.owner,
                c,
                self.move_speed,
                0.01 - 0.1,
                (true, true, false),
                1000,
                1,
                None,
            );
        }
        self.sit_anim_started = false;
    }
    fn can_continue_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        cx.me.traverser.ready()
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        let Some((nest, pos)) = self.target else {
            return false;
        };
        if cx.w.env.nest_occupied(nest, cx.me.id) {
            self.on_bad_target(cx);
            return false;
        }
        let d = pos.horizontal_square_distance_to(cx.me.phys.pos.x, cx.me.phys.pos.z);
        cx.me.traverser.set_desired_target(pos);
        if d <= 0.01 {
            cx.stop_traverser();
            if let Some(m) = &self.base.anim_meta {
                let code = m.code.clone();
                cx.me.anims.stop(&code);
            }
            if !cx.w.env.nest_suitable(nest) {
                self.on_bad_target(cx);
                return false;
            }
            cx.w.env.set_nest_occupier(nest, Some(cx.me.id));
            if let (Some(m), false) = (&self.sit_anim, self.sit_anim_started) {
                cx.me.anims.start(m);
                self.sit_anim_started = true;
                self.sit_end_day = cx.w.total_days + self.sit_days as f64;
            }
            self.sit_time_now += dt;
            if self.sit_time_now >= self.lay_time && !self.laid {
                self.laid = true;
                let chick =
                    (self.required_entity_nearby(cx) && !self.chick_codes.is_empty()).then(|| {
                        self.chick_codes[cx.w.rng.next_int(self.chick_codes.len() as i32) as usize]
                            .clone()
                    });
                if cx.w.env.nest_suitable(nest) {
                    cx.w.emit(
                        cx.me.id,
                        AiAction::LayEgg {
                            nest,
                            chick_code: chick,
                            incubation_days: self.incubation_days,
                        },
                    );
                    let portion = self.portions_eaten_for_lay;
                    self.consume_food(cx, portion);
                    self.attempt_lay_egg_total_hours = -1.0;
                    if let Some(s) = self.base.sound.clone() {
                        cx.play_sound(&s, self.base.sound_range, true);
                    }
                    self.failed.remove(&nest);
                    return false;
                }
            }
            if cx.w.total_days >= self.sit_end_day {
                self.failed.remove(&nest);
                return false;
            }
        } else if !cx.me.traverser.active {
            let rx = (cx.w.rng.next_f32() * 0.3 - 0.15) as f64;
            let rz = (cx.w.rng.next_f32() * 0.3 - 0.15) as f64;
            cx.navigate_to(
                self.owner,
                pos.offset(rx, 0.0, rz),
                self.move_speed,
                0.01 - 0.15,
                (true, true, false),
                500,
                0,
                None,
            );
        }
        if self.now_stuck {
            return false;
        }
        if self.attempt_lay_egg_total_hours > 0.0
            && cx.w.total_hours - self.attempt_lay_egg_total_hours > 12.0
        {
            self.lay_egg_on_ground(cx);
            return false;
        }
        true
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        self.base.finish_execute(cx, cancelled);
        self.attempt_lay_egg_total_hours = -1.0;
        cx.stop_traverser();
        if let Some(m) = &self.sit_anim {
            let code = m.code.clone();
            cx.me.anims.stop(&code);
        }
        if let Some((nest, _)) = self.target {
            cx.w.env.set_nest_occupier(nest, None);
        }
        if cancelled {
            self.base.cooldown_until_total_hours = 0.0;
        }
    }
    fn on_traverser_event(&mut self, cx: &mut Cx<'_, '_>, ev: TraverserEvent) {
        match ev {
            TraverserEvent::Stuck => {
                self.now_stuck = true;
                self.on_bad_target(cx);
            }
            TraverserEvent::GoalReached => {
                cx.me.traverser.active = true;
                if let Some((n, _)) = self.target {
                    self.failed.remove(&n);
                }
            }
            _ => {}
        }
    }
}
