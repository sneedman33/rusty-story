//! `AiTaskStayCloseToEntity` (+ `FollowLeadHolder`,
//! `StayCloseToGuardedEntity`) and `AiTaskSeekFoodAndEat`.

use std::collections::HashMap;

use crate::ai::anim::AnimMeta;
use crate::ai::blocks::Layer;
use crate::ai::geom::{Cuboidd, Vec3d};
use crate::ai::pathfind::TraverserEvent;
use crate::ai::task::{AiAction, AiTask, Cfg, Cx, Diet, FoodPoi, TaskBase, TaskManager};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StayKind {
    Plain,
    LeadHolder,
    Guarded,
    /// `AiTaskComeToOwner`.
    Owner,
}

pub struct StayClose {
    pub base: TaskBase,
    owner: u32,
    kind: StayKind,
    target_entity: Option<i64>,
    move_speed: f32,
    range: f32,
    max_distance: f32,
    entity_code: Option<String>,
    stuck: bool,
    only_if_lower_id: bool,
    allow_teleport: bool,
    teleport_after_range: f32,
    teleport_to_range: i32,
    teleport_max_range: i32,
    min_seek_seconds: f32,
    target_offset: Vec3d,
    initial_target_pos: Vec3d,
    pub allow_teleport_count: i32,
    executing_seconds: f32,
    stuck_counter: i32,
    /// Vanilla writes this but compares `cooldownUntilMs`.
    _cooldown_until_total_ms: i64,
    // FollowLeadHolder
    lead_min_generation: i32,
    goal_reached_ms: i64,
    // StayCloseToGuardedEntity
    pub guarded_entity: Option<i64>,
    // AiTaskComeToOwner
    last_executed_ms: i64,
}

impl StayClose {
    pub fn new(base: TaskBase, c: &Cfg<'_>, index: usize, kind: StayKind) -> Self {
        Self {
            base,
            owner: TaskManager::owner(index),
            kind,
            target_entity: None,
            move_speed: c.f32("movespeed", 0.03),
            range: c.f32("searchRange", 8.0),
            max_distance: c.f32("maxDistance", 3.0),
            entity_code: c.str("entityCode").map(str::to_string),
            stuck: false,
            only_if_lower_id: c.bool("onlyIfLowerId", false),
            allow_teleport: c.bool("allowTeleport", false),
            teleport_after_range: c.f32("teleportAfterRange", 30.0),
            teleport_to_range: c.i32("teleportToRange", 1),
            teleport_max_range: c.i32("teleportMaxRange", i32::MAX),
            min_seek_seconds: if kind == StayKind::Owner {
                10.0
            } else {
                c.f32("minSeekSeconds", 3.0)
            },
            target_offset: Vec3d::ZERO,
            initial_target_pos: Vec3d::ZERO,
            allow_teleport_count: 0,
            executing_seconds: 0.0,
            stuck_counter: 0,
            _cooldown_until_total_ms: 0,
            lead_min_generation: c.i32("minGeneration", 0),
            goal_reached_ms: 0,
            guarded_entity: None,
            last_executed_ms: 0,
        }
    }

    fn find_decent_teleport_pos(&self, cx: &mut Cx<'_, '_>, te: Vec3d) -> Option<Vec3d> {
        for i in self.teleport_to_range..self.teleport_to_range + 30 {
            let range = (i as f32 / 5.0).clamp(2.0, 4.5) as f64;
            let rx = cx.w.rng.next_double() * 2.0 * range - range;
            let rz = cx.w.rng.next_double() * 2.0 * range - range;
            for j in 0..8 {
                let dy = (1 - j % 2 * 2) * ((j as f32 / 2.0).ceil() as i32);
                let mut pos = Vec3d::new(te.x + rx, te.y + dy as f64, te.z + rz);
                let b = (pos.x as i32, pos.y as i32, pos.z as i32);
                let above = cx.w.ba.block(b.0, b.1, b.2, Layer::Default);
                if !cx.w.ba.collision_boxes(b.0, b.1, b.2, above.id).is_empty()
                    || above.inside_damage as i32 > 0
                {
                    continue;
                }
                let below = cx.w.ba.block(b.0, b.1 - 1, b.2, Layer::Default);
                let boxes = cx.w.ba.collision_boxes(b.0, b.1 - 1, b.2, below.id);
                if boxes.is_empty() {
                    continue;
                }
                if below.inside_damage as i32 <= 0 {
                    pos.y = ((pos.y as i32 - 1) as f32
                        + boxes.iter().map(|c| c.y2).fold(f32::MIN, f32::max))
                        as f64;
                    return Some(pos);
                }
            }
        }
        None
    }

    fn try_teleport(&mut self, cx: &mut Cx<'_, '_>) {
        if (!self.allow_teleport && self.allow_teleport_count <= 0) || self.target_entity.is_none()
        {
            return;
        }
        let Some(te) = self
            .target_entity
            .and_then(|id| cx.w.view(id))
            .map(|e| e.pos)
        else {
            return;
        };
        if let Some(pos) = self.find_decent_teleport_pos(cx, te) {
            cx.me.phys.pos = pos;
            cx.me.teleported = true;
            self.initial_target_pos = te;
            cx.me.traverser.retarget();
            self.allow_teleport_count = (self.allow_teleport_count - 1).max(0);
        }
    }

    fn lead_should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        self.min_seek_seconds = 99.0;
        if cx.me.generation < self.lead_min_generation {
            return false;
        }
        if cx.w.elapsed_ms - self.goal_reached_ms < 1000 {
            return false;
        }
        let Some(holder) = cx.w.env.lead_holder(cx.me.id) else {
            return false;
        };
        self.target_entity = Some(holder);
        let Some(te) = cx.w.view(holder) else {
            return false;
        };
        te.pos.distance_to(cx.me.phys.pos) >= 2.0
    }
}

impl AiTask for StayClose {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        match self.kind {
            StayKind::LeadHolder => return self.lead_should_execute(cx),
            StayKind::Guarded => {
                if cx.w.rng.next_double() < 0.1 {
                    self.guarded_entity = cx.me.guarded_entity;
                }
                let Some(g) = self.guarded_entity else {
                    return false;
                };
                if cx.w.rng.next_double() > 0.10000000149011612 {
                    return false;
                }
                if cx.me.command_sit {
                    return false;
                }
                self.target_entity = Some(g);
                let Some(te) = cx.w.view(g) else { return false };
                return cx
                    .me
                    .phys
                    .pos
                    .square_distance_to(te.pos.x, te.pos.y, te.pos.z) as f32
                    as f64
                    > (self.max_distance * self.max_distance) as f64;
            }
            StayKind::Owner => {
                if cx.me.owner_uid.is_none() {
                    self.last_executed_ms = -99999;
                    return false;
                }
                if !(((cx.w.elapsed_ms - self.last_executed_ms) as f32) / 1000.0 < 20.0) {
                    return false;
                }
            }
            StayKind::Plain => {}
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if cx.w.rng.next_double() > self.base.execution_chance {
            return false;
        }
        if self.stuck_counter > 3 {
            self.stuck_counter = 0;
            self._cooldown_until_total_ms = cx.w.elapsed_ms + 60000;
        }
        if cx.w.elapsed_ms < self.base.cooldown_until_ms {
            return false;
        }
        let target_alive = self
            .target_entity
            .and_then(|id| cx.w.view(id))
            .is_some_and(|e| e.alive);
        if !target_alive {
            let me = cx.me.id;
            let code = self.entity_code.clone().unwrap_or_default();
            let lower = self.only_if_lower_id;
            self.target_entity =
                cx.w.nearest_entity_around(cx.me.phys.pos, self.range, 2.0, |e| {
                    (!lower || e.id < me) && e.code == code
                });
        }
        if let Some(te) = self.target_entity.and_then(|id| cx.w.view(id)) {
            if !te.alive || te.should_despawn {
                self.target_entity = None;
            }
        }
        let Some(te) = self.target_entity.and_then(|id| cx.w.view(id)) else {
            return false;
        };
        cx.me
            .phys
            .pos
            .square_distance_to(te.pos.x, te.pos.y, te.pos.z) as f32 as f64
            > (self.max_distance * self.max_distance) as f64
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        if self.kind == StayKind::Owner {
            self.last_executed_ms = cx.w.elapsed_ms;
            let owner = cx.me.owner_uid.clone();
            self.target_entity = cx
                .w
                .views
                .iter()
                .find(|v| matches!(&v.kind, crate::ai::task::ViewKind::Player { uid, .. } if Some(uid) == owner.as_ref()))
                .map(|v| v.id);
            if let Some(te) = self.target_entity.and_then(|id| cx.w.view(id).cloned()) {
                let size = te.selection_box.x_size();
                cx.navigate_to_async(
                    self.owner,
                    te.pos,
                    self.move_speed,
                    size + 0.2,
                    (true, true, false),
                    1000,
                    1,
                    None,
                );
                self.target_offset = Vec3d::new(
                    cx.w.rng.next_double() * 2.0 - 1.0,
                    0.0,
                    cx.w.rng.next_double() * 2.0 - 1.0,
                );
                self.stuck = false;
            }
        }
        let Some(te) = self.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return;
        };
        let size = te.selection_box.x_size();
        if self.kind == StayKind::LeadHolder {
            cx.walk_towards(self.owner, te.pos, self.move_speed, size + 1.0, true, true);
            self.target_offset = Vec3d::ZERO;
            self.stuck = false;
        }
        // AiTaskStayCloseToEntity.StartExecute
        self.base.start_execute(cx);
        self.executing_seconds = 0.0;
        self.initial_target_pos = te.pos;
        if te.pos.distance_to(cx.me.phys.pos) > self.teleport_max_range as f64 {
            self.stuck = true;
            return;
        }
        cx.navigate_to_async(
            self.owner,
            te.pos,
            self.move_speed,
            size + 0.2,
            (true, true, true),
            1000,
            1,
            None,
        );
        self.target_offset = Vec3d::new(
            cx.w.rng.next_double() * 2.0 - 1.0,
            0.0,
            cx.w.rng.next_double() * 2.0 - 1.0,
        );
        self.stuck = false;
        if self.kind == StayKind::Guarded {
            cx.navigate_to_async(
                self.owner,
                te.pos,
                self.move_speed,
                size + 0.2,
                (true, true, true),
                1000,
                1,
                None,
            );
            self.target_offset = Vec3d::new(
                cx.w.rng.next_double() * 2.0 - 1.0,
                0.0,
                cx.w.rng.next_double() * 2.0 - 1.0,
            );
            self.stuck = false;
        }
    }
    fn can_continue_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        cx.me.traverser.ready()
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        let Some(te) = self.target_entity.and_then(|id| cx.w.view(id).cloned()) else {
            return false;
        };
        if self.kind == StayKind::LeadHolder {
            let size = te.selection_box.x_size();
            let d = te.pos.distance_to(cx.me.phys.pos);
            if d > 2.0 {
                self.initial_target_pos = te.pos;
                cx.walk_towards(self.owner, te.pos, self.move_speed, size + 1.0, true, true);
            }
            if d < (size + 1.0) as f64 {
                return false;
            }
            return cx.w.env.lead_holder(cx.me.id) == Some(te.id);
        }
        if self.initial_target_pos.distance_to(te.pos) > 3.0 {
            self.initial_target_pos = te.pos;
            cx.me.traverser.retarget();
        }
        let t = Vec3d::new(
            te.pos.x + self.target_offset.x,
            te.pos.y,
            te.pos.z + self.target_offset.z,
        );
        cx.me.traverser.set_desired_target(t);
        let dist = cx.me.phys.pos.square_distance_to(t.x, t.y, t.z) as f32;
        if dist < 9.0 {
            cx.stop_traverser();
            return false;
        }
        if (self.allow_teleport || self.allow_teleport_count > 0)
            && self.executing_seconds > 4.0
            && (dist > self.teleport_after_range * self.teleport_after_range || self.stuck)
            && cx.w.rng.next_double() < 0.05
        {
            self.try_teleport(cx);
        }
        self.executing_seconds += dt;
        if self.stuck || !cx.me.traverser.active {
            return self.executing_seconds < self.min_seek_seconds;
        }
        true
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        if self.stuck {
            self.stuck_counter += 1;
        } else {
            self.stuck_counter = 0;
        }
        self.base.finish_execute(cx, cancelled);
    }
    fn on_traverser_event(&mut self, cx: &mut Cx<'_, '_>, ev: TraverserEvent) {
        match ev {
            TraverserEvent::Stuck => self.stuck = true,
            TraverserEvent::GoalReached => {
                if self.kind == StayKind::LeadHolder {
                    self.goal_reached_ms = cx.w.elapsed_ms;
                }
            }
            // Guarded's own `tryTeleport` no-path callback never registers:
            // its second `NavigateTo_Async` is rejected while the base
            // search is pending.
            TraverserEvent::NoPath => {}
            TraverserEvent::FoundPath => {}
        }
    }
}

#[derive(Default, Clone, Copy)]
struct FailedAttempt {
    count: i32,
    last_try_ms: i64,
}

pub struct SeekFoodAndEat {
    pub base: TaskBase,
    owner: u32,
    eat_sound: Option<String>,
    target_poi: Option<FoodPoi>,
    move_speed: f32,
    stuck_at_ms: i64,
    now_stuck: bool,
    eat_time: f32,
    eat_time_now: f32,
    sound_played: bool,
    do_consume_portion: bool,
    eat_anim_started: bool,
    eat_loose_items: bool,
    quantity_eaten: f32,
    eat_anim: Option<AnimMeta>,
    eat_anim_loose: Option<AnimMeta>,
    failed: HashMap<String, FailedAttempt>,
    extra_target_dist: f32,
    last_poi_search_ms: i64,
    diet: Option<Diet>,
}

fn poi_key(p: &FoodPoi) -> String {
    match p {
        FoodPoi::LooseItem { entity_id, .. } => format!("i{entity_id}"),
        FoodPoi::Block { pos, .. } => format!("b{},{},{}", pos.0, pos.1, pos.2),
    }
}

impl SeekFoodAndEat {
    pub fn new(base: TaskBase, c: &Cfg<'_>, index: usize, cx: &mut Cx<'_, '_>) -> Self {
        let anim = |code_key: &str, speed_key: &str| {
            c.str(code_key).map(|code| {
                let mut m = AnimMeta::new(code, c.f32(speed_key, 1.0));
                m.ease_in_speed = 10.0;
                m
            })
        };
        Self {
            owner: TaskManager::owner(index),
            eat_sound: c.str("eatSound").map(|s| {
                let s = s.strip_prefix("game:").unwrap_or(s);
                format!("sounds/{s}")
            }),
            target_poi: None,
            move_speed: c.f32("movespeed", 0.02),
            stuck_at_ms: -9999,
            now_stuck: false,
            eat_time: c.f32("eatTime", 1.5),
            eat_time_now: 0.0,
            sound_played: false,
            do_consume_portion: c.bool("doConsumePortion", true),
            eat_anim_started: false,
            eat_loose_items: c.bool("eatLooseItems", true),
            quantity_eaten: 0.0,
            eat_anim: anim("eatAnimation", "eatAnimationSpeed"),
            eat_anim_loose: anim("eatAnimationLooseItems", "eatAnimationSpeedLooseItems"),
            failed: HashMap::new(),
            extra_target_dist: 0.0,
            last_poi_search_ms: 0,
            diet: cx.me.ty.diet.clone(),
            base,
        }
    }

    fn min_distance_to_target(&self, cx: &Cx<'_, '_>) -> f32 {
        (self.extra_target_dist + 0.6).max(cx.me.cfg.selection_box.x_size() / 2.0 + 0.05)
    }

    fn suitable(&self, cx: &Cx<'_, '_>, poi: &FoodPoi) -> bool {
        let Some(diet) = &self.diet else { return false };
        match poi {
            FoodPoi::LooseItem { entity_id, .. } => cx.w.view(*entity_id).is_some_and(|v| {
                matches!(v.kind, crate::ai::task::ViewKind::Item { stack_size, .. } if stack_size > 0)
            }),
            _ => cx.w.env.food_poi_suitable(poi, diet),
        }
    }
}

impl AiTask for SeekFoodAndEat {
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
        if self.base.is_on_cooldown(cx) {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        if cx.me.should_eat == Some(false) && cx.w.rng.next_double() < 0.996 {
            return false;
        }
        let Some(diet) = self.diet.clone() else {
            return false;
        };
        self.target_poi = None;
        self.extra_target_dist = 0.0;
        self.last_poi_search_ms = cx.w.elapsed_ms;
        if self.eat_loose_items {
            let env = cx.w.env;
            let mut found = None;
            cx.w.walk_entities(cx.me.phys.pos, 10.0, true, |e| {
                if let crate::ai::task::ViewKind::Item {
                    item_class,
                    item_id,
                    ..
                } = e.kind
                {
                    let (cat, tags) = env.item_food(item_class, item_id);
                    if diet.matches(cat.as_deref(), &tags, 0.0) {
                        found = Some(FoodPoi::LooseItem {
                            entity_id: e.id,
                            pos: e.pos,
                        });
                        return false;
                    }
                }
                true
            });
            self.target_poi = found;
        }
        if self.target_poi.is_none() {
            let now = cx.w.elapsed_ms;
            let failed = &self.failed;
            self.target_poi =
                cx.w.env
                    .nearest_food_poi(cx.me.phys.pos, 48.0, &diet, &|poi| {
                        failed
                            .get(&poi_key(poi))
                            .is_some_and(|f| !(f.count < 4 || f.last_try_ms < now - 60000))
                    });
        }
        self.target_poi.is_some()
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.stuck_at_ms = -9999;
        self.now_stuck = false;
        self.sound_played = false;
        self.eat_time_now = 0.0;
        let pos = self
            .target_poi
            .as_ref()
            .map(|p| p.position())
            .unwrap_or(cx.me.phys.pos);
        let md = self.min_distance_to_target(cx) - 0.1;
        cx.navigate_to_async(
            self.owner,
            pos,
            self.move_speed,
            md,
            (true, true, false),
            1000,
            1,
            None,
        );
        self.eat_anim_started = false;
    }
    fn can_continue_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        cx.me.traverser.ready()
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        let Some(poi) = self.target_poi.clone() else {
            return false;
        };
        let pos = poi.position();
        cx.me.traverser.set_desired_target(pos);
        let sel = cx.me.cfg.selection_box;
        let dist = Cuboidd::from_rel(&sel, cx.me.phys.pos).shortest_distance_from_point(pos);
        let min_dist = self.min_distance_to_target(cx);
        if dist <= min_dist as f64 {
            cx.stop_traverser();
            if let Some(m) = &self.base.anim_meta {
                if cx.me.anims.is_active(&m.code) {
                    let code = m.code.clone();
                    cx.me.anims.stop(&code);
                }
            }
            if cx.me.should_eat == Some(false) {
                return false;
            }
            if !self.suitable(cx, &poi) {
                return false;
            }
            if let (Some(eat), false) = (&self.eat_anim, self.eat_anim_started) {
                let meta = match (&poi, &self.eat_anim_loose) {
                    (FoodPoi::LooseItem { .. }, Some(l)) => l.clone(),
                    _ => eat.clone(),
                };
                cx.me.anims.start(&meta);
                self.eat_anim_started = true;
            }
            self.eat_time_now += dt;
            if let FoodPoi::LooseItem { entity_id, .. } = &poi {
                cx.w.emit(
                    cx.me.id,
                    AiAction::EatParticles {
                        pos,
                        item: *entity_id,
                    },
                );
            }
            if self.eat_time_now > self.eat_time * 0.75 && !self.sound_played {
                self.sound_played = true;
                if let Some(s) = self.eat_sound.clone() {
                    cx.play_sound(&s, 16.0, true);
                }
            }
            if self.eat_time_now >= self.eat_time {
                if self.do_consume_portion {
                    let sat = match &poi {
                        FoodPoi::LooseItem { entity_id, .. } => {
                            cx.w.emit(cx.me.id, AiAction::ConsumeItem { item: *entity_id });
                            1.0
                        }
                        _ => cx.w.env.consume_food_poi(&poi, cx.me.id),
                    };
                    self.quantity_eaten += sat;
                    cx.me.saturation += sat;
                    cx.me.last_meal_total_hours = cx.w.total_hours;
                    cx.me.watched_dirty = true;
                } else {
                    self.quantity_eaten = 1.0;
                }
                self.failed.remove(&poi_key(&poi));
                return false;
            }
        } else if !cx.me.traverser.active {
            let rx = (cx.w.rng.next_double() as f32 * 0.3 - 0.15) as f64;
            let rz = (cx.w.rng.next_double() as f32 * 0.3 - 0.15) as f64;
            if !cx.navigate_to(
                self.owner,
                pos.offset(rx, 0.0, rz),
                self.move_speed,
                min_dist - 0.15,
                (true, true, false),
                500,
                1,
                None,
            ) {
                return false;
            }
        }
        if self.now_stuck
            && cx.w.elapsed_ms as f32 > self.stuck_at_ms as f32 + self.eat_time * 1000.0
        {
            return false;
        }
        true
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        let b = &mut self.base;
        let roll = cx.w.rng.next_double() * (b.max_cooldown_hours - b.min_cooldown_hours);
        if cx.me.portions_left_to_eat > 0.0 && !cx.me.pregnant {
            b.cooldown_until_total_hours += b.min_cooldown_hours + roll;
        } else {
            b.cooldown_until_total_hours = cx.w.total_hours + b.min_cooldown_hours + roll;
        }
        cx.stop_traverser();
        for m in [&self.eat_anim, &self.eat_anim_loose, &self.base.anim_meta]
            .into_iter()
            .flatten()
        {
            cx.me.anims.stop(&m.code);
        }
        if cancelled || self.quantity_eaten < 1.0 {
            self.base.cooldown_until_total_hours = 0.0;
        } else {
            self.quantity_eaten = 0.0;
        }
    }
    fn on_traverser_event(&mut self, cx: &mut Cx<'_, '_>, ev: TraverserEvent) {
        match ev {
            TraverserEvent::Stuck => {
                self.stuck_at_ms = cx.w.elapsed_ms;
                self.now_stuck = true;
                if let Some(p) = &self.target_poi {
                    let a = self.failed.entry(poi_key(p)).or_default();
                    a.count += 1;
                    a.last_try_ms = cx.w.elapsed_ms;
                }
            }
            TraverserEvent::GoalReached => {
                cx.me.traverser.active = true;
                if let Some(p) = &self.target_poi {
                    self.failed.remove(&poi_key(p));
                }
            }
            _ => {}
        }
    }
}
