//! Vanilla repair/analyze mode (`ServerConfig.RepairMode`,
//! `AnalyzeMode`, `RegenerateCorruptChunks`, `CorruptionProtection`).
//!
//! Vanilla discovers corruption while loading a chunk and either exits,
//! initializes an empty chunk (repair) or regenerates it. This server scans
//! the writable save once at startup, deletes rows that fail the same
//! deserialization checks when repair/regenerate is enabled, and otherwise
//! aborts like the official server.

use std::path::Path;

use anyhow::{bail, Context, Result};
use rusqlite::Connection;

use crate::official::{to_chunk_index, validate_saved_chunk, validate_saved_map_chunk, validate_saved_map_region};

#[derive(Debug, Default)]
pub struct RepairReport {
    pub chunks_scanned: usize,
    pub bad_chunks: usize,
    pub bad_map_chunks: usize,
    pub bad_map_regions: usize,
    /// Rows deleted because repair/regeneration is enabled.
    pub repaired: usize,
    /// Whether rows were left in place (analyze mode without repair).
    pub analyzed_only: bool,
}

pub struct RepairMode {
    pub repair: bool,
    pub analyze: bool,
    pub regenerate: bool,
}

fn table_exists(connection: &Connection, table: &str) -> bool {
    connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |_| Ok(()),
        )
        .is_ok()
}

/// Scan (and optionally repair) the writable save.
pub fn scan(path: &Path, mode: &RepairMode) -> Result<RepairReport> {
    let connection = Connection::open(path)
        .with_context(|| format!("open save for repair scan {}", path.display()))?;
    connection
        .busy_timeout(std::time::Duration::from_secs(10))
        .context("set repair busy timeout")?;
    let mut report = RepairReport::default();

    let mut bad_chunk_positions: Vec<i64> = Vec::new();
    if table_exists(&connection, "chunk") {
        let mut statement = connection
            .prepare("SELECT position, data FROM chunk")
            .context("prepare chunk repair scan")?;
        let mut rows = statement.query([]).context("query chunk repair scan")?;
        while let Some(row) = rows.next().context("read chunk repair row")? {
            let position: i64 = row.get(0).context("chunk position")?;
            let data: Vec<u8> = row.get(1).context("chunk data")?;
            report.chunks_scanned += 1;
            if let Err(err) = validate_saved_chunk(&data) {
                report.bad_chunks += 1;
                let (x, y, z, _) = crate::official::from_chunk_index(position as u64);
                if mode.repair || mode.regenerate {
                    tracing::error!(
                        "failed deserializing chunk {x}/{y}/{z}; repair mode will regenerate it: {err}"
                    );
                    bad_chunk_positions.push(position);
                } else if mode.analyze {
                    tracing::error!("failed deserializing chunk {x}/{y}/{z}: {err}");
                } else {
                    bail!(
                        "Failed deserializing chunk {x}/{y}/{z}. Not in repair mode, will exit. \
                         Run with RepairMode/AnalyzeMode enabled or --repair-mode."
                    );
                }
            }
        }
    }

    let mut bad_map_chunk_positions: Vec<i64> = Vec::new();
    if table_exists(&connection, "mapchunk") {
        let mut statement = connection
            .prepare("SELECT position, data FROM mapchunk")
            .context("prepare map chunk repair scan")?;
        let mut rows = statement
            .query([])
            .context("query map chunk repair scan")?;
        while let Some(row) = rows.next().context("read map chunk repair row")? {
            let position: i64 = row.get(0).context("map chunk position")?;
            let data: Vec<u8> = row.get(1).context("map chunk data")?;
            if let Err(err) = validate_saved_map_chunk(&data) {
                report.bad_map_chunks += 1;
                let (x, _, z, _) = crate::official::from_chunk_index(position as u64);
                if mode.repair || mode.regenerate {
                    tracing::error!(
                        "failed deserializing map chunk {x}/{z}; repair mode will regenerate it: {err}"
                    );
                    bad_map_chunk_positions.push(position);
                } else if mode.analyze {
                    tracing::error!("failed deserializing map chunk {x}/{z}: {err}");
                } else {
                    bail!("Failed deserializing map chunk {x}/{z}. Not in repair mode, will exit.");
                }
            }
        }
    }

    let mut bad_region_positions: Vec<i64> = Vec::new();
    if table_exists(&connection, "mapregion") {
        let mut statement = connection
            .prepare("SELECT position, data FROM mapregion")
            .context("prepare map region repair scan")?;
        let mut rows = statement
            .query([])
            .context("query map region repair scan")?;
        while let Some(row) = rows.next().context("read map region repair row")? {
            let position: i64 = row.get(0).context("map region position")?;
            let data: Vec<u8> = row.get(1).context("map region data")?;
            if let Err(err) = validate_saved_map_region(&data) {
                report.bad_map_regions += 1;
                let (x, _, z, _) = crate::official::from_chunk_index(position as u64);
                if mode.repair || mode.regenerate {
                    tracing::error!(
                        "failed deserializing map region {x}/{z}; repair mode will regenerate it: {err}"
                    );
                    bad_region_positions.push(position);
                } else if mode.analyze {
                    tracing::error!("failed deserializing map region {x}/{z}: {err}");
                } else {
                    bail!(
                        "Failed deserializing map region {x}/{z}. Not in repair mode, will exit."
                    );
                }
            }
        }
    }

    report.analyzed_only = mode.analyze && !mode.repair && !mode.regenerate;
    if (!bad_chunk_positions.is_empty()
        || !bad_map_chunk_positions.is_empty()
        || !bad_region_positions.is_empty())
        && (mode.repair || mode.regenerate)
    {
        let transaction = connection
            .unchecked_transaction()
            .context("begin repair transaction")?;
        {
            let mut chunk = transaction
                .prepare_cached("DELETE FROM chunk WHERE position = ?1")
                .context("prepare chunk repair delete")?;
            for position in &bad_chunk_positions {
                report.repaired += chunk
                    .execute([position])
                    .context("delete corrupt chunk")?;
            }
            let mut map_chunk = transaction
                .prepare_cached("DELETE FROM mapchunk WHERE position = ?1")
                .context("prepare map chunk repair delete")?;
            for position in &bad_map_chunk_positions {
                report.repaired += map_chunk
                    .execute([position])
                    .context("delete corrupt map chunk")?;
            }
            let mut region = transaction
                .prepare_cached("DELETE FROM mapregion WHERE position = ?1")
                .context("prepare map region repair delete")?;
            for position in &bad_region_positions {
                report.repaired += region
                    .execute([position])
                    .context("delete corrupt map region")?;
            }
        }
        transaction.commit().context("commit repair transaction")?;
    }
    Ok(report)
}

/// Unit-test helper: validate the position encoding used by the repair scan.
#[cfg(test)]
pub(crate) fn test_position(x: i32, y: i32, z: i32) -> i64 {
    to_chunk_index(x, y, z) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_chunk_rows_are_deleted_in_repair_mode() {
        let dir = std::env::temp_dir().join(format!("vs-repair-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("world.vcdbs");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE chunk (position INTEGER PRIMARY KEY, data BLOB);\
                     CREATE TABLE mapchunk (position INTEGER PRIMARY KEY, data BLOB);\
                     CREATE TABLE mapregion (position INTEGER PRIMARY KEY, data BLOB);",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO chunk (position, data) VALUES (?1, ?2)",
                    rusqlite::params![test_position(1, 0, 2), vec![0xffu8, 0xff, 0xff]],
                )
                .unwrap();
        }
        let report = scan(
            &path,
            &RepairMode {
                repair: true,
                analyze: false,
                regenerate: false,
            },
        )
        .expect("repair scan");
        assert_eq!(report.bad_chunks, 1);
        assert_eq!(report.repaired, 1);
        let connection = Connection::open(&path).unwrap();
        let left: i64 = connection
            .query_row("SELECT COUNT(*) FROM chunk", [], |row| row.get(0))
            .unwrap();
        assert_eq!(left, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corruption_without_repair_mode_aborts() {
        let dir = std::env::temp_dir().join(format!("vs-repair-abort-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("world.vcdbs");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch("CREATE TABLE chunk (position INTEGER PRIMARY KEY, data BLOB);")
                .unwrap();
            connection
                .execute(
                    "INSERT INTO chunk (position, data) VALUES (?1, ?2)",
                    rusqlite::params![test_position(0, 0, 0), vec![0xffu8, 0xff]],
                )
                .unwrap();
        }
        let error = scan(
            &path,
            &RepairMode {
                repair: false,
                analyze: false,
                regenerate: false,
            },
        )
        .expect_err("must abort");
        assert!(error.to_string().contains("Not in repair mode"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
