//! Port of `EntityBehaviorEmotionStates` and `EmotionState`.

use super::Rng;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccumType {
    Sum,
    Max,
    NoAccum,
}

/// `EmotionState` (JSON config, case-insensitive like `AsObject<T>`).
#[derive(Debug, Clone)]
pub struct EmotionStateDef {
    pub code: String,
    pub duration: f32,
    pub chance: f32,
    pub slot: i32,
    pub priority: f32,
    pub stress_level: f32,
    pub max_generation: i32,
    pub accum_type: AccumType,
    pub when_health_rel_below: f32,
    pub when_source_untargetable: bool,
    pub entity_codes: Option<Vec<String>>,
    pub notify_range: f32,
    pub below_temp_duration: f32,
    pub below_temp_threshold: f32,
}

impl EmotionStateDef {
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        let get = |k: &str| super::task::json_get(v, k);
        let f = |k: &str, d: f32| {
            get(k)
                .and_then(|x| x.as_f64())
                .map(|x| x as f32)
                .unwrap_or(d)
        };
        let code = get("code")?.as_str()?.to_string();
        Some(Self {
            code,
            duration: f("duration", 0.0),
            chance: f("chance", 0.0),
            slot: get("slot").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
            priority: f("priority", 0.0),
            stress_level: f("stressLevel", 0.0),
            max_generation: get("maxGeneration")
                .and_then(|x| x.as_i64())
                .map(|x| x as i32)
                .unwrap_or(i32::MAX),
            accum_type: match get("accumType")
                .and_then(|x| x.as_str())
                .map(|s| s.to_ascii_lowercase())
            {
                Some(s) if s == "sum" => AccumType::Sum,
                Some(s) if s == "noaccum" => AccumType::NoAccum,
                _ => AccumType::Max,
            },
            when_health_rel_below: f("whenHealthRelBelow", 999.0),
            when_source_untargetable: get("whenSourceUntargetable")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            entity_codes: get("entityCodes").and_then(|x| x.as_array()).map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(|s| s.to_string()))
                    .collect()
            }),
            notify_range: f("notifyRange", 12.0),
            below_temp_duration: f("belowTempDuration", 0.0),
            below_temp_threshold: f("belowTempThreshold", -9999.0),
        })
    }
}

#[derive(Debug, Clone)]
pub struct ActiveEmoState {
    pub duration: f32,
    pub source_entity_id: i64,
    pub state_id: usize,
}

/// Inputs `tryActivateState` needs from the entity and world.
pub struct EmotionCtx<'a> {
    pub generation: i32,
    pub temperature: &'a dyn Fn() -> f32,
    /// `entitiesNearby(newstate)`: any interactable entity with one of the
    /// codes within `NotifyRange`.
    pub entities_nearby: &'a dyn Fn(&EmotionStateDef) -> bool,
}

#[derive(Debug, Clone, Default)]
pub struct EmotionStates {
    pub available: Vec<EmotionStateDef>,
    /// `ActiveStatesByCode` in insertion order.
    pub active: Vec<(String, ActiveEmoState)>,
    pub health_rel: f32,
    tick_accum: f32,
    /// Pending `whenSourceUntargetable` path probe: (state id, source id,
    /// path found).
    pub pending_path_probe: Option<(usize, i64)>,
}

impl EmotionStates {
    pub fn new(available: Vec<EmotionStateDef>, rng: &mut Rng) -> Self {
        Self {
            available,
            active: Vec::new(),
            health_rel: 1.0,
            tick_accum: (rng.next_double() * 0.33) as f32,
            pending_path_probe: None,
        }
    }

    pub fn is_in(&self, code: &str) -> bool {
        self.active.iter().any(|(c, _)| c == code)
    }

    pub fn get(&self, code: &str) -> Option<&ActiveEmoState> {
        self.active.iter().find(|(c, _)| c == code).map(|(_, s)| s)
    }

    pub fn clear(&mut self) {
        self.active.clear();
    }

    pub fn has_state(&self, code: &str) -> bool {
        self.available.iter().any(|s| s.code == code)
    }

    /// `TryTriggerState(statecode, sourceEntityId)`.
    pub fn try_trigger(
        &mut self,
        code: &str,
        source: i64,
        rng: &mut Rng,
        cx: &EmotionCtx<'_>,
    ) -> bool {
        let rnd = rng.next_double();
        self.try_trigger_with(code, rnd, source, cx)
    }

    /// `TryTriggerState(statecode, rndValue, sourceEntityId)`.
    pub fn try_trigger_with(
        &mut self,
        code: &str,
        rnd: f64,
        source: i64,
        cx: &EmotionCtx<'_>,
    ) -> bool {
        let mut triggered = false;
        for id in 0..self.available.len() {
            let st = &self.available[id];
            if st.code != code || rnd > st.chance as f64 {
                continue;
            }
            if st.when_source_untargetable {
                if self.pending_path_probe.is_none() {
                    self.pending_path_probe = Some((id, source));
                }
            } else if self.try_activate(id, source, cx) {
                triggered = true;
            }
        }
        triggered
    }

    /// Resolve a `whenSourceUntargetable` probe once the path search ran.
    pub fn resolve_path_probe(&mut self, found_path: bool, cx: &EmotionCtx<'_>) {
        if let Some((id, source)) = self.pending_path_probe.take() {
            if !found_path {
                self.try_activate(id, source, cx);
            }
        }
    }

    /// `tryActivateState`.
    pub fn try_activate(&mut self, id: usize, source: i64, cx: &EmotionCtx<'_>) -> bool {
        let new = self.available[id].clone();
        if new.when_health_rel_below < self.health_rel {
            return false;
        }
        let mut existing: Option<usize> = None;
        let mut remove: Option<usize> = None;
        for (i, (code, st)) in self.active.iter().enumerate() {
            if *code == new.code {
                existing = Some(i);
                continue;
            }
            let active_def = &self.available[st.state_id];
            if active_def.slot != new.slot {
                continue;
            }
            if active_def.priority > new.priority {
                return false;
            }
            remove = Some(i);
            break;
        }
        if let Some(r) = remove {
            self.active.remove(r);
            if let Some(e) = existing {
                if e > r {
                    existing = Some(e - 1);
                }
            }
        }
        if new.max_generation < cx.generation {
            return false;
        }
        if new.code == "aggressivearoundentities"
            && (existing.is_some() || !(cx.entities_nearby)(&new))
        {
            return false;
        }
        let mut duration = new.duration;
        if new.below_temp_threshold > -99.0 && (cx.temperature)() < new.below_temp_threshold {
            duration = new.below_temp_duration;
        }
        let cur = existing.map(|i| self.active[i].1.duration);
        let new_duration = match new.accum_type {
            // Vanilla: `activeState?.Duration ?? (0f + duration)`.
            AccumType::Sum => cur.unwrap_or(duration),
            AccumType::Max => cur.unwrap_or(0.0).max(duration),
            AccumType::NoAccum => match cur {
                Some(d) if d > 0.0 => d,
                _ => duration,
            },
        };
        match existing {
            None => self.active.push((
                new.code.clone(),
                ActiveEmoState {
                    duration: new_duration,
                    source_entity_id: source,
                    state_id: id,
                },
            )),
            Some(i) => self.active[i].1.source_entity_id = source,
        }
        true
    }

    /// `OnGameTick`. Returns the new `stressLevel` watched attribute when it
    /// changed.
    pub fn on_game_tick(
        &mut self,
        dt: f32,
        aggressive_hostility: bool,
        stress_level: f32,
        rng: &mut Rng,
        cx: &EmotionCtx<'_>,
    ) -> Option<f32> {
        self.tick_accum += dt;
        if self.tick_accum < 0.33 {
            return None;
        }
        self.tick_accum = 0.0;
        if aggressive_hostility {
            self.try_trigger("aggressivearoundentities", 0, rng, cx);
        }
        let mut now_stress = 0.0;
        let available = &self.available;
        self.active.retain_mut(|(_, st)| {
            st.duration -= 10.0 * dt;
            if st.duration <= 0.0 {
                false
            } else {
                now_stress += available[st.state_id].stress_level;
                true
            }
        });
        if now_stress > 0.0 {
            Some(stress_level.max(now_stress))
        } else if stress_level > 0.0 {
            Some((stress_level - dt * 1.25).max(0.0))
        } else {
            None
        }
    }
}
