//! `AiTaskEidolonSlam`: the eidolon's rock-fall slam.
//!
//! At `releaseAtMs` it optionally summons `locust-bronze` creatures, throws
//! `spawnAmount` boulders above the area, damages every grounded creature
//! within 9 blocks and drops a boulder on each nearby player. Projectiles are
//! spawned with zero initial motion and fall under gravity, like
//! `EntityThrownStone` with `Pos` only.

use crate::ai::geom::{Vec3d};
use crate::ai::task::{
    AiAction, AiTask, Cfg, Cx, DamageSource, DamageSourceKind, TaskBase, Targetable,
};

const DAMAGE_MODIFIER: f32 = 1.0;

pub struct EidolonSlam {
    pub base: TaskBase,
    pub t: Targetable,
    duration_ms: i32,
    release_at_ms: i32,
    projectile_code: String,
    projectile_damage: f32,
    projectile_damage_tier: i32,
    creature_code: Option<String>,
    creature_spawn_chance: f32,
    creature_spawn_count: f32,
    spawn_range: f32,
    spawn_height: f32,
    spawn_amount: f32,
    max_dist: f32,
    search_wait_ms: i64,
    last_search_ms: i64,
    accum: f32,
    did_spawn: bool,
    creatures_left: i32,
}

impl EidolonSlam {
    pub fn new(base: TaskBase, c: &Cfg<'_>) -> Self {
        Self {
            base,
            t: Targetable::new(c, false),
            duration_ms: c.i32("durationMs", 1500),
            release_at_ms: c.i32("releaseAtMs", 1000),
            projectile_code: c
                .str("projectileCode")
                .unwrap_or("thrownstone-{rock}")
                .to_string(),
            projectile_damage: c.f32("projectileDamage", 1.0),
            projectile_damage_tier: c.i32("projectileDamageTier", 0),
            creature_code: c.str("creatureCode").map(str::to_string),
            // `EntityEidolon.OnGameTick` raises the chance while below half
            // health; the task starts with it off.
            creature_spawn_chance: 0.0,
            creature_spawn_count: 6.5,
            spawn_range: c.f32("spawnRange", 9.0),
            spawn_height: c.f32("spawnHeight", 9.0),
            spawn_amount: c.f32("spawnAmount", 10.0),
            max_dist: c.f32("maxDist", 12.0),
            search_wait_ms: 2000,
            last_search_ms: 0,
            accum: 0.0,
            did_spawn: false,
            creatures_left: 0,
        }
    }

    fn spawn_at(&mut self, cx: &mut Cx<'_, '_>, offset: Vec3d) {
        let me = cx.me.id;
        if self.creatures_left > 0 {
            if let Some(code) = &self.creature_code {
                self.creatures_left -= 1;
                let yaw = cx.w.rng.next_f32() * std::f32::consts::TAU;
                cx.w.emit(
                    me,
                    AiAction::SpawnEntity {
                        code: code.clone(),
                        pos: cx.me.phys.pos + offset,
                        yaw,
                    },
                );
            }
            return;
        }
        let code = self.projectile_code.replace("{rock}", "granite");
        cx.w.emit(
            me,
            AiAction::Projectile {
                code,
                pos: cx.me.phys.pos + offset,
                // `EntityThrownStone` spawns with no motion; the projectile
                // physics applies gravity from zero velocity.
                velocity: Vec3d::new(0.0, 0.0, 0.0),
                damage: self.projectile_damage,
                damage_tier: self.projectile_damage_tier,
                damage_type: "BluntAttack".to_string(),
            },
        );
    }

    fn release(&mut self, cx: &mut Cx<'_, '_>) {
        let me = cx.me.id;
        let pos = cx.me.phys.pos;
        // `EntityEidolon.OnGameTick`: raise the summon chance while the eidolon
        // is below half health.
        if self.creature_spawn_chance <= 0.0 && cx.me.health / cx.me.max_health.max(1.0) < 0.5 {
            self.creature_spawn_chance = 0.3;
        } else {
            self.creature_spawn_chance = 0.0;
        }
        if cx.w.rng.next_double() < f64::from(self.creature_spawn_chance) {
            if let Some(code) = &self.creature_code {
                let nearby = cx
                    .w
                    .views
                    .iter()
                    .filter(|view| view.code == *code && view.alive)
                    .filter(|view| {
                        view.pos.square_distance_to(pos.x, pos.y, pos.z) <= 49.0
                    })
                    .count() as i32;
                let roll = self.creature_spawn_count;
                let rounded = roll as i32
                    + i32::from(
                        cx.w.rng.next_double() < f64::from(roll - roll.floor()),
                    );
                self.creatures_left = (rounded - nearby).max(0);
            }
        }
        for _ in 0..self.spawn_amount as i32 {
            let dx = cx.w.rng.next_f32() * 2.0 * self.spawn_range - self.spawn_range;
            let dz = cx.w.rng.next_f32() * 2.0 * self.spawn_range - self.spawn_range;
            self.spawn_at(cx, Vec3d::new(dx as f64, self.spawn_height as f64, dz as f64));
        }
        // Grounded creatures within 9 blocks take a distance-scaled hit.
        let hit: Vec<(i64, f32, f32)> = cx
            .w
            .views
            .iter()
            .filter(|view| view.id != me && view.interactable && view.alive && view.on_ground)
            .filter_map(|view| {
                let distance = view.pos.distance_to(pos) as f32;
                if distance >= 9.0 {
                    return None;
                }
                let scale = (5.0 - distance) / 5.0;
                let damage = (6.0 * DAMAGE_MODIFIER * scale).max(0.02);
                let knock = (10.0 - distance).clamp(0.0, 5.0);
                Some((view.id, damage, knock))
            })
            .collect();
        for (target, damage, knockback) in hit {
            let mut src = DamageSource::new(DamageSourceKind::Entity, "BluntAttack");
            src.source_entity = Some(me);
            src.cause_entity = Some(me);
            src.damage_tier = 1;
            src.knockback_strength = knockback;
            src.source_pos = Some(pos);
            cx.w.emit(me, AiAction::Damage { target, source: src, damage });
        }
        // A boulder directly above every playing player in range.
        let players: Vec<(f64, f64)> = cx
            .w
            .views
            .iter()
            .filter(|view| view.is_player())
            .map(|view| (view.pos.x - pos.x, view.pos.z - pos.z))
            .filter(|(dx, dz)| {
                dx.abs() <= f64::from(self.spawn_range) && dz.abs() <= f64::from(self.spawn_range)
            })
            .collect();
        for (dx, dz) in players {
            self.spawn_at(cx, Vec3d::new(dx, self.spawn_height as f64, dz));
        }
        cx.w.emit(
            me,
            AiAction::ScreenShake {
                pos,
                strength: 1.0,
                range: 16.0,
            },
        );
    }
}

impl AiTask for EidolonSlam {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut TaskBase {
        &mut self.base
    }

    fn should_execute(&mut self, cx: &mut Cx<'_, '_>) -> bool {
        // `rand.NextDouble() > 0.1 && no emotion state` early-out.
        let in_emotion = self
            .base
            .when_in_emotion_states
            .as_ref()
            .is_some_and(|state| TaskBase::is_in_emotion_states(cx, state));
        if cx.w.rng.next_double() > 0.1 && !in_emotion {
            return false;
        }
        if !self.base.preconditions_satisfied(cx) {
            return false;
        }
        let now = cx.w.elapsed_ms;
        if self.last_search_ms + self.search_wait_ms > now {
            return false;
        }
        if self.base.when_in_emotion_states.is_none() && cx.w.rng.next_double() > 0.5 {
            return false;
        }
        if self.base.cooldown_until_ms > now {
            return false;
        }
        let range = self.max_dist;
        self.last_search_ms = now;
        let cxr: &Cx<'_, '_> = cx;
        let found = cxr.w.nearest_creature(cxr.me.phys.pos, range as f64, |view| {
            self.t.is_targetable(cxr, view, range, true)
        });
        self.t.target_entity = found;
        found.is_some()
    }

    fn start_execute(&mut self, cx: &mut Cx<'_, '_>) {
        self.base.start_execute(cx);
        self.t.start_execute(cx);
        self.accum = 0.0;
        self.did_spawn = false;
    }

    fn continue_execute(&mut self, cx: &mut Cx<'_, '_>, dt: f32) -> bool {
        if !self.base.is_in_valid_day_time_hours(cx, false) {
            return false;
        }
        if let Some(meta) = self.base.anim_meta.as_mut() {
            meta.ease_in_speed = 1.0;
            meta.ease_out_speed = 1.0;
            let meta = meta.clone();
            cx.me.anims.start(&meta);
        }
        self.accum += dt;
        if self.accum > self.release_at_ms as f32 / 1000.0 && !self.did_spawn {
            self.did_spawn = true;
            self.release(cx);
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
