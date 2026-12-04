//! Vanilla `PlayerAntiAbuseMonitor` block-break burst detection.
//!
//! `AntiAbuse` enables the monitor; `AntiAbuseBufferSize`,
//! `AntiAbuseTriggerOnBlockBreakCount`, `AntiAbuseTriggerOnDurationMs` and
//! `AntiAbuseBlockBurstAbuseBanDays` control the window and the ban. Vanilla
//! also uses `AntiAbuse >= Basic` for interaction-range checks; those are not
//! modelled here (this port validates edits through its own block pipeline).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::commands;
use crate::world::{BanEntry, World};

pub struct AntiAbuse {
    enabled: bool,
    buffer_size: usize,
    trigger_count: usize,
    duration_ms: i64,
    ban_days: f64,
    started: Instant,
    breaks: Mutex<HashMap<String, PlayerBreaks>>,
}

#[derive(Default)]
struct PlayerBreaks {
    /// Milliseconds since `AntiAbuse::started`, oldest first.
    ring: VecDeque<i64>,
    /// Set while the player is offline, like `PlayerBlockBreaks.LogoutTotalMs`.
    logout_ms: Option<i64>,
}

impl AntiAbuse {
    pub fn new(
        enabled: bool,
        buffer_size: usize,
        trigger_count: usize,
        duration_ms: i64,
        ban_days: f64,
    ) -> Self {
        Self {
            enabled,
            buffer_size: buffer_size.max(trigger_count.max(1)),
            trigger_count: trigger_count.max(1),
            duration_ms: duration_ms.max(1),
            ban_days: ban_days.max(0.0),
            started: Instant::now(),
            breaks: Mutex::new(HashMap::new()),
        }
    }

    pub fn from_mode(
        mode: &str,
        buffer_size: usize,
        trigger_count: usize,
        duration_ms: i64,
        ban_days: f64,
    ) -> Self {
        Self::new(
            !mode.eq_ignore_ascii_case("off") && !mode.trim().is_empty(),
            buffer_size,
            trigger_count,
            duration_ms,
            ban_days,
        )
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    fn now_ms(&self) -> i64 {
        self.started.elapsed().as_millis() as i64
    }

    /// `EventManager_DidBreakBlock`: append to the player's ring buffer.
    pub fn record(&self, uid: &str) {
        if !self.enabled {
            return;
        }
        let now = self.now_ms();
        let mut breaks = self.breaks.lock().expect("anti abuse lock");
        let entry = breaks.entry(uid.to_string()).or_default();
        entry.ring.push_back(now);
        while entry.ring.len() > self.buffer_size {
            entry.ring.pop_front();
        }
        entry.logout_ms = None;
    }

    pub fn note_logout(&self, uid: &str) {
        if !self.enabled {
            return;
        }
        let now = self.now_ms();
        if let Some(entry) = self.breaks.lock().expect("anti abuse lock").get_mut(uid) {
            entry.logout_ms = Some(now);
        }
    }

    /// `OnServerTick`: ban players whose ring contains
    /// `trigger_count` breaks within `duration_ms`.
    pub fn check(&self, world: &World, compress: bool) {
        if !self.enabled {
            return;
        }
        let now = self.now_ms();
        let mut offenders = Vec::new();
        {
            let mut breaks = self.breaks.lock().expect("anti abuse lock");
            breaks.retain(|uid, entry| {
                let online = world.player_by_uid(uid).is_some();
                if !online
                    && entry
                        .logout_ms
                        .is_some_and(|logout| now - logout > 2_000)
                {
                    return false;
                }
                true
            });
            for (uid, entry) in breaks.iter_mut() {
                if entry.ring.len() < self.trigger_count {
                    continue;
                }
                let Some(player) = world.player_by_uid(uid) else {
                    continue;
                };
                if commands::player_has_privilege(&player, "gamemode")
                    || commands::player_has_privilege(&player, "controlserver")
                {
                    continue;
                }
                let ring: Vec<i64> = entry.ring.iter().copied().collect();
                if burst_within(&ring, self.trigger_count, self.duration_ms) {
                    entry.ring.clear();
                    offenders.push((uid.clone(), player.name.clone()));
                }
            }
        }
        for (uid, name) in offenders {
            let days = self.ban_days;
            let reason = format!(
                "Player {name}, uid {uid} exceeded the block break burst limit of {} over the course of {} milliseconds.",
                self.trigger_count, self.duration_ms
            );
            tracing::warn!("{reason}");
            let until = (days > 0.0).then(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_secs() as i64)
                    .unwrap_or(0)
                    + (days * 86_400.0) as i64
            });
            world.add_ban(BanEntry {
                name: name.clone(),
                uid: uid.clone(),
                reason: "anti abuse system".to_string(),
                until,
                by: "anti abuse system".to_string(),
            });
            if let Some(player) = world.player_by_uid(&uid) {
                let frame: Arc<[u8]> = crate::packets::frame(
                    &crate::packets::disconnect(&format!(
                        "You have exceeded the block break burst limit of this server. You have been banned for {days} days"
                    )),
                    compress,
                )
                .into();
                player.outbound.push(crate::outbound::Outbound::Frame(frame));
                player.outbound.close();
            }
        }
    }
}

fn burst_within(ring: &[i64], count: usize, duration_ms: i64) -> bool {
    if count == 0 || ring.len() < count {
        return false;
    }
    ring.windows(count)
        .any(|window| window[count - 1] - window[0] <= duration_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_toggles_the_monitor() {
        let enabled = AntiAbuse::from_mode("Basic", 100, 40, 2000, 14.0);
        assert!(enabled.enabled());
        let off = AntiAbuse::from_mode("Off", 100, 40, 2000, 14.0);
        assert!(!off.enabled());
    }

    #[test]
    fn detects_only_windows_inside_the_duration() {
        assert!(burst_within(&[0, 100, 200, 300], 4, 300));
        assert!(!burst_within(&[0, 100, 200, 400], 4, 300));
        assert!(burst_within(&[0, 100, 200, 400, 450], 2, 50));
        assert!(!burst_within(&[0], 2, 50));
        assert!(!burst_within(&[], 1, 50));
    }
}
