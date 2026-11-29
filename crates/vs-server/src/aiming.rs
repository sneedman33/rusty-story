//! `EntityBehaviorAimingAccuracy` for players: aim accuracy ramps up while a
//! bow, sling, spear or throwable is held drawn, and the random aim offsets
//! chosen at aim start are scaled by `1 - accuracy` when the shot is
//! released (`EntityProjectileBase.GetProjectileDirection`, `ItemBow`).
//!
//! Modifiers, from `AccuracyModifier` subclasses:
//! - `BaseAimingAccuracy`: `clamp(t * rangedWeaponsSpeed * itemSpeedMul *
//!   1.7, 0, 1 - 0.075 / rangedWeaponsAcc)` plus a small wobble after 0.75 s;
//! - `MovingAimingAccuracy` / `SprintAimingAccuracy`: penalties that build
//!   up while moving/sprinting (max 0.2/0.3) and decay otherwise. They are
//!   per-entity state and persist between aims, and only change while aiming;
//! - `OnHurtAimingAccuracy`: vanilla computes a penalty but never applies it
//!   to the accuracy, so it has no effect and is not modelled.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::world::PlayerHandle;

/// `EntityControls.ToInt` bits.
const CONTROL_MOVE: u32 = 1 | 2 | 4 | 8;
const CONTROL_SPRINT: u32 = 64;

#[derive(Debug, Clone)]
struct AimState {
    aiming: bool,
    /// `SecondsSinceAimStart`, advanced by the server tick.
    seconds: f32,
    /// `WatchedAttributes["aimingRandPitch"/"aimingRandYaw"]`, in [-0.5, 0.5).
    rand_pitch: f64,
    rand_yaw: f64,
    moving_penalty: f32,
    sprint_penalty: f32,
    /// `Attributes["aimingAccuracy"]`.
    accuracy: f32,
}

impl Default for AimState {
    fn default() -> Self {
        Self {
            aiming: false,
            seconds: 0.0,
            // Vanilla `GetDouble("aimingRandPitch", 1.0)` before any aim.
            rand_pitch: 1.0,
            rand_yaw: 1.0,
            moving_penalty: 0.0,
            sprint_penalty: 0.0,
            accuracy: 0.0,
        }
    }
}

/// Aim offsets to apply to a released shot.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AimOffset {
    pub pitch: f64,
    pub yaw: f64,
}

#[derive(Default)]
pub struct AimTracker {
    players: Mutex<HashMap<i32, AimState>>,
}

impl AimTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// `Attributes.SetInt("aiming", 1)`: `OnAimingChanged` rolls new random
    /// offsets and every modifier's `BeginAim` resets the aim timer.
    pub fn begin(&self, player: &PlayerHandle) {
        let mut players = self.players.lock().expect("aim tracker lock");
        let state = players.entry(player.client_id).or_default();
        if state.aiming {
            return;
        }
        state.aiming = true;
        state.seconds = 0.0;
        state.rand_pitch = player.next_damage_random() - 0.5;
        state.rand_yaw = player.next_damage_random() - 0.5;
        state.accuracy = 0.0;
    }

    /// `Attributes.SetInt("aiming", 0)`.
    pub fn end(&self, client_id: i32) {
        if let Some(state) = self
            .players
            .lock()
            .expect("aim tracker lock")
            .get_mut(&client_id)
        {
            state.aiming = false;
        }
    }

    pub fn forget(&self, client_id: i32) {
        self.players
            .lock()
            .expect("aim tracker lock")
            .remove(&client_id);
    }

    /// `EntityBehaviorAimingAccuracy.OnGameTick` for one player.
    /// `item_speed_mul` is the held item's `rangedWeaponsSpeedMul`.
    pub fn tick(&self, player: &PlayerHandle, dt: f32, item_speed_mul: f32) {
        let mut players = self.players.lock().expect("aim tracker lock");
        let Some(state) = players.get_mut(&player.client_id) else {
            return;
        };
        if !state.aiming {
            return;
        }
        if !player.alive.load(std::sync::atomic::Ordering::Acquire) {
            state.aiming = false;
            return;
        }
        let controls = player.controls();
        let tries_to_move = controls & CONTROL_MOVE != 0;
        let sprint = controls & CONTROL_SPRINT != 0;
        state.seconds += dt;
        let seconds = state.seconds;
        state.accuracy = update_accuracy(
            state,
            dt,
            seconds,
            player.stat("rangedWeaponsAcc"),
            player.stat("rangedWeaponsSpeed") * item_speed_mul,
            tries_to_move,
            sprint,
        );
    }

    /// Clients whose players are currently aiming.
    pub fn aiming_clients(&self) -> Vec<i32> {
        self.players
            .lock()
            .expect("aim tracker lock")
            .iter()
            .filter(|(_, state)| state.aiming)
            .map(|(client_id, _)| *client_id)
            .collect()
    }

    /// Offsets for a shot released now: `aimingRand * max(0.001, 1 -
    /// aimingAccuracy) * dispersionFactor`.
    pub fn offset(&self, client_id: i32, dispersion_factor: f64) -> AimOffset {
        let players = self.players.lock().expect("aim tracker lock");
        let state = players.get(&client_id).cloned().unwrap_or_default();
        let dispersion = (1.0 - state.accuracy).max(0.001) as f64;
        AimOffset {
            pitch: state.rand_pitch * dispersion * dispersion_factor,
            yaw: state.rand_yaw * dispersion * dispersion_factor,
        }
    }

    #[cfg(test)]
    pub fn accuracy(&self, client_id: i32) -> f32 {
        self.players
            .lock()
            .expect("aim tracker lock")
            .get(&client_id)
            .map_or(0.0, |state| state.accuracy)
    }
}

/// Apply the vanilla modifiers in registration order.
fn update_accuracy(
    state: &mut AimState,
    dt: f32,
    seconds: f32,
    ranged_acc: f32,
    speed: f32,
    tries_to_move: bool,
    sprint: bool,
) -> f32 {
    // BaseAimingAccuracy.
    let max_accuracy = (1.0 - 0.075 / ranged_acc).min(1.0);
    let mut accuracy = (seconds * speed * 1.7).clamp(0.0, max_accuracy);
    if seconds >= 0.75 {
        accuracy += (seconds * 8.0).sin() / 80.0 / ranged_acc.max(1.0);
    }
    // MovingAimingAccuracy.
    state.moving_penalty = if tries_to_move {
        (state.moving_penalty + dt / 0.75).clamp(0.0, 0.2)
    } else {
        (state.moving_penalty - dt / 2.0).clamp(0.0, 0.2)
    };
    accuracy -= state.moving_penalty / ranged_acc.max(1.0);
    // SprintAimingAccuracy.
    state.sprint_penalty = if tries_to_move && sprint {
        (state.sprint_penalty + dt / 0.75).clamp(0.0, 0.3)
    } else {
        (state.sprint_penalty - dt / 2.0).clamp(0.0, 0.3)
    };
    accuracy -= state.sprint_penalty / ranged_acc.max(1.0);
    accuracy
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(seconds: f32, tries_to_move: bool, sprint: bool) -> (f32, AimState) {
        let mut state = AimState::default();
        let dt = 1.0 / 30.0;
        let mut t = 0.0;
        let mut accuracy = 0.0;
        while t < seconds {
            t += dt;
            accuracy = update_accuracy(&mut state, dt, t, 1.0, 1.0, tries_to_move, sprint);
        }
        (accuracy, state)
    }

    #[test]
    fn accuracy_ramps_to_the_vanilla_maximum() {
        // 1.7 per second: half-drawn after ~0.3 s.
        let (early, _) = run(0.3, false, false);
        assert!((early - 0.3 * 1.7).abs() < 0.06, "{early}");
        // Capped at 1 - 0.075, with the post-0.75 s wobble of 1/80.
        let (late, _) = run(2.0, false, false);
        assert!((late - 0.925).abs() <= 1.0 / 80.0 + 1e-4, "{late}");
    }

    #[test]
    fn moving_and_sprinting_reduce_accuracy() {
        let (still, _) = run(1.0, false, false);
        let (walking, state) = run(1.0, true, false);
        let (sprinting, _) = run(1.0, true, true);
        assert!((state.moving_penalty - 0.2).abs() < 1e-6);
        assert!((still - walking - 0.2).abs() < 1e-4, "{still} {walking}");
        assert!(
            (walking - sprinting - 0.3).abs() < 1e-4,
            "{walking} {sprinting}"
        );
    }
}
