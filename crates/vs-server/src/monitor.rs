//! Vanilla `ServerSystemMonitor` (1.22.7): disk-space, memory and error-count
//! shutdown guards.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

use crate::session::ServerState;

/// Errors/fatals seen by the subscriber, mirroring `ServerSystemMonitor.errors`.
pub static ERROR_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Tracing layer that counts `ERROR`/`FATAL` events. `FATAL` is logged as
/// `ERROR` by this server, matching the vanilla counter's two levels.
pub struct ErrorCountLayer;

impl<S: Subscriber> Layer<S> for ErrorCountLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if *event.metadata().level() == Level::ERROR {
            ERROR_COUNT.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct Discard;
impl Visit for Discard {
    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
}

fn notify(state: &ServerState, message: &str) {
    state
        .world
        .broadcast(&crate::packets::chat_line(message, 0, 7), None);
}

/// Free space in MiB on the filesystem holding the save, or `None` when the
/// platform/filesystem cannot report it.
#[cfg(unix)]
fn free_disk_mb(path: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    let c_path = std::ffi::CString::new(bytes).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if result != 0 {
        return None;
    }
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Some(stat.f_bavail.saturating_mul(block_size) / (1024 * 1024))
}

#[cfg(not(unix))]
fn free_disk_mb(_path: &std::path::Path) -> Option<u64> {
    None
}

/// Resident set size in MiB from `/proc/self/status` (Linux), or `None`.
fn rss_mb() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb = rest.split_whitespace().next()?.parse::<f64>().ok()?;
            return Some(kb / 1024.0);
        }
    }
    None
}

/// `ServerSystemLoadAndSaveGame` startup check. Returns the fatal message when
/// the save filesystem is below `DieBelowDiskSpaceMb`.
pub fn startup_disk_error(state: &ServerState) -> Option<String> {
    let threshold = state.config.die_below_disk_space_mb;
    if threshold < 0 {
        return None;
    }
    let dir = state.world.path().parent().unwrap_or_else(|| std::path::Path::new("."));
    let free = free_disk_mb(dir)?;
    if free < threshold as u64 {
        return Some(format!(
            "Disk space is below {threshold} megabytes ({free} mb left). A full harddisk can \
             heavily corrupt a savegame. Please free up more disk space or adjust the threshold \
             in the serverconfig.json (or set to -1 to disable this check). Will kill server now..."
        ));
    }
    None
}

async fn soft_stop(state: &Arc<ServerState>, reason: &str, detail: &str) {
    tracing::error!("{reason}: {detail}");
    notify(state, detail);
    // Reuse the console stop path: it saves the world and exits without a hard
    // kill, matching `Server.Stop(..., EnumExitMode.SoftExit)`.
    let _ = crate::commands::execute_console(state, "stop").await;
}

/// Start the 60-second monitor used by dedicated servers.
pub fn start(state: Arc<ServerState>) {
    tokio::spawn(async move {
        let memory_limit = state.config.die_above_memory_usage_mb;
        let error_limit = state.config.die_above_error_count;
        let mut warning_sent = false;
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if let Some(usage) = rss_mb() {
                if memory_limit > 0 && usage > memory_limit as f64 {
                    soft_stop(
                        &state,
                        "server is consuming too much RAM",
                        &format!(
                            "Server is consuming more than {memory_limit} MB of RAM ({usage:.0} MB); shutting down"
                        ),
                    )
                    .await;
                    return;
                }
                if memory_limit > 0
                    && usage > memory_limit as f64 * 0.9
                    && !warning_sent
                {
                    warning_sent = true;
                    tracing::warn!(
                        "The server is currently using more than 90% of its maximum allowed memory. If usage reaches 100% ({memory_limit} MB), the server will shut down automatically."
                    );
                    notify(
                        &state,
                        "<strong><font color=\"orange\">The server is currently using more than 90% of its maximum allowed memory. If usage reaches 100%, the server will shut down automatically.</font></strong>",
                    );
                }
            }
            if error_limit >= 0 {
                let errors = ERROR_COUNT.load(Ordering::Relaxed);
                if errors > error_limit as usize {
                    soft_stop(
                        &state,
                        "too many errors detected",
                        &format!(
                            "More then {error_limit} errors detected. Shutting down now. Threshold can be changed in serverconfig.json \"DieAboveErrorCount\""
                        ),
                    )
                    .await;
                    return;
                }
            }
            if let Some(message) = startup_disk_error(&state) {
                soft_stop(&state, "disk space is too low", &message).await;
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_layer_counts_only_errors() {
        use tracing_subscriber::prelude::*;
        let subscriber = tracing_subscriber::registry().with(ErrorCountLayer);
        let before = ERROR_COUNT.load(Ordering::Relaxed);
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!("not counted");
            tracing::error!("counted");
        });
        assert!(ERROR_COUNT.load(Ordering::Relaxed) >= before + 1);
    }

    #[test]
    fn rss_is_positive_on_linux() {
        if let Some(usage) = rss_mb() {
            assert!(usage > 0.0);
        }
    }
}
