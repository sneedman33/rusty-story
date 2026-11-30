//! Legacy/development state storage.
//!
//! Official worlds now keep blocks, entities, block entities, players, claims,
//! storms, rifts, weather, snow and rain in the vanilla tables/moddata.
//! Custom runtime snapshots are stored through `SaveGame.StoreData`
//! (`vsWorldState`/`vsEntityState`). The old `vsserver` table is only read for
//! one-time migration and is dropped by the first native save. Flat/replay
//! development worlds use `vsstate.db` with the same codec.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::de::DeserializeOwned;
use serde::Serialize;

pub const WORLD_KEY: &str = "world";
pub const ENTITIES_KEY: &str = "entities";
pub const SNOW_KEY: &str = "snow";

const TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS vsserver (\
                         key TEXT PRIMARY KEY, data BLOB NOT NULL)";

/// Prefix for the binary CBOR state format. Older saves stored JSON bytes in
/// the same table; those are still readable and are rewritten as CBOR on the
/// next save.
const STATE_MAGIC: &[u8; 4] = b"VSS2";

/// Serialize a runtime snapshot. This is CBOR, not JSON.
pub fn encode_state<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut bytes = STATE_MAGIC.to_vec();
    ciborium::into_writer(value, &mut bytes).context("encode server state as CBOR")?;
    Ok(bytes)
}

/// Decode current CBOR state or an older JSON-in-snapshot value.
pub fn decode_state<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    if let Some(cbor) = bytes.strip_prefix(STATE_MAGIC) {
        return ciborium::from_reader(cbor).context("decode CBOR server state");
    }
    serde_json::from_slice(bytes).context("decode legacy JSON server state")
}

/// The writable official save, or a small non-JSON SQLite store for worlds
/// running without an official save (flat tests and development worlds).
pub fn path_for_world(world_dir: &Path) -> PathBuf {
    let official = world_dir.join("world.vcdbs");
    if official.is_file() {
        official
    } else {
        world_dir.join("vsstate.db")
    }
}

/// State store for `--new-world`: always the development store, even when a
/// `.vcdbs` save exists in the directory. The save is left untouched.
pub fn path_for_new_world(world_dir: &Path) -> PathBuf {
    world_dir.join("vsstate.db")
}

fn connect_existing(path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open server state store {}", path.display()))?;
    connection
        .busy_timeout(Duration::from_secs(10))
        .context("set server state busy timeout")?;
    Ok(connection)
}

/// Read one compressed blob. Returns `None` when the table has not been
/// created yet (older save or a world that has never used the server).
pub fn read(path: &Path, key: &str) -> Result<Option<Vec<u8>>> {
    if !path.is_file() {
        return Ok(None);
    }
    let connection = connect_existing(path)?;
    let has_table: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'vsserver'",
            [],
            |row| row.get(0),
        )
        .with_context(|| format!("inspect server state table in {}", path.display()))?;
    if has_table == 0 {
        return Ok(None);
    }
    let compressed: Option<Vec<u8>> = connection
        .query_row(
            "SELECT data FROM vsserver WHERE key = ?1",
            rusqlite::params![key],
            |row| row.get(0),
        )
        .optional()
        .with_context(|| format!("read server state {key} from {}", path.display()))?;
    let Some(compressed) = compressed else {
        return Ok(None);
    };
    let raw = zstd::stream::decode_all(std::io::Cursor::new(compressed))
        .with_context(|| format!("decompress server state {key} from {}", path.display()))?;
    Ok(Some(raw))
}

/// Atomically write one or more blobs into the save.
pub fn write(path: &Path, entries: &[(&str, &[u8])]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create server state directory {}", parent.display()))?;
    }
    let mut connection = Connection::open(path)
        .with_context(|| format!("open server state store {}", path.display()))?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .context("set server state journal mode")?;
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .context("set server state synchronous mode")?;
    connection
        .busy_timeout(Duration::from_secs(10))
        .context("set server state busy timeout")?;
    connection
        .execute_batch(TABLE_SQL)
        .context("create server state table")?;
    let transaction = connection
        .transaction()
        .context("begin server state transaction")?;
    {
        let mut statement = transaction
            .prepare_cached("INSERT OR REPLACE INTO vsserver (key, data) VALUES (?1, ?2)")
            .context("prepare server state write")?;
        for (key, raw) in entries {
            let compressed = zstd::bulk::compress(raw, 3)
                .with_context(|| format!("compress server state {key}"))?;
            statement
                .execute(rusqlite::params![key, compressed])
                .with_context(|| format!("write server state {key}"))?;
        }
    }
    transaction
        .commit()
        .context("commit server state transaction")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_codec_uses_cbor_and_reads_old_json_blobs() {
        let value = serde_json::json!({"players": {}, "total": 7});
        let bytes = encode_state(&value).unwrap();
        assert!(bytes.starts_with(STATE_MAGIC), "new state must be CBOR");
        let decoded: serde_json::Value = decode_state(&bytes).unwrap();
        assert_eq!(decoded, value);
        let old = serde_json::to_vec(&value).unwrap();
        let decoded: serde_json::Value = decode_state(&old).unwrap();
        assert_eq!(decoded, value, "old JSON-in-blob saves must still load");
    }

    #[test]
    fn server_state_round_trips_through_sqlite() {
        let dir = std::env::temp_dir().join(format!(
            "vs-server-store-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = path_for_world(&dir);
        assert_eq!(path, dir.join("vsstate.db"));
        assert!(read(&path, WORLD_KEY).unwrap().is_none());
        write(&path, &[(WORLD_KEY, b"first"), (ENTITIES_KEY, b"entities")]).unwrap();
        assert_eq!(
            read(&path, WORLD_KEY).unwrap().as_deref(),
            Some(&b"first"[..])
        );
        assert_eq!(
            read(&path, ENTITIES_KEY).unwrap().as_deref(),
            Some(&b"entities"[..])
        );
        write(&path, &[(WORLD_KEY, b"second")]).unwrap();
        assert_eq!(
            read(&path, WORLD_KEY).unwrap().as_deref(),
            Some(&b"second"[..])
        );
        assert_eq!(
            read(&path, ENTITIES_KEY).unwrap().as_deref(),
            Some(&b"entities"[..])
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
