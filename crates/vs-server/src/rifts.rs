//! Vanilla temporal rifts and rift-weather activity.
//!
//! Rifts are not entities: they are server state rendered by the client from
//! the `rifts` channel (19). Rift activity is driven by the survival
//! `riftweather.json` patterns and sent on channel 20.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::outbound::Outbound;
use crate::packets;
use crate::session::ServerState;
use crate::world::Position;

pub const RIFTS_CHANNEL: i32 = 19;
pub const RIFT_WEATHER_CHANNEL: i32 = 20;
pub const RIFT_SPAWN_MIN_DISTANCE: f64 = 16.0;
pub const RIFT_SPAWN_ADD_DISTANCE: f64 = 180.0;
pub const RIFT_DESPAWN_DISTANCE: f64 = 190.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiftState {
    pub id: i32,
    pub size: f32,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub spawned_hours: f64,
    pub die_hours: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiftWeatherState {
    pub code: String,
    pub until_hours: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RiftPattern {
    code: String,
    #[serde(default = "default_chance")]
    chance: f32,
    #[serde(default)]
    mob_spawn_mul: f32,
    #[serde(default)]
    duration_hours: NatFloat,
    #[serde(default)]
    start_total_hours: f64,
}

fn default_chance() -> f32 {
    1.0
}

#[derive(Debug, Clone, Deserialize, Default)]
struct NatFloat {
    #[serde(default)]
    avg: f32,
    #[serde(default)]
    var: f32,
}

#[derive(Debug, Deserialize)]
struct RiftWeatherConfig {
    #[serde(default)]
    patterns: Vec<RiftPattern>,
}

pub struct RiftSystem {
    patterns: Vec<RiftPattern>,
    rng: Mutex<u64>,
    next_id: AtomicI32,
    /// Last 32-block chunk per player, used to resend the nearby rift list
    /// when the client crosses a chunk boundary (vanilla `OnServerTick100ms`).
    chunk_by_player: Mutex<HashMap<String, (i32, i32, i32)>>,
}

impl RiftSystem {
    pub fn new(config: &Config) -> Self {
        let path = config
            .worldgen_assets
            .join("survival/config/riftweather.json");
        let patterns = match std::fs::read_to_string(&path) {
            Ok(text) => json5::from_str::<RiftWeatherConfig>(&text)
                .map(|config| config.patterns)
                .unwrap_or_else(|err| {
                    tracing::warn!("could not parse {}: {err}", path.display());
                    Vec::new()
                }),
            Err(err) => {
                tracing::warn!("could not read {}: {err}", path.display());
                Vec::new()
            }
        };
        let seed = (config.seed as u64)
            ^ 0x9e37_79b9_7f4a_7c15
            ^ std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos() as u64)
                .unwrap_or(0);
        Self {
            patterns,
            rng: Mutex::new(seed | 1),
            next_id: AtomicI32::new(1),
            chunk_by_player: Mutex::new(HashMap::new()),
        }
    }

    pub fn enabled(&self, config: &Config) -> bool {
        !config.temporal_rifts.eq_ignore_ascii_case("off") && !self.patterns.is_empty()
    }

    fn rand_f64(&self) -> f64 {
        let mut state = self.rng.lock().expect("rift rng lock");
        let mut value = *state;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        *state = value;
        (value >> 11) as f64 / ((1u64 << 53) as f64)
    }

    fn current_pattern<'a>(&'a self, state: &ServerState) -> Option<&'a RiftPattern> {
        let weather = state.world.rift_weather()?;
        self.patterns
            .iter()
            .find(|pattern| pattern.code == weather.code)
    }

    fn choose_pattern(&self, hours: f64) -> Option<(String, f64, f32)> {
        let eligible: Vec<&RiftPattern> = self
            .patterns
            .iter()
            .filter(|pattern| pattern.start_total_hours <= hours && pattern.chance > 0.0)
            .collect();
        if eligible.is_empty() {
            return None;
        }
        let weight: f32 = eligible.iter().map(|pattern| pattern.chance).sum();
        if weight <= 0.0 {
            return None;
        }
        let mut value = self.rand_f64() as f32 * weight;
        let mut chosen = *eligible.last()?;
        for pattern in &eligible {
            value -= pattern.chance;
            if value <= 0.0 {
                chosen = pattern;
                break;
            }
        }
        let duration = (chosen.duration_hours.avg
            + (self.rand_f64() as f32 * 2.0 - 1.0) * chosen.duration_hours.var)
            .max(1.0);
        Some((
            chosen.code.clone(),
            hours + f64::from(duration),
            chosen.mob_spawn_mul,
        ))
    }

    fn ensure_weather(&self, state: &ServerState) -> bool {
        if self.patterns.is_empty() {
            return false;
        }
        let hours = state.world.total_seconds() as f64 / 3600.0;
        if let Some(current) = state.world.rift_weather() {
            if current.until_hours > hours
                && self.patterns.iter().any(|pattern| pattern.code == current.code)
            {
                return false;
            }
        }
        let Some((code, until, _)) = self.choose_pattern(hours) else {
            return false;
        };
        state.world.set_rift_weather(RiftWeatherState {
            code,
            until_hours: until,
        });
        true
    }

    pub fn tick_weather(&self, state: &ServerState) {
        if !self.enabled(&state.config) {
            return;
        }
        if self.ensure_weather(state) {
            self.broadcast_pattern(state);
        }
    }

    pub fn send_join_packets(&self, state: &ServerState, player: &crate::world::PlayerHandle) {
        let enabled = self.enabled(&state.config);
        // Status is sent once per join, like vanilla. Creative/spectator
        // players receive an empty list instead of a second status packet so
        // the client does not register a duplicate rift renderer when they
        // switch game modes later.
        self.send_custom(
            state,
            player,
            RIFTS_CHANNEL,
            1,
            encode_rifts_status(enabled),
        );
        if !enabled {
            return;
        }
        if !self.visible_for(state, player) {
            self.send_custom(state, player, RIFTS_CHANNEL, 0, encode_rift_list(&[]));
            return;
        }
        if self.ensure_weather(state) {
            self.broadcast_pattern(state);
        }
        if let Some(weather) = state.world.rift_weather() {
            self.send_custom(
                state,
                player,
                RIFT_WEATHER_CHANNEL,
                0,
                encode_pattern(&weather.code, weather.until_hours),
            );
        }
        self.send_rift_list(state, player);
    }

    /// Re-send the current rift list after a game-mode change.
    pub fn refresh_player(&self, state: &ServerState, player: &crate::world::PlayerHandle) {
        self.send_rift_list(state, player);
    }

    fn visible_for(&self, state: &ServerState, player: &crate::world::PlayerHandle) -> bool {
        self.enabled(&state.config)
            && player.game_mode() != 2
            && player.game_mode() != 3
    }

    fn send_custom(
        &self,
        state: &ServerState,
        player: &crate::world::PlayerHandle,
        channel: i32,
        message: i32,
        data: Vec<u8>,
    ) {
        let frame: Arc<[u8]> = packets::frame(
            &packets::custom_packet(channel, message, data),
            state.config.compress_packets(),
        )
        .into();
        player.outbound.push(Outbound::Frame(frame));
    }

    fn broadcast_pattern(&self, state: &ServerState) {
        let Some(weather) = state.world.rift_weather() else {
            return;
        };
        let data = encode_pattern(&weather.code, weather.until_hours);
        let frame: Arc<[u8]> = packets::frame(
            &packets::custom_packet(RIFT_WEATHER_CHANNEL, 0, data),
            state.config.compress_packets(),
        )
        .into();
        for player in state.world.players() {
            if player.ready.load(Ordering::Acquire) {
                player.outbound.push(Outbound::Frame(Arc::clone(&frame)));
            }
        }
    }

    fn send_rift_list(&self, state: &ServerState, player: &crate::world::PlayerHandle) {
        if !player.ready.load(Ordering::Acquire) {
            return;
        }
        if !self.visible_for(state, player) {
            self.send_custom(state, player, RIFTS_CHANNEL, 0, encode_rift_list(&[]));
            return;
        }
        let position = player.position();
        let rifts: Vec<RiftState> = state
            .world
            .rifts()
            .into_iter()
            .filter(|rift| {
                let dx = rift.x - position.x;
                let dy = rift.y - position.y;
                let dz = rift.z - position.z;
                dx * dx + dy * dy + dz * dz < (RIFT_DESPAWN_DISTANCE + 10.0).powi(2)
            })
            .collect();
        self.send_custom(
            state,
            player,
            RIFTS_CHANNEL,
            0,
            encode_rift_list(&rifts),
        );
    }

    fn broadcast_rift_lists(&self, state: &ServerState) {
        for player in state.world.players() {
            self.send_rift_list(state, &player);
        }
    }

    /// Vanilla resends the nearby rift list whenever a player enters a new
    /// 32-block chunk, even if no rift spawned or died. The client uses that
    /// list to set `stabilityOffset` for its local temporal-stability
    /// simulation; a stale list makes the HUD disagree with the server.
    pub fn tick_player_chunks(&self, state: &ServerState) {
        if !self.enabled(&state.config) {
            return;
        }
        let players: Vec<Arc<crate::world::PlayerHandle>> = state
            .world
            .players()
            .into_iter()
            .filter(|player| player.ready.load(Ordering::Acquire))
            .collect();
        let mut resend = Vec::new();
        {
            let mut chunks = self
                .chunk_by_player
                .lock()
                .expect("rift chunk map lock");
            for player in &players {
                let position = player.position();
                let key = (
                    (position.x.floor() as i32).div_euclid(32),
                    (position.y.floor() as i32).div_euclid(32),
                    (position.z.floor() as i32).div_euclid(32),
                );
                if chunks.insert(player.uid.clone(), key) != Some(key) {
                    resend.push(Arc::clone(player));
                }
            }
            let live: std::collections::HashSet<&str> =
                players.iter().map(|player| player.uid.as_str()).collect();
            chunks.retain(|uid, _| live.contains(uid.as_str()));
        }
        for player in resend {
            self.send_rift_list(state, &player);
        }
    }

    pub fn tick_rifts(&self, state: &ServerState) {
        if !self.enabled(&state.config) {
            return;
        }
        self.ensure_weather(state);
        let hours = state.world.total_seconds() as f64 / 3600.0;
        let mut rifts = state.world.rifts();
        let mut changed = false;
        let players: Vec<Arc<crate::world::PlayerHandle>> = state
            .world
            .players()
            .into_iter()
            .filter(|player| player.ready.load(Ordering::Acquire))
            .collect();

        // Expire and collect nearby rifts per player.
        let mut nearby: HashMap<i32, Vec<usize>> = HashMap::new();
        for player in &players {
            nearby.insert(player.client_id, Vec::new());
        }
        let mut keep = Vec::with_capacity(rifts.len());
        for rift in rifts.drain(..) {
            if rift.die_hours <= hours {
                changed = true;
                continue;
            }
            let mut any_nearby = false;
            for player in &players {
                let p = player.position();
                let dx = rift.x - p.x;
                let dz = rift.z - p.z;
                if dx * dx + dz * dz <= RIFT_DESPAWN_DISTANCE * RIFT_DESPAWN_DISTANCE {
                    any_nearby = true;
                    if let Some(list) = nearby.get_mut(&player.client_id) {
                        list.push(keep.len());
                    }
                }
            }
            if !any_nearby {
                let updated = RiftState {
                    die_hours: rift.die_hours.min(hours + 0.2),
                    ..rift
                };
                if updated.die_hours != rift.die_hours {
                    changed = true;
                }
                keep.push(updated);
            } else {
                keep.push(rift);
            }
        }
        rifts = keep;

        // Over-cap rifts die soon, oldest expected death first.
        for player in &players {
            if player.game_mode() == 2 || player.game_mode() == 3 {
                continue;
            }
            let cap = self.rift_cap(state, player);
            let Some(indices) = nearby.get_mut(&player.client_id) else {
                continue;
            };
            let count = indices.len() as f32;
            let over = (count - cap).floor() as usize;
            if over == 0 {
                continue;
            }
            indices.sort_by(|a, b| {
                rifts[*a]
                    .die_hours
                    .partial_cmp(&rifts[*b].die_hours)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for index in indices.iter().take(over) {
                if let Some(rift) = rifts.get_mut(*index) {
                    let die = rift.die_hours.min(hours + 0.2);
                    if die != rift.die_hours {
                        rift.die_hours = die;
                        changed = true;
                    }
                }
            }
        }

        // Spawn new rifts per player.
        let total_days = hours / 24.0;
        for player in &players {
            if player.game_mode() == 2 || player.game_mode() == 3 {
                continue;
            }
            let position = player.position();
            let daylight = state.mobs.daylight_strength(position.x, position.z);
            if total_days < 2.0 && daylight > 0.9 {
                continue;
            }
            let cap = self.rift_cap(state, player);
            let count = nearby
                .get(&player.client_id)
                .map(|list| list.len() as f32)
                .unwrap_or(0.0);
            let mut can_spawn = (cap - count).floor().max(0.0) as i32;
            let fraction = cap - count - can_spawn as f32;
            if self.rand_f64() < f64::from(fraction) / 50.0 {
                can_spawn += 1;
            }
            for _ in 0..can_spawn {
                let distance =
                    RIFT_SPAWN_MIN_DISTANCE + self.rand_f64() * RIFT_SPAWN_ADD_DISTANCE;
                let angle = self.rand_f64() * std::f64::consts::TAU;
                let x = position.x + distance * angle.cos();
                let z = position.z + distance * angle.sin();
                let Some(terrain) = state.world.terrain_height_at(x as i32, z as i32) else {
                    continue;
                };
                let mut y = terrain;
                if !self.can_spawn_rift_at(state, (x as i32, y, z as i32)) {
                    continue;
                }
                if crate::extra::rift_ward_blocks(state, (x as i32, y, z as i32)) {
                    continue;
                }
                let size = 2.0 + self.rand_f64() as f32 * 4.0;
                y = terrain + (size / 2.0) as i32 + 1;
                let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                let spawned = hours;
                let die = hours + 8.0 + self.rand_f64() * 48.0;
                rifts.push(RiftState {
                    id,
                    size,
                    x,
                    y: f64::from(y),
                    z,
                    spawned_hours: spawned,
                    die_hours: die,
                });
                changed = true;
            }
        }

        if changed {
            state.world.set_rifts(rifts);
            self.broadcast_rift_lists(state);
        }
    }

    fn rift_cap(&self, state: &ServerState, player: &crate::world::PlayerHandle) -> f32 {
        let position = player.position();
        let daylight = state.mobs.daylight_strength(position.x, position.z);
        let multiplier = self
            .current_pattern(state)
            .map(|pattern| pattern.mob_spawn_mul)
            .unwrap_or(0.0);
        8.0 * multiplier * (1.1 - daylight).clamp(0.45, 1.0)
    }

    fn can_spawn_rift_at(&self, state: &ServerState, mut pos: (i32, i32, i32)) -> bool {
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        let replaceable = |pos: (i32, i32, i32)| {
            let id = crate::blocks::effective_block_id(state, pos);
            if id == 0 {
                9999
            } else {
                assets
                    .block(id)
                    .and_then(|block| block.replacable)
                    .unwrap_or(0)
            }
        };
        if replaceable(pos) < 6000 {
            pos.1 += 1;
        }
        let at = crate::blocks::effective_block_id(state, pos);
        let liquid = assets
            .block(at)
            .and_then(|block| block.code.as_deref())
            .is_some_and(|code| code.starts_with("water") || code.starts_with("lava"));
        if liquid && self.rand_f64() > 0.1 {
            return false;
        }
        let light = |pos: (i32, i32, i32)| {
            state
                .light
                .as_ref()
                .and_then(|map| map.cached_block_light(pos))
                .flatten()
                .unwrap_or(0)
        };
        if light(pos) >= 3 || light((pos.0, pos.1 + 1, pos.2)) >= 3 || light((pos.0, pos.1 + 2, pos.2)) >= 3 {
            return false;
        }
        true
    }

    pub fn stability_offset(&self, state: &ServerState, position: &Position) -> f32 {
        let mut nearest = f32::MAX;
        let mut size = 0.0f32;
        for rift in state.world.rifts() {
            if rift.size <= 0.0 {
                continue;
            }
            let dx = rift.x - position.x;
            let dy = rift.y - position.y;
            let dz = rift.z - position.z;
            let distance_sq = (dx * dx + dy * dy + dz * dz) as f32;
            if distance_sq < nearest {
                nearest = distance_sq;
                size = rift.size;
            }
        }
        if nearest == f32::MAX {
            return 0.0;
        }
        let distance = (nearest.sqrt() - 2.0 - size / 2.0).max(0.0);
        let strength = (1.0 - distance / 3.0).max(0.0);
        -strength * strength * 20.0
    }

    pub fn current_activity(&self, state: &ServerState) -> Option<(String, f64)> {
        let weather = state.world.rift_weather()?;
        Some((weather.code, weather.until_hours))
    }

    pub fn reset_weather(&self, state: &ServerState) -> bool {
        let hours = state.world.total_seconds() as f64 / 3600.0;
        let Some((code, until, _)) = self.choose_pattern(hours) else {
            return false;
        };
        state.world.set_rift_weather(RiftWeatherState {
            code,
            until_hours: until,
        });
        self.broadcast_pattern(state);
        true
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

fn write_key(out: &mut Vec<u8>, field: u32, wire: u8) {
    write_varint(out, u64::from(field << 3 | u32::from(wire)));
}

fn write_fixed32(out: &mut Vec<u8>, field: u32, value: f32) {
    write_key(out, field, 5);
    out.extend_from_slice(&value.to_bits().to_le_bytes());
}

fn write_fixed64(out: &mut Vec<u8>, field: u32, value: f64) {
    write_key(out, field, 1);
    out.extend_from_slice(&value.to_bits().to_le_bytes());
}

fn write_string(out: &mut Vec<u8>, field: u32, value: &str) {
    write_key(out, field, 2);
    write_varint(out, value.len() as u64);
    out.extend_from_slice(value.as_bytes());
}

fn write_bytes(out: &mut Vec<u8>, field: u32, value: &[u8]) {
    write_key(out, field, 2);
    write_varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

pub fn encode_rifts_status(enabled: bool) -> Vec<u8> {
    let mut out = Vec::new();
    write_key(&mut out, 1, 0);
    write_varint(&mut out, u64::from(enabled));
    out
}

pub fn encode_rift_list(rifts: &[RiftState]) -> Vec<u8> {
    let mut out = Vec::new();
    for rift in rifts {
        let mut message = Vec::new();
        write_key(&mut message, 1, 0);
        write_varint(&mut message, rift.id.max(0) as u64);
        write_fixed32(&mut message, 2, rift.size);
        let mut position = Vec::new();
        write_fixed64(&mut position, 1, rift.x);
        write_fixed64(&mut position, 2, rift.y);
        write_fixed64(&mut position, 3, rift.z);
        write_bytes(&mut message, 3, &position);
        write_fixed64(&mut message, 4, rift.spawned_hours);
        write_fixed64(&mut message, 5, rift.die_hours);
        write_bytes(&mut out, 1, &message);
    }
    out
}

pub fn encode_pattern(code: &str, until_hours: f64) -> Vec<u8> {
    let mut pattern = Vec::new();
    write_string(&mut pattern, 1, code);
    write_fixed64(&mut pattern, 2, until_hours);
    let mut out = Vec::new();
    write_bytes(&mut out, 1, &pattern);
    out
}

/// Encode the vanilla `Dictionary<int, Rift>` stored at `SaveGame.StoreData("rifts")`.
pub fn encode_saved_rifts(rifts: &[RiftState]) -> Vec<u8> {
    let mut out = Vec::new();
    for rift in rifts {
        let mut value = Vec::new();
        write_key(&mut value, 1, 0);
        write_varint(&mut value, rift.id.max(0) as u64);
        write_fixed32(&mut value, 2, rift.size);
        let mut position = Vec::new();
        write_fixed64(&mut position, 1, rift.x);
        write_fixed64(&mut position, 2, rift.y);
        write_fixed64(&mut position, 3, rift.z);
        write_bytes(&mut value, 3, &position);
        write_fixed64(&mut value, 4, rift.spawned_hours);
        write_fixed64(&mut value, 5, rift.die_hours);

        let mut entry = Vec::new();
        write_key(&mut entry, 1, 0);
        write_varint(&mut entry, rift.id.max(0) as u64);
        write_bytes(&mut entry, 2, &value);
        write_bytes(&mut out, 1, &entry);
    }
    out
}

/// Decode the vanilla `rifts` moddata entry.
pub fn decode_saved_rifts(data: &[u8]) -> Vec<RiftState> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while let Some((tag, wire)) = read_tag(data, &mut offset) {
        if tag == 1 && wire == 2 {
            let Some(entry) = read_bytes(data, &mut offset) else {
                break;
            };
            if let Some(rift) = decode_rift_map_entry(entry) {
                out.push(rift);
            }
        } else if !skip_value(data, &mut offset, wire) {
            break;
        }
    }
    out
}

fn decode_rift_map_entry(data: &[u8]) -> Option<RiftState> {
    let mut offset = 0usize;
    while let Some((tag, wire)) = read_tag(data, &mut offset) {
        if tag == 2 && wire == 2 {
            return decode_rift_entry(read_bytes(data, &mut offset)?);
        }
        if !skip_value(data, &mut offset, wire) {
            break;
        }
    }
    None
}

fn decode_rift_entry(data: &[u8]) -> Option<RiftState> {
    let mut offset = 0usize;
    let mut id = 0i32;
    let mut size = 1.0f32;
    let mut x = 0.0f64;
    let mut y = 0.0f64;
    let mut z = 0.0f64;
    let mut spawned = 0.0f64;
    let mut die = 0.0f64;
    while let Some((tag, wire)) = read_tag(data, &mut offset) {
        match (tag, wire) {
            (1, 0) => id = read_varint(data, &mut offset)? as i32,
            (2, 5) => size = f32::from_bits(read_fixed32(data, &mut offset)?),
            (3, 2) => {
                let position = read_bytes(data, &mut offset)?;
                let mut pos_offset = 0usize;
                while let Some((ptag, pwire)) = read_tag(position, &mut pos_offset) {
                    match (ptag, pwire) {
                        (1, 1) => x = f64::from_bits(read_fixed64(position, &mut pos_offset)?),
                        (2, 1) => y = f64::from_bits(read_fixed64(position, &mut pos_offset)?),
                        (3, 1) => z = f64::from_bits(read_fixed64(position, &mut pos_offset)?),
                        _ => {
                            if !skip_value(position, &mut pos_offset, pwire) {
                                break;
                            }
                        }
                    }
                }
            }
            (4, 1) => spawned = f64::from_bits(read_fixed64(data, &mut offset)?),
            (5, 1) => die = f64::from_bits(read_fixed64(data, &mut offset)?),
            _ => {
                if !skip_value(data, &mut offset, wire) {
                    break;
                }
            }
        }
    }
    Some(RiftState {
        id,
        size,
        x,
        y,
        z,
        spawned_hours: spawned,
        die_hours: die,
    })
}

/// Encode the vanilla `CurrentPattern` stored at `riftweather`.
pub fn encode_saved_rift_weather(state: &RiftWeatherState) -> Vec<u8> {
    let mut out = Vec::new();
    write_string(&mut out, 1, &state.code);
    write_fixed64(&mut out, 2, state.until_hours);
    out
}

pub fn decode_saved_rift_weather(data: &[u8]) -> Option<RiftWeatherState> {
    let mut offset = 0usize;
    let mut code = String::new();
    let mut until = 0.0f64;
    while let Some((tag, wire)) = read_tag(data, &mut offset) {
        match (tag, wire) {
            (1, 2) => {
                let bytes = read_bytes(data, &mut offset)?;
                code = String::from_utf8_lossy(bytes).into_owned();
            }
            (2, 1) => until = f64::from_bits(read_fixed64(data, &mut offset)?),
            _ => {
                if !skip_value(data, &mut offset, wire) {
                    break;
                }
            }
        }
    }
    (!code.is_empty()).then_some(RiftWeatherState {
        code,
        until_hours: until,
    })
}

fn read_tag(data: &[u8], offset: &mut usize) -> Option<(u32, u8)> {
    let key = read_varint(data, offset)?;
    let wire = (key & 7) as u8;
    let tag = (key >> 3) as u32;
    (tag != 0).then_some((tag, wire))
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

fn read_fixed32(data: &[u8], offset: &mut usize) -> Option<u32> {
    let bytes = data.get(*offset..*offset + 4)?;
    *offset += 4;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_fixed64(data: &[u8], offset: &mut usize) -> Option<u64> {
    let bytes = data.get(*offset..*offset + 8)?;
    *offset += 8;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

fn read_bytes<'a>(data: &'a [u8], offset: &mut usize) -> Option<&'a [u8]> {
    let len = read_varint(data, offset)? as usize;
    let bytes = data.get(*offset..*offset + len)?;
    *offset += len;
    Some(bytes)
}

fn skip_value(data: &[u8], offset: &mut usize, wire: u8) -> bool {
    match wire {
        0 => read_varint(data, offset).is_some(),
        1 => {
            if data.len() < *offset + 8 {
                false
            } else {
                *offset += 8;
                true
            }
        }
        2 => read_bytes(data, offset).is_some(),
        5 => {
            if data.len() < *offset + 4 {
                false
            } else {
                *offset += 4;
                true
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rift_weather_patterns_load_from_the_game_assets() {
        let mut config = <Config as clap::Parser>::parse_from(["vs-server"]);
        config.worldgen_assets =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extracted/assets");
        if !config.worldgen_assets.is_dir() {
            return;
        }
        let system = RiftSystem::new(&config);
        assert!(!system.patterns.is_empty());
        let codes: Vec<&str> = system
            .patterns
            .iter()
            .map(|pattern| pattern.code.as_str())
            .collect();
        assert!(codes.contains(&"calm"));
        assert!(codes.contains(&"veryhigh"));
    }

    #[test]
    fn native_rift_state_round_trips() {
        let rifts = vec![RiftState {
            id: 5,
            size: 2.5,
            x: -1.5,
            y: 100.25,
            z: 3.75,
            spawned_hours: 4.5,
            die_hours: 9.25,
        }];
        let encoded = encode_saved_rifts(&rifts);
        let decoded = decode_saved_rifts(&encoded);
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].id, 5);
        assert!((decoded[0].size - 2.5).abs() < 1e-6);
        assert!((decoded[0].x + 1.5).abs() < 1e-9);
        assert!((decoded[0].y - 100.25).abs() < 1e-9);
        assert!((decoded[0].z - 3.75).abs() < 1e-9);
        assert!((decoded[0].spawned_hours - 4.5).abs() < 1e-9);
        assert!((decoded[0].die_hours - 9.25).abs() < 1e-9);

        let weather = RiftWeatherState {
            code: "medium".to_string(),
            until_hours: 123.5,
        };
        let encoded = encode_saved_rift_weather(&weather);
        let decoded = decode_saved_rift_weather(&encoded).expect("pattern");
        assert_eq!(decoded.code, "medium");
        assert!((decoded.until_hours - 123.5).abs() < 1e-9);
    }

    #[test]
    fn rift_packets_match_the_protobuf_net_layout() {
        assert_eq!(encode_rifts_status(true), vec![0x08, 0x01]);
        let rifts = vec![RiftState {
            id: 7,
            size: 2.5,
            x: 1.0,
            y: 2.0,
            z: 3.0,
            spawned_hours: 4.0,
            die_hours: 5.0,
        }];
        let data = encode_rift_list(&rifts);
        assert_eq!(data[0], 0x0a);
        assert!(data.contains(&0x15));
        assert!(data.contains(&0x1a));
        assert!(data.contains(&0x19));
        let pattern = encode_pattern("low", 3.5);
        assert_eq!(pattern[0], 0x0a);
        assert!(pattern.contains(&0x0a));
    }
}
