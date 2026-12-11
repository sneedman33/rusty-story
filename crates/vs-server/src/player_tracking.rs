//! Vanilla `SystemRemotePlayerTracking`: the world map's player markers.
//!
//! Since 1.22 the client's `PlayerMapLayer` draws every player, the local one
//! included, only from `PacketPlayerPosition` messages on the
//! `remoteplayertracker` channel. The server walks a round-robin queue of
//! online players every 100 ms and sends one of them per tick: always to that
//! player, and to the others depending on `mapHideOtherPlayers`,
//! `mapPlayerRenderDistance` and `mapShowGroupPlayers`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::outbound::Outbound;
use crate::packets;
use crate::session::ServerState;
use crate::world::PlayerHandle;

/// Channel id of `remoteplayertracker` in the vanilla 1.22.7 NetworkChannels.
pub const REMOTE_PLAYER_TRACKER_CHANNEL: i32 = 2;
/// `PacketPlayerPosition` is the channel's only (first) message type.
const PLAYER_POSITION_MESSAGE: i32 = 0;
/// `RegisterGameTickListener(OnTick, 100)`.
pub const TICK_MS: u64 = 100;
/// `EnumGameMode.Spectator`.
const SPECTATOR: i32 = 3;

/// Server half of `SystemRemotePlayerTracking`.
#[derive(Default)]
pub struct PlayerTracker {
    /// `playerQueue`, by player UID, in join order.
    queue: Mutex<VecDeque<String>>,
}

impl PlayerTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// One `OnTick`: pick up joins and leaves, then send the player at the
    /// head of the queue and move it to the back.
    pub fn tick(&self, state: &ServerState) {
        if !state.config.allow_map {
            return;
        }
        let players = state.world.players();
        let departed = {
            let mut queue = self.queue.lock().expect("player tracker queue");
            // `ServerEvent_PlayerJoin` enqueues the player.
            for player in &players {
                if !queue.iter().any(|uid| *uid == player.uid) {
                    queue.push_back(player.uid.clone());
                }
            }
            // `ServerEvent_PlayerDisconnect` removes it.
            let mut departed = Vec::new();
            queue.retain(|uid| {
                let online = players.iter().any(|player| player.uid == *uid);
                if !online {
                    departed.push(uid.clone());
                }
                online
            });
            departed
        };
        for uid in departed {
            // Broadcast to everyone still online.
            let frame = position_frame(state, &PlayerPosition::despawn(&uid));
            for player in &players {
                player.outbound.push(Outbound::Frame(Arc::clone(&frame)));
            }
        }
        let next = {
            let mut queue = self.queue.lock().expect("player tracker queue");
            let next = queue.pop_front();
            if let Some(uid) = &next {
                queue.push_back(uid.clone());
            }
            next
        };
        let Some(uid) = next else {
            return;
        };
        // `player.Entity != null && ConnectionState == Playing`.
        let Some(player) = players.iter().find(|player| player.uid == uid) else {
            return;
        };
        if player.is_ready() {
            send_player_packet(state, player, &players);
        }
    }
}

/// `sendPlayerPacket`.
fn send_player_packet(state: &ServerState, player: &PlayerHandle, players: &[Arc<PlayerHandle>]) {
    let position = player.position();
    let packet = PlayerPosition {
        player_uid: player.uid.clone(),
        pos_x: position.x,
        pos_z: position.z,
        yaw: f64::from(position.yaw),
        despawn: false,
    };
    let frame = position_frame(state, &packet);
    let despawn = position_frame(state, &PlayerPosition::despawn(&player.uid));
    player.outbound.push(Outbound::Frame(Arc::clone(&frame)));
    let others = players.iter().filter(|other| other.uid != player.uid);
    if state.config.map_hide_other_players || player.game_mode() == SPECTATOR {
        for other in others {
            other.outbound.push(Outbound::Frame(Arc::clone(&despawn)));
        }
        return;
    }
    let render_distance = state.config.map_player_render_distance;
    if render_distance < 0.0 {
        for other in others {
            other.outbound.push(Outbound::Frame(Arc::clone(&frame)));
        }
        return;
    }
    let our_groups: Vec<i32> = state
        .groups
        .groups_for(&player.uid)
        .into_iter()
        .map(|group| group.uid)
        .collect();
    let check_groups = state.config.map_show_group_players && !our_groups.is_empty();
    for other in others {
        let near = {
            let theirs = other.position();
            let (dx, dz) = (theirs.x - position.x, theirs.z - position.z);
            (dx * dx + dz * dz).sqrt() <= render_distance
        };
        let shares_group = check_groups
            && state
                .groups
                .groups_for(&other.uid)
                .iter()
                .any(|group| our_groups.contains(&group.uid));
        let frame = if near || shares_group {
            &frame
        } else {
            &despawn
        };
        other.outbound.push(Outbound::Frame(Arc::clone(frame)));
    }
}

fn position_frame(state: &ServerState, packet: &PlayerPosition) -> Arc<[u8]> {
    packets::frame(
        &packets::custom_packet(
            REMOTE_PLAYER_TRACKER_CHANNEL,
            PLAYER_POSITION_MESSAGE,
            packet.encode(),
        ),
        state.config.compress_packets(),
    )
    .into()
}

/// `PacketPlayerPosition` (protobuf-net, default values omitted).
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerPosition {
    pub player_uid: String,
    pub pos_x: f64,
    pub pos_z: f64,
    pub yaw: f64,
    pub despawn: bool,
}

impl PlayerPosition {
    fn despawn(uid: &str) -> Self {
        Self {
            player_uid: uid.to_string(),
            pos_x: 0.0,
            pos_z: 0.0,
            yaw: 0.0,
            despawn: true,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(48);
        if !self.player_uid.is_empty() {
            out.push(0x0a);
            write_varint(&mut out, self.player_uid.len() as u64);
            out.extend_from_slice(self.player_uid.as_bytes());
        }
        for (tag, value) in [(0x11u8, self.pos_x), (0x19, self.pos_z), (0x21, self.yaw)] {
            if value != 0.0 {
                out.push(tag);
                out.extend_from_slice(&value.to_le_bytes());
            }
        }
        if self.despawn {
            out.extend_from_slice(&[0x28, 0x01]);
        }
        out
    }
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_like_protobuf_net() {
        let packet = PlayerPosition {
            player_uid: "ab".to_string(),
            pos_x: 1.5,
            pos_z: -2.0,
            yaw: 0.0,
            despawn: false,
        };
        let mut expected = vec![0x0a, 0x02, b'a', b'b', 0x11];
        expected.extend_from_slice(&1.5f64.to_le_bytes());
        expected.push(0x19);
        expected.extend_from_slice(&(-2.0f64).to_le_bytes());
        assert_eq!(packet.encode(), expected);
        assert_eq!(
            PlayerPosition::despawn("ab").encode(),
            vec![0x0a, 0x02, b'a', b'b', 0x28, 0x01]
        );
    }
}
