//! Server side of `ModSystemDevastationEffects` and the `devastation`
//! network channel: `GenDevastationLayer` registers `DevaLocation`
//! (message 0) and `ModSystemDevastationEffects` registers
//! `ErelAnnoyedPacket` (message 1).

use std::sync::{Arc, Mutex};

use crate::mobs::DevastationSpawn;
use crate::packets;
use crate::persistence::SavedMob;
use crate::session::ServerState;
use crate::world::{PlayerHandle, Position, World};

/// Server channel id of `devastation` in the vanilla 1.22.7 channel table.
pub const CHANNEL_ID: i32 = 24;
/// `DevaLocation` message id on the channel.
const MSG_DEVA_LOCATION: i32 = 0;
/// `ErelAnnoyedPacket` message id on the channel.
const MSG_EREL_ANNOYED: i32 = 1;
/// `ModSystemDevastationEffects.EffectDist`.
const EFFECT_DIST: f64 = 5000.0;
/// `EnumDespawnReason.OutOfRange`.
const DESPAWN_OUT_OF_RANGE: i32 = 2;

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn put_varint_field(out: &mut Vec<u8>, field: u32, value: u64) {
    put_varint(out, u64::from(field << 3));
    put_varint(out, value);
}

/// protobuf-net `BlockPos { X = 1, Y = 2 (InternalY), Z = 3 }`; zero values
/// are omitted.
fn encode_block_pos(pos: (i32, i32, i32)) -> Vec<u8> {
    let mut out = Vec::new();
    for (field, value) in [(1, pos.0), (2, pos.1), (3, pos.2)] {
        if value != 0 {
            put_varint_field(&mut out, field, value as i64 as u64);
        }
    }
    out
}

/// `DevaLocation { Pos = 1, Radius = 2 }`.
pub fn encode_deva_location(center: (i32, i32, i32), radius: i32) -> Vec<u8> {
    let mut out = Vec::new();
    let pos = encode_block_pos(center);
    put_varint(&mut out, u64::from((1u32 << 3) | 2));
    put_varint(&mut out, pos.len() as u64);
    out.extend_from_slice(&pos);
    if radius != 0 {
        put_varint_field(&mut out, 2, radius as i64 as u64);
    }
    out
}

/// `ErelAnnoyedPacket { Annoyed = 1 }`; protobuf-net omits `false`.
pub fn encode_erel_annoyed(annoyed: bool) -> Vec<u8> {
    if annoyed {
        vec![0x08, 0x01]
    } else {
        Vec::new()
    }
}

/// `ModSystemDevastationEffects.SetErelAnnoyed`: a no-op unless the system
/// started server side (`loreContent`).
pub fn set_erel_annoyed(world: &World, on: bool) {
    if !world.devastation_effects() {
        return;
    }
    let packet = packets::custom_packet(CHANNEL_ID, MSG_EREL_ANNOYED, encode_erel_annoyed(on));
    world.broadcast(&packet, None);
    world.set_erel_annoyed(on);
}

/// `MobExtraSpawnsDeva.DevaAreaMobConfig` from `config/mobextraspawns.json`.
#[derive(Debug, Clone, Default)]
pub struct DevaAreaMobConfig {
    /// `(group, quantity, variant codes)` in file order.
    pub groups: Vec<(String, f32, Vec<String>)>,
}

impl DevaAreaMobConfig {
    pub fn parse(text: &str) -> Option<Self> {
        let root: serde_json::Value = json5::from_str(text).ok()?;
        let spawns = root.get("devastationAreaSpawns")?;
        let quantities = spawns.get("quantities")?.as_object()?;
        let variants = spawns.get("variantGroups")?.as_object()?;
        let groups = variants
            .iter()
            .map(|(group, codes)| {
                let codes = codes
                    .as_array()
                    .map(|codes| {
                        codes
                            .iter()
                            .filter_map(|code| code.as_str())
                            .map(|code| code.strip_prefix("game:").unwrap_or(code).to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                // `Quantities[groupcode]` throws for a missing key; treat it
                // as no allowance instead.
                let quantity = quantities
                    .get(group)
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0) as f32;
                (group.clone(), quantity, codes)
            })
            .collect();
        Some(Self { groups })
    }
}

/// Server state of `ModSystemDevastationEffects`.
pub struct DevastationEffects {
    mob_config: Option<DevaAreaMobConfig>,
    /// `entityErel`.
    erel: Mutex<Option<i64>>,
    /// `SaveGame.StoreData("erelEntity")`.
    saved_erel: Mutex<Option<SavedMob>>,
    /// `sapi.World.Rand`.
    rng: Mutex<crate::ai::Rng>,
}

impl DevastationEffects {
    /// `Event_SaveGameLoaded`: reads the devastation area spawn config.
    pub fn new(config: &crate::config::Config) -> Self {
        let path = config
            .worldgen_assets
            .join("survival/config/mobextraspawns.json");
        let mob_config = match std::fs::read_to_string(&path) {
            Ok(text) => DevaAreaMobConfig::parse(&text),
            Err(_) => None,
        };
        if mob_config.is_none() {
            tracing::warn!(
                "config/mobextraspawns.json missing. Devastation area spawns will not work."
            );
        }
        Self {
            mob_config,
            erel: Mutex::new(None),
            saved_erel: Mutex::new(None),
            rng: Mutex::new(crate::ai::Rng::new(config.seed as u64 ^ 0x6465_7661)),
        }
    }

    /// `Event_GameWorldSave` -> `saveErel`: the live erel, or the one stored
    /// when it was last unloaded.
    pub fn saved_erel(&self, state: &ServerState) -> Option<SavedMob> {
        let live = *self.erel.lock().expect("erel lock");
        if let Some(saved) = live.and_then(|id| state.mobs.snapshot_one(id)) {
            *self.saved_erel.lock().expect("saved erel lock") = Some(saved);
        }
        self.saved_erel.lock().expect("saved erel lock").clone()
    }

    pub fn restore_saved_erel(&self, saved: Option<SavedMob>) {
        *self.saved_erel.lock().expect("saved erel lock") = saved;
    }

    /// `OnGameTickServer`, every second.
    pub fn tick(&self, state: &Arc<ServerState>) {
        if !state.world.devastation_effects() {
            return;
        }
        let Some((cx, cy, cz)) = state.world.deva_location(0) else {
            return;
        };
        let effect_radius = state.world.deva_story().map_or(0, |(_, radius)| radius);
        let players: Vec<_> = state
            .world
            .players()
            .into_iter()
            .filter(|player| player.is_ready())
            .collect();
        let mut tower_min_distance_xz = f64::MAX;
        for player in &players {
            let pos = player.position();
            let (dx, dy, dz) = (pos.x - cx, pos.y - cy, pos.z - cz);
            let distance = (dx * dx + dy * dy + dz * dz).sqrt();
            tower_min_distance_xz = tower_min_distance_xz.min((dx * dx + dz * dz).sqrt());
            let has_effect = player.has_extra_stat_mod("gliderLiftMax", "deva");
            if distance < f64::from(effect_radius) {
                if !has_effect {
                    player.set_extra_stat_mod("gliderSpeedMax", "deva", -0.185);
                    player.set_extra_stat_mod("gliderLiftMax", "deva", -1.01);
                    crate::survival::refresh_wearable_stats(state, player);
                }
                let roll = self.rng.lock().expect("deva rng lock").next_double();
                if roll < 0.1 && distance > 25.0 {
                    self.try_spawn_mobs_for_player(state, pos, players.len());
                }
            } else if has_effect {
                player.remove_extra_stat_mod("gliderSpeedMax", "deva");
                player.remove_extra_stat_mod("gliderLiftMax", "deva");
                crate::survival::refresh_wearable_stats(state, player);
            }
        }
        let mut erel = self.erel.lock().expect("erel lock");
        if erel.is_none() {
            // The erel also rides along in the regular entity snapshot, so a
            // restart can bring it back before this system loads it.
            *erel = state.mobs.first_of_class("EntityErel");
        }
        if tower_min_distance_xz < EFFECT_DIST {
            if erel.is_none_or(|id| state.mobs.position(id).is_none()) {
                *erel = self.load_erel(state, (cx, cz));
            }
        } else if let Some(id) = erel.take() {
            if let Some(saved) = state.mobs.snapshot_one(id) {
                *self.saved_erel.lock().expect("saved erel lock") = Some(saved);
            }
            if state.mobs.remove(id).is_some() {
                state
                    .world
                    .broadcast(&packets::entity_despawn(vec![id], DESPAWN_OUT_OF_RANGE), None);
            }
        }
    }

    /// `loadErel`: the stored erel, or a fresh `erel-corrupted` above the
    /// devastation centre at sea level + 90. `AfterInitialized` then syncs
    /// its annoyed state.
    fn load_erel(&self, state: &ServerState, (cx, cz): (f64, f64)) -> Option<i64> {
        let mut id = state.mobs.first_of_class("EntityErel");
        if id.is_none() {
            let saved = self.saved_erel.lock().expect("saved erel lock").clone();
            if let Some(saved) = saved {
                state.mobs.restore(&[saved]);
                id = state.mobs.first_of_class("EntityErel");
            }
        }
        if id.is_none() {
            id = state
                .mobs
                .spawn(
                    "erel-corrupted",
                    Position {
                        x: cx,
                        y: f64::from(state.config.sea_level + 90),
                        z: cz,
                        yaw: 0.0,
                        pitch: 0.0,
                    },
                )
                .map(|spawn| spawn.entity_id);
        }
        if let Some(id) = id {
            set_erel_annoyed(&state.world, state.mobs.erel_annoyed(id).unwrap_or(false));
        }
        id
    }

    /// `trySpawnMobsForPlayer`: count each group's creatures within 45
    /// blocks, shuffle the groups and queue the ones under their scaled cap.
    fn try_spawn_mobs_for_player(&self, state: &ServerState, pos: Position, online: usize) {
        let Some(config) = self.mob_config.as_ref() else {
            return;
        };
        let nearby = state.mobs.nearby_codes(pos, 30.0 + 15.0);
        let mut order: Vec<usize> = (0..config.groups.len()).collect();
        {
            // `ArrayExtensions.Shuffle(Random)`.
            let mut rng = self.rng.lock().expect("deva rng lock");
            let mut n = order.len();
            while n > 1 {
                let k = rng.next_int(n as i32) as usize;
                n -= 1;
                order.swap(n, k);
            }
        }
        let spawn_cap_mul = 1.0
            + ((online as f32 - 1.0) * state.config.spawn_cap_player_scaling).max(0.0);
        let groups: Vec<Vec<String>> = order
            .into_iter()
            .filter_map(|index| {
                let (_, quantity, codes) = &config.groups[index];
                let now_count = nearby.iter().filter(|code| codes.contains(code)).count();
                ((now_count as f32) < spawn_cap_mul * quantity).then(|| codes.clone())
            })
            .collect();
        if groups.is_empty() {
            return;
        }
        state.mobs.queue_devastation_spawn(DevastationSpawn {
            player: (pos.x, pos.y, pos.z),
            groups,
        });
    }
}

fn send(state: &ServerState, player: &PlayerHandle, packet: &vs_proto::Server) {
    let frame: std::sync::Arc<[u8]> = packets::frame(packet, state.config.compress_packets()).into();
    player.outbound.push(crate::outbound::Outbound::Frame(frame));
}

/// `GenDevastationLayer.Event_PlayerJoin`: only registered with
/// `loreContent`, and only sent when the world has a devastation area.
///
/// `ModSystemDevastationEffects.Event_PlayerJoin` follows with the current
/// `ErelAnnoyed`.
pub fn on_player_join(state: &ServerState, player: &PlayerHandle) {
    if !crate::timeswitch::world_config_bool(state, "loreContent", true) {
        return;
    }
    if let Some((center, radius)) = state.world.deva_story() {
        let packet = packets::custom_packet(
            CHANNEL_ID,
            MSG_DEVA_LOCATION,
            encode_deva_location(center, radius),
        );
        send(state, player, &packet);
    }
    let packet = packets::custom_packet(
        CHANNEL_ID,
        MSG_EREL_ANNOYED,
        encode_erel_annoyed(state.world.erel_annoyed()),
    );
    send(state, player, &packet);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deva_location_encodes_nested_block_pos() {
        assert_eq!(
            encode_deva_location((512_300, 110, 511_900), 700),
            vec![
                0x0a, 0x0a, 0x08, 0xac, 0xa2, 0x1f, 0x10, 0x6e, 0x18, 0x9c, 0x9f, 0x1f, 0x10,
                0xbc, 0x05,
            ]
        );
        assert_eq!(encode_deva_location((0, 0, 0), 0), vec![0x0a, 0x00]);
    }

    #[test]
    fn erel_annoyed_omits_false() {
        assert_eq!(encode_erel_annoyed(true), vec![0x08, 0x01]);
        assert!(encode_erel_annoyed(false).is_empty());
    }

    #[test]
    fn vanilla_mob_config_parses() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../extracted/assets/survival/config/mobextraspawns.json"
        ))
        .expect("mobextraspawns.json");
        let config = DevaAreaMobConfig::parse(&text).expect("devastationAreaSpawns");
        let mut groups: Vec<_> = config
            .groups
            .iter()
            .map(|(group, quantity, codes)| (group.as_str(), *quantity, codes.len()))
            .collect();
        groups.sort_by(|a, b| a.0.cmp(b.0));
        assert_eq!(
            groups,
            vec![("bowtorn", 2.0, 2), ("drifter", 1.0, 2), ("shiver", 2.0, 2)]
        );
        assert!(config.groups.iter().any(|(_, _, codes)| codes
            .contains(&"drifter-corrupt".to_string())));
    }
}
