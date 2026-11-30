//! Runtime metrics and the periodic terminal report.
//!
//! Counters are cumulative atomics updated on the hot paths with relaxed
//! ordering. The reporter runs once every few seconds, takes deltas, and
//! prints one compact line so the server terminal shows the live load.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::time::MissedTickBehavior;
use tracing::info;

use crate::session::ServerState;

#[derive(Default)]
pub struct Metrics {
    pub bytes_read: AtomicU64,
    pub bytes_written: AtomicU64,
    pub frames_read: AtomicU64,
    pub frames_written: AtomicU64,
    /// Visibility ticker iterations.
    pub snapshots: AtomicU64,
    /// Changed position entries encoded by the ticker.
    pub moved_entries: AtomicU64,
    /// Bulk position frames sent to observers.
    pub bulk_frames: AtomicU64,
    /// Position entries delivered inside bulk frames.
    pub bulk_entries: AtomicU64,
    pub visibility_spawns: AtomicU64,
    pub visibility_despawns: AtomicU64,
    /// Tick snapshots dropped because a visibility worker was behind.
    pub dropped_ticks: AtomicU64,
    /// Number of visibility worker threads.
    pub snapshot_workers: AtomicU64,
    /// UDP datagrams received and movement updates applied.
    pub udp_bytes_read: AtomicU64,
    pub udp_packets_read: AtomicU64,
    pub udp_bytes_written: AtomicU64,
    pub udp_packets_written: AtomicU64,
    pub udp_positions: AtomicU64,
    pub udp_custom_packets: AtomicU64,
    /// Combat and ground-item activity.
    pub player_hits: AtomicU64,
    pub player_deaths: AtomicU64,
    pub item_spawns: AtomicU64,
    pub item_pickups: AtomicU64,
}

/// Tracing target for the periodic full metrics line. The interactive console
/// filters this target from the footer and shows a compact status instead.
pub const METRICS_TARGET: &str = "vs_server::metrics_report";

/// Start the periodic `metrics:` terminal line.
///
/// `interval_secs == 0` disables the report.
pub fn spawn_reporter(state: Arc<ServerState>, interval_secs: u64) {
    if interval_secs == 0 {
        info!("metrics reporting disabled");
        return;
    }
    tokio::spawn(async move {
        // The status footer refreshes once a second; the full detailed line is
        // written to the log file at the configured interval.
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // The first tick is immediate; consume it so the first line covers a
        // real interval instead of a few microseconds.
        interval.tick().await;
        let log_every = Duration::from_secs(interval_secs);
        let mut last_log = Instant::now();
        let mut previous_bytes_read = 0u64;
        let mut previous_bytes_written = 0u64;
        let mut previous_snapshots = 0u64;
        let mut previous_moved = 0u64;
        let mut previous_bulk = 0u64;
        let mut previous_bulk_entries = 0u64;
        let mut previous_spawns = 0u64;
        let mut previous_despawns = 0u64;
        let mut previous_dropped_ticks = 0u64;
        let mut previous_udp_packets = 0u64;
        let mut previous_udp_packets_written = 0u64;
        let mut previous_ticks = process_cpu_ticks();
        let mut previous_time = Instant::now();

        loop {
            interval.tick().await;
            let now = Instant::now();
            let elapsed = now.duration_since(previous_time).as_secs_f64().max(0.001);
            previous_time = now;

            let metrics = &state.metrics;
            let bytes_read = metrics.bytes_read.load(Ordering::Relaxed);
            let bytes_written = metrics.bytes_written.load(Ordering::Relaxed);
            let snapshots = metrics.snapshots.load(Ordering::Relaxed);
            let moved = metrics.moved_entries.load(Ordering::Relaxed);
            let bulk = metrics.bulk_frames.load(Ordering::Relaxed);
            let bulk_entries = metrics.bulk_entries.load(Ordering::Relaxed);
            let spawns = metrics.visibility_spawns.load(Ordering::Relaxed);
            let despawns = metrics.visibility_despawns.load(Ordering::Relaxed);
            let dropped_ticks = metrics.dropped_ticks.load(Ordering::Relaxed);

            let read_rate = bytes_read.saturating_sub(previous_bytes_read) as f64 / elapsed;
            let write_rate = bytes_written.saturating_sub(previous_bytes_written) as f64 / elapsed;
            let snapshot_rate = snapshots.saturating_sub(previous_snapshots) as f64 / elapsed;
            let moved_rate = moved.saturating_sub(previous_moved) as f64 / elapsed;
            let bulk_rate = bulk.saturating_sub(previous_bulk) as f64 / elapsed;
            let bulk_entries_rate =
                bulk_entries.saturating_sub(previous_bulk_entries) as f64 / elapsed;
            let spawn_rate = spawns.saturating_sub(previous_spawns) as f64 / elapsed;
            let despawn_rate = despawns.saturating_sub(previous_despawns) as f64 / elapsed;
            let drop_rate = dropped_ticks.saturating_sub(previous_dropped_ticks) as f64 / elapsed;
            let udp_packets = metrics.udp_packets_read.load(Ordering::Relaxed);
            let udp_packet_rate = udp_packets.saturating_sub(previous_udp_packets) as f64 / elapsed;
            previous_udp_packets = udp_packets;
            let udp_packets_written = metrics.udp_packets_written.load(Ordering::Relaxed);
            let udp_written_rate =
                udp_packets_written.saturating_sub(previous_udp_packets_written) as f64 / elapsed;
            previous_udp_packets_written = udp_packets_written;

            previous_bytes_read = bytes_read;
            previous_bytes_written = bytes_written;
            previous_snapshots = snapshots;
            previous_moved = moved;
            previous_bulk = bulk;
            previous_bulk_entries = bulk_entries;
            previous_spawns = spawns;
            previous_despawns = despawns;
            previous_dropped_ticks = dropped_ticks;

            let players = state.world.players();
            let ready = players.iter().filter(|player| player.is_ready()).count();
            let mut queued = 0u64;
            let mut peak = 0u64;
            let mut dropped_snapshots = 0u64;
            let mut overflows = 0u64;
            for player in &players {
                queued += player.outbound.queued_bytes() as u64;
                peak = peak.max(player.outbound.high_water_bytes());
                dropped_snapshots += player.outbound.dropped_snapshots();
                if player.outbound.overflowed() {
                    overflows += 1;
                }
            }

            let ticks = process_cpu_ticks();
            let cpu_cores = ticks.saturating_sub(previous_ticks) as f64
                / clock_ticks_per_second() as f64
                / elapsed;
            previous_ticks = ticks;
            let rss_mib = resident_bytes() as f64 / 1_048_576.0;
            let fds = open_fd_count();
            let fd_limit = soft_fd_limit();

            let status = format!(
                "players {}/{} | ready {} | mobs {} | cpu {:.2} | rss {:.0}M | net {}/{} | udp {} | items {} | chunks {} | queues {}K | {:.0}Hz",
                players.len(),
                state.config.max_clients,
                ready,
                state.mobs.count(),
                cpu_cores,
                rss_mib,
                human_rate(read_rate),
                human_rate(write_rate),
                state
                    .udp
                    .as_ref()
                    .map(|udp| udp.connected_clients())
                    .unwrap_or(0),
                state.entities.item_count(),
                state.chunks.chunk_count(),
                queued / 1024,
                snapshot_rate,
            );
            crate::console_ui::set_status(&status);

            if last_log.elapsed() >= log_every {
                last_log = now;
                info!(
                    target: METRICS_TARGET,
                    "players={} ready={} mobs={} conn={}/{} | cpu={:.2}cores rss={:.0}MiB fds={}/{} | net in={} out={} | workers={} snaps={:.0}/s moved={:.0}/s bulk={:.0}/s entries={:.0}/s spawn={:.1}/s despawn={:.1}/s visdrop={:.1}/s | udp={} in={:.0}/s out={:.0}/s items={} hits={} deaths={} picks={} | queues={}KiB peak={}KiB drops={} overflow={} | chunks={}",
                players.len(),
                ready,
                state.mobs.count(),
                state.active_connections(),
                state.config.max_clients,
                cpu_cores,
                rss_mib,
                fds,
                fd_limit,
                human_rate(read_rate),
                human_rate(write_rate),
                metrics.snapshot_workers.load(Ordering::Relaxed),
                snapshot_rate,
                moved_rate,
                bulk_rate,
                bulk_entries_rate,
                spawn_rate,
                despawn_rate,
                drop_rate,
                state
                    .udp
                    .as_ref()
                    .map(|udp| udp.connected_clients())
                    .unwrap_or(0),
                udp_packet_rate,
                udp_written_rate,
                state.entities.item_count(),
                metrics.player_hits.load(Ordering::Relaxed),
                metrics.player_deaths.load(Ordering::Relaxed),
                metrics.item_pickups.load(Ordering::Relaxed),
                queued / 1024,
                peak / 1024,
                dropped_snapshots,
                    overflows,
                    state.chunks.chunk_count(),
                );
            }
        }
    });
}

fn human_rate(bytes_per_second: f64) -> String {
    if bytes_per_second >= 1_048_576.0 {
        format!("{:.1}MiB/s", bytes_per_second / 1_048_576.0)
    } else if bytes_per_second >= 1024.0 {
        format!("{:.0}KiB/s", bytes_per_second / 1024.0)
    } else {
        format!("{bytes_per_second:.0}B/s")
    }
}

fn process_cpu_ticks() -> u64 {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return 0;
    };
    // `comm` may contain spaces, so split after its closing parenthesis.
    let Some(close) = stat.rfind(')') else {
        return 0;
    };
    let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    // After comm: state=0, ... utime=11, stime=12.
    let utime: u64 = fields.get(11).and_then(|v| v.parse().ok()).unwrap_or(0);
    let stime: u64 = fields.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
    utime + stime
}

fn clock_ticks_per_second() -> i64 {
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks > 0 {
        ticks
    } else {
        100
    }
}

fn resident_bytes() -> u64 {
    let Ok(statm) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let resident_pages: u64 = statm
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    resident_pages * page_size.max(1) as u64
}

fn open_fd_count() -> u64 {
    std::fs::read_dir("/proc/self/fd")
        .map(|entries| entries.filter_map(Result::ok).count() as u64)
        .unwrap_or(0)
}

fn soft_fd_limit() -> u64 {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
        limit.rlim_cur as u64
    } else {
        0
    }
}
