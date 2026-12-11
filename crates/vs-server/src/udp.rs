//! UDP movement transport.
//!
//! The official client sends its login token over the TCP login channel and
//! then repeatedly sends `UdpPacket{Id=1, ConnectionPacket{LoginToken}}` over
//! UDP. Once the server binds that token to the datagram endpoint it answers
//! with `Server{Id=81}` on TCP (the signal the client waits for) and a
//! `UdpPacket{Id=1}` connection confirmation. Position input then arrives as
//! `UdpPacket{Id=2}` datagrams.
//!
//! Output follows the official split: a player position is one
//! `UdpPacket{Id=5}` datagram, non-player entities are batched into
//! `UdpPacket{Id=4, BulkPositions}` datagrams of at most eight entries, and a
//! client that asks for TCP fallback receives the same payloads wrapped in
//! `Server{Id=79}`. The idle timeout is configurable with
//! `--udp-timeout`/`VS_UDP_TIMEOUT`; position traffic refreshes it as well as
//! the Id=7 keepalive, and the timer starts only after the client finishes
//! joining.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use prost::Message;
use tokio::net::UdpSocket;
use tracing::{debug, info, warn};
use vs_proto as proto;

use crate::collision;
use crate::config::Config;
use crate::metrics::Metrics;
use crate::outbound::Outbound;
use crate::packets;
use crate::positions::PositionQueue;
use crate::world::{Position, World};

const POSITION_SCALE: f64 = 16_384.0;
const ROTATION_SCALE: f32 = 1024.0;
const MAX_PACKET_SIZE: usize = 5_000;

/// Decode the protobuf-net `MountAnimationPacket` carried by
/// `UdpPacket{Id=3}.ChannelPacket`. `ImplicitFields.AllFields` orders the two
/// members alphabetically: animPacket (1), gaitCode (2).
fn parse_mount_animation(data: &[u8]) -> Option<(Option<Vec<u8>>, Option<String>)> {
    let mut animation = None;
    let mut gait = None;
    let mut offset = 0usize;
    while offset < data.len() {
        let key = read_varint(data, &mut offset)?;
        if key == 0 {
            break;
        }
        let field = key >> 3;
        let wire = key & 7;
        match (field, wire) {
            (1, 2) => {
                let len = read_varint(data, &mut offset)? as usize;
                let end = offset.checked_add(len)?;
                animation = Some(data.get(offset..end)?.to_vec());
                offset = end;
            }
            (2, 2) => {
                let len = read_varint(data, &mut offset)? as usize;
                let end = offset.checked_add(len)?;
                gait = data
                    .get(offset..end)
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .map(str::to_string);
                offset = end;
            }
            (_, 0) => {
                let _ = read_varint(data, &mut offset)?;
            }
            (_, 1) => offset = offset.checked_add(8)?,
            (_, 5) => offset = offset.checked_add(4)?,
            _ => return None,
        }
    }
    Some((animation, gait))
}

fn read_varint(data: &[u8], offset: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0u32;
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

fn position_from_packet(packet: &proto::EntityPosition) -> Position {
    Position {
        x: packet.x.unwrap_or(0) as f64 / POSITION_SCALE,
        y: packet.y.unwrap_or(0) as f64 / POSITION_SCALE,
        z: packet.z.unwrap_or(0) as f64 / POSITION_SCALE,
        yaw: packet.yaw.unwrap_or(0) as f32 / ROTATION_SCALE,
        pitch: packet.pitch.unwrap_or(0) as f32 / ROTATION_SCALE,
    }
}

/// A server-side custom UDP channel, matching vanilla `UdpNetworkChannel`.
///
/// The official 1.22.7 client has no built-in UDP channels, but mods (and
/// future server systems) can register one. `UdpPacket{Id=6}` carries the
/// `CustomPacket` wrapper in both directions.
pub struct UdpChannel {
    id: i32,
    name: String,
    handlers: RwLock<HashMap<i32, Arc<dyn Fn(i32, &proto::CustomPacket) + Send + Sync>>>,
}

#[allow(dead_code)]
impl UdpChannel {
    pub fn id(&self) -> i32 {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Register the handler for one message id, mirroring
    /// `INetworkChannel.RegisterMessageType<T>().SetMessageHandler<T>()`.
    pub fn register_handler<F>(&self, message_id: i32, handler: F)
    where
        F: Fn(i32, &proto::CustomPacket) + Send + Sync + 'static,
    {
        self.handlers
            .write()
            .expect("udp channel handler lock")
            .insert(message_id, Arc::new(handler));
    }

    fn dispatch(&self, client_id: i32, packet: &proto::CustomPacket) {
        let message_id = packet.message_id.unwrap_or(0);
        let handler = self
            .handlers
            .read()
            .expect("udp channel handler lock")
            .get(&message_id)
            .cloned();
        if let Some(handler) = handler {
            handler(client_id, packet);
        }
    }
}

#[derive(Default)]
struct Endpoint {
    last_seen: Option<Instant>,
    /// Updated by `UdpPacket{Id=7}` and by position traffic. The official
    /// client only starts its keepalive task after joining, and a slow client
    /// can spend a long time downloading assets/chunks. Position traffic is
    /// also proof that the UDP channel is alive.
    last_keepalive: Option<Instant>,
    /// The idle threshold starts only once the player has finished joining;
    /// otherwise a slow world load would force TCP before the client ever
    /// sends a position update.
    ready_seen: bool,
}

pub struct UdpServer {
    socket: Arc<UdpSocket>,
    world: Arc<World>,
    metrics: Arc<Metrics>,
    assets: Option<Arc<vs_assets::AssetRegistry>>,
    config: Config,
    /// Full server state, attached after construction. Used to advance chunk
    /// streaming when movement arrives over UDP instead of TCP.
    state: RwLock<Option<Arc<crate::session::ServerState>>>,
    /// Login token -> TCP client id. Registered on `LoginTokenQuery`.
    tokens: RwLock<HashMap<String, i32>>,
    /// Datagram endpoint -> TCP client id.
    endpoints: RwLock<HashMap<SocketAddr, i32>>,
    /// TCP client id -> datagram endpoint and last activity.
    clients: RwLock<HashMap<i32, (SocketAddr, Endpoint)>>,
    /// Filled after `ServerState` is built; input positions are handed to the
    /// visibility ticker through this queue.
    position_queue: RwLock<Option<Arc<PositionQueue>>>,
    /// Registered custom UDP channels by channel id.
    channels: RwLock<HashMap<i32, Arc<UdpChannel>>>,
    next_channel_id: AtomicI32,
}

impl UdpServer {
    pub async fn start(
        bind: &str,
        port: u16,
        world: Arc<World>,
        metrics: Arc<Metrics>,
        assets: Option<Arc<vs_assets::AssetRegistry>>,
        config: Config,
    ) -> Result<Arc<Self>> {
        let address = crate::config::bind_address(bind, port);
        let socket = match UdpSocket::bind(&address).await {
            Ok(socket) => socket,
            Err(err) if bind == "0.0.0.0" => {
                let fallback = format!("0.0.0.0:{port}");
                tracing::warn!("dual-stack UDP bind on {address} failed: {err}; using {fallback}");
                UdpSocket::bind(&fallback)
                    .await
                    .map_err(|err| anyhow::anyhow!("could not bind UDP {fallback}: {err}"))?
            }
            Err(err) => {
                return Err(anyhow::anyhow!("could not bind UDP {address}: {err}"));
            }
        };
        // Large connection/movement bursts (1k load tests, server joins) can
        // overflow the default 208 KiB datagram queue before the single UDP
        // receive loop drains it. The kernel doubles these values.
        #[cfg(unix)]
        unsafe {
            use std::os::fd::AsRawFd;
            let fd = socket.as_raw_fd();
            for option in [libc::SO_RCVBUF, libc::SO_SNDBUF] {
                let size: libc::c_int = 8 * 1024 * 1024;
                let _ = libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    option,
                    &size as *const libc::c_int as *const libc::c_void,
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
        }
        socket.set_broadcast(false)?;
        let local = socket.local_addr()?;
        info!("UDP movement transport listening on {local}");
        let server = Arc::new(Self {
            socket: Arc::new(socket),
            world,
            metrics,
            assets,
            config,
            state: RwLock::new(None),
            tokens: RwLock::new(HashMap::new()),
            endpoints: RwLock::new(HashMap::new()),
            clients: RwLock::new(HashMap::new()),
            position_queue: RwLock::new(None),
            channels: RwLock::new(HashMap::new()),
            next_channel_id: AtomicI32::new(0),
        });
        let receiver = Arc::clone(&server);
        tokio::spawn(async move {
            receiver.run().await;
        });
        let expiry = Arc::clone(&server);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                expiry.expire_idle();
            }
        });
        Ok(server)
    }

    /// Attach the position queue once `ServerState` has created it.
    pub fn set_position_queue(&self, queue: Arc<PositionQueue>) {
        *self
            .position_queue
            .write()
            .expect("udp position queue lock") = Some(queue);
    }

    pub fn set_state(&self, state: Arc<crate::session::ServerState>) {
        *self.state.write().expect("udp server state lock") = Some(state);
    }

    /// Register a custom UDP channel. Channel ids start at 1, matching
    /// `NetworkAPI.RegisterUdpChannel` in the official server.
    #[allow(dead_code)]
    pub fn register_channel(&self, name: &str) -> Arc<UdpChannel> {
        let id = self.next_channel_id.fetch_add(1, Ordering::Relaxed) + 1;
        let channel = Arc::new(UdpChannel {
            id,
            name: name.to_string(),
            handlers: RwLock::new(HashMap::new()),
        });
        self.channels
            .write()
            .expect("udp channel lock")
            .insert(id, Arc::clone(&channel));
        channel
    }

    /// Registered channel ids and names for `NetworkChannels.ChannelUdp*`.
    pub fn channel_advertisement(&self) -> (Vec<i32>, Vec<String>) {
        let mut channels: Vec<(i32, String)> = self
            .channels
            .read()
            .expect("udp channel lock")
            .values()
            .map(|channel| (channel.id(), channel.name().to_string()))
            .collect();
        channels.sort_by_key(|(id, _)| *id);
        channels.into_iter().unzip()
    }

    /// Dispatch a `CustomPacket` that arrived either directly on UDP or through
    /// the `Packet_Client{Id=35}` TCP fallback.
    pub fn dispatch_channel_packet(&self, client_id: i32, packet: &proto::CustomPacket) {
        let channel_id = packet.channel_id.unwrap_or(0);
        let channel = self
            .channels
            .read()
            .expect("udp channel lock")
            .get(&channel_id)
            .cloned();
        if let Some(channel) = channel {
            channel.dispatch(client_id, packet);
        }
    }

    /// Send a custom UDP channel message to one client. If that client has
    /// requested TCP fallback, the same `UdpPacket{Id=6}` is wrapped in
    /// `Server{Id=79}` as `UdpNetworkChannel.SendPacket` does.
    #[allow(dead_code)]
    pub fn send_channel_packet(
        &self,
        client_id: i32,
        channel_id: i32,
        message_id: i32,
        data: Vec<u8>,
    ) -> bool {
        let packet = proto::UdpPacket {
            id: Some(6),
            channel_packet: Some(proto::CustomPacket {
                channel_id: Some(channel_id),
                message_id: Some(message_id),
                data: Some(data),
            }),
            ..Default::default()
        };
        let raw = packet.encode_to_vec();
        let fallback = self
            .world
            .player(client_id)
            .map(|player| player.position_fallback_requested())
            .unwrap_or(false);
        if fallback {
            if let Some(outbound) = self.world.connection_outbound(client_id) {
                let frame = packets::udp_tcp_frame(&raw, self.config.compress_packets());
                outbound.push(Outbound::Frame(frame.into()));
                return true;
            }
            return false;
        }
        self.send_raw(client_id, &raw)
    }

    /// Broadcast a custom UDP channel message to every client with a usable
    /// transport. TCP-fallback clients receive the wrapped packet.
    #[allow(dead_code)]
    pub fn broadcast_channel_packet(
        &self,
        channel_id: i32,
        message_id: i32,
        data: Vec<u8>,
        except_client_id: Option<i32>,
    ) {
        let player_ids: Vec<i32> = self
            .world
            .players()
            .iter()
            .map(|player| player.client_id)
            .filter(|id| Some(*id) != except_client_id)
            .collect();
        for client_id in player_ids {
            self.send_channel_packet(client_id, channel_id, message_id, data.clone());
        }
    }

    /// Send a raw `UdpPacket` datagram to a connected client. Returns false if
    /// the client has no endpoint or the socket cannot accept the datagram.
    pub fn send_raw(&self, client_id: i32, payload: &[u8]) -> bool {
        if payload.len() > MAX_PACKET_SIZE {
            return false;
        }
        let endpoint = self
            .clients
            .read()
            .expect("udp clients lock")
            .get(&client_id)
            .map(|(endpoint, _)| *endpoint);
        let Some(endpoint) = endpoint else {
            return false;
        };
        match self.socket.try_send_to(payload, endpoint) {
            Ok(written) => {
                self.metrics
                    .udp_bytes_written
                    .fetch_add(written as u64, Ordering::Relaxed);
                self.metrics
                    .udp_packets_written
                    .fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => false,
            Err(err) => {
                debug!("UDP send to {endpoint} failed: {err}");
                false
            }
        }
    }

    /// Send several raw `UdpPacket` datagrams to one client. The endpoint is
    /// looked up once and, on Linux, the datagrams leave in `sendmmsg` calls
    /// instead of one syscall each. Datagrams the socket cannot accept are
    /// dropped, as with `send_raw`. Returns how many were sent.
    pub fn send_raw_batch<T: AsRef<[u8]>>(&self, client_id: i32, payloads: &[T]) -> usize {
        let endpoint = self
            .clients
            .read()
            .expect("udp clients lock")
            .get(&client_id)
            .map(|(endpoint, _)| *endpoint);
        let Some(endpoint) = endpoint else {
            return 0;
        };
        let payloads: Vec<&[u8]> = payloads
            .iter()
            .map(AsRef::as_ref)
            .filter(|payload| payload.len() <= MAX_PACKET_SIZE)
            .collect();
        let (sent, bytes) = self.send_batch_to(endpoint, &payloads);
        if sent > 0 {
            self.metrics
                .udp_bytes_written
                .fetch_add(bytes as u64, Ordering::Relaxed);
            self.metrics
                .udp_packets_written
                .fetch_add(sent as u64, Ordering::Relaxed);
        }
        sent
    }

    #[cfg(target_os = "linux")]
    fn send_batch_to(&self, endpoint: SocketAddr, payloads: &[&[u8]]) -> (usize, usize) {
        use std::os::fd::AsRawFd;
        const BATCH: usize = 64;
        if payloads.len() == 1 {
            return match self.socket.try_send_to(payloads[0], endpoint) {
                Ok(written) => (1, written),
                Err(err) => {
                    if err.kind() != std::io::ErrorKind::WouldBlock {
                        debug!("UDP send to {endpoint} failed: {err}");
                    }
                    (0, 0)
                }
            };
        }
        let (addr, addr_len) = socket_addr_to_raw(endpoint);
        let fd = self.socket.as_raw_fd();
        let (mut sent, mut bytes) = (0usize, 0usize);
        let mut next = 0;
        while next < payloads.len() {
            let batch = &payloads[next..(next + BATCH).min(payloads.len())];
            let mut iovs: Vec<libc::iovec> = batch
                .iter()
                .map(|payload| libc::iovec {
                    iov_base: payload.as_ptr() as *mut libc::c_void,
                    iov_len: payload.len(),
                })
                .collect();
            let mut msgs: Vec<libc::mmsghdr> = iovs
                .iter_mut()
                .map(|iov| {
                    // SAFETY: an all-zero msghdr is a valid empty header.
                    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
                    hdr.msg_name = &addr as *const libc::sockaddr_storage as *mut libc::c_void;
                    hdr.msg_namelen = addr_len;
                    hdr.msg_iov = iov as *mut libc::iovec;
                    hdr.msg_iovlen = 1;
                    libc::mmsghdr {
                        msg_hdr: hdr,
                        msg_len: 0,
                    }
                })
                .collect();
            // SAFETY: every header points at `addr` and at an iovec over a
            // live payload slice; all of them outlive the call.
            let n = unsafe {
                libc::sendmmsg(
                    fd,
                    msgs.as_mut_ptr(),
                    msgs.len() as libc::c_uint,
                    libc::MSG_DONTWAIT,
                )
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::WouldBlock {
                    break;
                }
                // The first datagram failed: drop it and go on with the rest,
                // like a failed single send.
                debug!("UDP send to {endpoint} failed: {err}");
                next += 1;
                continue;
            }
            let n = n as usize;
            sent += n;
            bytes += msgs[..n]
                .iter()
                .map(|msg| msg.msg_len as usize)
                .sum::<usize>();
            next += n.max(1).min(batch.len());
            if n == 0 {
                break;
            }
        }
        (sent, bytes)
    }

    #[cfg(not(target_os = "linux"))]
    fn send_batch_to(&self, endpoint: SocketAddr, payloads: &[&[u8]]) -> (usize, usize) {
        let (mut sent, mut bytes) = (0usize, 0usize);
        for payload in payloads {
            match self.socket.try_send_to(payload, endpoint) {
                Ok(written) => {
                    sent += 1;
                    bytes += written;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) => debug!("UDP send to {endpoint} failed: {err}"),
            }
        }
        (sent, bytes)
    }

    pub fn register_token(&self, token: &str, client_id: i32) {
        self.tokens
            .write()
            .expect("udp token lock")
            .insert(token.to_string(), client_id);
    }

    pub fn remove_client(&self, client_id: i32) {
        let endpoint = self
            .clients
            .write()
            .expect("udp clients lock")
            .remove(&client_id)
            .map(|(endpoint, _)| endpoint);
        if let Some(endpoint) = endpoint {
            self.endpoints
                .write()
                .expect("udp endpoints lock")
                .remove(&endpoint);
        }
        self.tokens
            .write()
            .expect("udp token lock")
            .retain(|_, id| *id != client_id);
    }

    async fn run(self: Arc<Self>) {
        let mut buffer = vec![0u8; 65_536];
        loop {
            let (len, endpoint) = match self.socket.recv_from(&mut buffer).await {
                Ok(received) => received,
                Err(err) => {
                    warn!("UDP receive failed: {err}");
                    continue;
                }
            };
            if len > MAX_PACKET_SIZE {
                continue;
            }
            let Ok(packet) = Self::decode_udp_packet(&buffer[..len]) else {
                continue;
            };
            self.metrics
                .udp_bytes_read
                .fetch_add(len as u64, Ordering::Relaxed);
            self.metrics
                .udp_packets_read
                .fetch_add(1, Ordering::Relaxed);
            let packet_id = packet.id.unwrap_or(0);
            match packet_id {
                1 => self.handle_connect(&packet, endpoint).await,
                2 => self.handle_position(&packet, endpoint),
                3 => self.handle_mount_position(&packet, endpoint),
                6 => self.handle_custom_channel(&packet, endpoint),
                7 => {
                    debug!("UDP keepalive from {endpoint}");
                    self.handle_keepalive(endpoint);
                }
                _ => debug!("UDP packet id {packet_id} from {endpoint} ({len} bytes)"),
            }
        }
    }

    async fn handle_connect(&self, packet: &proto::UdpPacket, endpoint: SocketAddr) {
        let Some(token) = packet
            .connection_packet
            .as_ref()
            .and_then(|connection| connection.login_token.as_deref())
        else {
            return;
        };
        let Some(client_id) = self
            .tokens
            .read()
            .expect("udp token lock")
            .get(token)
            .copied()
        else {
            debug!("UDP connect with unknown token from {endpoint}");
            return;
        };
        if self
            .endpoints
            .read()
            .expect("udp endpoints lock")
            .contains_key(&endpoint)
        {
            if let Some((_, state)) = self
                .clients
                .write()
                .expect("udp clients lock")
                .get_mut(&client_id)
            {
                state.last_seen = Some(Instant::now());
            }
            return;
        }
        self.endpoints
            .write()
            .expect("udp endpoints lock")
            .insert(endpoint, client_id);
        self.clients.write().expect("udp clients lock").insert(
            client_id,
            (
                endpoint,
                Endpoint {
                    last_seen: Some(Instant::now()),
                    last_keepalive: Some(Instant::now()),
                    ready_seen: false,
                },
            ),
        );
        // Vanilla removes the one-shot login token as soon as it binds the
        // datagram endpoint. A lost confirmation is recovered by the retry
        // path above because the endpoint is already registered.
        self.tokens
            .write()
            .expect("udp token lock")
            .retain(|_, id| *id != client_id);
        debug!("UDP client {client_id} connected from {endpoint}");

        // Tell the TCP session that UDP works. The client stops its connect
        // loop when this packet arrives.
        if let Some(outbound) = self.world.connection_outbound(client_id) {
            let frame: Arc<[u8]> = packets::frame(&packets::did_receive_udp(), false).into();
            outbound.push(Outbound::Frame(frame));
        }

        // A datagram can be dropped; repeat the confirmation like the official
        // server does. The client ignores duplicates.
        let socket = Arc::clone(&self.socket);
        let world = Arc::clone(&self.world);
        let token = token.to_string();
        tokio::spawn(async move {
            for _ in 0..20 {
                if world
                    .player(client_id)
                    .is_some_and(|player| player.position_fallback_requested())
                {
                    break;
                }
                let confirmation = proto::UdpPacket {
                    id: Some(1),
                    connection_packet: Some(proto::ConnectionPacket {
                        login_token: Some(token.clone()),
                    }),
                    ..Default::default()
                };
                let bytes = confirmation.encode_to_vec();
                if let Err(err) = socket.send_to(&bytes, endpoint).await {
                    debug!("UDP connection confirmation to {endpoint} failed: {err}");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
    }

    fn handle_custom_channel(&self, packet: &proto::UdpPacket, endpoint: SocketAddr) {
        let Some(client_id) = self
            .endpoints
            .read()
            .expect("udp endpoints lock")
            .get(&endpoint)
            .copied()
        else {
            debug!("UDP custom channel packet from unconnected endpoint {endpoint}");
            return;
        };
        let Some(channel_packet) = packet.channel_packet.as_ref() else {
            return;
        };
        if let Some((_, state)) = self
            .clients
            .write()
            .expect("udp clients lock")
            .get_mut(&client_id)
        {
            state.last_seen = Some(Instant::now());
            state.last_keepalive = Some(Instant::now());
        }
        self.metrics
            .udp_custom_packets
            .fetch_add(1, Ordering::Relaxed);
        self.dispatch_channel_packet(client_id, channel_packet);
    }

    /// Decode one UDP datagram. The C# client's `CitoMemoryStream.ToArray`
    /// can leave trailing zero padding in the datagram; the official parser
    /// treats a zero key as end-of-message, while prost rejects it as an
    /// invalid tag. Retry the prefixes so official-client position packets
    /// are not dropped.
    fn decode_udp_packet(payload: &[u8]) -> Result<proto::UdpPacket, prost::DecodeError> {
        match proto::UdpPacket::decode(payload) {
            Ok(packet) => Ok(packet),
            Err(first_error) => {
                for trim in 1..=payload.len().min(256) {
                    let end = payload.len() - trim;
                    if end == 0 {
                        break;
                    }
                    if let Ok(packet) = proto::UdpPacket::decode(&payload[..end]) {
                        debug!("trimmed {trim} trailing zero bytes from UDP packet");
                        return Ok(packet);
                    }
                }
                Err(first_error)
            }
        }
    }

    fn handle_position(&self, packet: &proto::UdpPacket, endpoint: SocketAddr) {
        let Some(position_packet) = packet.entity_position.as_ref() else {
            return;
        };
        let Some(client_id) = self
            .endpoints
            .read()
            .expect("udp endpoints lock")
            .get(&endpoint)
            .copied()
        else {
            debug!(
                "UDP position from unknown endpoint {endpoint} entity={:?}",
                position_packet.entity_id
            );
            return;
        };
        self.apply_player_position(client_id, position_packet);
    }

    fn handle_mount_position(&self, packet: &proto::UdpPacket, endpoint: SocketAddr) {
        let Some(position_packet) = packet.entity_position.as_ref() else {
            return;
        };
        let Some(client_id) = self
            .endpoints
            .read()
            .expect("udp endpoints lock")
            .get(&endpoint)
            .copied()
        else {
            debug!(
                "UDP mount position from unknown endpoint {endpoint} entity={:?}",
                position_packet.entity_id
            );
            return;
        };
        self.apply_mount_position_packet(
            client_id,
            position_packet,
            packet.channel_packet.as_ref(),
        );
    }

    /// Apply a client `UdpPacket{Id=2}` position, shared with the TCP
    /// `Packet_Client{Id=35}` fallback. Mirrors vanilla
    /// `ServerUdpNetwork.HandlePlayerPosition`: version check, per-player tick,
    /// 128-block sanity rejection and an authoritative correction.
    pub fn apply_player_position(&self, client_id: i32, packet: &proto::EntityPosition) -> bool {
        let Some(player) = self.world.player(client_id) else {
            debug!("UDP position for missing client {client_id}");
            return false;
        };
        self.touch(client_id);
        let version = packet.position_version.unwrap_or(0);
        if version < player.position_version.load(Ordering::Relaxed) {
            debug!(
                "UDP client {client_id} stale position version {version} < {}",
                player.position_version.load(Ordering::Relaxed)
            );
            // A client that missed the join teleport keeps sending an old
            // version and would freeze in place while its local player keeps
            // moving, so worldgen never sees the new position. Re-send the
            // watched attribute so the client can catch up; this does not
            // relax the teleport-authority check itself.
            if player.should_resend_position_version() {
                if let Some(frame) = player.attributes_frame() {
                    player.outbound.push(Outbound::Frame(frame));
                }
            }
            return false;
        }
        // Share the world tick with entity spawn frames so the client always
        // accepts the next packet for this entity.
        let tick = self.world.next_tick();
        let mut desired = position_from_packet(packet);
        if !desired.x.is_finite()
            || !desired.y.is_finite()
            || !desired.z.is_finite()
            || desired.y.abs() > 30_000_000.0
        {
            return false;
        }
        // The client sends `EntityPos.Y`; the server keeps `InternalY`.
        desired.y += player.dimension_offset();

        let controls = packet.controls.unwrap_or(0);
        player.set_shift_key(controls & 0x8000 != 0);
        player.set_ctrl_key(controls & 0x4000 != 0);
        player.set_controls(controls as u32);
        player.set_mount_controls(packet.mount_controls.unwrap_or(0));

        let previous = player.position();
        if (desired.x - previous.x).abs() > 128.0
            || (desired.y - previous.y).abs() > 128.0
            || (desired.z - previous.z).abs() > 128.0
        {
            // Vanilla treats a >128 block jump as a rejected packet and sends
            // the last authoritative position back on the same tick.
            debug!(
                "UDP client {client_id} rejected position {:.1}/{:.1}/{:.1}; server is {:.1}/{:.1}/{:.1}",
                desired.x, desired.y, desired.z, previous.x, previous.y, previous.z
            );
            let entry = player.position_entry_payload(tick, false);
            self.send_single_entry(client_id, &entry);
            return false;
        }

        let (position, corrected) = collision::resolve_player_position(
            &self.world,
            self.assets.as_deref(),
            &self.config,
            previous,
            desired,
        );
        if corrected {
            debug!(
                "UDP client {client_id} position corrected to {:.2}/{:.2}/{:.2}",
                position.x, position.y, position.z
            );
        }
        let yaw = position.yaw;
        let pitch = position.pitch;
        let body_yaw = packet
            .body_yaw
            .map(|value| value as f32 / ROTATION_SCALE)
            .unwrap_or(yaw);
        let head_yaw = packet
            .head_yaw
            .map(|value| value as f32 / ROTATION_SCALE)
            .unwrap_or(yaw);
        let head_pitch = packet
            .head_pitch
            .map(|value| value as f32 / ROTATION_SCALE)
            .unwrap_or(pitch);
        player.set_position(position);
        self.world.set_last_position(&player.uid, position);
        player.set_rotation(
            yaw,
            pitch,
            body_yaw,
            head_yaw,
            head_pitch,
            (
                packet.motion_x.unwrap_or(0) as f64 / POSITION_SCALE,
                packet.motion_y.unwrap_or(0) as f64 / POSITION_SCALE,
                packet.motion_z.unwrap_or(0) as f64 / POSITION_SCALE,
            ),
        );
        if let Some(tags) = packet.tags.as_ref() {
            player.set_tags([
                tags.part1.unwrap_or(0) as u64,
                tags.part2.unwrap_or(0) as u64,
                tags.part3.unwrap_or(0) as u64,
                tags.part4.unwrap_or(0) as u64,
            ]);
        }

        // UDP movement must advance the streamed chunk area too. Previously
        // only TCP position packets did this, so clients using UDP stayed in
        // their initial chunk quad forever.
        let center = crate::session::stream_center(&player);
        if player.stream_target() != Some(center) {
            player.set_stream_target(center);
            if let Some(state) = self.state.read().expect("udp server state lock").clone() {
                let player = Arc::clone(&player);
                tokio::spawn(async move {
                    if let Err(err) = crate::session::stream_world_at(&state, &player, center).await
                    {
                        tracing::debug!("UDP chunk stream failed: {err:#}");
                    }
                });
            }
        }

        let entry = player.position_entry_payload(tick, false);
        if let Some(queue) = self
            .position_queue
            .read()
            .expect("udp position queue lock")
            .as_ref()
            .cloned()
        {
            queue.push_player(player.entity_id, position, entry.clone().into());
        }
        let first_pose = player.take_initial_pose();
        if first_pose {
            // The first server position unregisters the client's local-player
            // position interpolator. Never echo ordinary collision
            // corrections: the client is authoritative for its own rotation,
            // and such a stream overwrites Pos.Pitch every tick. The yaw is
            // recomputed from the continuous mouse value, but pitch is
            // accumulated on Pos.Pitch, so echoing pitch locks vertical look.
            self.send_single_entry(client_id, &entry);
        }
        self.metrics.udp_positions.fetch_add(1, Ordering::Relaxed);
        self.touch(client_id);
        true
    }

    /// Apply a client `UdpPacket{Id=3}` mount position. Vanilla accepts the
    /// mounted player's position for boats, elevators and rideable mobs and
    /// relays it to observers; the entity id must belong to a mount the player
    /// is currently riding.
    pub fn apply_mount_position_packet(
        &self,
        client_id: i32,
        packet: &proto::EntityPosition,
        channel: Option<&proto::CustomPacket>,
    ) -> bool {
        let Some(state) = self.state.read().expect("udp server state lock").clone() else {
            return false;
        };
        self.touch(client_id);
        let Some(entity_id) = packet.entity_id else {
            return false;
        };
        let position = position_from_packet(packet);
        if !position.x.is_finite()
            || !position.y.is_finite()
            || !position.z.is_finite()
            || position.y.abs() > 30_000_000.0
        {
            return false;
        }
        let payload = if state.generic.mounted_boat(client_id) == Some(entity_id)
            || state.generic.mounted_elevator(client_id) == Some(entity_id)
        {
            if !state.generic.apply_mount_position(
                entity_id,
                position,
                packet.mount_controls.unwrap_or(0),
            ) {
                return false;
            }
            let tick = self.world.next_tick();
            state.generic.position_payload(entity_id, tick)
        } else if state.mobs.apply_mount_position(
            entity_id,
            client_id,
            position,
            packet.mount_controls.unwrap_or(0),
        ) {
            state.mobs.position_payload(entity_id)
        } else {
            return false;
        };
        let animation_frame = channel
            .and_then(|channel| channel.data.as_deref())
            .and_then(parse_mount_animation)
            .and_then(|(animation, _gait)| animation)
            .map(|payload| {
                Arc::<[u8]>::from(packets::frame(
                    &packets::custom_packet(1, 0, payload),
                    self.config.compress_packets(),
                ))
            });
        if let Some(payload) = payload {
            // Vanilla `HandleMountPosition` relays an accepted mount position
            // as `UdpPacket{Id=5}` and its animation/gait on `EntityAnims` to
            // every other client tracking the mount.
            for observer in self.world.players() {
                if observer.client_id == client_id {
                    continue;
                }
                let observer_position = observer.position();
                let dx = observer_position.x - position.x;
                let dy = observer_position.y - position.y;
                let dz = observer_position.z - position.z;
                if dx * dx + dy * dy + dz * dz
                    <= crate::positions::TRACKING_RANGE * crate::positions::TRACKING_RANGE
                {
                    self.send_single_entry(observer.client_id, &payload);
                    if let Some(frame) = animation_frame.as_ref() {
                        observer.outbound.push(Outbound::Frame(Arc::clone(frame)));
                    }
                }
            }
        }
        self.touch(client_id);
        true
    }

    fn touch(&self, client_id: i32) {
        if let Some((_, state)) = self
            .clients
            .write()
            .expect("udp clients lock")
            .get_mut(&client_id)
        {
            state.last_seen = Some(Instant::now());
            state.last_keepalive = Some(Instant::now());
        }
    }

    fn send_single_entry(&self, client_id: i32, entry: &[u8]) {
        let raw = packets::udp_single_payload(entry);
        let Some(player) = self.world.player(client_id) else {
            return;
        };
        if player.position_fallback_requested() {
            if let Some(outbound) = self.world.connection_outbound(client_id) {
                let frame: Arc<[u8]> =
                    packets::udp_tcp_frame(&raw, self.config.compress_packets()).into();
                outbound.push(Outbound::Frame(frame));
            }
        } else {
            self.send_raw(client_id, &raw);
        }
    }

    fn handle_keepalive(&self, endpoint: SocketAddr) {
        let Some(client_id) = self
            .endpoints
            .read()
            .expect("udp endpoints lock")
            .get(&endpoint)
            .copied()
        else {
            return;
        };
        if let Some((_, state)) = self
            .clients
            .write()
            .expect("udp clients lock")
            .get_mut(&client_id)
        {
            state.last_seen = Some(Instant::now());
            state.last_keepalive = Some(Instant::now());
        }
    }

    pub fn connected_clients(&self) -> usize {
        self.clients.read().expect("udp clients lock").len()
    }

    /// Last datagram (position or keepalive) received from this client.
    pub fn last_seen(&self, client_id: i32) -> Option<std::time::Instant> {
        self.clients
            .read()
            .expect("udp clients lock")
            .get(&client_id)
            .and_then(|(_, state)| state.last_seen)
    }

    /// Whether this client completed the UDP handshake.
    pub fn is_connected(&self, client_id: i32) -> bool {
        self.clients
            .read()
            .expect("udp clients lock")
            .contains_key(&client_id)
    }

    /// Mark clients whose UDP channel has been silent for longer than
    /// `udp_timeout_secs` as TCP-fallback. Vanilla leaves the endpoint mapped
    /// and keeps `FallBackToTcp` until disconnect; position, custom-channel
    /// and keepalive datagrams all refresh the timer. Runs on a dedicated
    /// one-second timer started with the UDP server.
    pub fn expire_idle(&self) {
        let now = Instant::now();
        let mut expired: Vec<i32> = Vec::new();
        {
            let mut clients = self.clients.write().expect("udp clients lock");
            for (client_id, (_, state)) in clients.iter_mut() {
                let player = self.world.player(*client_id);
                if player.as_ref().is_some_and(|player| !player.is_ready()) {
                    continue;
                }
                if player.is_some() && !state.ready_seen {
                    // Start the idle window when the client actually joins.
                    state.ready_seen = true;
                    state.last_seen = Some(now);
                    state.last_keepalive = Some(now);
                    continue;
                }
                let timeout = Duration::from_secs(self.config.udp_timeout_secs.max(1));
                if state
                    .last_keepalive
                    .is_some_and(|last| now.duration_since(last) > timeout)
                {
                    expired.push(*client_id);
                }
            }
        }
        for client_id in expired {
            let Some(player) = self.world.player(client_id) else {
                // Connection still exists but its player entity has not been
                // created yet (or has just gone away): tell the client to use
                // TCP before dropping the endpoint.
                if let Some(outbound) = self.world.connection_outbound(client_id) {
                    let frame: Arc<[u8]> =
                        packets::frame(&packets::request_position_tcp(), false).into();
                    outbound.push(Outbound::Frame(frame));
                }
                self.remove_client(client_id);
                continue;
            };
            if player.position_fallback_requested() {
                continue;
            }
            // Vanilla `ServerSystemNotifyPing`: send `RequestPositionTCP`
            // (server id 78) and set `FallBackToTcp`, but leave the UDP
            // endpoint registered until the client disconnects.
            player.request_position_fallback();
            info!("client {client_id} UDP idle; switching movement to TCP");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::OutboundQueue;
    use clap::Parser;

    #[test]
    fn mount_animation_packet_decodes_animation_and_gait() {
        let animation = [0x08, 0x01];
        let mut data = Vec::new();
        data.push(0x0a);
        data.push(animation.len() as u8);
        data.extend_from_slice(&animation);
        data.push(0x12);
        data.push(4);
        data.extend_from_slice(b"walk");
        let (anim, gait) = parse_mount_animation(&data).unwrap();
        assert_eq!(anim.as_deref(), Some(animation.as_slice()));
        assert_eq!(gait.as_deref(), Some("walk"));
    }

    #[test]
    fn trims_cito_trailing_zero_padding() {
        let packet = proto::UdpPacket {
            id: Some(2),
            entity_position: Some(proto::EntityPosition {
                entity_id: Some(15),
                yaw: Some(1025),
                pitch: Some(3072),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut datagram = packet.encode_to_vec();
        datagram.extend_from_slice(&[0u8; 26]);
        let decoded = UdpServer::decode_udp_packet(&datagram).unwrap();
        assert_eq!(decoded.id, Some(2));
        let position = decoded.entity_position.unwrap();
        assert_eq!(position.entity_id, Some(15));
        assert_eq!(position.yaw, Some(1025));
        assert_eq!(position.pitch, Some(3072));
    }

    #[tokio::test]
    async fn bulk_positions_are_sent_as_raw_udp_datagrams() {
        let dir = std::env::temp_dir().join(format!("vs-udp-send-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let world = Arc::new(World::load(&dir, false));
        let config = Config::parse_from(["vs-server"]);
        let udp = UdpServer::start(
            "127.0.0.1",
            0,
            Arc::clone(&world),
            Arc::new(Metrics::default()),
            None,
            config,
        )
        .await
        .unwrap();
        let server_addr = udp.socket.local_addr().unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();

        udp.register_token("token", 7);
        let connect = proto::UdpPacket {
            id: Some(1),
            connection_packet: Some(proto::ConnectionPacket {
                login_token: Some("token".to_string()),
            }),
            ..Default::default()
        }
        .encode_to_vec();
        client.send_to(&connect, server_addr).await.unwrap();

        let mut buffer = [0u8; 2048];
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let (len, _) = client.recv_from(&mut buffer).await.unwrap();
                let packet = proto::UdpPacket::decode(&buffer[..len]).unwrap();
                if packet.id == Some(1) {
                    break;
                }
            }
        })
        .await
        .expect("UDP connection confirmation");
        assert!(udp.is_connected(7));

        let first = packets::position_entry_payload(
            11,
            100,
            200,
            300,
            1024,
            512,
            7,
            1,
            &packets::PositionExtra::default(),
        );
        let second = packets::position_entry_payload(
            12,
            400,
            500,
            600,
            -1024,
            -512,
            7,
            0,
            &packets::PositionExtra::default(),
        );
        let raw = packets::udp_bulk_payload::<std::sync::Arc<[u8]>>(&[first.into(), second.into()]);
        assert!(udp.send_raw(7, &raw));

        let bulk = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let (len, _) = client.recv_from(&mut buffer).await.unwrap();
                let packet = proto::UdpPacket::decode(&buffer[..len]).unwrap();
                if packet.id == Some(4) {
                    break packet;
                }
            }
        })
        .await
        .expect("bulk position datagram");
        let bulk = bulk.bulk_positions.unwrap();
        assert_eq!(bulk.entity_positions.len(), 2);
        assert_eq!(bulk.entity_positions[0].entity_id, Some(11));
        assert_eq!(bulk.entity_positions[1].entity_id, Some(12));

        // A batch arrives as separate datagrams in order.
        let batch: Vec<Vec<u8>> = (21..24)
            .map(|id| {
                let entry = packets::position_entry_payload(
                    id,
                    0,
                    0,
                    0,
                    0,
                    0,
                    7,
                    0,
                    &packets::PositionExtra::default(),
                );
                packets::udp_single_payload(&entry)
            })
            .collect();
        assert_eq!(udp.send_raw_batch(7, &batch), 3);
        assert_eq!(udp.send_raw_batch(99, &batch), 0);
        let mut ids = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            while ids.len() < 3 {
                let (len, _) = client.recv_from(&mut buffer).await.unwrap();
                let packet = proto::UdpPacket::decode(&buffer[..len]).unwrap();
                if packet.id == Some(5) {
                    ids.push(packet.entity_position.unwrap().entity_id.unwrap());
                }
            }
        })
        .await
        .expect("batched single position datagrams");
        assert_eq!(ids, [21, 22, 23]);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn custom_udp_channel_packets_are_dispatched_and_sent() {
        let dir = std::env::temp_dir().join(format!("vs-udp-channel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let world = Arc::new(World::load(&dir, false));
        let config = Config::parse_from(["vs-server"]);
        let udp = UdpServer::start(
            "127.0.0.1",
            0,
            Arc::clone(&world),
            Arc::new(Metrics::default()),
            None,
            config,
        )
        .await
        .unwrap();
        let channel = udp.register_channel("test-channel");
        assert_eq!(
            udp.channel_advertisement(),
            (vec![channel.id()], vec!["test-channel".to_string()])
        );
        let received = Arc::new(std::sync::Mutex::new(Vec::<(i32, Vec<u8>)>::new()));
        let sink = Arc::clone(&received);
        channel.register_handler(7, move |client_id, packet| {
            sink.lock()
                .unwrap()
                .push((client_id, packet.data.clone().unwrap_or_default()));
        });

        let server_addr = udp.socket.local_addr().unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        udp.register_token("token", 7);
        let connect = proto::UdpPacket {
            id: Some(1),
            connection_packet: Some(proto::ConnectionPacket {
                login_token: Some("token".to_string()),
            }),
            ..Default::default()
        }
        .encode_to_vec();
        client.send_to(&connect, server_addr).await.unwrap();
        let mut buffer = [0u8; 2048];
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let (len, _) = client.recv_from(&mut buffer).await.unwrap();
                let packet = proto::UdpPacket::decode(&buffer[..len]).unwrap();
                if packet.id == Some(1) {
                    break;
                }
            }
        })
        .await
        .expect("UDP connection confirmation");

        let incoming = proto::UdpPacket {
            id: Some(6),
            channel_packet: Some(proto::CustomPacket {
                channel_id: Some(channel.id()),
                message_id: Some(7),
                data: Some(vec![1, 2, 3]),
            }),
            ..Default::default()
        }
        .encode_to_vec();
        client.send_to(&incoming, server_addr).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if !received.lock().unwrap().is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("custom UDP packet dispatch");
        assert_eq!(received.lock().unwrap().as_slice(), &[(7, vec![1, 2, 3])]);

        assert!(udp.send_channel_packet(7, channel.id(), 8, vec![9, 8, 7]));
        let outgoing = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let (len, _) = client.recv_from(&mut buffer).await.unwrap();
                let packet = proto::UdpPacket::decode(&buffer[..len]).unwrap();
                if packet.id == Some(6) {
                    break packet;
                }
            }
        })
        .await
        .expect("custom UDP datagram");
        let custom = outgoing.channel_packet.unwrap();
        assert_eq!(custom.channel_id, Some(channel.id()));
        assert_eq!(custom.message_id, Some(8));
        assert_eq!(custom.data, Some(vec![9, 8, 7]));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn idle_udp_client_is_switched_to_tcp_instead_of_silently_dropped() {
        let dir = std::env::temp_dir().join(format!("vs-udp-expire-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let world = Arc::new(World::load(&dir, false));
        let config = Config::parse_from(["vs-server"]);
        let udp = UdpServer::start(
            "127.0.0.1",
            0,
            Arc::clone(&world),
            Arc::new(Metrics::default()),
            None,
            config,
        )
        .await
        .unwrap();

        let outbound = Arc::new(OutboundQueue::new(64 * 1024));
        world.add_connection(7, Arc::clone(&outbound));
        let endpoint: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        udp.endpoints.write().unwrap().insert(endpoint, 7);
        udp.clients.write().unwrap().insert(
            7,
            (
                endpoint,
                Endpoint {
                    last_seen: Some(Instant::now() - Duration::from_secs(1200)),
                    last_keepalive: Some(Instant::now() - Duration::from_secs(1200)),
                    ready_seen: true,
                },
            ),
        );

        udp.expire_idle();

        let mut switched = false;
        for item in outbound.next_batch(usize::MAX, usize::MAX).await.unwrap() {
            let Outbound::Frame(frame) = item else {
                continue;
            };
            let packet = proto::Server::decode(&frame[4..]).unwrap();
            if packet.id == Some(proto::server_id::REQUEST_POSITION_TCP) {
                switched = true;
            }
        }
        assert!(switched, "idle UDP client must be told to use TCP");
        assert!(!udp.is_connected(7));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(target_os = "linux")]
fn socket_addr_to_raw(addr: SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
    // SAFETY: an all-zero sockaddr_storage is valid; the matching family
    // struct is written into its start below.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let len = match addr {
        SocketAddr::V4(v4) => {
            let sin = libc::sockaddr_in {
                sin_family: libc::AF_INET as libc::sa_family_t,
                sin_port: v4.port().to_be(),
                sin_addr: libc::in_addr {
                    s_addr: u32::from_ne_bytes(v4.ip().octets()),
                },
                sin_zero: [0; 8],
            };
            // SAFETY: sockaddr_storage is larger than and aligned for sockaddr_in.
            unsafe {
                std::ptr::write(&mut storage as *mut _ as *mut libc::sockaddr_in, sin);
            }
            std::mem::size_of::<libc::sockaddr_in>()
        }
        SocketAddr::V6(v6) => {
            let sin6 = libc::sockaddr_in6 {
                sin6_family: libc::AF_INET6 as libc::sa_family_t,
                sin6_port: v6.port().to_be(),
                sin6_flowinfo: v6.flowinfo(),
                sin6_addr: libc::in6_addr {
                    s6_addr: v6.ip().octets(),
                },
                sin6_scope_id: v6.scope_id(),
            };
            // SAFETY: sockaddr_storage is larger than and aligned for sockaddr_in6.
            unsafe {
                std::ptr::write(&mut storage as *mut _ as *mut libc::sockaddr_in6, sin6);
            }
            std::mem::size_of::<libc::sockaddr_in6>()
        }
    };
    (storage, len as libc::socklen_t)
}
