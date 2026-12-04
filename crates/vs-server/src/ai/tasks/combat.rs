//! `AiTaskFleeEntity`, `AiTaskSeekEntity`, `AiTaskMeleeAttack` and their
//! targeting-entity / jealous variants.

use std::collections::HashMap;

use crate::ai::anim::AnimMeta;
use crate::ai::blocks::{CreatureType, Layer};
use crate::ai::geom::{angle_rad_distance, Cuboidd, Vec3d};
use crate::ai::pathfind::TraverserEvent;
use crate::ai::physics::OVERALL_SPEED_MULTIPLIER;
use crate::ai::task::{
    AiAction, AiTask, Cfg, Cx, DamageSource, DamageSourceKind, EntityView, Guard, GuardKind,
    LightKind, SiblingRequest, Targetable, TaskBase, TaskManager, ViewKind,
};

fn creature_type_cfg(c: &Cfg<'_>) -> Option<CreatureType> {
    c.get("aiCreatureType").map(|v| match v.as_i64() {
        Some(1) => CreatureType::LandCreature,
        Some(2) => CreatureType::Humanoid,
        Some(3) => CreatureType::HeatProofCreature,
        Some(4) => CreatureType::SeaCreature,
        Some(_) => CreatureType::Default,
        None => CreatureType::parse(v.as_str().unwrap_or("")),
    })
}

pub struct FleeEntity {
    pub base: TaskBase,
    pub t: Targetable,
    owner: u32,
    target_pos: Vec3d,
    target_yaw: f32,
    move_speed: f32,
    seeking_range: f32,
    fleeing_distance: f32,
    min_day_light: f32,
    flee_duration_ms: f32,
    instaflee_on_damage_chance: f32,
    cancel_on_hurt: bool,
    flee_start_ms: i64,
    stuck: bool,
    low_stability_attracted: bool,
    ignore_deep_day_light: bool,
    cancel_now: bool,
    now_fleeing_distance: f32,
    instaflee_now: bool,
    intelligent_flee: bool,
    creature_type: Option<CreatureType>,
    last_failed_path_search_ms: i64,
    rndnum: i32,
}

impl FleeEntity {
    pub fn new(base: TaskBase, c: &Cfg<'_>, index: usize, cx: &mut Cx<'_, '_>) -> Self {
        let seeking = c.f32("seekingRange", 25.0);
        Self {
            base,
            t: Targetable::new(c, true),
            owner: TaskManager::owner(index),
            target_pos: Vec3d::ZERO,
            target_yaw: 0.0,
            move_speed: c.f32("movespeed", 0.02),
            seeking_range: seeking,
            fleeing_distance: c.f32("fleeingDistance", seeking + 15.0),
            min_day_light: c.f32("minDayLight", -1.0),
            flee_duration_ms: c.i32("fleeDurationMs", 9000) as f32,
            instaflee_on_damage_chance: c.f32("instafleeOnDamageChance", 0.0),
            cancel_on_hurt: c.bool("cancelOnHurt", false),
            flee_start_ms: 0,
            stuck: false,
            low_stability_attracted: cx.me.ty.spawn_closer_low_stability,
            ignore_deep_day_light: c.bool("ignoreDeepDayLight", false),
            cancel_now: false,
            now_fleeing_distance: 0.0,
            instaflee_now: false,
            intelligent_flee: c.bool("intelligentFlee", false),
            creature_type: creature_type_cfg(c),
            last_failed_path_search_ms: -9999,
            rndnum: cx.w.rng.next_int(2000),
        }
    }

    fn intelli_flee_paused(&self, cx: &Cx<'_, '_>) -> bool {
        self.intelligent_flee
            && cx.w.elapsed_ms - self.last_failed_path_search_ms < 9000 + self.rndnum as i64
    }

    fn sun_rel(&self, cx: &Cx<'_, '_>) -> f32 {
        let p = cx.me.phys.pos;
        cx.light(
            (p.x as i32, p.y as i32, p.z as i32),
            LightKind::TimeOfDaySunLight,
        ) as f32
            / cx.w.env.sun_brightness().max(1) as f32
    }

    fn try_insta_flee(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        let target = self.t.target_entity.and_then(|id| cx.w.view(id).cloned());
        match target {
            Some(te) if cx.me.phys.pos.distance_to(te.pos) <= self.seeking_range as f64 => {
                self.now_fleeing_distance = cx.me.phys.pos.distance_to(te.pos) as f32 + 15.0;
                if cx.me.tolerates_damage_from(Some(&te)) {
                    self.now_fleeing_distance /= 2.5;
                }
                self.target_pos = self.t.update_target_pos_flee_mode(cx, cx.me.phys.yaw);
            }
            _ => {
                let yaw = cx.me.phys.yaw;
                let p = cx.me.phys.pos;
                self.target_pos = Vec3d::new(
                    p.x + (yaw.sin() as f64) * 200.0,
                    p.y,
                    p.z + (yaw.cos() as f64) * 200.0,
                );
                self.target_yaw = yaw;
                self.t.target_entity = None;
            }
        }
        self.instaflee_now = false;
        true
    }
}

impl AiTask for FleeEntity {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        self.base.sound_chance = (self.base.sound_chance + 0.002).min(1.01);
        if self.instaflee_now {
            return self.try_insta_flee(cx);
        }
        if cx.w.rng.next_double() > self.base.execution_chance {
            return false;
        }
        if self.intelli_flee_paused(cx) {
            return false;
        }
        if self.t.no_entity_codes()
            && (self.t.attacked_by_entity.is_none() || !self.t.retaliate_attacks)
        {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if self.min_day_light > 0.0 {
            if cx.me.ignore_daylight_flee {
                return false;
            }
            if self.ignore_deep_day_light && cx.me.phys.pos.y < (cx.w.env.sea_level() - 2) as f64 {
                return false;
            }
            if self.sun_rel(cx) < self.min_day_light {
                return false;
            }
        }
        let gen = Targetable::own_generation(cx);
        let fear = if self.base.when_in_emotion_states.is_some() {
            1.0
        } else {
            ((self.t.taming_generations - gen as f32) / self.t.taming_generations).max(0.0)
        };
        let range = fear * self.seeking_range;
        let own = cx.me.phys.pos;
        let t = &self.t;
        let found = {
            let cxr: &Cx<'_, '_> = cx;
            if self.low_stability_attracted {
                cxr.w.nearest_creature(own, range as f64, |e| {
                    e.is_agent()
                        && t.is_targetable(cxr, e, range, false)
                        && match &e.kind {
                            ViewKind::Player {
                                temporal_stability, ..
                            } => *temporal_stability > 0.25,
                            _ => true,
                        }
                })
            } else if t.entity_tags.is_none() {
                if t.first_letters.is_empty() {
                    cxr.w.nearest_creature(own, range as f64, |e| {
                        t.is_targetable_no_tags_all(cxr, e, range, false) && e.is_agent()
                    })
                } else {
                    cxr.w.nearest_creature(own, range as f64, |e| {
                        t.is_targetable_no_tags_no_all(cxr, e, range, false) && e.is_agent()
                    })
                }
            } else {
                cxr.w.nearest_creature(own, range as f64, |e| {
                    t.is_targetable(cxr, e, range, false) && e.is_agent()
                })
            }
        };
        self.t.target_entity = found;
        self.now_fleeing_distance = self.fleeing_distance;
        let Some(te) = found.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        if cx.me.tolerates_damage_from(Some(&te)) {
            self.now_fleeing_distance /= 2.0;
        }
        let yaw = ((te.pos.x - own.x).atan2(te.pos.z - own.z)) as f32;
        self.target_pos = self.t.update_target_pos_flee_mode(cx, yaw);
        true
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.t.start_execute(cx);
        self.cancel_now = false;
        self.base.sound_chance = (self.base.sound_chance - 0.2).max(0.025);
        let te = self.t.target_entity.and_then(|id| cx.w.view(id).cloned());
        if self.intelligent_flee {
            let depth = if cx.w.rng.next_double() < 0.05 {
                10000
            } else {
                3500
            };
            let from = te.map(|e| e.pos).unwrap_or(cx.me.phys.pos);
            cx.flee_async(
                self.owner,
                from,
                self.fleeing_distance,
                self.move_speed,
                (true, true, true),
                depth,
                self.creature_type,
            );
        } else {
            let size = te.map(|e| e.selection_box.x_size()).unwrap_or(0.0);
            cx.walk_towards(
                self.owner,
                self.target_pos,
                self.move_speed,
                size + 0.2,
                true,
                true,
            );
        }
        self.flee_start_ms = cx.w.elapsed_ms;
        self.stuck = false;
    }
    fn can_continue_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if self.intelligent_flee && cx.me.traverser.ready() {
            cx.me.last_good_path_ms = cx.w.elapsed_ms;
        }
        if self.intelligent_flee {
            return cx.me.traverser.ready();
        }
        true
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, _dt: f32) -> bool {
        let te = self.t.target_entity.and_then(|id| cx.w.view(id).cloned());
        if !self.intelligent_flee && cx.w.rng.next_double() < 0.2 {
            let yaw = match &te {
                None => -self.target_yaw,
                Some(e) => ((e.pos.x - cx.me.phys.pos.x).atan2(e.pos.z - cx.me.phys.pos.z)) as f32,
            };
            let t = self.t.update_target_pos_flee_mode(cx, yaw);
            cx.me.traverser.set_desired_target(t);
            cx.me.traverser.retarget();
        }
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        if let Some(e) = &te {
            let d = cx.me.phys.pos.square_distance_to(e.pos.x, e.pos.y, e.pos.z);
            if d > (self.now_fleeing_distance * self.now_fleeing_distance) as f64 {
                return false;
            }
        }
        if self.t.target_entity.is_none() && cx.w.elapsed_ms - self.flee_start_ms > 5000 {
            return false;
        }
        if cx.w.rng.next_double() < 0.25 {
            let sun = self.sun_rel(cx);
            if ((self.ignore_deep_day_light
                && cx.me.phys.pos.y < (cx.w.env.sea_level() - 2) as f64)
                || sun < self.min_day_light)
                && !cx.me.ignore_daylight_flee
            {
                return false;
            }
        }
        let target_alive = te
            .as_ref()
            .map_or(self.t.target_entity.is_none(), |e| e.alive);
        if !self.stuck
            && target_alive
            && ((cx.w.elapsed_ms - self.flee_start_ms) as f32) < self.flee_duration_ms
            && !self.cancel_now
        {
            return cx.me.traverser.active;
        }
        false
    }
    fn on_entity_hurt(&mut self, cx: &mut Cx<'_, '_>, source: &DamageSource, _damage: f32) {
        self.t.on_entity_hurt(cx, source);
        if self.cancel_on_hurt {
            self.cancel_now = true;
        }
        if !source.is_heal() && cx.w.rng.next_double() < self.instaflee_on_damage_chance as f64 {
            self.instaflee_now = true;
            self.t.target_entity = source.cause_entity;
        }
    }
    fn on_sibling_request(&mut self, _cx: &mut Cx<'_, '_>, req: &SiblingRequest) {
        let SiblingRequest::InstaFleeFrom(from) = req else {
            return;
        };
        self.instaflee_now = true;
        self.t.target_entity = *from;
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        cx.stop_traverser();
        self.base.finish_execute(cx, cancelled);
    }
    fn on_traverser_event(&mut self, cx: &mut Cx<'_, '_>, ev: TraverserEvent) {
        match ev {
            TraverserEvent::Stuck => self.stuck = true,
            TraverserEvent::GoalReached => {
                if !self.intelligent_flee {
                    cx.me.traverser.retarget();
                }
            }
            TraverserEvent::NoPath => {
                self.last_failed_path_search_ms = cx.w.elapsed_ms;
                cx.me.last_failed_path_ms = cx.w.elapsed_ms;
                self.stuck = true;
            }
            TraverserEvent::FoundPath => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttackPattern {
    DirectAttack,
    CircleTarget,
}

pub struct SeekEntity {
    pub base: TaskBase,
    pub t: Targetable,
    owner: u32,
    guard: Guard,
    target_pos: Vec3d,
    /// After the synchronous re-path, vanilla's traverser target and
    /// `targetPos` are the same `Vec3d` object.
    target_aliased: bool,
    move_speed: f32,
    seeking_range: f32,
    below_temp_seeking_range: f32,
    below_temp_threshold: f32,
    max_follow_time: f32,
    stop_now: bool,
    active: bool,
    current_follow_time: f32,
    alarm_herd: bool,
    leap_at_target: bool,
    leap_height_mul: f32,
    leap_animation_code: Option<String>,
    leap_chance: f32,
    attack_pattern: AttackPattern,
    creature_type: Option<CreatureType>,
    finished_ms: i64,
    jump_anim_on: bool,
    last_search_ms: i64,
    attack_mode_begin_ms: i64,
    last_hurt_by_target_ms: i64,
    extra_target_distance: f32,
    search_wait_ms: i32,
    last_goal_reached_pos: Option<Vec3d>,
    futility: Option<HashMap<i64, i32>>,
    jumped_ms: i64,
    last_path_update_seconds: f32,
    now_seek_range: f32,
    search_inanimate: bool,
    circle_unable_pending: bool,
}

impl SeekEntity {
    pub fn new(base: TaskBase, c: &Cfg<'_>, index: usize, kind: GuardKind) -> Self {
        let mut base = base;
        if base.id.is_none() {
            base.id = Some("seekentity".into());
        }
        let mut t = Targetable::new(c, false);
        t.taming_generations = c.f32("tamingGenerations", 10.0);
        Self {
            base,
            t,
            owner: TaskManager::owner(index),
            guard: Guard::new(kind),
            target_pos: Vec3d::ZERO,
            target_aliased: false,
            move_speed: c.f32("movespeed", 0.02),
            seeking_range: c.f32("seekingRange", 25.0),
            below_temp_seeking_range: c.f32("belowTempSeekingRange", 25.0),
            below_temp_threshold: c.f32("belowTempThreshold", -999.0),
            max_follow_time: c.f32("maxFollowTime", 60.0),
            stop_now: false,
            active: false,
            current_follow_time: 0.0,
            alarm_herd: c.bool("alarmHerd", false),
            leap_at_target: c.bool("leapAtTarget", false),
            leap_height_mul: c.f32("leapHeightMul", 1.0),
            leap_animation_code: match c.0.get("leapAnimation") {
                None => Some("jump".into()),
                Some(v) => v.as_str().map(str::to_string),
            },
            leap_chance: c.f32("leapChance", 1.0),
            attack_pattern: AttackPattern::DirectAttack,
            creature_type: creature_type_cfg(c),
            finished_ms: 0,
            jump_anim_on: false,
            last_search_ms: 0,
            attack_mode_begin_ms: 0,
            last_hurt_by_target_ms: 0,
            extra_target_distance: c.f32("extraTargetDistance", 0.0),
            search_wait_ms: if kind == GuardKind::TargetingEntity {
                1000
            } else {
                c.i32("searchWaitMs", 4000)
            },
            last_goal_reached_pos: None,
            futility: None,
            jumped_ms: 0,
            last_path_update_seconds: 0.0,
            now_seek_range: 0.0,
            search_inanimate: c
                .str("searchType")
                .is_some_and(|s| s.eq_ignore_ascii_case("Inanimate")),
            circle_unable_pending: false,
        }
    }

    fn get_seek_range(&self, cx: &Cx<'_, '_>) -> f32 {
        let mut r = self.seeking_range;
        if self.below_temp_threshold > -99.0
            && cx.w.env.temperature(cx.me.phys.pos.as_block_pos()) <= self.below_temp_threshold
        {
            r = self.below_temp_seeking_range;
        }
        if self
            .t
            .should_retaliate_for_range(cx, self.now_seek_range * 1.5, true)
        {
            r *= 1.5;
        }
        r
    }

    fn min_distance_to_target(&self, cx: &Cx<'_, '_>) -> f32 {
        let te = self.t.target_entity.and_then(|id| cx.w.view(id));
        let tx = te.map(|e| e.selection_box.x_size()).unwrap_or(0.0);
        self.extra_target_distance + (tx / 2.0 + cx.me.cfg.selection_box.x_size() / 2.0).max(0.1)
    }

    fn can_sense_futility(&mut self, cx: &Cx<'_, '_>, e: &EntityView, range: f64) -> bool {
        let r = self.t.can_sense(cx, e, range, true);
        if r {
            if let Some(f) = self.futility.as_mut() {
                if let Some(c) = f.get_mut(&e.id) {
                    if *c > 0 {
                        *c -= 2;
                        return false;
                    }
                }
            }
        }
        r
    }

    fn get_distance_to_target(&self, cx: &Cx<'_, '_>) -> f64 {
        let Some(te) = self.t.target_entity.and_then(|id| cx.w.view(id)) else {
            return f64::MAX;
        };
        let b = Cuboidd::from_rel(&te.selection_box, te.pos);
        let sel = cx.me.cfg.selection_box;
        let p = cx
            .me
            .phys
            .pos
            .offset(0.0, (sel.y2 / 2.0) as f64, 0.0)
            .ahead((sel.x_size() / 2.0) as f64, 0.0, cx.me.phys.yaw);
        b.shortest_distance_from_point(p)
    }

    fn try_circle_target(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        self.attack_pattern = AttackPattern::CircleTarget;
        let p = cx.me.phys.pos;
        let angle = ((p.x - self.target_pos.x).atan2(p.z - self.target_pos.z)) as f32;
        let sel = cx.me.cfg.selection_box;
        for _ in 0..3 {
            let value = angle as f64 + 0.5 + cx.w.rng.next_double() / 2.0;
            let distance = 4.0 + cx.w.rng.next_double() * 6.0;
            self.target_pos.x += (value as f32).sin() as f64 * distance;
            self.target_pos.z += (value as f32).cos() as f64 * distance;
            let tmp = (
                self.target_pos.x as i32,
                self.target_pos.y as i32,
                self.target_pos.z as i32,
            );
            let mut ok = false;
            for dy in 0..5 {
                let below = cx.w.ba.block(tmp.0, tmp.1 - dy, tmp.2, Layer::Default);
                if below.side_solid[4]
                    && !cx.is_colliding(
                        &sel,
                        Vec3d::new(
                            tmp.0 as f64 + 0.5,
                            (tmp.1 - dy + 1) as f64,
                            tmp.2 as f64 + 0.5,
                        ),
                        false,
                    )
                {
                    ok = true;
                    self.target_pos.y -= dy as f64;
                    self.target_pos.y += 1.0;
                    break;
                }
                let above = cx.w.ba.block(tmp.0, tmp.1 + dy, tmp.2, Layer::Default);
                if above.side_solid[4]
                    && !cx.is_colliding(
                        &sel,
                        Vec3d::new(
                            tmp.0 as f64 + 0.5,
                            (tmp.1 + dy + 1) as f64,
                            tmp.2 as f64 + 0.5,
                        ),
                        false,
                    )
                {
                    ok = true;
                    self.target_pos.y += dy as f64;
                    self.target_pos.y += 1.0;
                    break;
                }
            }
            if ok {
                let md = self.min_distance_to_target(cx);
                self.circle_unable_pending = true;
                cx.navigate_to_async(
                    self.owner,
                    self.target_pos,
                    self.move_speed,
                    md,
                    (true, true, true),
                    3500,
                    1,
                    None,
                );
                return true;
            }
        }
        false
    }

    fn on_circle_target_unable(&mut self, cx: &mut Cx<'_, '_>) {
        cx.sibling
            .push(SiblingRequest::InstaFleeFrom(self.t.target_entity));
    }
}

impl AiTask for SeekEntity {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if !self.guard.refresh(cx) {
            return false;
        }
        if self.guard.kind == GuardKind::TargetingEntity {
            if cx.me.command_sit {
                return false;
            }
            if cx.w.elapsed_ms - self.guard.last_attacking_found_ms > 30000
                || self.guard.last_attacking == self.guard.guarded
            {
                self.guard.last_attacking = None;
            }
        }
        if self.t.no_entity_codes()
            && (self.t.attacked_by_entity.is_none() || !self.t.retaliate_attacks)
        {
            return false;
        }
        let in_emo = self
            .base
            .when_in_emotion_states
            .as_ref()
            .is_some_and(|s| TaskBase::is_in_emotion_states(cx, s));
        if cx.w.rng.next_double() > self.base.execution_chance
            && !in_emo
            && !self.t.recently_attacked(cx)
        {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if self.base.when_in_emotion_states.is_none() && cx.w.rng.next_double() > 0.5 {
            return false;
        }
        if self.last_search_ms + self.search_wait_ms as i64 > cx.w.elapsed_ms {
            return false;
        }
        if self.jump_anim_on && cx.w.elapsed_ms - self.finished_ms > 2000 {
            cx.me.anims.stop("jump");
        }
        if self.base.cooldown_until_ms > cx.w.elapsed_ms && !self.t.recently_attacked(cx) {
            return false;
        }
        self.last_search_ms = cx.w.elapsed_ms;
        if !self.t.recently_attacked(cx) {
            self.t.attacked_by_entity = None;
        }
        self.now_seek_range = self.get_seek_range(cx);
        let attacker_ok = self
            .t
            .attacked_by_entity
            .and_then(|id| cx.w.view(id))
            .is_some_and(|a| self.guard.can_sense(a));
        if attacker_ok
            && self
                .t
                .should_retaliate_for_range(cx, self.now_seek_range, true)
        {
            self.t.target_entity = self.t.attacked_by_entity;
            if let Some(e) = self.t.target_entity.and_then(|id| cx.w.view(id)) {
                self.target_pos = e.pos;
            }
            return true;
        }
        let tamed = self.guard.kind == GuardKind::TargetingEntity
            || Targetable::own_generation(cx) as f32 >= self.t.taming_generations;
        let own = cx.me.phys.pos;
        let range = self.now_seek_range;
        let attacker = self
            .t
            .attacked_by_entity
            .and_then(|id| cx.w.view(id).cloned());
        let views = cx.w.views;
        let mut best: Option<(f64, i64)> = None;
        let r2 = (range as f64) * (range as f64);
        let inanimate = self.search_inanimate;
        for e in views.iter().filter(|e| e.is_creature() != inanimate) {
            let d = e.pos.square_distance_to(own.x, own.y, own.z);
            if d >= r2 || best.is_some_and(|(bd, _)| d >= bd) {
                continue;
            }
            if tamed
                && (self.t.is_non_attacking_player(e)
                    || cx.me.tolerates_damage_from(attacker.as_ref()))
            {
                continue;
            }
            let ok = if self.t.entity_tags.is_none() {
                if self.t.first_letters.is_empty() {
                    e.alive && self.can_sense_futility(cx, e, range as f64)
                } else {
                    self.t.is_target_entity(&e.code)
                        && e.alive
                        && self.can_sense_futility(cx, e, range as f64)
                }
            } else {
                self.t.is_targetable(cx, e, range, true)
            };
            if ok && !self.guard.can_sense(e) {
                continue;
            }
            if ok {
                best = Some((d, e.id));
            }
        }
        self.t.target_entity = best.map(|(_, id)| id);
        let Some(te) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        if self.alarm_herd && cx.me.herd_id > 0 {
            let herd = cx.me.herd_id;
            let me = cx.me.id;
            let mut notify = Vec::new();
            cx.w.nearest_entity_around(own, range, range, |e| {
                if e.id != me && e.is_agent() && e.alive && e.herd_id == herd {
                    notify.push(e.id);
                }
                false
            });
            for id in notify {
                cx.w.emit(
                    me,
                    AiAction::NotifySeekEntity {
                        target: id,
                        seek: te.id,
                    },
                );
            }
        }
        self.target_pos = te.pos;
        cx.me
            .phys
            .pos
            .square_distance_to(te.pos.x, te.pos.y, te.pos.z)
            > self.min_distance_to_target(cx) as f64
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.stop_now = false;
        self.active = true;
        self.current_follow_time = 0.0;
        self.attack_pattern = AttackPattern::DirectAttack;
        self.target_aliased = false;
        self.circle_unable_pending = false;
        let depth = if cx.w.rng.next_double() < 0.05 {
            10000
        } else {
            3500
        };
        let md = self.min_distance_to_target(cx);
        cx.navigate_to_async(
            self.owner,
            self.target_pos,
            self.move_speed,
            md,
            (true, true, true),
            depth,
            1,
            self.creature_type,
        );
        if self.guard.kind == GuardKind::TargetingEntity {
            self.guard.last_attacking_found_ms = cx.w.elapsed_ms;
            self.guard.last_attacking = self.t.target_entity;
        }
    }
    fn can_continue_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if cx.me.traverser.ready() {
            self.attack_mode_begin_ms = cx.w.elapsed_ms;
        }
        cx.me.traverser.ready()
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        let Some(te) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        if self.current_follow_time == 0.0 && (!self.stop_now || cx.w.rng.next_double() < 0.25) {
            self.base.start_execute(cx);
            self.t.start_execute(cx);
        }
        self.current_follow_time += dt;
        self.last_path_update_seconds += dt;
        let distance = self.get_distance_to_target(cx);
        if self.attack_pattern == AttackPattern::DirectAttack
            && self.last_path_update_seconds >= 0.75
            && self
                .target_pos
                .square_distance_to(te.pos.x, te.pos.y, te.pos.z)
                >= 9.0
        {
            self.target_pos = Vec3d::new(
                te.pos.x + te.motion.x * 10.0,
                te.pos.y,
                te.pos.z + te.motion.z * 10.0,
            );
            let md = self.min_distance_to_target(cx);
            cx.navigate_to(
                self.owner,
                self.target_pos,
                self.move_speed,
                md,
                (true, true, false),
                2000,
                1,
                None,
            );
            self.target_aliased = true;
            self.last_path_update_seconds = 0.0;
        }
        if self.leap_at_target {
            if let Some(meta) = self.base.anim_meta.clone() {
                if !cx.me.anims.is_active(&meta.code) {
                    let leap_active = self
                        .leap_animation_code
                        .as_deref()
                        .is_some_and(|c| cx.me.anims.is_active(c));
                    if !leap_active {
                        let mut m = meta;
                        m.ease_in_speed = 1.0;
                        m.ease_out_speed = 1.0;
                        self.base.anim_meta = Some(m.clone());
                        cx.me.anims.start(&m);
                    }
                }
            }
        }
        if self.jump_anim_on && cx.w.elapsed_ms - self.finished_ms > 2000 {
            if let Some(code) = &self.leap_animation_code {
                cx.me.anims.stop(code);
            }
            if let Some(m) = self.base.anim_meta.as_mut() {
                m.ease_in_speed = 1.0;
                m.ease_out_speed = 1.0;
                let m = m.clone();
                cx.me.anims.start(&m);
            }
        }
        if self.attack_pattern == AttackPattern::DirectAttack {
            cx.me.traverser.set_desired_target(te.pos);
            if self.target_aliased {
                self.target_pos = te.pos;
            }
        }
        let creative = matches!(
            te.kind,
            ViewKind::Player {
                invulnerable_mode: true,
                ..
            }
        );
        if !creative && self.leap_at_target && cx.w.rng.next_double() < self.leap_chance as f64 {
            let recently = cx.w.elapsed_ms - self.jumped_ms < 3000;
            let p = cx.me.phys.pos;
            if distance > 0.5 && distance < 4.0 && !recently && te.pos.y + 0.1 >= p.y {
                let dx = (te.pos.x + te.motion.x * 80.0 - p.x) / 30.0;
                let dz = (te.pos.z + te.motion.z * 80.0 - p.z) / 30.0;
                cx.me.phys.motion = cx.me.phys.motion
                    + Vec3d::new(
                        dx,
                        self.leap_height_mul as f64 * 0.13f64.max((te.pos.y - p.y) / 30.0),
                        dz,
                    );
                cx.me.phys.yaw = dx.atan2(dz) as f32;
                self.jumped_ms = cx.w.elapsed_ms;
                self.finished_ms = cx.w.elapsed_ms;
                if let Some(code) = self.leap_animation_code.clone() {
                    cx.me.anims.stop("walk");
                    cx.me.anims.stop("run");
                    cx.me.anims.start(&AnimMeta::new(&code, 1.0));
                    self.jump_anim_on = true;
                }
            }
            if recently && !cx.me.phys.collided() && distance < 0.5 {
                cx.me.phys.motion.scale(0.5);
            }
        }
        let min_dist = self.min_distance_to_target(cx);
        if te.alive
            && !self.stop_now
            && !creative
            && cx.me.traverser.active
            && self.current_follow_time < self.max_follow_time
            && distance < self.now_seek_range as f64
        {
            if !(distance > min_dist as f64) {
                return match &te.kind {
                    ViewKind::Player { tries_to_move, .. } => *tries_to_move,
                    ViewKind::Creature => te.motion.length_sq() > 1e-8,
                    _ => false,
                };
            }
            return true;
        }
        false
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        self.base.finish_execute(cx, cancelled);
        self.finished_ms = cx.w.elapsed_ms;
        cx.stop_traverser();
        self.active = false;
    }
    fn aggressive_target(&self) -> Option<i64> {
        self.t.target_entity
    }
    fn notify_seek_entity(&mut self, cx: &mut Cx<'_, '_>, target: i64) -> bool {
        self.t.target_entity = Some(target);
        if let Some(e) = cx.w.view(target) {
            self.target_pos = e.pos;
        }
        true
    }
    fn on_entity_hurt(&mut self, cx: &mut Cx<'_, '_>, source: &DamageSource, _damage: f32) {
        self.t.on_entity_hurt(cx, source);
        if self.t.target_entity != source.cause_entity && self.active {
            return;
        }
        self.last_hurt_by_target_ms = cx.w.elapsed_ms;
        let dist = source
            .cause_entity
            .and_then(|id| cx.w.view(id))
            .map(|e| e.pos.distance_to(cx.me.phys.pos) as f32)
            .unwrap_or(0.0);
        if dist > self.get_seek_range(cx) {
            cx.sibling
                .push(SiblingRequest::InstaFleeFrom(self.t.target_entity));
        }
    }
    fn on_traverser_event(&mut self, cx: &mut Cx<'_, '_>, ev: TraverserEvent) {
        match ev {
            TraverserEvent::Stuck => self.stop_now = true,
            TraverserEvent::NoPath => {
                if self.circle_unable_pending {
                    self.on_circle_target_unable(cx);
                } else if self.target_pos.distance_to(cx.me.phys.pos) < self.now_seek_range as f64
                    && !self.try_circle_target(cx)
                {
                    self.on_circle_target_unable(cx);
                }
            }
            TraverserEvent::GoalReached => {
                if self.attack_pattern != AttackPattern::DirectAttack {
                    return;
                }
                let p = cx.me.phys.pos;
                if let Some(last) = self.last_goal_reached_pos {
                    if last.square_distance_to(p.x, p.y, p.z) < 0.001 {
                        match self.futility.as_mut() {
                            None => self.futility = Some(HashMap::new()),
                            Some(f) => {
                                if let Some(t) = self.t.target_entity {
                                    let c = f.entry(t).or_insert(0);
                                    *c += 1;
                                    if *c > 19 {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
                self.last_goal_reached_pos = Some(p);
                cx.me.traverser.retarget();
            }
            TraverserEvent::FoundPath => {}
        }
    }
}

pub struct MeleeAttack {
    pub base: TaskBase,
    pub t: Targetable,
    last_check_or_attack_ms: i64,
    damage: f32,
    knockback_strength: f32,
    min_dist: f32,
    min_ver_dist: f32,
    attack_angle_range_deg: f32,
    damage_inflicted: bool,
    attack_duration_ms: i32,
    damage_player_at_ms: i32,
    damage_type: String,
    damage_tier: i32,
    attack_range: f32,
    turn_to_target: bool,
    /// `AiTaskEidolonMeleeAttack`: damage every contacted creature in a 6-block
    /// radius instead of only the locked target.
    cleave: bool,
    cur_turn_rad_per_sec: f32,
    did_start_anim: bool,
    guard: Guard,
}

/// `GlobalConstants.CreatureDamageModifier` (`creatureStrength` world config).
pub const CREATURE_DAMAGE_MODIFIER: f32 = 1.0;

impl MeleeAttack {
    pub fn new(base: TaskBase, c: &Cfg<'_>, kind: GuardKind) -> Self {
        let damage = c.f32("damage", 2.0);
        let cleave = base.code == "eidolonmeleeattack";
        let attack_range = if cleave {
            // `AiTaskEidolonMeleeAttack` constructor overrides the config.
            4.25
        } else {
            c.f32("attackRange", 3.0)
        };
        Self {
            base,
            t: Targetable::new(c, false),
            last_check_or_attack_ms: 0,
            damage,
            knockback_strength: c.f32("knockbackStrength", (damage / 4.0).sqrt()),
            min_dist: c.f32("minDist", 2.0),
            min_ver_dist: c.f32("minVerDist", 1.0),
            attack_angle_range_deg: c.f32("attackAngleRangeDeg", 20.0),
            damage_inflicted: false,
            attack_duration_ms: c.i32("attackDurationMs", 1500),
            damage_player_at_ms: c.i32("damagePlayerAtMs", 1000),
            damage_type: c.str("damageType").unwrap_or("BluntAttack").to_string(),
            damage_tier: c.i32("damageTier", 0),
            attack_range,
            turn_to_target: !cleave,
            cleave,
            cur_turn_rad_per_sec: 0.0,
            did_start_anim: false,
            guard: Guard::new(kind),
        }
    }

    fn attack_target(&mut self, cx: &mut Cx<'_, '_>) {
        if self.cleave {
            let me = cx.me.id;
            let pos = cx.me.phys.pos;
            let mut targets: Vec<i64> = Vec::new();
            {
                let cxr: &Cx<'_, '_> = cx;
                for view in cxr.w.views.iter() {
                    if view.id == me
                        || !view.is_creature()
                        || !view.interactable
                        || !view.alive
                    {
                        continue;
                    }
                    if view.pos.square_distance_to(pos.x, pos.y, pos.z) > 36.0 {
                        continue;
                    }
                    if self
                        .t
                        .has_direct_contact(cxr, view, self.min_dist, self.min_ver_dist)
                    {
                        targets.push(view.id);
                    }
                }
            }
            for target in targets {
                let mut src = DamageSource::new(DamageSourceKind::Entity, &self.damage_type);
                src.source_entity = Some(me);
                src.cause_entity = Some(me);
                src.damage_tier = self.damage_tier;
                // `AiTaskEidolonMeleeAttack.attackTarget` halves knockback.
                src.knockback_strength = self.knockback_strength / 2.0;
                src.source_pos = Some(pos);
                cx.w.emit(
                    me,
                    AiAction::Damage {
                        target,
                        source: src,
                        damage: self.damage * CREATURE_DAMAGE_MODIFIER,
                    },
                );
            }
            return;
        }
        let Some(te) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return;
        };
        if !self
            .t
            .has_direct_contact(cx, &te, self.min_dist, self.min_ver_dist)
        {
            return;
        }
        let mut src = DamageSource::new(DamageSourceKind::Entity, &self.damage_type);
        src.source_entity = Some(cx.me.id);
        src.cause_entity = Some(cx.me.id);
        src.damage_tier = self.damage_tier;
        src.knockback_strength = self.knockback_strength;
        src.source_pos = Some(cx.me.phys.pos);
        let lethal = te.health <= self.damage * CREATURE_DAMAGE_MODIFIER && !te.is_player();
        cx.w.emit(
            cx.me.id,
            AiAction::Damage {
                target: te.id,
                source: src,
                damage: self.damage * CREATURE_DAMAGE_MODIFIER,
            },
        );
        // `alive && !targetEntity.Alive` after ReceiveDamage.
        if te.alive && lethal {
            cx.me.last_meal_total_hours = cx.w.total_hours;
            cx.me.watched_dirty = true;
            cx.trigger_emotion("saturated", te.id);
        }
    }
}

impl AiTask for MeleeAttack {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if !self.guard.refresh(cx) {
            return false;
        }
        if self.guard.kind == GuardKind::TargetingEntity {
            if cx.w.elapsed_ms - self.guard.last_attacking_found_ms > 30000 {
                self.guard.last_attacking = None;
            }
            if self.t.attacked_by_entity.is_some()
                && self.t.attacked_by_entity == self.guard.guarded
            {
                self.t.attacked_by_entity = None;
            }
        }
        let now = cx.w.elapsed_ms;
        if now - self.last_check_or_attack_ms < self.attack_duration_ms as i64
            || self.base.cooldown_until_ms > now
        {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        let sel = cx.me.cfg.selection_box;
        let pos = cx
            .me
            .phys
            .pos
            .offset(0.0, (sel.y2 / 2.0) as f64, 0.0)
            .ahead((sel.x_size() / 2.0) as f64, 0.0, cx.me.phys.yaw);
        let gen = Targetable::own_generation(cx);
        let tamed = gen as f32 >= self.t.taming_generations;
        let mut fear =
            ((self.t.taming_generations - gen as f32) / self.t.taming_generations).max(0.0);
        if self.base.when_in_emotion_states.is_some() {
            fear = 1.0;
        }
        if fear <= 0.0 {
            return false;
        }
        if cx.w.elapsed_ms - self.t.attacked_by_entity_ms > 30000 {
            self.t.attacked_by_entity = None;
        }
        let attacker = self
            .t
            .attacked_by_entity
            .and_then(|id| cx.w.view(id).cloned());
        if self.t.should_retaliate_for_range(cx, 15.0, true)
            && attacker.as_ref().is_some_and(|a| {
                self.guard.can_sense(a)
                    && self
                        .t
                        .has_direct_contact(cx, a, self.min_dist, self.min_ver_dist)
            })
        {
            self.t.target_entity = self.t.attacked_by_entity;
        } else {
            let r = self.attack_range * fear;
            let t = &self.t;
            let guard = &self.guard;
            let cxr: &Cx<'_, '_> = cx;
            self.t.target_entity = cxr.w.nearest_entity_around(pos, r, r, |e| {
                if !guard.can_sense(e) {
                    return false;
                }
                if tamed
                    && (t.is_non_attacking_player(e)
                        || cxr.me.tolerates_damage_from(attacker.as_ref()))
                {
                    return false;
                }
                t.is_targetable(cxr, e, 15.0, true)
                    && t.has_direct_contact(cxr, e, self.min_dist, self.min_ver_dist)
            });
        }
        self.last_check_or_attack_ms = cx.w.elapsed_ms;
        self.damage_inflicted = false;
        self.t.target_entity.is_some()
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        if self.guard.kind == GuardKind::TargetingEntity {
            self.guard.last_attacking_found_ms = cx.w.elapsed_ms;
            self.guard.last_attacking = self.t.target_entity;
        }
        self.did_start_anim = false;
        self.cur_turn_rad_per_sec = cx.me.traverser.cur_turn_rad_per_sec;
        if !self.turn_to_target {
            self.base.start_execute(cx);
            self.t.start_execute(cx);
        }
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        let Some(te) = self.t.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        let mut correct_yaw = true;
        if self.turn_to_target {
            let own = cx.me.phys.pos;
            let desired = ((te.pos.x - own.x).atan2(te.pos.z - own.z)) as f32;
            let yaw_dist = angle_rad_distance(cx.me.phys.yaw, desired);
            let lim = self.cur_turn_rad_per_sec * dt * OVERALL_SPEED_MULTIPLIER;
            cx.me.phys.yaw += yaw_dist.clamp(-lim, lim);
            cx.me.phys.yaw %= std::f32::consts::PI * 2.0;
            correct_yaw =
                yaw_dist.abs() < self.attack_angle_range_deg * (std::f32::consts::PI / 180.0);
            if correct_yaw && !self.did_start_anim {
                self.did_start_anim = true;
                self.base.start_execute(cx);
                self.t.start_execute(cx);
            }
        }
        if self.last_check_or_attack_ms + self.damage_player_at_ms as i64 > cx.w.elapsed_ms {
            return true;
        }
        if !self.damage_inflicted && correct_yaw {
            self.attack_target(cx);
            self.damage_inflicted = true;
        }
        self.last_check_or_attack_ms + self.attack_duration_ms as i64 > cx.w.elapsed_ms
    }
    fn on_entity_hurt(&mut self, cx: &mut Cx<'_, '_>, source: &DamageSource, _damage: f32) {
        self.t.on_entity_hurt(cx, source);
    }
    fn aggressive_target(&self) -> Option<i64> {
        self.t.target_entity
    }
}
