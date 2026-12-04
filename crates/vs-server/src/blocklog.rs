//! Vanilla block audit log (`ServerSystemBlockLogger`).
//!
//! `LogBlockBreakPlace` writes `[Build]` entries to `Logs/server-build.log`
//! with the same line shape as `Logger.LogToFile` (`d.M.yyyy HH:mm:ss [Build]
//! message`) and rotates to `server-build-N.log` after
//! `LogFileSplitAfterLine` lines.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::world::Position;

pub struct BlockLog {
    enabled: bool,
    path: PathBuf,
    split_after: u64,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    file: Option<File>,
    lines: u64,
    split_number: u32,
}

impl BlockLog {
    pub fn new(enabled: bool, logs_dir: &Path, split_after: u64) -> Self {
        Self {
            enabled,
            path: logs_dir.join("server-build.log"),
            split_after: split_after.max(1),
            state: Mutex::new(State {
                split_number: 1,
                ..State::default()
            }),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn write_line(&self, message: &str) {
        if !self.enabled {
            return;
        }
        let mut state = self.state.lock().expect("block log lock");
        if state.lines >= self.split_after {
            let stem = self
                .path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("server-build");
            let rotated = self
                .path
                .with_file_name(format!("{stem}-{}.log", state.split_number));
            state.split_number += 1;
            state.file = None;
            let _ = std::fs::rename(&self.path, &rotated);
            state.lines = 0;
        }
        if state.file.is_none() {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            state.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0);
        if let Some(file) = state.file.as_mut() {
            let _ = writeln!(file, "{} [Build] {}", format_timestamp(now), message);
            let _ = file.flush();
        }
        state.lines += 1;
    }

    /// `ServerSystemBlockLogger.DidPlaceBLock`.
    pub fn placed(
        &self,
        player: &str,
        item_code: &str,
        previous_code: Option<&str>,
        pos: (i32, i32, i32),
    ) {
        if !self.enabled {
            return;
        }
        let block = pos_string(pos);
        match previous_code.filter(|code| !code.is_empty()) {
            Some(previous) => self.write_line(&format!(
                "{player} placed {item_code} [pre: {previous}] at {block}"
            )),
            None => self.write_line(&format!("{player} placed {item_code} at {block}")),
        }
    }

    /// `ServerSystemBlockLogger.DidBreakBock`.
    pub fn removed(&self, player: &str, block_code: &str, pos: (i32, i32, i32)) {
        if !self.enabled {
            return;
        }
        let block = if block_code.is_empty() {
            "Air"
        } else {
            block_code
        };
        self.write_line(&format!(
            "{player} removed {block} at {}",
            pos_string(pos)
        ));
    }

    #[allow(dead_code)]
    pub fn removed_at(&self, player: &str, block_code: &str, pos: Position) {
        self.removed(
            player,
            block_code,
            (pos.x as i32, pos.y as i32, pos.z as i32),
        );
    }
}

fn pos_string(pos: (i32, i32, i32)) -> String {
    format!("{}/{}/{}", pos.0, pos.1, pos.2)
}

/// `d.M.yyyy HH:mm:ss` in local time is not available without libc time
/// conversion; use UTC, which keeps the line parseable and monotonic.
fn format_timestamp(now: i64) -> String {
    let days = now.div_euclid(86_400);
    let secs = now.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = secs / 3600;
    let minute = (secs % 3600) / 60;
    let second = secs % 60;
    format!("{day}.{month}.{year} {hour:02}:{minute:02}:{second:02}")
}

/// Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_uses_vanilla_shape() {
        // 2026-12-02 00:00:00 UTC
        assert_eq!(format_timestamp(1_796_169_600), "2.12.2026 00:00:00");
    }

    #[test]
    fn writes_and_rotates_the_build_log() {
        let dir = std::env::temp_dir().join(format!("vs-blocklog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = BlockLog::new(true, &dir, 2);
        log.removed("Alice", "rock-granite", (1, 2, 3));
        log.placed("Alice", "rock-granite", Some("soil-medium-normal"), (1, 2, 3));
        // Third line triggers the split.
        log.removed("Bob", "soil-medium-normal", (4, 5, 6));
        let main = std::fs::read_to_string(dir.join("server-build.log")).unwrap();
        assert!(main.contains("Bob removed soil-medium-normal at 4/5/6"));
        let rotated = std::fs::read_to_string(dir.join("server-build-1.log")).unwrap();
        assert!(rotated.contains("Alice placed rock-granite [pre: soil-medium-normal] at 1/2/3"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
