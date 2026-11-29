//! `AiTaskFishMoveFast`, `AiTaskFishOutOfWater` (`EntityFish`).

use crate::ai::blocks::Layer;
use crate::ai::geom::Vec3d;
use crate::ai::pathfind::TraverserEvent;
use crate::ai::task::{
    AiAction, AiTask, Cfg, Cx, DamageSource, DamageSourceKind, LightKind, TaskBase, TaskManager,
};
use crate::ai::{Distribution, NatFloat};

/// Shared target search of the fish tasks.
fn fish_target(
    cx: &mut Cx<'_, '_>,
    range_h: &mut NatFloat,
    range_v: &mut NatFloat,
    out_of_water: bool,
    preferred_light: Option<f32>,
) -> Option<Vec3d> {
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
        let dx = (range_h.next_float(1.0, &mut cx.w.rng) * s(cx) * wmul) as f64;
        let dy = (range_v.next_float(1.0, &mut cx.w.rng) * s(cx) * wmul) as f64;
        let dz = (range_h.next_float(1.0, &mut cx.w.rng) * s(cx) * wmul) as f64;
        let t = Vec3d::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let mut w = if !cx
            .w
            .ba
            .block(t.x as i32, t.y as i32, t.z as i32, Layer::Fluid)
            .is_liquid
        {
            0.0
        } else if out_of_water {
            1.0 / ((dx - 1.0) * (dx - 1.0) + (dz - 1.0) * (dz - 1.0) + 1.0).sqrt()
        } else {
            1.0 / (dy.abs() + 1.0)
        };
        if let Some(pl) = preferred_light {
            if w != 0.0 {
                let l = cx.light((t.x as i32, t.y as i32, t.z as i32), LightKind::MaxLight);
                w /= (pl as i32 - l).abs().max(1) as f64;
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

pub struct FishMoveFast {
    pub base: TaskBase,
    owner: u32,
    main_target: Option<Vec3d>,
    done: bool,
    move_speed: f32,
    preferred_light: Option<f32>,
    target_distance: f32,
    range_h: NatFloat,
    range_v: NatFloat,
}

impl FishMoveFast {
    pub fn new(base: TaskBase, c: &Cfg<'_>, index: usize) -> Self {
        let pl = c.f32("preferredLightLevel", -99.0);
        Self {
            base,
            owner: TaskManager::owner(index),
            main_target: None,
            done: false,
            move_speed: c.f32("movespeed", 0.03),
            preferred_light: (pl >= 0.0).then_some(pl),
            target_distance: c.f32("targetDistance", 0.12),
            range_h: NatFloat::new(
                c.f32("wanderRangeMin", 3.0),
                c.f32("wanderRangeMax", 30.0),
                Distribution::StrongerInvExp,
            ),
            range_v: NatFloat::new(3.0, 10.0, Distribution::StrongerInvExp),
        }
    }
}

impl AiTask for FishMoveFast {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        if !cx.me.phys.swimming {
            return false;
        }
        if cx.w.rng.next_double() > self.base.execution_chance
            && !cx.me.phys.collided_horizontally
            && !cx.me.phys.collided_vertically
        {
            return false;
        }
        self.main_target = fish_target(
            cx,
            &mut self.range_h,
            &mut self.range_v,
            false,
            self.preferred_light,
        );
        self.main_target.is_some()
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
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
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        self.base.continue_execute(cx, dt);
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
        if matches!(ev, TraverserEvent::Stuck | TraverserEvent::GoalReached) {
            self.done = true;
        }
    }
}

pub struct FishOutOfWater {
    pub base: TaskBase,
    owner: u32,
    target: Option<Vec3d>,
    move_speed: f32,
    search_water_accum: f32,
    out_of_water_accum: f32,
    range_h: NatFloat,
    range_v: NatFloat,
}

impl FishOutOfWater {
    pub fn new(base: TaskBase, c: &Cfg<'_>, index: usize) -> Self {
        Self {
            base,
            owner: TaskManager::owner(index),
            target: None,
            move_speed: c.f32("movespeed", 0.03),
            search_water_accum: 0.0,
            out_of_water_accum: 0.0,
            range_h: NatFloat::new(3.0, 40.0, Distribution::StrongerInvExp),
            range_v: NatFloat::new(3.0, 10.0, Distribution::StrongerInvExp),
        }
    }
}

impl AiTask for FishOutOfWater {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }
    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        cx.me.phys.on_ground && !cx.me.phys.swimming
    }
    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.search_water_accum = 0.0;
        self.out_of_water_accum = 0.0;
        self.target = fish_target(cx, &mut self.range_h, &mut self.range_v, true, None);
        if let Some(t) = self.target {
            cx.walk_towards(self.owner, t, self.move_speed, 0.12, true, true);
        }
    }
    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        if cx.me.phys.swimming {
            return false;
        }
        self.out_of_water_accum += dt;
        if self.out_of_water_accum > 30.0 {
            // `entity.Die(Death, Suffocation)`.
            let src = DamageSource::new(DamageSourceKind::Internal, "Suffocation");
            cx.w.emit(
                cx.me.id,
                AiAction::Damage {
                    target: cx.me.id,
                    source: src,
                    damage: f32::MAX,
                },
            );
            return false;
        }
        if self.target.is_none() {
            self.search_water_accum += dt;
            if self.search_water_accum >= 2.0 {
                self.target = fish_target(cx, &mut self.range_h, &mut self.range_v, true, None);
                if let Some(t) = self.target {
                    cx.walk_towards(self.owner, t, self.move_speed, 0.12, true, true);
                }
                self.search_water_accum = 0.0;
            }
        }
        if let Some(t) = self.target {
            if cx.w.rng.next_double() < 0.2 && cx.me.traverser.current_target().is_some() {
                cx.me.traverser.set_desired_target(t);
            }
        }
        true
    }
    fn finish_execute(&mut self, cx: &mut Cx<'_, '_>, cancelled: bool) {
        cx.stop_traverser();
        self.base.finish_execute(cx, cancelled);
    }
}
