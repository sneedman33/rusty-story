//! Synthetic Vintage Story 1.22.7 load client.
//!
//! This is a protocol-level bot, not a renderer. It performs the offline
//! login/join handshake, downloads the world snapshot, sends movement over
//! UDP or TCP fallback at 15 Hz, drains all server traffic and counts
//! server-to-client UDP positions. Use it to measure server scaling; the
//! official client is still required to validate rendering and visual
//! behavior.
//!
//! Example:
//!   cargo run --release --bin vs-load -- --clients 1000 --spread 60 --duration 60

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::Semaphore;
use vs_proto as proto;
use vs_wire::{encode_frame, COMPRESSION_THRESHOLD};

/// Wire bodies above this size are skipped without decompression. Join-time
/// assets/chunk batches are tens of megabytes per bot; a 3k-client load test
/// would otherwise run out of memory just buffering them.
const DECODE_LIMIT: usize = 512 * 1024;
const MAX_DECODED: usize = 1024 * 1024;
const MAX_LOAD_FRAME: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Parser)]
#[command(name = "vs-load", version, about)]
struct Args {
    /// Server host.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    /// Server port.
    #[arg(long, default_value_t = 42420)]
    port: u16,

    /// Number of synthetic clients.
    #[arg(long, default_value_t = 100)]
    clients: usize,

    /// First bot index (used for names and spawn placement).
    #[arg(long, default_value_t = 0)]
    start_index: usize,

    /// Bots are placed in a disc of this radius around the server spawn point.
    #[arg(long, default_value_t = 60.0)]
    spread: f64,

    /// Fallback bot feet height when no map chunk heightmap has arrived yet.
    /// The flat-world generator puts the surface at `VS_GROUND_Y` (default
    /// 100); use ~158 for the captured official world.
    #[arg(long, default_value_t = 100.0)]
    y: f64,

    /// Radius of the random walk around each bot's start point, in blocks.
    #[arg(long, default_value_t = 24.0)]
    wander: f64,

    /// Client view distance sent to the server, in blocks.
    #[arg(long, default_value_t = 256)]
    view_distance: i32,

    /// Random block edits per bot per second. 0 disables block edits.
    #[arg(long, default_value_t = 0.1)]
    edit_rate: f64,

    /// Maximum horizontal distance from the bot for a random block edit.
    #[arg(long, default_value_t = 6.0)]
    edit_radius: f64,

    /// Block id used to seed the hotbar when a bot has no placeable block.
    /// 11045 is rock-granite in the 1.22.7 ServerAssets frame; use 0 to rely
    /// only on the server-provided hotbar.
    #[arg(long, default_value_t = 11_045)]
    place_block_id: i32,

    /// Fallback spawn X when the server does not send player spawn data.
    #[arg(long, default_value_t = 512_000.0)]
    spawn_x: f64,

    /// Fallback spawn Z when the server does not send player spawn data.
    #[arg(long, default_value_t = 512_000.0)]
    spawn_z: f64,

    /// Move the bot to this X after joining, overriding the server spawn.
    /// Intended for chunk-generation benchmarks against ungenerated terrain.
    #[arg(long)]
    teleport_x: Option<f64>,

    /// Optional Y for `--teleport-x/--teleport-z`.
    #[arg(long)]
    teleport_y: Option<f64>,

    /// Move the bot to this Z after joining, overriding the server spawn.
    #[arg(long)]
    teleport_z: Option<f64>,

    /// Movement updates per second per bot.
    #[arg(long, default_value_t = 15)]
    rate: u32,

    /// Bot walking speed in blocks/s. Their orbit radius is `spread / 2`.
    #[arg(long, default_value_t = 4.0)]
    speed: f64,

    /// Run duration in seconds. 0 runs until Ctrl-C.
    #[arg(long, default_value_t = 0)]
    duration: u64,

    /// Maximum bots joining at once. Join bursts stream the world assets and
    /// chunks; limiting this bounds memory and network bursts.
    #[arg(long, default_value_t = 64)]
    join_concurrency: usize,

    /// Decode bulk position packets to count delivered entity updates.
    #[arg(long, default_value_t = false)]
    count_entities: bool,

    /// Use the UDP movement channel after the token handshake instead of
    /// wrapping position packets in TCP (Client id 35).
    #[arg(long, default_value_t = false)]
    udp: bool,

    /// Send a melee attack at the next bot every 250 ms. Intended for combat
    /// and death-path validation on a small local test.
    #[arg(long, default_value_t = false)]
    attack: bool,

    /// Chat or command line to send once after joining.
    #[arg(long)]
    chat: Option<String>,

    /// Seconds to wait after joining before sending --chat.
    #[arg(long, default_value_t = 0.0)]
    chat_delay: f64,

    /// Chat group id sent with --chat; 0 is the general chat channel.
    #[arg(long, default_value_t = 0)]
    chat_group: i32,

    /// Second chat or command line sent after joining.
    #[arg(long)]
    chat2: Option<String>,

    /// Seconds to wait after joining before sending --chat2.
    #[arg(long, default_value_t = 0.0)]
    chat2_delay: f64,

    /// Chat group id sent with --chat2; 0 is the general chat channel.
    #[arg(long, default_value_t = 0)]
    chat2_group: i32,

    /// Print chat lines received from the server.
    #[arg(long, default_value_t = false)]
    print_chat: bool,

    /// Right-click a block after joining, as x,y,z.
    #[arg(long)]
    use_block: Option<String>,

    /// Right-click an entity id after joining (boat mounting tests).
    #[arg(long)]
    entity_interact: Option<i64>,

    /// Seconds to wait after joining before `--entity-interact`.
    #[arg(long, default_value_t = 0.0)]
    entity_interact_delay: f64,

    /// Selection box index sent with `--entity-interact`.
    #[arg(long, default_value_t = 1)]
    entity_interact_box: i32,

    /// Start a held-item use on a block, as x,y,z, then stop after
    /// `--held-use-duration` seconds.
    #[arg(long)]
    held_use: Option<String>,

    /// Hold Shift (the server interaction bit) before --held-use.
    #[arg(long, default_value_t = false)]
    shift: bool,

    /// Seconds to wait after joining before sending --held-use.
    #[arg(long, default_value_t = 0.0)]
    held_use_delay: f64,

    /// Seconds to hold --held-use before sending StopHeldItemUse.
    #[arg(long, default_value_t = 1.2)]
    held_use_duration: f64,

    /// Break a block after joining, as x,y,z.
    #[arg(long)]
    break_block: Option<String>,

    /// Seconds to wait after joining before sending --break-block.
    #[arg(long, default_value_t = 0.0)]
    break_block_delay: f64,

    /// Seconds to wait after joining before --use-block.
    #[arg(long, default_value_t = 0.0)]
    use_block_delay: f64,

    /// Send one of every client control packet after joining. Used to validate
    /// the server's remaining packet handlers.
    #[arg(long, default_value_t = false)]
    test_packets: bool,
}

struct LiveGuard<'a>(&'a AtomicU64);

impl Drop for LiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);

impl AbortOnDrop {
    fn abort(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.abort();
    }
}

struct Stats {
    connected: AtomicU64,
    live: AtomicU64,
    joined: AtomicU64,
    read_frames: AtomicU64,
    read_bytes: AtomicU64,
    entity_updates: AtomicU64,
    player_data: AtomicU64,
    inventories: AtomicU64,
    character_inventories: AtomicU64,
    entity_spawns: AtomicU64,
    entity_despawns: AtomicU64,
    errors: AtomicU64,
    udp_ready: AtomicU64,
    map_chunks: AtomicU64,
    chunks: AtomicU64,
    edits: AtomicU64,
    block_updates: AtomicU64,
    /// Total horizontal distance walked by all bots, in centimeters.
    walked: AtomicU64,
    /// Set by the reader when a server keepalive arrives.
    ping_reply: AtomicBool,
    stop: AtomicBool,
}

impl Stats {
    fn new() -> Self {
        Self {
            connected: AtomicU64::new(0),
            live: AtomicU64::new(0),
            joined: AtomicU64::new(0),
            read_frames: AtomicU64::new(0),
            read_bytes: AtomicU64::new(0),
            entity_updates: AtomicU64::new(0),
            player_data: AtomicU64::new(0),
            inventories: AtomicU64::new(0),
            character_inventories: AtomicU64::new(0),
            entity_spawns: AtomicU64::new(0),
            entity_despawns: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            udp_ready: AtomicU64::new(0),
            map_chunks: AtomicU64::new(0),
            chunks: AtomicU64::new(0),
            edits: AtomicU64::new(0),
            block_updates: AtomicU64::new(0),
            walked: AtomicU64::new(0),
            ping_reply: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        }
    }
}

type HeightMap = Arc<Vec<u16>>;
type SharedTerrain = Arc<RwLock<HashMap<(i32, i32), HeightMap>>>;

/// Decode a `ServerMapChunk` heightmap. The map chunk carries one little-endian
/// u16 per column in z-major order, matching `ServerWorldMap`.
fn record_map_chunk(terrain: &SharedTerrain, packet: &proto::Server) -> bool {
    if packet.id != Some(proto::server_id::MAP_CHUNK) {
        return false;
    }
    let Some(map) = packet.map_chunk.as_ref() else {
        return false;
    };
    let (Some(cx), Some(cz)) = (map.chunk_x, map.chunk_z) else {
        return false;
    };
    let decode = |bytes: &[u8]| -> Vec<u16> {
        bytes
            .chunks_exact(2)
            .take(1024)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect()
    };
    // Prefer the terrain map: the rain map includes tree canopies and roofs,
    // which would leave bots walking above the ground.
    let decode_map = |bytes: Option<&[u8]>| {
        bytes
            .filter(|bytes| bytes.len() >= 2048)
            .map(&decode)
            .filter(|values| values.len() == 1024 && values.iter().any(|height| *height > 0))
    };
    let heights = match decode_map(map.terrain_height_map.as_deref()) {
        Some(values) => values,
        None => {
            let Some(values) = decode_map(map.rain_height_map.as_deref()) else {
                return false;
            };
            values
        }
    };
    if let Ok(mut terrain) = terrain.write() {
        terrain.insert((cx, cz), Arc::new(heights));
        return true;
    }
    false
}

/// Surface feet height at a world position, if that map chunk has arrived.
fn height_at(terrain: &SharedTerrain, x: f64, z: f64) -> Option<f64> {
    let bx = x.floor() as i32;
    let bz = z.floor() as i32;
    let chunk = (bx.div_euclid(32), bz.div_euclid(32));
    let heights = terrain.read().ok()?.get(&chunk).cloned()?;
    let index = (bz.rem_euclid(32) as usize) * 32 + bx.rem_euclid(32) as usize;
    heights
        .get(index)
        .filter(|height| **height > 0)
        .map(|height| f64::from(*height))
}

/// Small deterministic PRNG so bots do not all move in lockstep.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        let seed = seed
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .wrapping_add(0xbf58_476d_1ce4_e5b9);
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn f64(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, min: f64, max: f64) -> f64 {
        min + (max - min) * self.f64()
    }

    fn chance(&mut self, probability: f64) -> bool {
        self.f64() < probability.clamp(0.0, 1.0)
    }
}

fn pick_wander_target(
    rng: &mut Rng,
    terrain: &SharedTerrain,
    base_x: f64,
    base_z: f64,
    wander: f64,
) -> (f64, f64) {
    let radius = wander.max(1.0);
    for _ in 0..12 {
        let angle = rng.range(0.0, std::f64::consts::TAU);
        let distance = radius * rng.f64().sqrt();
        let x = base_x + angle.cos() * distance;
        let z = base_z + angle.sin() * distance;
        if height_at(terrain, x, z).is_some() {
            return (x, z);
        }
    }
    (base_x, base_z)
}

async fn send_random_block_edit<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    uid: &str,
    x: f64,
    z: f64,
    terrain: &SharedTerrain,
    surface_offset: f64,
    rng: &mut Rng,
    radius: f64,
    place_block_id: Option<i32>,
    stats: &Stats,
) -> Result<()> {
    let radius = radius.max(1.0);
    let angle = rng.range(0.0, std::f64::consts::TAU);
    let distance = rng.range(0.5, radius);
    let target_x = x + angle.cos() * distance;
    let target_z = z + angle.sin() * distance;
    let Some(height) = height_at(terrain, target_x, target_z) else {
        return Ok(());
    };
    let feet = height + surface_offset;
    let place = rng.chance(0.5);
    let block_y = if place {
        feet.floor() as i32
    } else {
        feet.floor() as i32 - 1
    };
    if block_y < 1 || block_y > 255 {
        return Ok(());
    }
    if place {
        // Make sure the hotbar really contains a block. A clean survival
        // player starts with rock-granite in slot 9; bots reusing an old UID
        // may have an empty inventory, so seed slot 9 explicitly. This is a
        // load-test client, not an economy simulation.
        if let Some(block_id) = place_block_id {
            send_client(
                writer,
                &proto::Client {
                    id: Some(proto::client_id::CREATE_ITEMSTACK),
                    create_itemstack: Some(proto::CreateItemstack {
                        target_inventory_id: Some(format!("hotbar-{uid}")),
                        target_slot: Some(9),
                        itemstack: Some(proto::ItemStack {
                            item_class: Some(0),
                            item_id: Some(block_id),
                            stack_size: Some(64),
                            attributes: None,
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;
        }
        send_client(
            writer,
            &proto::Client {
                id: Some(proto::client_id::SELECTED_HOTBAR_SLOT),
                selected_hotbar_slot: Some(proto::SelectedHotbarSlot {
                    slot_number: Some(9),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await?;
    }
    send_client(
        writer,
        &proto::Client {
            id: Some(proto::client_id::BLOCK_PLACE_OR_BREAK),
            block_place_or_break: Some(proto::ClientBlockPlaceOrBreak {
                x: Some(target_x.floor() as i32),
                y: Some(block_y),
                z: Some(target_z.floor() as i32),
                mode: Some(if place { 1 } else { 0 }),
                on_block_face: Some(if place { 1 } else { 0 }),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await?;
    stats.edits.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let (soft_fds, hard_fds) = raise_fd_limit();
    let needed_fds = args.clients as u64 + 64;
    if soft_fds < needed_fds {
        eprintln!(
            "warning: only {soft_fds} file descriptors available (hard {hard_fds}) for {} clients; \
             raise it with `ulimit -n {needed_fds}`",
            args.clients
        );
    } else {
        println!("file descriptors: soft={soft_fds} hard={hard_fds}");
    }
    let stats = Arc::new(Stats::new());
    let started = Instant::now();

    let stats_task = {
        let stats = Arc::clone(&stats);
        tokio::spawn(async move {
            let mut last_frames = 0u64;
            let mut last_bytes = 0u64;
            let mut last_entities = 0u64;
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let frames = stats.read_frames.load(Ordering::Relaxed);
                let bytes = stats.read_bytes.load(Ordering::Relaxed);
                let entities = stats.entity_updates.load(Ordering::Relaxed);
                let connected = stats.connected.load(Ordering::Relaxed);
                let live = stats.live.load(Ordering::Relaxed);
                let joined = stats.joined.load(Ordering::Relaxed);
                let errors = stats.errors.load(Ordering::Relaxed);
                println!(
                    "t={:>3}s conn={connected:>5} online={live:>5} joined={joined:>5} udp={:>5} frames/s={:>8} MB/s={:>7.1} entities/s={:>9} pd={:>6} inv={:>6} char={:>6} spawn={:>6} despawn={:>6} live={:>5} terrain={:>6} chunks={:>7} edits={:>8} blkupd={:>8} errors={errors}",
                    started.elapsed().as_secs(),
                    stats.udp_ready.load(Ordering::Relaxed),
                    frames.saturating_sub(last_frames),
                    (bytes.saturating_sub(last_bytes)) as f64 / 1_048_576.0,
                    entities.saturating_sub(last_entities),
                    stats.player_data.load(Ordering::Relaxed),
                    stats.inventories.load(Ordering::Relaxed),
                    stats.character_inventories.load(Ordering::Relaxed),
                    stats.entity_spawns.load(Ordering::Relaxed),
                    stats.entity_despawns.load(Ordering::Relaxed),
                    stats
                        .entity_spawns
                        .load(Ordering::Relaxed)
                        .saturating_sub(stats.entity_despawns.load(Ordering::Relaxed)),
                    stats.map_chunks.load(Ordering::Relaxed),
                    stats.chunks.load(Ordering::Relaxed),
                    stats.edits.load(Ordering::Relaxed),
                    stats.block_updates.load(Ordering::Relaxed),
                );
                println!(
                    "    walked={:.0} blocks",
                    stats.walked.load(Ordering::Relaxed) as f64 / 100.0
                );
                last_frames = frames;
                last_bytes = bytes;
                last_entities = entities;
            }
        })
    };

    let terrain: SharedTerrain = Arc::new(RwLock::new(HashMap::new()));
    let mut bots = Vec::with_capacity(args.clients);
    let join_slots = Arc::new(Semaphore::new(args.join_concurrency.max(1)));
    for index in args.start_index..args.start_index + args.clients {
        let args = args.clone();
        let stats = Arc::clone(&stats);
        let join_slots = Arc::clone(&join_slots);
        let terrain = Arc::clone(&terrain);
        bots.push(tokio::spawn(async move {
            if let Err(err) = run_bot(index, &args, &stats, &join_slots, &terrain).await {
                stats.errors.fetch_add(1, Ordering::Relaxed);
                eprintln!("bot {index}: {err:#}");
            }
        }));
        // Stagger joins slightly to avoid pathological thundering herds while
        // still exercising concurrent asset/chunk delivery.
        if index % 16 == 15 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    if args.duration > 0 {
        println!(
            "load: {} clients, spread={}, wander={}, {} Hz, {} blocks/s, edits={}/s, join_concurrency={}, running for {}s",
            args.clients,
            args.spread,
            args.wander,
            args.rate,
            args.speed,
            args.edit_rate,
            args.join_concurrency,
            args.duration
        );
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(args.duration)) => {
                println!("duration reached; disconnecting bots");
            }
            _ = tokio::signal::ctrl_c() => {
                println!("Ctrl-C; disconnecting bots");
            }
        }
    } else {
        println!(
            "load: {} clients, spread={}, wander={}, {} Hz, {} blocks/s, edits={}/s, join_concurrency={}, running until Ctrl-C",
            args.clients,
            args.spread,
            args.wander,
            args.rate,
            args.speed,
            args.edit_rate,
            args.join_concurrency
        );
        let _ = tokio::signal::ctrl_c().await;
        println!("Ctrl-C; disconnecting bots");
    }
    stats.stop.store(true, Ordering::Release);
    for bot in &bots {
        bot.abort();
    }
    stats_task.abort();

    println!(
        "done: {} clients, {} joined, {} UDP, {} frames, {:.1} MB, {} entity updates, {} player data, {} inventories, {} character inventories, {} spawns, {} despawns, {} map chunks, {} chunks, {} block edits sent, {} block updates received, {} errors, {:.1}s",
        args.clients,
        stats.joined.load(Ordering::Relaxed),
        stats.udp_ready.load(Ordering::Relaxed),
        stats.read_frames.load(Ordering::Relaxed),
        stats.read_bytes.load(Ordering::Relaxed) as f64 / 1_048_576.0,
        stats.entity_updates.load(Ordering::Relaxed),
        stats.player_data.load(Ordering::Relaxed),
        stats.inventories.load(Ordering::Relaxed),
        stats.character_inventories.load(Ordering::Relaxed),
        stats.entity_spawns.load(Ordering::Relaxed),
        stats.entity_despawns.load(Ordering::Relaxed),
        stats.map_chunks.load(Ordering::Relaxed),
        stats.chunks.load(Ordering::Relaxed),
        stats.edits.load(Ordering::Relaxed),
        stats.block_updates.load(Ordering::Relaxed),
        stats.errors.load(Ordering::Relaxed),
        started.elapsed().as_secs_f64(),
    );
    Ok(())
}

async fn run_bot(
    index: usize,
    args: &Args,
    stats: &Arc<Stats>,
    join_slots: &Arc<Semaphore>,
    terrain: &SharedTerrain,
) -> Result<()> {
    // Bound concurrent asset/chunk downloads. Thousands of bots joining at
    // once otherwise buffer tens of megabytes each and OOM the load client.
    let join_permit = join_slots.acquire().await?;
    let stream = TcpStream::connect((args.host.as_str(), args.port))
        .await
        .with_context(|| format!("connect {}:{}", args.host, args.port))?;
    stream.set_nodelay(true)?;
    let (mut reader, mut writer) = stream.into_split();
    stats.connected.fetch_add(1, Ordering::Relaxed);

    send_client(
        &mut writer,
        &proto::Client {
            id: Some(proto::client_id::LOGIN_TOKEN_QUERY),
            login_token_query: Some(Default::default()),
            ..Default::default()
        },
    )
    .await?;

    let mut token_seen = false;
    let mut ready_seen = false;
    let udp_socket = if args.udp {
        let socket = Arc::new(UdpSocket::bind(("0.0.0.0", 0)).await?);
        socket.connect((args.host.as_str(), args.port)).await?;
        Some(socket)
    } else {
        None
    };
    let udp_ready = Arc::new(AtomicBool::new(false));
    let mut udp_task: Option<AbortOnDrop> = None;
    let bot_uid = format!("00000000-0000-4000-8000-{index:012}");
    let mut bot_entity_id = 11 + index as i64;
    let mut spawn = (args.spawn_x, args.y, args.spawn_z);
    let mut place_block_id = (args.place_block_id > 0).then_some(args.place_block_id);
    while !ready_seen {
        let Some((wire_len, payload)) = read_load_frame(&mut reader).await? else {
            anyhow::bail!("server closed during login");
        };
        stats.read_frames.fetch_add(1, Ordering::Relaxed);
        stats
            .read_bytes
            .fetch_add(wire_len as u64, Ordering::Relaxed);
        let Some(payload) = payload else {
            continue;
        };
        let packet = proto::Server::decode(payload.as_slice())?;
        if record_map_chunk(terrain, &packet) {
            stats.map_chunks.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(data) = packet.player_data.as_ref() {
            if data.player_uid.as_deref() == Some(bot_uid.as_str()) {
                bot_entity_id = data.entity_id.unwrap_or(bot_entity_id);
                if let Some(x) = data.spawnx {
                    spawn.0 = f64::from(x);
                }
                if let Some(y) = data.spawny {
                    spawn.1 = f64::from(y);
                }
                if let Some(z) = data.spawnz {
                    spawn.2 = f64::from(z);
                }
                for inventory in &data.inventory_contents {
                    if inventory.inventory_class.as_deref() != Some("hotbar") {
                        continue;
                    }
                    if let Some(stack) = inventory
                        .itemstacks
                        .iter()
                        .find(|stack| stack.item_class == Some(0) && stack.item_id.unwrap_or(0) > 0)
                    {
                        place_block_id = stack.item_id;
                    }
                }
            }
        }
        let dispatch = packet.id.unwrap_or(1);
        if dispatch == proto::server_id::TOKEN_ANSWER {
            if !token_seen {
                token_seen = true;
                if let (Some(socket), Some(token)) = (
                    udp_socket.as_ref(),
                    packet.token.as_ref().and_then(|token| token.token.clone()),
                ) {
                    let socket = Arc::clone(socket);
                    let ready = Arc::clone(&udp_ready);
                    let stats = Arc::clone(stats);
                    udp_task = Some(AbortOnDrop(Some(tokio::spawn(async move {
                        let mut buffer = [0u8; 2048];
                        let mut last_keepalive = Instant::now();
                        loop {
                            if stats.stop.load(Ordering::Acquire) {
                                break;
                            }
                            let connected = ready.load(Ordering::Acquire);
                            if !connected {
                                let connection = proto::UdpPacket {
                                    id: Some(1),
                                    connection_packet: Some(proto::ConnectionPacket {
                                        login_token: Some(token.clone()),
                                    }),
                                    ..Default::default()
                                };
                                let _ = socket.send(&connection.encode_to_vec()).await;
                            } else if last_keepalive.elapsed() >= Duration::from_secs(10) {
                                let keepalive = proto::UdpPacket {
                                    id: Some(7),
                                    ..Default::default()
                                };
                                let _ = socket.send(&keepalive.encode_to_vec()).await;
                                last_keepalive = Instant::now();
                            }
                            let wait = if connected { 250 } else { 350 };
                            if let Ok(Ok(len)) = tokio::time::timeout(
                                Duration::from_millis(wait),
                                socket.recv(&mut buffer),
                            )
                            .await
                            {
                                if let Ok(packet) = proto::UdpPacket::decode(&buffer[..len]) {
                                    match packet.id {
                                        Some(1) => {
                                            if !ready.swap(true, Ordering::AcqRel) {
                                                stats.udp_ready.fetch_add(1, Ordering::Relaxed);
                                                last_keepalive = Instant::now();
                                            }
                                        }
                                        Some(4) => {
                                            if let Some(bulk) = packet.bulk_positions {
                                                stats.entity_updates.fetch_add(
                                                    bulk.entity_positions.len() as u64,
                                                    Ordering::Relaxed,
                                                );
                                            }
                                        }
                                        Some(5) => {
                                            stats.entity_updates.fetch_add(1, Ordering::Relaxed);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            if !connected {
                                tokio::time::sleep(Duration::from_millis(150)).await;
                            }
                        }
                    }))));
                }
                let name = format!("bot{index}");
                let uid = format!("00000000-0000-4000-8000-{index:012}");
                send_client(
                    &mut writer,
                    &proto::Client {
                        id: Some(proto::client_id::PLAYER_IDENTIFICATION),
                        identification: Some(proto::ClientIdentification {
                            playername: Some(name),
                            player_uid: Some(uid),
                            network_version: Some("1.22.6".to_string()),
                            short_game_version: Some("1.22.7".to_string()),
                            md_protocol_version: Some("1.22.6".to_string()),
                            view_distance: Some(args.view_distance),
                            render_meta_blocks: Some(0),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )
                .await?;
            }
        }
        if dispatch == proto::server_id::SERVER_READY {
            ready_seen = true;
        }
    }

    send_client(
        &mut writer,
        &proto::Client {
            id: Some(proto::client_id::REQUEST_JOIN),
            request_join: Some(proto::ClientRequestJoin {
                language: Some("en".to_string()),
            }),
            ..Default::default()
        },
    )
    .await?;

    // Read the join burst until LevelFinalize.
    let mut finalized = false;
    while !finalized {
        let Some((wire_len, payload)) = read_load_frame(&mut reader).await? else {
            anyhow::bail!("server closed during join");
        };
        stats.read_frames.fetch_add(1, Ordering::Relaxed);
        stats
            .read_bytes
            .fetch_add(wire_len as u64, Ordering::Relaxed);
        let Some(payload) = payload else {
            continue;
        };
        let packet = proto::Server::decode(payload.as_slice())?;
        match packet.id.unwrap_or(1) {
            proto::server_id::LEVEL_FINALIZE => finalized = true,
            proto::server_id::DISCONNECT_PLAYER => anyhow::bail!("server disconnected bot"),
            _ => {}
        }
    }

    send_client(
        &mut writer,
        &proto::Client {
            id: Some(proto::client_id::CLIENT_LOADED),
            ..Default::default()
        },
    )
    .await?;
    send_client(
        &mut writer,
        &proto::Client {
            id: Some(proto::client_id::CLIENT_PLAYING),
            ..Default::default()
        },
    )
    .await?;
    // The load-test bots have no saved character in a fresh benchmark save.
    // Select the default class so the server persists a character and the
    // bot can proceed like a real client that completed the class dialog.
    {
        let mut selection = Vec::new();
        // CharacterSelectionPacket, protobuf-net with implicit fields in
        // alphabetical order: CharacterClass=1 (string), DidSelect=3 (bool),
        // SkinParts=4 (repeated map entries). Vanilla's handler iterates
        // SkinParts unconditionally, and protobuf-net leaves dictionary
        // members null when the field is absent — sending no entries made
        // every bot crash the character-selection handler with a
        // NullReferenceException and get disconnected. One entry is enough;
        // selectSkinPart stores unknown part codes without complaint.
        selection.push(0x0a);
        selection.push(b"commoner".len() as u8);
        selection.extend_from_slice(b"commoner");
        selection.push(0x18);
        selection.push(0x01);
        // One SkinParts entry: {"hair": "brown"} — map-entry message with
        // key at field 1 and value at field 2.
        let mut entry = Vec::new();
        entry.push(0x0a);
        entry.push(4);
        entry.extend_from_slice(b"hair");
        entry.push(0x12);
        entry.push(5);
        entry.extend_from_slice(b"brown");
        selection.push(0x22);
        selection.push(entry.len() as u8);
        selection.extend_from_slice(&entry);
        send_client(
            &mut writer,
            &proto::Client {
                id: Some(proto::client_id::CUSTOM_PACKET),
                custom_packet: Some(proto::CustomPacket {
                    channel_id: Some(13),
                    message_id: Some(0),
                    data: Some(selection),
                }),
                ..Default::default()
            },
        )
        .await?;
    }
    if args.test_packets {
        let test_packets = vec![
            proto::Client {
                id: Some(proto::client_id::SERVER_QUERY),
                query: Some(proto::ClientServerQuery {}),
                ..Default::default()
            },
            proto::Client {
                id: Some(proto::client_id::REQUEST_MODE_CHANGE),
                request_mode_change: Some(proto::PlayerMode {
                    player_uid: Some(bot_uid.clone()),
                    game_mode: Some(1),
                    move_speed: Some(64),
                    free_move: Some(0),
                    no_clip: Some(0),
                    view_distance: Some(1024),
                    picking_range: Some(6_400),
                    free_move_plane_lock: Some(0),
                    immersive_fp_mode: Some(0),
                    render_meta_blocks: Some(1),
                }),
                ..Default::default()
            },
            proto::Client {
                id: Some(proto::client_id::MOVE_KEY_CHANGE),
                move_key_change: Some(proto::MoveKeyChange {
                    key: Some(5),
                    down: Some(1),
                }),
                ..Default::default()
            },
            proto::Client {
                id: Some(proto::client_id::BLOCK_ENTITY_PACKET),
                block_entity_packet: Some(proto::BlockEntityPacket {
                    x: Some(512_000),
                    y: Some(100),
                    z: Some(512_000),
                    packetid: Some(1001),
                    data: None,
                }),
                ..Default::default()
            },
            proto::Client {
                id: Some(proto::client_id::SET_TOOL_MODE),
                tool_mode: Some(proto::ToolMode {
                    mode: Some(1),
                    x: Some(512_000),
                    y: Some(100),
                    z: Some(512_000),
                    face: Some(0),
                    ..Default::default()
                }),
                ..Default::default()
            },
            proto::Client {
                id: Some(proto::client_id::BLOCK_DAMAGE),
                block_damage: Some(proto::BlockDamage {
                    pos_x: Some(512_000),
                    pos_y: Some(100),
                    pos_z: Some(512_000),
                    facing: Some(0),
                    damage: Some(32),
                }),
                ..Default::default()
            },
            proto::Client {
                id: Some(proto::client_id::INV_OPEN_CLOSE),
                inv_opened_closed: Some(proto::InvOpenClose {
                    inventory_id: Some(format!("craftinggrid-{bot_uid}")),
                    opened: Some(1),
                }),
                ..Default::default()
            },
            proto::Client {
                id: Some(proto::client_id::MOVE_ITEMSTACK),
                move_itemstack: Some(proto::MoveItemstack {
                    source_inventory_id: Some(format!("hotbar-{bot_uid}")),
                    target_inventory_id: Some(format!("backpack-{bot_uid}")),
                    source_slot: Some(4),
                    // First empty content slot of the starting backpack
                    // (its slots 0..2 hold flint, a saw and planks).
                    target_slot: Some(7),
                    quantity: Some(1),
                    ..Default::default()
                }),
                ..Default::default()
            },
            proto::Client {
                id: Some(proto::client_id::MOVE_ITEMSTACK),
                move_itemstack: Some(proto::MoveItemstack {
                    source_inventory_id: Some(format!("backpack-{bot_uid}")),
                    target_inventory_id: Some(format!("hotbar-{bot_uid}")),
                    source_slot: Some(7),
                    target_slot: Some(10),
                    quantity: Some(1),
                    ..Default::default()
                }),
                ..Default::default()
            },
            proto::Client {
                id: Some(proto::client_id::ENTITY_PACKET),
                entity_packet: Some(proto::EntityPacket {
                    entity_id: Some(11 + index as i64),
                    packetid: Some(1000),
                    data: None,
                }),
                ..Default::default()
            },
            proto::Client {
                id: Some(proto::client_id::RUNTIME_SETTING),
                runtime_setting: Some(proto::RuntimeSetting {
                    immersive_fp_mode: Some(1),
                    item_collect_mode: Some(1),
                }),
                ..Default::default()
            },
        ];
        for packet in test_packets {
            send_client(&mut writer, &packet).await?;
        }
    }
    if let Some(chat) = &args.chat {
        if args.chat_delay > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(args.chat_delay)).await;
        }
        send_client(
            &mut writer,
            &proto::Client {
                id: Some(proto::client_id::CHAT_LINE),
                chatline: Some(proto::ChatLine {
                    message: Some(chat.clone()),
                    groupid: Some(args.chat_group as u32),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await?;
    }
    if let Some(chat) = &args.chat2 {
        if args.chat2_delay > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(args.chat2_delay)).await;
        }
        send_client(
            &mut writer,
            &proto::Client {
                id: Some(proto::client_id::CHAT_LINE),
                chatline: Some(proto::ChatLine {
                    message: Some(chat.clone()),
                    groupid: Some(args.chat2_group as u32),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await?;
    }
    if let Some(held_use) = &args.held_use {
        if args.shift {
            send_client(
                &mut writer,
                &proto::Client {
                    id: Some(proto::client_id::MOVE_KEY_CHANGE),
                    move_key_change: Some(proto::MoveKeyChange {
                        key: Some(14),
                        down: Some(1),
                    }),
                    ..Default::default()
                },
            )
            .await?;
        }
        if args.held_use_delay > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(args.held_use_delay)).await;
        }
        let coords: Vec<i32> = held_use
            .split(',')
            .filter_map(|part| part.trim().parse::<i32>().ok())
            .collect();
        if coords.len() == 3 {
            send_client(
                &mut writer,
                &proto::Client {
                    id: Some(proto::client_id::HAND_INTERACTION),
                    hand_interaction: Some(proto::ClientHandInteraction {
                        use_type: Some(2),
                        mouse_button: Some(2),
                        x: Some(coords[0]),
                        y: Some(coords[1]),
                        z: Some(coords[2]),
                        on_block_face: Some(4),
                        enum_hand_interact: Some(0),
                        first_event: Some(1),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;
            tokio::time::sleep(Duration::from_secs_f64(args.held_use_duration.max(0.0))).await;
            send_client(
                &mut writer,
                &proto::Client {
                    id: Some(proto::client_id::HAND_INTERACTION),
                    hand_interaction: Some(proto::ClientHandInteraction {
                        use_type: Some(2),
                        mouse_button: Some(2),
                        x: Some(coords[0]),
                        y: Some(coords[1]),
                        z: Some(coords[2]),
                        on_block_face: Some(4),
                        enum_hand_interact: Some(2),
                        using_count: Some(60),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;
        }
    }
    if let Some(entity_id) = args.entity_interact {
        if args.entity_interact_delay > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(args.entity_interact_delay)).await;
        }
        send_client(
            &mut writer,
            &proto::Client {
                id: Some(proto::client_id::ENTITY_INTERACTION),
                entity_interaction: Some(proto::EntityInteraction {
                    mouse_button: Some(1),
                    entity_id: Some(entity_id),
                    selection_box_index: Some(args.entity_interact_box),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await?;
    }
    if let Some(use_block) = &args.use_block {
        if args.use_block_delay > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(args.use_block_delay)).await;
        }
        let coords: Vec<i32> = use_block
            .split(',')
            .filter_map(|part| part.trim().parse::<i32>().ok())
            .collect();
        if coords.len() == 3 {
            send_client(
                &mut writer,
                &proto::Client {
                    id: Some(proto::client_id::HAND_INTERACTION),
                    hand_interaction: Some(proto::ClientHandInteraction {
                        use_type: Some(3),
                        mouse_button: Some(2),
                        x: Some(coords[0]),
                        y: Some(coords[1]),
                        z: Some(coords[2]),
                        on_block_face: Some(0),
                        enum_hand_interact: Some(4),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;
        }
    }
    if let Some(break_block) = &args.break_block {
        if args.break_block_delay > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(args.break_block_delay)).await;
        }
        let coords: Vec<i32> = break_block
            .split(',')
            .filter_map(|part| part.trim().parse::<i32>().ok())
            .collect();
        if coords.len() == 3 {
            send_client(
                &mut writer,
                &proto::Client {
                    id: Some(proto::client_id::BLOCK_PLACE_OR_BREAK),
                    block_place_or_break: Some(proto::ClientBlockPlaceOrBreak {
                        x: Some(coords[0]),
                        y: Some(coords[1]),
                        z: Some(coords[2]),
                        mode: Some(0),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;
        }
    }
    // `--teleport-*` moves the bot to a target (typically ungenerated terrain
    // for chunk-generation benchmarks) after login. The server rejects
    // client-reported positions that jump more than 128 blocks from its
    // authoritative copy — vanilla parity — so the bot walks to the target in
    // <=64-block steps instead of claiming the new position at once. `spawn`
    // keeps the server-provided join position as the walk origin.
    let mut teleport_target = if args.teleport_x.is_some() || args.teleport_z.is_some() {
        Some((
            args.teleport_x.unwrap_or(spawn.0),
            args.teleport_y.unwrap_or(spawn.1),
            args.teleport_z.unwrap_or(spawn.2),
        ))
    } else {
        None
    };
    stats.joined.fetch_add(1, Ordering::Relaxed);
    stats.live.fetch_add(1, Ordering::Relaxed);
    drop(join_permit);
    let _live_guard = LiveGuard(&stats.live);

    let mut rng = Rng::new(index as u64 + 1);
    let start_angle = rng.range(0.0, std::f64::consts::TAU);
    let start_radius = args.spread.max(0.0) * rng.f64().sqrt();
    let base_x = spawn.0 + start_angle.cos() * start_radius;
    let base_z = spawn.2 + start_angle.sin() * start_radius;
    let mut x = base_x;
    let mut z = base_z;
    let mut last_y = spawn.1;
    let mut yaw = start_angle;
    let mut target_x = base_x;
    let mut target_z = base_z;
    let mut paused_until = Instant::now();
    let mut surface_offset: Option<f64> = None;
    let mut next_edit = if args.edit_rate > 0.0 {
        Instant::now() + Duration::from_secs_f64(rng.range(0.2, 1.0 / args.edit_rate.max(0.01)))
    } else {
        Instant::now() + Duration::from_secs(86_400)
    };
    let period = Duration::from_millis((1000 / args.rate.max(1)) as u64);

    // Reading runs in its own task. A `select!` around `read_frame` is not
    // cancellation-safe: dropping a partially read header desynchronizes the
    // stream. Keeping the read loop independent also models a real client that
    // drains the socket while sending movement.
    let reader_stats = Arc::clone(&stats);
    let count_entities = args.count_entities;
    let print_chat = args.print_chat;
    let reader_terrain = Arc::clone(terrain);
    let reader_task = tokio::spawn(async move {
        loop {
            let frame = match read_load_frame(&mut reader).await {
                Ok(Some(frame)) => frame,
                Ok(None) => return,
                Err(err) => {
                    eprintln!("bot {index} read error: {err}");
                    reader_stats.errors.fetch_add(1, Ordering::Relaxed);
                    return;
                }
            };
            let (wire_len, payload) = frame;
            reader_stats.read_frames.fetch_add(1, Ordering::Relaxed);
            reader_stats
                .read_bytes
                .fetch_add(wire_len as u64, Ordering::Relaxed);
            let Some(payload) = payload else {
                continue;
            };
            let Ok(packet) = proto::Server::decode(payload.as_slice()) else {
                continue;
            };
            if record_map_chunk(&reader_terrain, &packet) {
                reader_stats.map_chunks.fetch_add(1, Ordering::Relaxed);
            }
            match packet.id.unwrap_or(0) {
                proto::server_id::CHUNKS => {
                    if let Some(chunks) = packet.chunks {
                        reader_stats
                            .chunks
                            .fetch_add(chunks.chunks.len() as u64, Ordering::Relaxed);
                    }
                }
                proto::server_id::SET_BLOCK
                | proto::server_id::SET_BLOCKS
                | proto::server_id::SET_BLOCKS_NO_RELIGHT
                | proto::server_id::SET_BLOCKS_MINIMAL => {
                    reader_stats.block_updates.fetch_add(1, Ordering::Relaxed);
                }
                proto::server_id::PING => {
                    reader_stats.ping_reply.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
            if count_entities || print_chat {
                {
                    if print_chat {
                        if let Some(chat) = packet.chatline.as_ref() {
                            println!(
                                "bot {index} chat: {}",
                                chat.message.as_deref().unwrap_or("")
                            );
                        }
                    }
                    match packet.id.unwrap_or(1) {
                        proto::server_id::UDP_PACKET => {
                            if let Some(udp) = packet.udp_packet {
                                if let Some(bulk) = udp.bulk_positions {
                                    reader_stats.entity_updates.fetch_add(
                                        bulk.entity_positions.len() as u64,
                                        Ordering::Relaxed,
                                    );
                                } else if udp.entity_position.is_some() {
                                    reader_stats.entity_updates.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                        proto::server_id::PLAYER_DATA => {
                            reader_stats.player_data.fetch_add(1, Ordering::Relaxed);
                            if let Some(data) = packet.player_data {
                                reader_stats.inventories.fetch_add(
                                    data.inventory_contents.len() as u64,
                                    Ordering::Relaxed,
                                );
                                reader_stats.character_inventories.fetch_add(
                                    data.inventory_contents
                                        .iter()
                                        .filter(|contents| {
                                            contents.inventory_class.as_deref() == Some("character")
                                        })
                                        .count() as u64,
                                    Ordering::Relaxed,
                                );
                            }
                        }
                        proto::server_id::ENTITY_SPAWN => {
                            if let Some(spawn) = packet.entity_spawn {
                                reader_stats
                                    .entity_spawns
                                    .fetch_add(spawn.entity.len() as u64, Ordering::Relaxed);
                            }
                        }
                        proto::server_id::ENTITY_DESPAWN => {
                            if let Some(despawn) = packet.entity_despawn {
                                reader_stats
                                    .entity_despawns
                                    .fetch_add(despawn.entity_id.len() as u64, Ordering::Relaxed);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    });

    let mut ticker = tokio::time::interval(period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut attack_counter = 0u64;
    loop {
        if stats.stop.load(Ordering::Acquire) {
            reader_task.abort();
            if let Some(task) = udp_task.as_mut() {
                task.abort();
            }
            return Ok(());
        }
        ticker.tick().await;
        if stats.ping_reply.swap(false, Ordering::Relaxed) {
            let packet = proto::Client {
                id: Some(proto::client_id::PING_REPLY),
                ..Default::default()
            };
            send_client(&mut writer, &packet).await?;
        }
        let mut moving = false;
        let mut motion = (0.0f64, 0.0f64);
        if args.attack {
            attack_counter += 1;
            if attack_counter % 4 == 0 {
                let target = 11 + ((index + 1) % args.clients.max(1)) as i64;
                let packet = proto::Client {
                    id: Some(proto::client_id::ENTITY_INTERACTION),
                    entity_interaction: Some(proto::EntityInteraction {
                        mouse_button: Some(0),
                        entity_id: Some(target),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                send_client(&mut writer, &packet).await?;
            }
        }
        let now = Instant::now();
        if surface_offset.is_none() {
            if let Some(height) =
                height_at(terrain, spawn.0, spawn.2).or_else(|| height_at(terrain, x, z))
            {
                // The server's spawn Y is not always the terrain surface: an
                // official save can spawn inside a tree canopy or above a
                // platform. Keep the 0/1 block difference for flat test worlds
                // but discard a large offset instead of hovering there.
                let diff = last_y - height;
                surface_offset = Some(if (0.0..=1.5).contains(&diff) {
                    diff
                } else {
                    1.0
                });
            }
        }
        if let Some((target_tx, _target_ty, target_tz)) = teleport_target {
            // Walk toward the teleport target in server-legal steps.
            const TELEPORT_STEP: f64 = 64.0;
            let dx = target_tx - x;
            let dz = target_tz - z;
            let dist = dx.hypot(dz);
            if dist <= TELEPORT_STEP {
                x = target_tx;
                z = target_tz;
                teleport_target = None;
            } else {
                x += dx / dist * TELEPORT_STEP;
                z += dz / dist * TELEPORT_STEP;
                yaw = dx.atan2(dz);
                moving = true;
                motion = (dx / dist * args.speed, dz / dist * args.speed);
                stats
                    .walked
                    .fetch_add((TELEPORT_STEP * 100.0) as u64, Ordering::Relaxed);
            }
        } else if now >= paused_until {
            let dx = target_x - x;
            let dz = target_z - z;
            let distance = dx.hypot(dz);
            let step = args.speed.max(0.1) / args.rate.max(1) as f64;
            if distance <= step.max(0.05) {
                stats
                    .walked
                    .fetch_add((distance * 100.0) as u64, Ordering::Relaxed);
                x = target_x;
                z = target_z;
                let (next_x, next_z) =
                    pick_wander_target(&mut rng, terrain, base_x, base_z, args.wander);
                target_x = next_x;
                target_z = next_z;
                // Real players stop and look around between short walks.
                if rng.chance(0.35) {
                    paused_until = now + Duration::from_secs_f64(rng.range(0.2, 2.0));
                }
            } else {
                x += dx / distance * step;
                z += dz / distance * step;
                yaw = dx.atan2(dz);
                moving = true;
                motion = (dx / distance * args.speed, dz / distance * args.speed);
                stats
                    .walked
                    .fetch_add((step * 100.0) as u64, Ordering::Relaxed);
            }
        }
        if let Some(height) = height_at(terrain, x, z) {
            last_y = height + surface_offset.unwrap_or(0.0);
        }
        if args.edit_rate > 0.0 && now >= next_edit {
            next_edit = now
                + Duration::from_secs_f64(
                    (rng.range(0.5, 1.5) / args.edit_rate.max(0.01)).max(0.05),
                );
            send_random_block_edit(
                &mut writer,
                &bot_uid,
                x,
                z,
                terrain,
                surface_offset.unwrap_or(0.0),
                &mut rng,
                args.edit_radius,
                place_block_id,
                stats,
            )
            .await?;
        }
        let yaw_scaled = ((yaw.rem_euclid(std::f64::consts::TAU)) * 1024.0) as i32;
        let position = proto::EntityPosition {
            entity_id: Some(bot_entity_id),
            x: Some((x * 16_384.0) as i64),
            y: Some((last_y * 16_384.0) as i64),
            z: Some((z * 16_384.0) as i64),
            yaw: Some(yaw_scaled),
            pitch: Some(0),
            body_yaw: Some(yaw_scaled),
            head_yaw: Some(yaw_scaled),
            head_pitch: Some(0),
            // Forward control bit: the client derives the other players'
            // walk/idle animations from this field.
            controls: Some(if moving { 1 } else { 0 }),
            motion_x: Some((motion.0 * 16_384.0) as i64),
            motion_y: Some(0),
            motion_z: Some((motion.1 * 16_384.0) as i64),
            // The bot never processes the server's positionVersionNumber
            // attribute or teleport packets, so echo a version that can never
            // be stale. Without it the join teleport (version 1) makes the
            // server reject every later bot position and streaming freezes.
            position_version: Some(i32::MAX),
            ..Default::default()
        };
        if args.udp && udp_ready.load(Ordering::Acquire) {
            if let Some(socket) = &udp_socket {
                let packet = proto::UdpPacket {
                    id: Some(2),
                    entity_position: Some(position),
                    ..Default::default()
                };
                let _ = socket.send(&packet.encode_to_vec()).await;
                continue;
            }
        }
        let packet = proto::Client {
            id: Some(proto::client_id::UDP_PACKET),
            udp_packet: Some(proto::UdpPacket {
                entity_position: Some(position),
                ..Default::default()
            }),
            ..Default::default()
        };
        send_client(&mut writer, &packet).await?;
    }
}

async fn read_load_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Option<(usize, Option<Vec<u8>>)>> {
    let mut header = [0u8; 4];
    let first = reader.read(&mut header[..1]).await?;
    if first == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..]).await?;
    let signed = i32::from_be_bytes(header);
    let compressed = signed < 0;
    let len = (signed & 0x7fff_ffff) as usize;
    if len > MAX_LOAD_FRAME {
        anyhow::bail!("server frame too large: {len}");
    }
    let wire_len = len + 4;
    if len > DECODE_LIMIT {
        // Discard without materializing. Join-time ServerAssets and chunk
        // batches are much larger than the protocol control packets we need.
        let mut remaining = len;
        let mut buffer = [0u8; 16 * 1024];
        while remaining > 0 {
            let chunk = remaining.min(buffer.len());
            let read = reader.read(&mut buffer[..chunk]).await?;
            if read == 0 {
                anyhow::bail!("connection closed while discarding a frame");
            }
            remaining -= read;
        }
        return Ok(Some((wire_len, None)));
    }

    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    let payload = if compressed {
        // Cap decompression; anything that exceeds the cap is a world asset,
        // not a control packet, so it is safe to discard for load purposes.
        zstd::bulk::decompress(&body, MAX_DECODED).ok()
    } else {
        Some(body)
    };
    Ok(Some((wire_len, payload)))
}

async fn send_client<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    packet: &proto::Client,
) -> Result<()> {
    let payload = packet.encode_to_vec();
    let frame = encode_frame(&payload, false, COMPRESSION_THRESHOLD)?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

fn raise_fd_limit() -> (u64, u64) {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return (0, 0);
    }
    let hard = limit.rlim_max as u64;
    let soft = limit.rlim_cur as u64;
    let target = if hard == libc::RLIM_INFINITY as libc::rlim_t {
        1_048_576
    } else {
        hard.min(1_048_576)
    };
    if soft >= target {
        return (soft, hard);
    }
    let updated = libc::rlimit {
        rlim_cur: target as libc::rlim_t,
        rlim_max: limit.rlim_max,
    };
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &updated) } == 0 {
        (target, hard)
    } else {
        (soft, hard)
    }
}
