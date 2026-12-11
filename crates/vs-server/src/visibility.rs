//! Spatial interest management and observer-sharded position snapshots.
//!
//! The world keeps authoritative player handles. This module contains the
//! read-only scaling path:
//!
//! 1. one ticker publishes an immutable snapshot of all ready players and
//!    pre-encodes each changed `EntityPosition` once per tick,
//! 2. observer workers are sharded by client id; each owns the visible set of
//!    its clients and never touches mutable world state,
//! 3. a worker emits `PlayerData`, `EntitySpawn`, `EntityDespawn` and one
//!    batched `BulkEntityPosition` frame per observer,
//! 4. frames are written to the connection's bounded queue, where stale
//!    snapshots coalesce.
//!
//! No global lock is taken on the movement path. Position reads are atomics;
//! the only shared mutable state is each connection's bounded queue.
//!
//! Player positions are delivered as individual `UdpPacket{Id=5}` messages
//! and non-player entities are batched into `UdpPacket{Id=4}` datagrams of at
//! most eight entries, matching the official server. Clients that requested
//! TCP fallback receive the same payloads wrapped in `Server{Id=79}` frames.

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::Duration;

use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

use crate::config::Config;
use crate::generic_entities::GenericEntityManager;
use crate::item_entities::EntityManager;
use crate::metrics::Metrics;
use crate::mobs::MobManager;
use crate::outbound::Outbound;
use crate::packets;
use crate::positions::{
    EntityKind, EntitySnapshot, PositionQueue, PositionTransport, QueuedAnimation, QueuedAttribute,
    QueuedPosition, MAX_TRACKED_ENTITIES, POSITION_TTL,
};
use crate::projectiles::ProjectileManager;
use crate::world::{PlayerHandle, Position, World};

const SCALE: f64 = 16_384.0;
const ROT_SCALE: f32 = 1024.0;
/// Existing visible players stay until this factor beyond the tracking range.
const HYSTERESIS: f64 = 1.15;
#[derive(Clone)]
struct EntitySource {
    items: Arc<EntityManager>,
    mobs: Arc<MobManager>,
    generic: Arc<GenericEntityManager>,
    projectiles: Arc<ProjectileManager>,
}

impl EntitySource {
    fn snapshots(&self) -> Vec<EntitySnapshot> {
        let mut out = self.items.network_snapshots();
        out.extend(self.mobs.network_snapshots());
        out.extend(self.generic.network_snapshots());
        out.extend(self.projectiles.network_snapshots());
        out
    }

    fn spawn_frame(&self, kind: EntityKind, entity_id: i64) -> Option<Arc<[u8]>> {
        match kind {
            EntityKind::Item => self.items.spawn_frame(entity_id),
            EntityKind::Mob => self.mobs.spawn_frame(entity_id),
            EntityKind::Generic => self.generic.spawn_frame(entity_id),
            EntityKind::Projectile => self.projectiles.spawn_frame(entity_id),
        }
    }

    fn animation_payload(&self, kind: EntityKind, entity_id: i64) -> Option<Vec<u8>> {
        match kind {
            EntityKind::Mob => self.mobs.animation_payload(entity_id),
            _ => None,
        }
    }
}

struct TickSnapshot {
    tick: i32,
    players: Vec<Arc<PlayerHandle>>,
    /// All live non-player entities, used for per-observer tracking.
    tracked_entities: Vec<EntitySnapshot>,
    /// Entity id -> pre-encoded `EntityPosition` payload for this tick.
    player_positions: HashMap<i64, Arc<[u8]>>,
    /// Moving non-player entities within the tracking radius, pre-encoded.
    entity_positions: Vec<QueuedPosition>,
    /// Entity id -> full watched-attributes update frame (Server id 37).
    attr_updates: HashMap<i64, Arc<[u8]>>,
    /// Entity id -> remote PlayerData update frame (equipment/inventory).
    data_updates: HashMap<i64, Arc<[u8]>>,
    /// Non-player watched-attribute updates waiting for batching.
    attribute_updates: HashMap<i64, QueuedAttribute>,
    /// Non-player `EntityAnims` animation payloads waiting for batching.
    animation_updates: HashMap<i64, QueuedAnimation>,
    /// `EntityDebugMode` debug-attribute trees waiting for batching.
    debug_updates: HashMap<i64, Vec<u8>>,
    /// Changed player tag masks (server id 55 on the EntityAnims channel).
    tag_updates: HashMap<i64, [u64; 4]>,
}

#[derive(Clone, Copy)]
struct WorkerConfig {
    visible_players: usize,
    tracking_range: i32,
    cell_size: i32,
    compress: bool,
}

pub struct VisibilityHub {
    #[allow(dead_code)]
    senders: Vec<SyncSender<Arc<TickSnapshot>>>,
}

impl VisibilityHub {
    /// Start the ticker and `worker_count` observer threads.
    pub fn start(
        world: Arc<World>,
        config: &Config,
        metrics: Arc<Metrics>,
        positions: Arc<PositionTransport>,
        position_queue: Arc<PositionQueue>,
        items: Arc<EntityManager>,
        mobs: Arc<MobManager>,
        generic: Arc<GenericEntityManager>,
        projectiles: Arc<ProjectileManager>,
    ) -> Self {
        let entity_source = EntitySource {
            items,
            mobs,
            generic,
            projectiles,
        };
        let hz = config.snapshot_hz.clamp(1, 120);
        let worker_count = if config.snapshot_workers == 0 {
            let cores = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4);
            // Visibility fan-out is the dominant cost at high visible counts.
            // Use most of the machine for snapshot workers instead of only a
            // quarter; the Tokio runtime is mostly waiting on I/O.
            (cores * 3 / 4).clamp(1, 32)
        } else {
            config.snapshot_workers.clamp(1, 64)
        };
        metrics
            .snapshot_workers
            .store(worker_count as u64, Ordering::Relaxed);
        let worker_config = WorkerConfig {
            visible_players: config.visible_players.max(1),
            tracking_range: config.tracking_range.max(1),
            cell_size: config.cell_size.max(8),
            compress: config.compress_packets(),
        };

        info!(
            "visibility: {worker_count} snapshot worker(s), {hz} Hz, cap {} players, tracking {} blocks",
            worker_config.visible_players, worker_config.tracking_range
        );
        let topology = Topology::discover();
        if config.pin_cores {
            info!("visibility: core pinning enabled; {}", topology.describe());
        }

        let mut senders = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let (tx, rx) = sync_channel::<Arc<TickSnapshot>>(4);
            senders.push(tx);
            let pin_cpu = config
                .pin_cores
                .then(|| topology.pin_order[index % topology.pin_order.len()]);
            let worker_metrics = Arc::clone(&metrics);
            let worker_positions = Arc::clone(&positions);
            let worker_entities = entity_source.clone();
            std::thread::Builder::new()
                .name(format!("vs-vis-{index}"))
                .spawn(move || {
                    if let Some(cpu) = pin_cpu {
                        pin_current_thread(cpu);
                    }
                    run_worker(
                        index,
                        worker_count,
                        rx,
                        worker_config,
                        worker_metrics,
                        worker_positions,
                        worker_entities,
                    )
                })
                .expect("spawn visibility worker");
        }

        let ticker_senders = senders.clone();
        tokio::spawn(async move {
            run_ticker(
                world,
                ticker_senders,
                hz,
                metrics,
                position_queue,
                entity_source,
            )
            .await;
        });

        Self { senders }
    }
}

async fn run_ticker(
    world: Arc<World>,
    senders: Vec<SyncSender<Arc<TickSnapshot>>>,
    hz: u32,
    metrics: Arc<Metrics>,
    queue: Arc<PositionQueue>,
    entity_source: EntitySource,
) {
    let mut interval = tokio::time::interval(Duration::from_secs_f64(1.0 / hz as f64));
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_positions: HashMap<i32, Position> = HashMap::default();
    let mut last_position_version: HashMap<i32, i32> = HashMap::default();
    let mut last_attributes: HashMap<i32, u64> = HashMap::default();
    let mut last_data: HashMap<i32, u64> = HashMap::default();
    let mut last_tags: HashMap<i32, [u64; 4]> = HashMap::default();
    let mut dropped = 0u64;

    loop {
        interval.tick().await;
        let players = world.players();
        let tick = world.next_tick();

        // Client-originated player positions are already encoded by the UDP
        // input handler or the TCP fallback handler. Server-side moves
        // (teleports, corrections, respawns) are detected below and encoded
        // here as a safety net.
        let queued_players: HashMap<i64, QueuedPosition> = queue
            .take_players()
            .into_iter()
            .filter(|(_, queued)| queued.queued.elapsed() <= POSITION_TTL)
            .collect();
        let entity_positions: Vec<QueuedPosition> = queue
            .take_entities()
            .into_values()
            .filter(|queued| queued.queued.elapsed() <= POSITION_TTL)
            .collect();
        let mut player_positions: HashMap<i64, Arc<[u8]>> =
            HashMap::with_capacity_and_hasher(queued_players.len(), Default::default());
        for (entity_id, queued) in queued_players {
            player_positions.insert(entity_id, queued.payload);
        }

        let tracked_entities = entity_source.snapshots();
        let attribute_updates: HashMap<i64, QueuedAttribute> = queue
            .take_attributes()
            .into_iter()
            .filter(|(_, update)| update.queued.elapsed() <= POSITION_TTL)
            .collect();
        let debug_updates = queue.take_debug_attributes();
        let animation_updates: HashMap<i64, QueuedAnimation> = queue
            .take_animations()
            .into_iter()
            .filter(|(_, update)| update.queued.elapsed() <= POSITION_TTL)
            .collect();
        let mut attr_updates = HashMap::default();
        let mut data_updates = HashMap::default();
        let mut tag_updates = HashMap::default();
        for player in &players {
            if !player.is_ready() {
                continue;
            }
            let attributes_version = player.attributes_version();
            if last_attributes.get(&player.client_id) != Some(&attributes_version) {
                last_attributes.insert(player.client_id, attributes_version);
                if let Some(frame) = player.attributes_frame() {
                    attr_updates.insert(player.entity_id, frame);
                }
            }
            let data_version = player.data_version();
            if let Some(previous) = last_data.get(&player.client_id) {
                if *previous != data_version {
                    last_data.insert(player.client_id, data_version);
                    data_updates.insert(player.entity_id, player.player_data_frame());
                }
            } else {
                last_data.insert(player.client_id, data_version);
            }

            let position = player.position();
            let position_version = player.position_version.load(Ordering::Relaxed);
            let changed = last_positions.get(&player.client_id) != Some(&position);
            let version_changed = last_position_version
                .get(&player.client_id)
                .is_some_and(|previous| *previous != position_version);
            if !player_positions.contains_key(&player.entity_id) && (changed || version_changed) {
                let payload = player.position_entry_payload(tick, version_changed);
                player_positions.insert(player.entity_id, payload.into());
            }
            last_positions.insert(player.client_id, position);
            last_position_version.insert(player.client_id, position_version);
            let tags = player.tags();
            if last_tags.insert(player.client_id, tags) != Some(tags) {
                tag_updates.insert(player.entity_id, tags);
            }
        }

        if last_positions.len() > players.len() {
            let ids: HashSet<i32> = players.iter().map(|player| player.client_id).collect();
            last_positions.retain(|client_id, _| ids.contains(client_id));
            last_attributes.retain(|client_id, _| ids.contains(client_id));
            last_data.retain(|client_id, _| ids.contains(client_id));
            last_position_version.retain(|client_id, _| ids.contains(client_id));
            last_tags.retain(|client_id, _| ids.contains(client_id));
        }

        let snapshot = Arc::new(TickSnapshot {
            tick,
            players,
            player_positions,
            entity_positions,
            tracked_entities,
            attr_updates,
            data_updates,
            attribute_updates,
            animation_updates,
            debug_updates: debug_updates.into_iter().collect(),
            tag_updates,
        });
        metrics.snapshots.fetch_add(1, Ordering::Relaxed);
        metrics.moved_entries.fetch_add(
            (snapshot.player_positions.len() + snapshot.entity_positions.len()) as u64,
            Ordering::Relaxed,
        );
        for sender in &senders {
            match sender.try_send(Arc::clone(&snapshot)) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    metrics.dropped_ticks.fetch_add(1, Ordering::Relaxed);
                    dropped += 1;
                    if dropped % 100 == 1 {
                        warn!("visibility worker backlog: dropped {dropped} tick snapshots");
                    }
                }
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
    }
}

fn run_worker(
    index: usize,
    worker_count: usize,
    rx: Receiver<Arc<TickSnapshot>>,
    config: WorkerConfig,
    metrics: Arc<Metrics>,
    positions: Arc<PositionTransport>,
    entity_source: EntitySource,
) {
    let cell_size = config.cell_size;
    let tracking_sq = (config.tracking_range as f64).powi(2);
    let keep_sq = ((config.tracking_range as f64) * HYSTERESIS).powi(2);
    let cell_radius =
        ((config.tracking_range as f64 * HYSTERESIS) / cell_size as f64).ceil() as i32;
    let tracked_cell_radius = ((128.0 * HYSTERESIS) / cell_size as f64).ceil() as i32;
    let mut observers: HashMap<i32, ObserverState> = HashMap::default();
    let mut candidates: Vec<(f64, usize)> = Vec::new();
    let mut selected: Vec<usize> = Vec::with_capacity(config.visible_players);
    let mut selected_distance: Vec<f64> = Vec::with_capacity(config.visible_players);
    let mut chosen: HashSet<i64> =
        HashSet::with_capacity_and_hasher(config.visible_players, Default::default());
    let mut removed: Vec<i64> = Vec::new();
    let mut added: Vec<usize> = Vec::new();
    let mut tracked_candidates: Vec<(f64, usize)> = Vec::new();
    let mut tracked_selected: Vec<(f64, usize)> = Vec::new();
    let mut tracked_chosen: HashSet<i64> = HashSet::default();
    let mut tracked_next: HashSet<i64> = HashSet::default();
    let mut tracked_spawned: Vec<usize> = Vec::new();
    let mut tracked_despawned: Vec<i64> = Vec::new();
    // Entity id -> index into `snapshot.entity_positions`. Indices instead of
    // `Arc` clones: every observer touches every nearby payload each snapshot,
    // and the shared refcounts bounced between the visibility workers.
    let mut entity_positions: HashMap<i64, u32> = HashMap::default();
    // Tracked entity index -> payload index (`u32::MAX`: no update this
    // tick), resolved once per snapshot instead of once per observer.
    let mut tracked_payload: Vec<u32> = Vec::new();
    let mut animation_payloads: Vec<Arc<[u8]>> = Vec::new();

    while let Ok(snapshot) = rx.recv() {
        // Rebuild the spatial grids for this tick. They only contain ready
        // players/entities, so loading clients never become visible.
        let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::default();
        let mut tracked_grid: HashMap<(i32, i32), Vec<usize>> = HashMap::default();
        let mut ready_ids: HashSet<i32> = HashSet::default();
        for (idx, player) in snapshot.players.iter().enumerate() {
            if !player.is_ready() {
                continue;
            }
            ready_ids.insert(player.client_id);
            let position = player.position();
            let cell = (
                (position.x.floor() as i32).div_euclid(cell_size),
                (position.z.floor() as i32).div_euclid(cell_size),
            );
            grid.entry(cell).or_default().push(idx);
        }
        for (idx, entity) in snapshot.tracked_entities.iter().enumerate() {
            let cell = (
                (entity.position.x.floor() as i32).div_euclid(cell_size),
                (entity.position.z.floor() as i32).div_euclid(cell_size),
            );
            tracked_grid.entry(cell).or_default().push(idx);
        }
        entity_positions.clear();
        for (idx, queued) in snapshot.entity_positions.iter().enumerate() {
            entity_positions.insert(queued.entity_id, idx as u32);
        }
        tracked_payload.clear();
        tracked_payload.extend(snapshot.tracked_entities.iter().map(|entity| {
            entity_positions
                .get(&entity.entity_id)
                .copied()
                .unwrap_or(u32::MAX)
        }));
        observers.retain(|client_id, _| ready_ids.contains(client_id));

        for (idx, observer) in snapshot.players.iter().enumerate() {
            if !observer.is_ready()
                || (observer.client_id.rem_euclid(worker_count as i32) as usize) != index
            {
                continue;
            }
            let observer_position = observer.position();
            let cell = (
                (observer_position.x.floor() as i32).div_euclid(cell_size),
                (observer_position.z.floor() as i32).div_euclid(cell_size),
            );

            candidates.clear();
            for dz in -cell_radius..=cell_radius {
                for dx in -cell_radius..=cell_radius {
                    let Some(cell_players) = grid.get(&(cell.0 + dx, cell.1 + dz)) else {
                        continue;
                    };
                    for &candidate_idx in cell_players {
                        if candidate_idx == idx {
                            continue;
                        }
                        let candidate = &snapshot.players[candidate_idx];
                        let p = candidate.position();
                        let ddx = p.x - observer_position.x;
                        let ddy = p.y - observer_position.y;
                        let ddz = p.z - observer_position.z;
                        let distance_sq = ddx * ddx + ddy * ddy + ddz * ddz;
                        if distance_sq <= keep_sq {
                            candidates.push((distance_sq, candidate_idx));
                        }
                    }
                }
            }

            let state = observers.entry(observer.client_id).or_default();
            select_visible(
                &mut candidates,
                &state.visible,
                &snapshot.players,
                tracking_sq,
                config.visible_players,
                &mut selected,
                &mut selected_distance,
                &mut chosen,
            );

            state.next.clear();
            for &candidate_idx in &selected {
                state.next.insert(snapshot.players[candidate_idx].entity_id);
            }

            removed.clear();
            removed.extend(
                state
                    .visible
                    .iter()
                    .copied()
                    .filter(|entity_id| !state.next.contains(entity_id)),
            );
            removed.sort_unstable();

            added.clear();
            added.extend(selected.iter().copied().filter(|&candidate_idx| {
                !state
                    .visible
                    .contains(&snapshot.players[candidate_idx].entity_id)
            }));

            if !removed.is_empty() {
                metrics
                    .visibility_despawns
                    .fetch_add(removed.len() as u64, Ordering::Relaxed);
                let frame = packets::frame(
                    &packets::entity_despawn(removed.clone(), 5),
                    config.compress,
                );
                observer.outbound.push(Outbound::Frame(frame.into()));
            }

            metrics
                .visibility_spawns
                .fetch_add(added.len() as u64, Ordering::Relaxed);
            for &candidate_idx in &added {
                let player = &snapshot.players[candidate_idx];
                observer
                    .outbound
                    .push(Outbound::Frame(player.player_data_frame()));
                if let Some(frame) = player.entity_spawn_frame() {
                    observer.outbound.push(Outbound::Frame(frame));
                }
                let position = player.position();
                let frame = packets::entity_spawn_position_frame(
                    player.entity_id,
                    (position.x * SCALE) as i64,
                    (position.y * SCALE) as i64,
                    (position.z * SCALE) as i64,
                    (position.yaw * ROT_SCALE) as i32,
                    (position.pitch * ROT_SCALE) as i32,
                    snapshot.tick,
                );
                observer.outbound.push(Outbound::Frame(frame.into()));
            }

            std::mem::swap(&mut state.visible, &mut state.next);

            // ---- non-player entity tracking -------------------------------
            tracked_candidates.clear();
            for dz in -tracked_cell_radius..=tracked_cell_radius {
                for dx in -tracked_cell_radius..=tracked_cell_radius {
                    let Some(cell_entities) = tracked_grid.get(&(cell.0 + dx, cell.1 + dz)) else {
                        continue;
                    };
                    for &entity_idx in cell_entities {
                        let entity = &snapshot.tracked_entities[entity_idx];
                        let ddx = entity.position.x - observer_position.x;
                        let ddy = entity.position.y - observer_position.y;
                        let ddz = entity.position.z - observer_position.z;
                        let distance_sq = ddx * ddx + ddy * ddy + ddz * ddz;
                        let range = entity.range.min(config.tracking_range as f64) * HYSTERESIS;
                        if distance_sq <= range * range {
                            tracked_candidates.push((distance_sq, entity_idx));
                        }
                    }
                }
            }
            let cap = MAX_TRACKED_ENTITIES.saturating_sub(state.visible.len());
            select_tracked(
                &mut tracked_candidates,
                &snapshot.tracked_entities,
                &state.tracked_entities,
                cap,
                &mut tracked_selected,
                &mut tracked_chosen,
            );

            tracked_spawned.clear();
            tracked_spawned.extend(tracked_selected.iter().copied().filter_map(
                |(_, entity_idx)| {
                    let entity = &snapshot.tracked_entities[entity_idx];
                    (!state.tracked_entities.contains(&entity.entity_id)).then_some(entity_idx)
                },
            ));
            // Steady state: nothing new and the same count means the tracked
            // set is unchanged, so skip rebuilding it and the despawn diff.
            let tracked_changed = !tracked_spawned.is_empty()
                || tracked_selected.len() != state.tracked_entities.len();
            if tracked_changed {
                tracked_next.clear();
                for &(_, entity_idx) in &tracked_selected {
                    tracked_next.insert(snapshot.tracked_entities[entity_idx].entity_id);
                }

                tracked_despawned.clear();
                tracked_despawned.extend(
                    state
                        .tracked_entities
                        .iter()
                        .copied()
                        .filter(|entity_id| !tracked_next.contains(entity_id)),
                );
                tracked_despawned.sort_unstable();
                if !tracked_despawned.is_empty() {
                    let frame = packets::frame(
                        &packets::entity_despawn(tracked_despawned.clone(), 5),
                        config.compress,
                    );
                    observer.outbound.push(Outbound::Frame(frame.into()));
                }
            }

            for &entity_idx in &tracked_spawned {
                let entity = &snapshot.tracked_entities[entity_idx];
                if !entity.spawn_already_broadcast {
                    if let Some(frame) = entity_source.spawn_frame(entity.kind, entity.entity_id) {
                        observer.outbound.push(Outbound::Frame(frame));
                    }
                }
                if let Some(payload) =
                    entity_source.animation_payload(entity.kind, entity.entity_id)
                {
                    let frame: Arc<[u8]> =
                        packets::frame(&packets::custom_packet(1, 0, payload), config.compress)
                            .into();
                    observer.outbound.push(Outbound::Frame(frame));
                }
            }
            if tracked_changed {
                std::mem::swap(&mut state.tracked_entities, &mut tracked_next);
            }

            if !snapshot.attr_updates.is_empty() {
                for entity_id in &state.visible {
                    if let Some(frame) = snapshot.attr_updates.get(entity_id) {
                        observer.outbound.push(Outbound::Frame(Arc::clone(frame)));
                    }
                }
            }
            if !snapshot.data_updates.is_empty() {
                for entity_id in &state.visible {
                    if let Some(frame) = snapshot.data_updates.get(entity_id) {
                        observer.outbound.push(Outbound::Frame(Arc::clone(frame)));
                    }
                }
            }
            if !snapshot.tag_updates.is_empty() {
                for entity_id in &state.visible {
                    if let Some(tags) = snapshot.tag_updates.get(entity_id) {
                        let payload = packets::entity_tag_payload(*entity_id, *tags);
                        let frame: Arc<[u8]> =
                            packets::frame(&packets::custom_packet(1, 2, payload), config.compress)
                                .into();
                        observer.outbound.push(Outbound::Frame(frame));
                    }
                }
            }

            // Non-player attribute updates are batched into server id 60 for
            // exactly the entities this observer currently tracks.
            let mut full_updates = Vec::new();
            let mut partial_updates = Vec::new();
            for entity_id in &state.tracked_entities {
                if let Some(update) = snapshot.attribute_updates.get(entity_id) {
                    if let Some(full) = update.full.clone() {
                        full_updates.push(full);
                    }
                    if let Some(partial) = update.partial.clone() {
                        partial_updates.push(partial);
                    }
                }
            }
            if !full_updates.is_empty() || !partial_updates.is_empty() {
                let frame: Arc<[u8]> = packets::frame(
                    &packets::entity_bulk_attributes(full_updates, partial_updates),
                    config.compress,
                )
                .into();
                observer.outbound.push(Outbound::Frame(frame));
            }

            // `EntityDebugMode`: debug attributes of tracked entities go out
            // as one `BulkEntityDebugAttributes` (server id 62).
            if !snapshot.debug_updates.is_empty() {
                let debug: Vec<vs_proto::EntityAttributes> = state
                    .tracked_entities
                    .iter()
                    .filter_map(|entity_id| {
                        snapshot.debug_updates.get(entity_id).map(|data| {
                            vs_proto::EntityAttributes {
                                entity_id: Some(*entity_id),
                                data: Some(data.clone()),
                            }
                        })
                    })
                    .collect();
                if !debug.is_empty() {
                    let frame: Arc<[u8]> = packets::frame(
                        &packets::entity_bulk_debug_attributes(debug),
                        config.compress,
                    )
                    .into();
                    observer.outbound.push(Outbound::Frame(frame));
                }
            }

            // Vanilla sends each other player's position as a single
            // `UdpPacket{Id=5}` (`HandlePlayerPosition`), while only non-player
            // entities go through the `Id=4` bulk batch.
            let single_entries: Vec<&[u8]> = selected
                .iter()
                .filter_map(|&candidate_idx| {
                    let player = &snapshot.players[candidate_idx];
                    snapshot
                        .player_positions
                        .get(&player.entity_id)
                        .map(|entry| &entry[..])
                })
                .collect();

            animation_payloads.clear();
            let mut bulk_entries: Vec<&[u8]> = Vec::with_capacity(tracked_selected.len());
            for &(_, entity_idx) in &tracked_selected {
                let entity = &snapshot.tracked_entities[entity_idx];
                if !tracked_spawned.contains(&entity_idx) {
                    let payload_idx = tracked_payload[entity_idx];
                    if payload_idx != u32::MAX {
                        bulk_entries.push(&snapshot.entity_positions[payload_idx as usize].payload);
                        if bulk_entries.len() >= MAX_TRACKED_ENTITIES {
                            break;
                        }
                    }
                }
                if let Some(animation) = snapshot.animation_updates.get(&entity.entity_id) {
                    animation_payloads.push(Arc::clone(&animation.payload));
                }
            }
            if !animation_payloads.is_empty() {
                let payload = packets::bulk_animation_payload(&animation_payloads);
                let frame: Arc<[u8]> =
                    packets::frame(&packets::custom_packet(1, 1, payload), config.compress).into();
                observer.outbound.push(Outbound::Frame(frame));
            }
            if !bulk_entries.is_empty() {
                metrics.bulk_frames.fetch_add(1, Ordering::Relaxed);
                metrics
                    .bulk_entries
                    .fetch_add(bulk_entries.len() as u64, Ordering::Relaxed);
            }
            positions.send_observer_positions(observer, &single_entries, &bulk_entries);
        }
    }
}

/// Select the non-player tracked set for one observer.
fn select_tracked(
    candidates: &mut Vec<(f64, usize)>,
    entities: &[EntitySnapshot],
    previous: &HashSet<i64>,
    cap: usize,
    selected: &mut Vec<(f64, usize)>,
    chosen: &mut HashSet<i64>,
) {
    selected.clear();
    chosen.clear();
    // Fast path: when every candidate fits under the cap, nothing competes
    // for a slot, so the selection is the same set without sorting: tracked
    // entities still inside the hysteresis range plus everything within the
    // normal range. The grid query yields each entity once.
    if candidates.len() <= cap {
        for &(distance_sq, idx) in candidates.iter() {
            let entity = &entities[idx];
            if distance_sq <= entity.range * entity.range
                || (distance_sq <= (entity.range * HYSTERESIS).powi(2)
                    && previous.contains(&entity.entity_id))
            {
                selected.push((distance_sq, idx));
            }
        }
        return;
    }
    candidates.sort_unstable_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| entities[a.1].entity_id.cmp(&entities[b.1].entity_id))
    });

    for &(distance_sq, idx) in candidates.iter() {
        if selected.len() >= cap {
            break;
        }
        let entity = &entities[idx];
        let keep_sq = (entity.range * HYSTERESIS).powi(2);
        if previous.contains(&entity.entity_id) && distance_sq <= keep_sq {
            chosen.insert(entity.entity_id);
            selected.push((distance_sq, idx));
        }
    }
    for &(distance_sq, idx) in candidates.iter() {
        if selected.len() >= cap {
            break;
        }
        let entity = &entities[idx];
        if distance_sq <= entity.range * entity.range && chosen.insert(entity.entity_id) {
            selected.push((distance_sq, idx));
        }
    }
}

#[derive(Default)]
struct ObserverState {
    visible: HashSet<i64>,
    next: HashSet<i64>,
    tracked_entities: HashSet<i64>,
}

/// Choose the visible set for one observer.
///
/// `candidates` holds `(distance_sq, player_index)` within the hysteresis
/// radius, sorted in place. Existing visible players keep their slot; new
/// players fill empty slots or displace a clearly farther player. This avoids
/// spawn/despawn churn when players hover around the cap boundary.
fn select_visible(
    candidates: &mut Vec<(f64, usize)>,
    previous: &HashSet<i64>,
    players: &[Arc<PlayerHandle>],
    tracking_sq: f64,
    cap: usize,
    selected: &mut Vec<usize>,
    selected_distance: &mut Vec<f64>,
    chosen: &mut HashSet<i64>,
) {
    selected.clear();
    selected_distance.clear();
    chosen.clear();

    // Fast path for dense worlds: when every candidate fits under the visible
    // cap, no distance sorting or replacement is necessary. This is the
    // common case with a high cap (e.g. cap 1000 with 1000 players in range).
    if candidates.len() <= cap {
        for &(distance_sq, idx) in candidates.iter() {
            if distance_sq <= tracking_sq || previous.contains(&players[idx].entity_id) {
                selected.push(idx);
            }
        }
        return;
    }

    candidates.sort_unstable_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| players[a.1].entity_id.cmp(&players[b.1].entity_id))
    });

    // Keep currently visible players first. They are already inside the
    // hysteresis radius because the grid query filtered candidates.
    for &(distance_sq, idx) in candidates.iter() {
        if selected.len() >= cap {
            break;
        }
        let entity_id = players[idx].entity_id;
        if previous.contains(&entity_id) && chosen.insert(entity_id) {
            selected.push(idx);
            selected_distance.push(distance_sq);
        }
    }

    // Fill remaining slots with the nearest other candidates inside the
    // normal tracking range.
    for &(distance_sq, idx) in candidates.iter() {
        if selected.len() >= cap {
            break;
        }
        if distance_sq > tracking_sq {
            break;
        }
        let entity_id = players[idx].entity_id;
        if chosen.insert(entity_id) {
            selected.push(idx);
            selected_distance.push(distance_sq);
        }
    }

    // If the set is full, a newcomer that is clearly closer displaces the
    // farthest kept player. Candidates are sorted, so the first candidate that
    // does not beat the farthest kept player ends the scan.
    if selected.len() >= cap {
        let mut replacements = 0;
        for &(distance_sq, idx) in candidates.iter() {
            if replacements >= 16 || distance_sq > tracking_sq {
                break;
            }
            let entity_id = players[idx].entity_id;
            if chosen.contains(&entity_id) {
                continue;
            }
            let Some(farthest_pos) = selected_distance
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(pos, _)| pos)
            else {
                break;
            };
            let farthest_sq = selected_distance[farthest_pos];
            if distance_sq * 10.0 >= farthest_sq * 8.0 {
                break;
            }
            let displaced = selected[farthest_pos];
            chosen.remove(&players[displaced].entity_id);
            selected[farthest_pos] = idx;
            selected_distance[farthest_pos] = distance_sq;
            chosen.insert(entity_id);
            replacements += 1;
        }
    }
}

/// CPU topology used for optional worker pinning.
///
/// `pin_order` interleaves NUMA nodes so consecutive workers land on different
/// nodes first. The I/O runtime is expected to be placed with `taskset` /
/// `numactl`; these helpers only cover the dedicated visibility threads.
struct Topology {
    pin_order: Vec<usize>,
    description: String,
}

impl Topology {
    fn discover() -> Self {
        let affinity = available_cores();
        let nodes = read_numa_nodes();
        let mut by_node: Vec<Vec<usize>> = Vec::new();
        for node_cpus in &nodes {
            let local: Vec<usize> = node_cpus
                .iter()
                .copied()
                .filter(|cpu| affinity.contains(cpu))
                .collect();
            if !local.is_empty() {
                by_node.push(local);
            }
        }

        let mut pin_order = Vec::new();
        if by_node.is_empty() {
            pin_order.extend(affinity.iter().copied());
        } else {
            let mut round = 0;
            while pin_order.len() < affinity.len() {
                let mut added = false;
                for node in &by_node {
                    if let Some(cpu) = node.get(round) {
                        if !pin_order.contains(cpu) {
                            pin_order.push(*cpu);
                            added = true;
                        }
                    }
                }
                if !added {
                    break;
                }
                round += 1;
            }
            for cpu in &affinity {
                if !pin_order.contains(cpu) {
                    pin_order.push(*cpu);
                }
            }
        }
        if pin_order.is_empty() {
            pin_order.push(0);
        }

        let description = if nodes.is_empty() {
            format!("{} cpu(s) visible, no NUMA sysfs", affinity.len())
        } else {
            let nodes: Vec<String> = nodes
                .iter()
                .enumerate()
                .map(|(index, cpus)| format!("node{index}={cpus:?}"))
                .collect();
            format!(
                "{} cpu(s) visible, {} NUMA node(s): {}",
                affinity.len(),
                nodes.len(),
                nodes.join(", ")
            )
        };
        Self {
            pin_order,
            description,
        }
    }

    fn describe(&self) -> &str {
        &self.description
    }
}

fn available_cores() -> Vec<usize> {
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::cpu_set_t>();
    let result = unsafe { libc::sched_getaffinity(0, size, &mut set) };
    if result != 0 {
        return (0..std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1))
            .collect();
    }
    (0..libc::CPU_SETSIZE as usize)
        .filter(|cpu| unsafe { libc::CPU_ISSET(*cpu, &set) })
        .collect()
}

fn pin_current_thread(cpu: usize) {
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        libc::CPU_SET(cpu, &mut set);
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
    }
}

fn read_numa_nodes() -> Vec<Vec<usize>> {
    let base = std::path::Path::new("/sys/devices/system/node");
    let online = match std::fs::read_to_string(base.join("online")) {
        Ok(text) => text,
        Err(_) => return Vec::new(),
    };
    let mut nodes = Vec::new();
    for node in parse_cpu_list(online.trim()) {
        let path = base.join(format!("node{node}/cpulist"));
        if let Ok(text) = std::fs::read_to_string(path) {
            nodes.push(parse_cpu_list(text.trim()));
        }
    }
    nodes
}

fn parse_cpu_list(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start, end)) = part.split_once('-') {
            if let (Ok(start), Ok(end)) = (start.parse::<usize>(), end.parse::<usize>()) {
                out.extend(start..=end);
            }
        } else if let Ok(cpu) = part.parse::<usize>() {
            out.push(cpu);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::OutboundQueue;
    use std::sync::atomic::Ordering;

    fn player(client_id: i32, x: f64) -> Arc<PlayerHandle> {
        let handle = Arc::new(PlayerHandle::new(
            client_id,
            client_id as i64 + 100,
            format!("p{client_id}"),
            format!("uid-{client_id}"),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Vec::new().into(),
            Vec::new().into(),
            None,
            Position {
                x,
                y: 0.0,
                z: 0.0,
                yaw: 0.0,
                pitch: 0.0,
            },
            crate::world::PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        handle.ready.store(true, Ordering::Release);
        handle
    }

    #[test]
    fn tracked_entities_keep_hysteresis_and_fill_nearest_new_ones() {
        let entities = vec![
            EntitySnapshot {
                entity_id: 10,
                position: Position {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                range: 128.0,
                kind: EntityKind::Mob,
                spawn_already_broadcast: false,
            },
            EntitySnapshot {
                entity_id: 11,
                position: Position {
                    x: 130.0,
                    y: 0.0,
                    z: 0.0,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                range: 128.0,
                kind: EntityKind::Mob,
                spawn_already_broadcast: false,
            },
            EntitySnapshot {
                entity_id: 12,
                position: Position {
                    x: 20.0,
                    y: 0.0,
                    z: 0.0,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                range: 128.0,
                kind: EntityKind::Mob,
                spawn_already_broadcast: false,
            },
            EntitySnapshot {
                entity_id: 13,
                position: Position {
                    x: 400.0,
                    y: 0.0,
                    z: 0.0,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                range: 128.0,
                kind: EntityKind::Mob,
                spawn_already_broadcast: false,
            },
        ];
        let previous: HashSet<i64> = [11].into_iter().collect();
        // Entity 11 is beyond the normal 128 range but inside the 1.15
        // hysteresis; 12 is a new entity inside range; 13 is outside both.
        let mut candidates = vec![(130.0 * 130.0, 1), (20.0 * 20.0, 2), (400.0 * 400.0, 3)];
        let mut selected = Vec::new();
        let mut chosen = HashSet::default();
        select_tracked(
            &mut candidates,
            &entities,
            &previous,
            10,
            &mut selected,
            &mut chosen,
        );
        let ids: Vec<i64> = selected
            .iter()
            .map(|(_, idx)| entities[*idx].entity_id)
            .collect();
        assert_eq!(ids, vec![11, 12]);
    }

    #[test]
    fn cap_selects_nearest_players() {
        let players: Vec<_> = (1..=10).map(|i| player(i, i as f64 * 10.0)).collect();
        let previous = HashSet::default();
        let mut candidates: Vec<(f64, usize)> = players
            .iter()
            .enumerate()
            .skip(1)
            .map(|(idx, p)| {
                let dx = p.position().x;
                (dx * dx, idx)
            })
            .collect();
        let mut selected = Vec::new();
        let mut selected_distance = Vec::new();
        let mut chosen = HashSet::default();
        select_visible(
            &mut candidates,
            &previous,
            &players,
            128.0 * 128.0,
            3,
            &mut selected,
            &mut selected_distance,
            &mut chosen,
        );
        let ids: Vec<i64> = selected.iter().map(|&idx| players[idx].entity_id).collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(ids, vec![102, 103, 104]);
    }

    #[test]
    fn fast_path_keeps_previous_outside_tracking_but_not_new_ones() {
        let players = vec![
            player(1, 0.0),
            player(2, 5.0),
            player(3, 10.0),
            player(4, 20.0),
        ];
        // Entity 102 is new and in range; 103 is new but outside tracking;
        // 104 is already visible and inside the hysteresis radius.
        let previous: HashSet<i64> = [104].into_iter().collect();
        let mut candidates = vec![(25.0, 1), (100.0, 2), (400.0, 3)];
        let mut selected = Vec::new();
        let mut selected_distance = Vec::new();
        let mut chosen = HashSet::default();
        select_visible(
            &mut candidates,
            &previous,
            &players,
            50.0,
            10,
            &mut selected,
            &mut selected_distance,
            &mut chosen,
        );
        let ids: Vec<i64> = selected.iter().map(|&idx| players[idx].entity_id).collect();
        assert_eq!(ids, vec![102, 104]);
    }

    #[test]
    fn existing_player_keeps_slot_within_hysteresis() {
        let players = vec![
            player(1, 0.0),
            player(2, 100.0),
            player(3, 110.0),
            player(4, 120.0),
        ];
        let previous: HashSet<i64> = [102, 103].into_iter().collect();
        let mut candidates = vec![(100.0 * 100.0, 1), (110.0 * 110.0, 2), (120.0 * 120.0, 3)];
        let mut selected = Vec::new();
        let mut selected_distance = Vec::new();
        let mut chosen = HashSet::default();
        select_visible(
            &mut candidates,
            &previous,
            &players,
            128.0 * 128.0,
            2,
            &mut selected,
            &mut selected_distance,
            &mut chosen,
        );
        let ids: Vec<i64> = selected.iter().map(|&idx| players[idx].entity_id).collect();
        assert_eq!(ids, vec![102, 103]);
    }
}
