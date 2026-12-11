//! Entity-position transport selection and batching.
//!
//! Positions are produced by the visibility ticker (players), the mob loop,
//! the ground-item loop and the projectile loop. The official server sends
//! these over UDP by default and falls back to `Server{Id=79, UdpPacket}` on
//! TCP only when the client requests TCP or the UDP channel times out.
//!
//! `PositionQueue` is the small hand-off between simulation loops and the
//! 30 Hz visibility ticker. It keeps only the newest payload per entity, so a
//! slow tick can never grow an unbounded backlog. `PositionTransport` performs
//! the per-observer UDP/TCP choice and the vanilla eight-position datagram
//! split.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::outbound::Outbound;
use crate::packets;
use crate::udp::UdpServer;
use crate::world::{PlayerHandle, Position, World};
use vs_proto as proto;

/// Vanilla `MagicNum.DefaultEntityTrackingRange * ServerChunkSize`.
pub const TRACKING_RANGE: f64 = 128.0;
/// Vanilla `MagicNum.TrackedEntitiesPerClient`.
pub const MAX_TRACKED_ENTITIES: usize = 3000;
/// The official server puts at most eight positions in one UDP datagram.
pub const MAX_POSITIONS_PER_DATAGRAM: usize = 8;

/// Which manager owns a non-player entity. Used by the visibility workers to
/// fetch the cached spawn/animation data only when a client starts tracking it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum EntityKind {
    Item,
    Mob,
    Generic,
    Projectile,
}

#[derive(Clone, Debug)]
pub struct EntitySnapshot {
    pub entity_id: i64,
    pub position: Position,
    /// Vanilla `Entity.SimulationRange`; effectively the tracking radius.
    pub range: f64,
    pub kind: EntityKind,
    /// True when the manager already broadcast a complete spawn frame (with
    /// the initial physics position) at creation. Tracking must not send a
    /// second spawn frame, or the client resets its interpolation.
    pub spawn_already_broadcast: bool,
}

#[derive(Clone, Debug)]
pub struct QueuedAttribute {
    pub full: Option<proto::EntityAttributes>,
    pub partial: Option<proto::EntityAttributeUpdate>,
    pub queued: Instant,
}

#[derive(Clone, Debug)]
pub struct QueuedAnimation {
    /// Serialized `AnimationPacket` payload inside the `EntityAnims` channel.
    pub payload: Arc<[u8]>,
    pub queued: Instant,
}

#[derive(Clone, Debug)]
pub struct QueuedPosition {
    pub entity_id: i64,
    pub position: Position,
    /// Tracking radius for this entity type, in blocks.
    pub range: f64,
    /// Pre-encoded `EntityPosition` payload, without the `UdpPacket` wrapper.
    pub payload: Arc<[u8]>,
    /// When this entry replaced the previous one. Vanilla `ServerUdpQueue`
    /// discards packets older than 750 ms so a stalled worker cannot deliver
    /// obsolete positions.
    pub queued: Instant,
}

/// Vanilla `ServerUdpQueue.PacketTTL`.
pub const POSITION_TTL: Duration = Duration::from_millis(750);

#[derive(Default)]
pub struct PositionQueue {
    players: Mutex<HashMap<i64, QueuedPosition>>,
    entities: Mutex<HashMap<i64, QueuedPosition>>,
    attributes: Mutex<HashMap<i64, QueuedAttribute>>,
    animations: Mutex<HashMap<i64, QueuedAnimation>>,
    /// `EntityDebugMode` debug-attribute trees (`Packet_EntityAttributes`).
    debug_attributes: Mutex<HashMap<i64, Vec<u8>>>,
}

impl PositionQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue a player position received from the client. The visibility
    /// ticker sends it as `UdpPacket{Id=5}` to every observer that has the
    /// player in its visible set.
    pub fn push_player(&self, entity_id: i64, position: Position, payload: Arc<[u8]>) {
        let mut players = self.players.lock().expect("player position queue lock");
        players.insert(
            entity_id,
            QueuedPosition {
                entity_id,
                position,
                range: TRACKING_RANGE,
                payload,
                queued: Instant::now(),
            },
        );
    }

    /// Queue a moving non-player entity. These are batched into
    /// `UdpPacket{Id=4, BulkPositions}` datagrams.
    pub fn push_entity(&self, entity_id: i64, position: Position, range: f64, payload: Arc<[u8]>) {
        let mut entities = self.entities.lock().expect("entity position queue lock");
        entities.insert(
            entity_id,
            QueuedPosition {
                entity_id,
                position,
                range,
                payload,
                queued: Instant::now(),
            },
        );
    }

    /// Queue a full watched-attributes update for a tracked non-player entity.
    /// The visibility worker batches these into `BulkEntityAttributes`.
    pub fn push_attribute_full(&self, entity_id: i64, data: Vec<u8>) {
        self.attributes
            .lock()
            .expect("attribute queue lock")
            .insert(
                entity_id,
                QueuedAttribute {
                    full: Some(proto::EntityAttributes {
                        entity_id: Some(entity_id),
                        data: Some(data),
                    }),
                    partial: None,
                    queued: Instant::now(),
                },
            );
    }

    /// Queue a serialized `AnimationPacket` for one tracked entity.
    pub fn push_animation(&self, entity_id: i64, payload: Vec<u8>) {
        self.animations
            .lock()
            .expect("animation queue lock")
            .insert(
                entity_id,
                QueuedAnimation {
                    payload: payload.into(),
                    queued: Instant::now(),
                },
            );
    }

    /// Queue an entity's serialized `DebugAttributes` tree.
    pub fn push_debug_attributes(&self, entity_id: i64, data: Vec<u8>) {
        self.debug_attributes
            .lock()
            .expect("debug attribute queue lock")
            .insert(entity_id, data);
    }

    pub fn take_debug_attributes(&self) -> HashMap<i64, Vec<u8>> {
        std::mem::take(
            &mut *self
                .debug_attributes
                .lock()
                .expect("debug attribute queue lock"),
        )
    }

    pub fn take_attributes(&self) -> HashMap<i64, QueuedAttribute> {
        std::mem::take(&mut *self.attributes.lock().expect("attribute queue lock"))
    }

    pub fn take_animations(&self) -> HashMap<i64, QueuedAnimation> {
        std::mem::take(&mut *self.animations.lock().expect("animation queue lock"))
    }

    pub fn take_players(&self) -> HashMap<i64, QueuedPosition> {
        std::mem::take(&mut *self.players.lock().expect("player position queue lock"))
    }

    pub fn take_entities(&self) -> HashMap<i64, QueuedPosition> {
        std::mem::take(&mut *self.entities.lock().expect("entity position queue lock"))
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.players
            .lock()
            .expect("player position queue lock")
            .is_empty()
            && self
                .entities
                .lock()
                .expect("entity position queue lock")
                .is_empty()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Udp,
    Tcp,
    Drop,
}

pub struct PositionTransport {
    world: Arc<World>,
    udp: Option<Arc<UdpServer>>,
    compress: bool,
}

impl PositionTransport {
    pub fn new(world: Arc<World>, udp: Option<Arc<UdpServer>>, compress: bool) -> Self {
        Self {
            world,
            udp,
            compress,
        }
    }

    /// Send one pre-serialized `UdpPacket{Id=5}` to one observer. The packet
    /// is built once per player update by the visibility ticker and shared by
    /// every observer.
    pub fn send_player_packet(&self, observer: &PlayerHandle, raw: &[u8]) -> bool {
        match self.mode(observer.client_id) {
            Mode::Udp => self.send_udp(observer.client_id, raw),
            Mode::Tcp => observer.outbound.push(Outbound::Frame(
                packets::udp_tcp_frame(raw, self.compress).into(),
            )),
            Mode::Drop => false,
        }
    }

    /// Send a batch of non-player positions to one observer. UDP is split into
    /// the vanilla eight-entry datagrams; TCP fallback keeps the entire batch
    /// in one `Server{Id=79}` packet.
    pub fn send_bulk<T: AsRef<[u8]>>(&self, observer: &PlayerHandle, entries: &[T]) -> bool {
        if entries.is_empty() {
            return false;
        }
        match self.mode(observer.client_id) {
            Mode::Udp => {
                let udp = self.udp.as_ref().expect("UDP mode has a server");
                let mut sent = false;
                for chunk in entries.chunks(MAX_POSITIONS_PER_DATAGRAM) {
                    let raw = packets::udp_bulk_payload(chunk);
                    sent |= udp.send_raw(observer.client_id, &raw);
                }
                sent
            }
            Mode::Tcp => {
                // Vanilla wraps the same `UdpPacket{Id=4, BulkPositions}` in
                // `Server{Id=79}` on TCP and does not split the batch at eight
                // entries; that split applies only to UDP datagrams.
                observer.outbound.push(Outbound::Frame(
                    packets::bulk_position_frame(entries, self.compress).into(),
                ));
                true
            }
            Mode::Drop => false,
        }
    }

    /// Send one observer's per-tick positions: each other player's entry as
    /// its own `UdpPacket{Id=5}` and the non-player entries as bulk batches.
    /// Same packets as `send_single_to` per player followed by `send_bulk`,
    /// but the transport is resolved once and UDP datagrams are batched.
    pub fn send_observer_positions(
        &self,
        observer: &PlayerHandle,
        singles: &[&[u8]],
        bulk: &[&[u8]],
    ) {
        if singles.is_empty() && bulk.is_empty() {
            return;
        }
        match self.mode(observer.client_id) {
            Mode::Udp => {
                let udp = self.udp.as_ref().expect("UDP mode has a server");
                let mut datagrams: Vec<Vec<u8>> = Vec::with_capacity(
                    singles.len() + bulk.len().div_ceil(MAX_POSITIONS_PER_DATAGRAM),
                );
                datagrams.extend(
                    singles
                        .iter()
                        .map(|entry| packets::udp_single_payload(entry)),
                );
                datagrams.extend(
                    bulk.chunks(MAX_POSITIONS_PER_DATAGRAM)
                        .map(packets::udp_bulk_payload),
                );
                udp.send_raw_batch(observer.client_id, &datagrams);
            }
            Mode::Tcp => {
                for entry in singles {
                    let raw = packets::udp_single_payload(entry);
                    observer.outbound.push(Outbound::Frame(
                        packets::udp_tcp_frame(&raw, self.compress).into(),
                    ));
                }
                if !bulk.is_empty() {
                    observer.outbound.push(Outbound::Frame(
                        packets::bulk_position_frame(bulk, self.compress).into(),
                    ));
                }
            }
            Mode::Drop => {}
        }
    }

    /// Send a single packet to a specific player. Used for server-side
    /// position corrections; the caller already built the `EntityPosition`.
    pub fn send_single_to(&self, client_id: i32, entry: &[u8]) -> bool {
        let Some(player) = self.world.player(client_id) else {
            return false;
        };
        let raw = packets::udp_single_payload(entry);
        self.send_player_packet(&player, &raw)
    }

    fn send_udp(&self, client_id: i32, raw: &[u8]) -> bool {
        self.udp
            .as_ref()
            .expect("UDP mode has a server")
            .send_raw(client_id, raw)
    }

    fn mode(&self, client_id: i32) -> Mode {
        let Some(udp) = &self.udp else {
            // UDP is disabled in the server config: this is the same effective
            // state as a client that requested TCP fallback.
            return Mode::Tcp;
        };
        let Some(player) = self.world.player(client_id) else {
            return Mode::Drop;
        };
        if player.position_fallback_requested() {
            return Mode::Tcp;
        }
        if udp.is_connected(client_id) {
            Mode::Udp
        } else {
            // The official server drops position traffic until the UDP
            // handshake completes; the 10 s fallback timer switches the client
            // and server to TCP if it never does.
            Mode::Drop
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn position(x: f64) -> Position {
        Position {
            x,
            y: 64.0,
            z: 0.0,
            yaw: 0.0,
            pitch: 0.0,
        }
    }

    #[tokio::test]
    async fn tcp_fallback_keeps_positions_in_one_bulk_packet() {
        use crate::world::PlayerInventory;
        use prost::Message;
        use vs_proto as proto;

        let dir = std::env::temp_dir().join(format!("vs-tcp-bulk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let world = Arc::new(World::load(&dir, false));
        let outbound = Arc::new(crate::outbound::OutboundQueue::new(64 * 1024));
        let observer = PlayerHandle::new(
            1,
            11,
            "p1".to_string(),
            "uid-1".to_string(),
            Arc::clone(&outbound),
            Vec::new().into(),
            Vec::new().into(),
            None,
            position(0.0),
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        );
        let transport = PositionTransport::new(Arc::clone(&world), None, false);
        let first = packets::position_entry_payload(
            21,
            100,
            200,
            300,
            0,
            0,
            1,
            0,
            &packets::PositionExtra::default(),
        );
        let second = packets::position_entry_payload(
            22,
            400,
            500,
            600,
            0,
            0,
            1,
            0,
            &packets::PositionExtra::default(),
        );
        assert!(transport.send_bulk::<Arc<[u8]>>(&observer, &[first.into(), second.into()]));

        let batch = outbound.next_batch(usize::MAX, usize::MAX).await.unwrap();
        let mut decoded = None;
        for item in batch {
            let Outbound::Frame(frame) = item else {
                continue;
            };
            let server = proto::Server::decode(&frame[4..]).unwrap();
            if server.id == Some(proto::server_id::UDP_PACKET) {
                decoded = server.udp_packet;
            }
        }
        let udp = decoded.expect("TCP fallback must contain a UdpPacket");
        assert_eq!(udp.id, Some(4));
        let bulk = udp.bulk_positions.expect("bulk positions");
        assert_eq!(bulk.entity_positions.len(), 2);
        assert_eq!(bulk.entity_positions[0].entity_id, Some(21));
        assert_eq!(bulk.entity_positions[1].entity_id, Some(22));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn newest_player_position_wins() {
        let queue = PositionQueue::new();
        queue.push_player(11, position(1.0), Arc::from(vec![1u8]));
        queue.push_player(11, position(2.0), Arc::from(vec![2u8]));
        let drained = queue.take_players();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[&11].position.x, 2.0);
        assert_eq!(&*drained[&11].payload, &[2u8]);
    }

    #[test]
    fn entity_and_player_queues_are_independent() {
        let queue = PositionQueue::new();
        queue.push_player(11, position(1.0), Arc::from(vec![1u8]));
        queue.push_entity(12, position(2.0), 128.0, Arc::from(vec![2u8]));
        assert_eq!(queue.take_players().len(), 1);
        assert_eq!(queue.take_entities().len(), 1);
        assert!(queue.is_empty());
    }
}
