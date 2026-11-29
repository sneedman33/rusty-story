//! Vanilla `SystemTemporalStability` storm schedule.
//!
//! The server persisted a `TemporalStormRunTimeData` blob in the save's
//! `temporalStormData` moddata entry. This module decodes that state, advances
//! it on the vanilla two-second cadence, broadcasts the same protobuf to
//! clients on the `temporalstability` network channel (38 in the captured
//! 1.22.7 channel list) and exposes the current glitch strength to the
//! survival tick.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vs_worldgen::noise::LcgRandom;

use crate::outbound::Outbound;
use crate::session::ServerState;
use crate::world::{PlayerHandle, Position};

/// Channel index of `temporalstability` in the vanilla 1.22.7
/// `NetworkChannels` packet.
pub const STORM_CHANNEL: i32 = 38;
/// `TemporalStormRunTimeData` is the only message registered on the channel.
pub const STORM_MESSAGE: i32 = 0;

#[derive(Debug, Clone, PartialEq)]
pub struct StormData {
    pub spawn_pattern_code: String,
    pub now_storm_active: bool,
    pub storm_day_notify: i32,
    pub storm_glitch_strength: f32,
    pub storm_active_total_days: f64,
    pub next_storm_total_days: f64,
    pub next_storm_strength: i32,
    pub next_storm_str_double: f64,
    pub rare_spawn_count: Vec<(String, i32)>,
}

impl Default for StormData {
    fn default() -> Self {
        Self {
            spawn_pattern_code: "default".to_string(),
            now_storm_active: false,
            storm_day_notify: 99,
            storm_glitch_strength: 0.0,
            storm_active_total_days: 0.0,
            next_storm_total_days: 5.0,
            next_storm_strength: 0,
            next_storm_str_double: 0.0,
            rare_spawn_count: Vec::new(),
        }
    }
}

impl StormData {
    /// Decode a protobuf-net `TemporalStormRunTimeData` blob. Unknown fields
    /// are skipped and truncated data falls back to the fields read so far.
    pub fn decode(bytes: &[u8]) -> Self {
        let mut data = Self::default();
        let mut offset = 0usize;
        while offset < bytes.len() {
            let Some(key) = read_varint(bytes, &mut offset) else {
                break;
            };
            let field = key >> 3;
            let wire = (key & 7) as u8;
            match (field, wire) {
                (1, 1) => {
                    let Some(value) = read_fixed64(bytes, &mut offset) else {
                        break;
                    };
                    data.next_storm_str_double = f64::from_bits(value);
                }
                (2, 0) => {
                    let Some(value) = read_varint(bytes, &mut offset) else {
                        break;
                    };
                    data.next_storm_strength = value as i32;
                }
                (3, 1) => {
                    let Some(value) = read_fixed64(bytes, &mut offset) else {
                        break;
                    };
                    data.next_storm_total_days = f64::from_bits(value);
                }
                (4, 0) => {
                    let Some(value) = read_varint(bytes, &mut offset) else {
                        break;
                    };
                    data.now_storm_active = value != 0;
                }
                (5, 2) => {
                    let Some(payload) = read_bytes(bytes, &mut offset) else {
                        break;
                    };
                    if let Some(entry) = decode_rare_spawn(payload) {
                        data.rare_spawn_count.push(entry);
                    }
                }
                (6, 2) => {
                    let Some(value) = read_bytes(bytes, &mut offset) else {
                        break;
                    };
                    if let Ok(text) = std::str::from_utf8(value) {
                        data.spawn_pattern_code = text.to_string();
                    }
                }
                (7, 1) => {
                    let Some(value) = read_fixed64(bytes, &mut offset) else {
                        break;
                    };
                    data.storm_active_total_days = f64::from_bits(value);
                }
                (8, 0) => {
                    let Some(value) = read_varint(bytes, &mut offset) else {
                        break;
                    };
                    data.storm_day_notify = value as i32;
                }
                (9, 5) => {
                    let Some(value) = read_fixed32(bytes, &mut offset) else {
                        break;
                    };
                    data.storm_glitch_strength = f32::from_bits(value);
                }
                _ => {
                    if !skip_field(bytes, &mut offset, wire) {
                        break;
                    }
                }
            }
        }
        data
    }

    /// Encode the same implicit-field ordering as protobuf-net
    /// (`ImplicitFields.AllPublic` sorts the public members by name).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.next_storm_str_double != 0.0 {
            write_fixed64(&mut out, 1, self.next_storm_str_double.to_bits());
        }
        if self.next_storm_strength != 0 {
            write_varint_field(&mut out, 2, self.next_storm_strength as u64);
        }
        if self.next_storm_total_days != 0.0 {
            write_fixed64(&mut out, 3, self.next_storm_total_days.to_bits());
        }
        if self.now_storm_active {
            write_varint_field(&mut out, 4, 1);
        }
        for (key, value) in &self.rare_spawn_count {
            let mut entry = Vec::new();
            write_string(&mut entry, 1, key);
            write_varint_field(&mut entry, 2, *value as u64);
            write_bytes_field(&mut out, 5, &entry);
        }
        if !self.spawn_pattern_code.is_empty() {
            write_string(&mut out, 6, &self.spawn_pattern_code);
        }
        if self.storm_active_total_days != 0.0 {
            write_fixed64(&mut out, 7, self.storm_active_total_days.to_bits());
        }
        if self.storm_day_notify != 0 {
            write_varint_field(&mut out, 8, self.storm_day_notify as u64);
        }
        if self.storm_glitch_strength != 0.0 {
            write_fixed32(&mut out, 9, self.storm_glitch_strength.to_bits());
        }
        out
    }
}

#[derive(Debug, Clone, Copy)]
struct StormConfig {
    frequency_avg: f32,
    frequency_var: f32,
    strength_increase: f32,
    strength_cap: f32,
}

impl StormConfig {
    fn for_mode(mode: &str) -> Self {
        match mode.to_ascii_lowercase().as_str() {
            "veryrare" => Self {
                frequency_avg: 30.0,
                frequency_var: 5.0,
                strength_increase: 0.025,
                strength_cap: 0.25,
            },
            "rare" => Self {
                frequency_avg: 25.0,
                frequency_var: 5.0,
                strength_increase: 0.05,
                strength_cap: 0.5,
            },
            "often" => Self {
                frequency_avg: 7.5,
                frequency_var: 2.5,
                strength_increase: 0.15,
                strength_cap: 1.5,
            },
            "veryoften" => Self {
                frequency_avg: 4.5,
                frequency_var: 1.5,
                strength_increase: 0.2,
                strength_cap: 2.0,
            },
            // `sometimes`, the default for survival play styles.
            _ => Self {
                frequency_avg: 15.0,
                frequency_var: 5.0,
                strength_increase: 0.1,
                strength_cap: 1.0,
            },
        }
    }
}

pub struct StormSystem {
    enabled: bool,
    config: StormConfig,
    data: Mutex<StormData>,
    rand: Mutex<LcgRandom>,
    /// World config `tempstormDurationMul`.
    duration_mul: f64,
    /// World config `tempStormFrequencyMul`.
    frequency_mul: f64,
    spawn_rand: Mutex<LcgRandom>,
    spawn_state: Mutex<StormSpawnState>,
}

#[derive(Default)]
struct StormSpawnState {
    nobreak_spawns: u32,
    break_until: Option<Instant>,
}

impl StormSystem {
    pub fn new(mode: &str, saved: Option<Vec<u8>>, world_seed: i64) -> Self {
        Self {
            enabled: !matches!(mode.to_ascii_lowercase().as_str(), "off" | "none"),
            config: StormConfig::for_mode(mode),
            data: Mutex::new(
                saved
                    .as_deref()
                    .map(StormData::decode)
                    .unwrap_or_default(),
            ),
            rand: Mutex::new(LcgRandom::new(
                world_seed ^ 0x5f37_59df_6a09_e667_u64 as i64,
            )),
            duration_mul: 1.0,
            frequency_mul: 1.0,
            spawn_rand: Mutex::new(LcgRandom::new(
                world_seed ^ 0x2545_f491_4f6c_dd1d_u64 as i64,
            )),
            spawn_state: Mutex::new(StormSpawnState::default()),
        }
    }

    /// Vanilla `SystemTemporalStability.StormStrength`.
    pub fn strength(&self) -> f32 {
        if !self.enabled {
            return 0.0;
        }
        let data = self.data.lock().expect("storm data lock");
        if data.now_storm_active {
            data.storm_glitch_strength
        } else {
            0.0
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        self.data
            .lock()
            .expect("storm data lock")
            .encode()
    }

    fn encode_for(&self, visible: bool) -> Vec<u8> {
        let data = self.data.lock().expect("storm data lock").clone();
        if visible {
            data.encode()
        } else {
            let mut data = data;
            data.now_storm_active = false;
            data.storm_glitch_strength = 0.0;
            data.storm_day_notify = 99;
            data.storm_active_total_days = 0.0;
            data.rare_spawn_count.clear();
            data.encode()
        }
    }

    fn visible_to(player: &PlayerHandle) -> bool {
        !matches!(player.game_mode(), 2 | 3)
    }

    fn frame(state: &ServerState, data: Vec<u8>) -> std::sync::Arc<[u8]> {
        let packet = crate::packets::custom_packet(STORM_CHANNEL, STORM_MESSAGE, data);
        crate::packets::frame(&packet, state.config.compress_packets()).into()
    }

    fn broadcast_state(&self, state: &ServerState) {
        let active = Self::frame(state, self.encode_for(true));
        let inactive = Self::frame(state, self.encode_for(false));
        for player in state.world.players() {
            if !player.ready.load(std::sync::atomic::Ordering::Acquire) {
                continue;
            }
            let frame = if Self::visible_to(&player) {
                std::sync::Arc::clone(&active)
            } else {
                std::sync::Arc::clone(&inactive)
            };
            player.outbound.push(Outbound::Frame(frame));
        }
    }

    /// Re-send the appropriate storm state after a game-mode change.
    pub fn refresh_player(&self, state: &ServerState, player: &PlayerHandle) {
        if !player.ready.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let data = self.encode_for(Self::visible_to(player));
        player.outbound.push(Outbound::Frame(Self::frame(state, data)));
    }

    /// Send the current runtime data to one player, mirroring
    /// `Event_PlayerJoin` in the vanilla mod system.
    pub fn send_to(&self, state: &ServerState, player: &PlayerHandle) {
        let data = self.encode_for(Self::visible_to(player));
        player.outbound.push(Outbound::Frame(Self::frame(state, data)));
    }

    /// Port of `onTempStormTick`; the vanilla listener runs every 2000 ms.
    pub fn tick(&self, state: &ServerState) {
        if !self.enabled {
            let mut data = self.data.lock().expect("storm data lock");
            data.now_storm_active = false;
            data.storm_glitch_strength = 0.0;
            return;
        }
        let total_days = state.world.total_seconds() as f64 / 86_400.0;
        let mut broadcast = false;
        let mut notifications: Vec<String> = Vec::new();
        let mut storm_active = false;
        let mut storm_strength = 0.0f32;
        let mut storm_pattern = String::new();
        let mut storm_end_days = 0.0f64;
        {
            let mut data = self.data.lock().expect("storm data lock");
            let mut rand = self.rand.lock().expect("storm rand lock");

            let mut next_days_left = data.next_storm_total_days - total_days;
            if !data.now_storm_active
                && next_days_left > 0.03
                && next_days_left < 0.35
                && data.storm_day_notify > 1
            {
                data.storm_day_notify = 1;
                notifications.push(format!(
                    "A {} temporal storm is approaching",
                    strength_name(data.next_storm_strength)
                ));
            }
            if !data.now_storm_active
                && next_days_left <= 0.02
                && data.storm_day_notify > 0
            {
                data.storm_day_notify = 0;
                notifications.push(format!(
                    "A {} temporal storm is imminent",
                    strength_name(data.next_storm_strength)
                ));
            }

            // Active storms end on their own schedule, even while the next
            // storm is already scheduled for the future.
            if data.now_storm_active {
                let days_left = data.storm_active_total_days - total_days;
                if days_left < 0.02 && data.storm_day_notify == 0 {
                    data.storm_day_notify = -1;
                    notifications.push("The temporal storm seems to be waning".to_string());
                }
                if days_left < 0.0 {
                    data.storm_glitch_strength = 0.0;
                    data.now_storm_active = false;
                    data.storm_day_notify = 99;
                    self.prepare_next_storm(&mut data, &mut rand, total_days);
                    tracing::info!("temporal storm ended");
                    broadcast = true;
                    next_days_left = data.next_storm_total_days - total_days;
                }
            }

            if !data.now_storm_active && next_days_left <= 0.0 {
                let duration = (0.1 + data.next_storm_str_double * 0.1) * self.duration_mul;
                if next_days_left + duration < 0.0 {
                    // Too late to replay this storm (e.g. the world was
                    // offline for a long time). Vanilla schedules the next
                    // one and returns without touching an active storm.
                    self.prepare_next_storm(&mut data, &mut rand, total_days);
                    broadcast = true;
                } else {
                    data.storm_active_total_days = total_days + duration;
                    data.storm_glitch_strength =
                        storm_strength_for(data.next_storm_strength, &mut rand);
                    data.now_storm_active = true;
                    tracing::info!(
                        "temporal storm started (strength {:.2}, {:.2} days)",
                        data.storm_glitch_strength,
                        duration
                    );
                    broadcast = true;
                }
            }
            storm_active = data.now_storm_active;
            storm_strength = data.storm_glitch_strength;
            storm_pattern = data.spawn_pattern_code.clone();
            storm_end_days = data.storm_active_total_days;
        }
        for message in notifications {
            let frame: std::sync::Arc<[u8]> = crate::packets::frame(
                &crate::packets::chat_line(&message, 0, 7),
                state.config.compress_packets(),
            )
            .into();
            for player in state.world.players() {
                if Self::visible_to(&player) {
                    player.outbound.push(Outbound::Frame(std::sync::Arc::clone(&frame)));
                }
            }
        }
        if broadcast {
            self.broadcast_state(state);
        }
        if storm_active {
            self.try_spawn_mobs(
                state,
                storm_strength,
                &storm_pattern,
                storm_end_days,
            );
        }
    }

    /// Vanilla `/nexttempstorm now` for testing and admin control.
    pub fn force_storm(&self, state: &ServerState, total_days: f64) {
        {
            let mut data = self.data.lock().expect("storm data lock");
            data.now_storm_active = true;
            data.storm_active_total_days = total_days + 0.25;
            data.storm_glitch_strength = 0.9;
            data.next_storm_strength = 2;
            data.next_storm_str_double = 1.0;
            data.storm_day_notify = -1;
            data.spawn_pattern_code = "default".to_string();
            data.rare_spawn_count = rare_spawn_defaults();
        }
        self.broadcast_state(state);
    }

    pub fn status(&self) -> String {
        let data = self.data.lock().expect("storm data lock");
        let total_days = data.next_storm_total_days;
        if data.now_storm_active {
            format!(
                "Temporal storm active: strength {:.0}%, {:.2} days remaining, pattern {}",
                data.storm_glitch_strength * 100.0,
                (data.storm_active_total_days - total_days).max(0.0),
                data.spawn_pattern_code
            )
        } else {
            format!(
                "No temporal storm active; next storm at day {:.2}",
                total_days
            )
        }
    }

    fn try_spawn_mobs(
        &self,
        state: &ServerState,
        strength: f32,
        pattern_code: &str,
        storm_end_days: f64,
    ) {
        if strength < 0.01 {
            return;
        }
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let mut rand = self.spawn_rand.lock().expect("storm spawn rand lock");
        if rand.next_double() < 0.5 {
            return;
        }
        let now = Instant::now();
        {
            let mut spawn = self.spawn_state.lock().expect("storm spawn state lock");
            if spawn.break_until.is_some_and(|until| now < until) {
                return;
            }
            spawn.nobreak_spawns = spawn.nobreak_spawns.wrapping_add(1);
            if rand.next_double() + 0.04 < f64::from(spawn.nobreak_spawns) / 100.0 {
                spawn.break_until =
                    Some(now + Duration::from_secs_f64(rand.next_double() * 15.0));
            }
        }
        let weights = storm_pattern_weights(pattern_code);
        let mut rare_available: HashMap<String, i32> = self
            .data
            .lock()
            .expect("storm data lock")
            .rare_spawn_count
            .iter()
            .cloned()
            .collect();
        let mut rare_changed = false;
        for player in state.world.players() {
            if !player.is_ready()
                || !player.alive.load(std::sync::atomic::Ordering::Acquire)
                || !Self::visible_to(&player)
            {
                continue;
            }
            if rand.next_double() < 0.7 {
                continue;
            }
            let player_pos = player.position();
            let nearby = state.mobs.nearby_codes(player_pos, 45.0);
            let mut main_counts = [0i32; 3];
            let mut rare_counts: HashMap<&str, i32> = HashMap::new();
            for code in &nearby {
                for (index, variants) in STORM_VARIANTS.iter().enumerate() {
                    if variants.iter().any(|variant| *variant == code.as_str()) {
                        main_counts[index] += 1;
                    }
                }
                for (rare, _) in RARE_SPAWNS {
                    if code == rare {
                        *rare_counts.entry(rare).or_insert(0) += 1;
                    }
                }
            }
            for group in 0..3 {
                let weight = weights[group];
                if weight <= 0.0 {
                    continue;
                }
                let allowed =
                    ((2.0 + strength * 8.0) * weight * STORM_VARIANT_MULS[group]).round() as i32;
                if main_counts[group] >= allowed {
                    continue;
                }
                let variants = &STORM_VARIANTS[group];
                let mut tries = 10;
                let mut spawned = 0;
                while tries > 0 && spawned < 2 {
                    tries -= 1;
                    let typernd = (strength * 0.15
                        + rand.next_double() as f32 * (0.3 + strength / 2.0))
                        * variants.len() as f32;
                    let mut index =
                        (typernd.round() as i32).clamp(0, variants.len() as i32 - 1) as usize;
                    let mut code = variants[index];
                    if (index == 3 || index == 4) && rand.next_double() < 0.2 {
                        for (rare, _) in RARE_SPAWNS {
                            let present = rare_counts.get(rare).copied().unwrap_or(0);
                            if present > 0 {
                                continue;
                            }
                            let available = rare_available
                                .keys()
                                .find(|key| key.strip_prefix("game:").unwrap_or(key) == rare)
                                .cloned();
                            if let Some(key) = available {
                                if rare_available.get(&key).copied().unwrap_or(0) > 0 {
                                    *rare_available.get_mut(&key).unwrap() -= 1;
                                    rare_changed = true;
                                    code = rare;
                                    break;
                                }
                            }
                        }
                    }
                    let bx = (player_pos.x + rand.next_double() * 30.0 - 15.0).floor() as i32;
                    let mut by = (player_pos.y + rand.next_double() * 30.0 - 15.0).floor() as i32;
                    let bz = (player_pos.z + rand.next_double() * 30.0 - 15.0).floor() as i32;
                    if bx <= 0
                        || bz <= 0
                        || bx >= state.config.map_size_x
                        || bz >= state.config.map_size_z
                        || by <= 0
                        || by >= state.config.map_size_y
                    {
                        continue;
                    }
                    while by > 0
                        && crate::blocks::effective_block_id(state, (bx, by - 1, bz)) == 0
                    {
                        by -= 1;
                    }
                    if by <= 0 {
                        continue;
                    }
                    let feet = crate::blocks::effective_block_id(state, (bx, by, bz));
                    let head = crate::blocks::effective_block_id(state, (bx, by + 1, bz));
                    if !crate::worldsim::is_replaceable(state, assets, feet)
                        || !crate::worldsim::is_replaceable(state, assets, head)
                    {
                        continue;
                    }
                    let spawn = Position {
                        x: bx as f64 + 0.5,
                        y: by as f64 + 0.001,
                        z: bz as f64 + 0.5,
                        yaw: (rand.next_double() * std::f64::consts::TAU) as f32,
                        pitch: 0.0,
                    };
                    let despawn =
                        storm_end_days + 0.1 * f64::from(strength) * rand.next_double();
                    if state.mobs.spawn_storm_mob(code, spawn, despawn).is_some() {
                        spawned += 1;
                        main_counts[group] += 1;
                    }
                }
            }
        }
        if rare_changed {
            let mut data = self.data.lock().expect("storm data lock");
            data.rare_spawn_count = rare_available.into_iter().collect();
        }
    }

    fn prepare_next_storm(&self, data: &mut StormData, rand: &mut LcgRandom, total_days: f64) {
        let add_strength = (f64::from(self.config.strength_increase) * total_days
            / f64::from(self.config.frequency_avg))
        .min(f64::from(self.config.strength_cap));
        let frequency = f64::from(self.config.frequency_avg)
            + (rand.next_double() - 0.5) * 2.0 * f64::from(self.config.frequency_var);
        data.next_storm_total_days = total_days
            + frequency.max(1.0) / (1.0 + add_strength / 3.0) / self.frequency_mul.max(0.1);
        let storm_strength =
            add_strength + rand.next_double() * rand.next_double() * add_strength * 5.0;
        data.next_storm_strength = (storm_strength.min(2.0)) as i32;
        data.next_storm_str_double = add_strength.max(0.0);
        data.rare_spawn_count = rare_spawn_defaults();
    }
}

const STORM_VARIANTS: [[&str; 5]; 3] = [
    [
        "drifter-normal",
        "drifter-deep",
        "drifter-tainted",
        "drifter-corrupt",
        "drifter-nightmare",
    ],
    [
        "shiver-surface",
        "shiver-deep",
        "shiver-tainted",
        "shiver-corrupt",
        "shiver-nightmare",
    ],
    [
        "bowtorn-surface",
        "bowtorn-deep",
        "bowtorn-tainted",
        "bowtorn-corrupt",
        "bowtorn-nightmare",
    ],
];
const STORM_VARIANT_MULS: [f32; 3] = [1.0, 0.75, 0.75];
const RARE_SPAWNS: [(&str, &str); 2] = [
    ("drifter-double-headed", "boss"),
    ("shiver-deepsplit", "boss"),
];

fn rare_spawn_defaults() -> Vec<(String, i32)> {
    vec![
        ("game:drifter-double-headed".to_string(), 1),
        ("game:shiver-deepsplit".to_string(), 1),
    ]
}

fn storm_pattern_weights(code: &str) -> [f32; 3] {
    match code.strip_prefix("game:").unwrap_or(code) {
        "drifterstorm" => [1.0, 0.0, 0.0],
        "shiverstorm" => [0.4, 0.6, 0.0],
        "bowtornstorm" => [0.4, 0.0, 0.6],
        "shiverbowtornstorm" => [0.25, 0.375, 0.375],
        "driftershiverstorm" => [0.4, 0.6, 0.0],
        _ => [0.5, 0.25, 0.25],
    }
}

fn storm_strength_for(strength: i32, rand: &mut LcgRandom) -> f32 {
    let base = match strength {
        2 => 0.9,
        1 => 0.67,
        _ => 0.53,
    };
    base + rand.next_double() as f32 / 10.0
}

fn strength_name(strength: i32) -> &'static str {
    match strength {
        2 => "heavy",
        1 => "medium",
        _ => "light",
    }
}

fn read_varint(data: &[u8], offset: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *data.get(*offset)?;
        *offset += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

fn read_fixed64(data: &[u8], offset: &mut usize) -> Option<u64> {
    let bytes = data.get(*offset..*offset + 8)?;
    *offset += 8;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

fn read_fixed32(data: &[u8], offset: &mut usize) -> Option<u32> {
    let bytes = data.get(*offset..*offset + 4)?;
    *offset += 4;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_bytes<'a>(data: &'a [u8], offset: &mut usize) -> Option<&'a [u8]> {
    let len = read_varint(data, offset)? as usize;
    let value = data.get(*offset..*offset + len)?;
    *offset += len;
    Some(value)
}

fn skip_field(data: &[u8], offset: &mut usize, wire: u8) -> bool {
    match wire {
        0 => read_varint(data, offset).is_some(),
        1 => read_fixed64(data, offset).is_some(),
        2 => read_bytes(data, offset).is_some(),
        5 => read_fixed32(data, offset).is_some(),
        _ => false,
    }
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            return;
        }
    }
}

fn write_varint_field(out: &mut Vec<u8>, field: u32, value: u64) {
    write_varint(out, (u64::from(field) << 3) | 0);
    write_varint(out, value);
}

fn write_fixed64(out: &mut Vec<u8>, field: u32, value: u64) {
    write_varint(out, (u64::from(field) << 3) | 1);
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_fixed32(out: &mut Vec<u8>, field: u32, value: u32) {
    write_varint(out, (u64::from(field) << 3) | 5);
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_bytes_field(out: &mut Vec<u8>, field: u32, value: &[u8]) {
    write_varint(out, (u64::from(field) << 3) | 2);
    write_varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

fn write_string(out: &mut Vec<u8>, field: u32, value: &str) {
    write_bytes_field(out, field, value.as_bytes());
}

fn decode_rare_spawn(payload: &[u8]) -> Option<(String, i32)> {
    let mut offset = 0usize;
    let mut key = String::new();
    let mut count = 0i32;
    while offset < payload.len() {
        let key_field = read_varint(payload, &mut offset)?;
        match ((key_field >> 3) as u32, (key_field & 7) as u8) {
            (1, 2) => {
                let value = read_bytes(payload, &mut offset)?;
                key = std::str::from_utf8(value).ok()?.to_string();
            }
            (2, 0) => {
                count = read_varint(payload, &mut offset)? as i32;
            }
            (_, wire) => {
                if !skip_field(payload, &mut offset, wire) {
                    return None;
                }
            }
        }
    }
    (!key.is_empty()).then_some((key, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pristine world's `temporalStormData` entry.
    const SAVED: &[u8] = &[
        0x09, 0x7e, 0xd2, 0x27, 0x4d, 0x23, 0x01, 0xcf, 0x3f, 0x19, 0x14, 0xc5, 0x71, 0xc2,
        0x68, 0x50, 0x47, 0x40, 0x2a, 0x1e, 0x0a, 0x1a, 0x67, 0x61, 0x6d, 0x65, 0x3a, 0x64,
        0x72, 0x69, 0x66, 0x74, 0x65, 0x72, 0x2d, 0x64, 0x6f, 0x75, 0x62, 0x6c, 0x65, 0x2d,
        0x68, 0x65, 0x61, 0x64, 0x65, 0x64, 0x10, 0x01, 0x2a, 0x19, 0x0a, 0x15, 0x67, 0x61,
        0x6d, 0x65, 0x3a, 0x73, 0x68, 0x69, 0x76, 0x65, 0x72, 0x2d, 0x64, 0x65, 0x65, 0x70,
        0x73, 0x70, 0x6c, 0x69, 0x74, 0x10, 0x01, 0x32, 0x0b, 0x73, 0x68, 0x69, 0x76, 0x65,
        0x72, 0x73, 0x74, 0x6f, 0x72, 0x6d, 0x40, 0x63,
    ];

    #[test]
    fn decodes_and_reencodes_the_saved_storm_data() {
        let data = StormData::decode(SAVED);
        assert!(!data.now_storm_active);
        assert_eq!(data.spawn_pattern_code, "shiverstorm");
        assert_eq!(data.storm_day_notify, 99);
        assert!((data.next_storm_total_days - 46.6).abs() < 0.1);
        assert_eq!(data.rare_spawn_count.len(), 2);
        let encoded = data.encode();
        assert_eq!(StormData::decode(&encoded), data);
    }

    #[test]
    fn a_long_offline_gap_reschedules_without_draining_stability() {
        let system = StormSystem::new("sometimes", Some(SAVED.to_vec()), 7);
        // The live calendar is around day 271; the saved next storm was day
        // 46.6, far more than one storm duration in the past.
        let data = system.data.lock().unwrap();
        assert!(!data.now_storm_active);
        drop(data);
        let total_days = 271.0;
        let mut data = system.data.lock().unwrap();
        let mut rand = system.rand.lock().unwrap();
        system.prepare_next_storm(&mut data, &mut rand, total_days);
        assert!(!data.now_storm_active);
        assert!(data.next_storm_total_days > total_days);
        assert!(data.next_storm_total_days < total_days + 20.0);
        drop(rand);
        drop(data);
        assert_eq!(system.strength(), 0.0);
    }
    #[test]
    fn creative_storm_payloads_are_inactive() {
        let mut data = StormData::default();
        data.now_storm_active = true;
        data.storm_glitch_strength = 1.0;
        data.storm_day_notify = 0;
        data.storm_active_total_days = 10.0;
        data.rare_spawn_count.push(("game:drifter-double-headed".to_string(), 1));
        let system = StormSystem::new("sometimes", Some(data.encode()), 7);
        let visible = StormData::decode(&system.encode_for(true));
        assert!(visible.now_storm_active);
        assert_eq!(visible.storm_glitch_strength, 1.0);
        let hidden = StormData::decode(&system.encode_for(false));
        assert!(!hidden.now_storm_active);
        assert_eq!(hidden.storm_glitch_strength, 0.0);
        assert_eq!(hidden.storm_day_notify, 99);
        assert!(hidden.rare_spawn_count.is_empty());
    }

    #[test]
    fn storm_spawn_patterns_match_the_vanilla_weights() {
        assert_eq!(storm_pattern_weights("default"), [0.5, 0.25, 0.25]);
        assert_eq!(storm_pattern_weights("game:shiverstorm"), [0.4, 0.6, 0.0]);
        assert_eq!(
            storm_pattern_weights("shiverbowtornstorm"),
            [0.25, 0.375, 0.375]
        );
        let rares = rare_spawn_defaults();
        assert!(rares.iter().any(|(code, count)| {
            code == "game:drifter-double-headed" && *count == 1
        }));
    }

}
