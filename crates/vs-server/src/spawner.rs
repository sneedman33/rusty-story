//! `BlockSpawner` / `BlockEntitySpawner` support.
//!
//! The creative spawner block (`game:meta-spawner`) stores a protobuf-net
//! `BESpawnerData` message. The client owns the configuration GUI and sends
//! packet 1001 with the encoded message; the server stores it, ticks the
//! spawner and writes the block entity back to the vanilla save.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use anyhow::{bail, Result};
use vs_proto as proto;

use crate::session::ServerState;
use crate::treeattr::{self, Attr, Tree};
use crate::world::Position;

/// Server-side state for one placed spawner.
#[derive(Debug, Clone)]
pub struct SpawnerState {
    pub data: SpawnerData,
    /// Exact `BESpawnerData` bytes received from the client, replayed in the
    /// `1000` open packet so the GUI shows the current configuration.
    pub raw: Vec<u8>,
    /// Entities created by this spawner, used for the concurrent cap.
    pub spawned: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnerData {
    pub entity_codes: Vec<String>,
    /// Offsets from the spawner block: x1, y1, z1, x2, y2, z2.
    pub area: [i32; 6],
    pub interval_hours: f32,
    pub max_count: i32,
    pub group_size: i32,
    pub remove_after_spawn_count: i32,
    pub initial_spawn_quantity: i32,
    pub spawn_only_after_import: bool,
    pub was_imported: bool,
    pub initial_quantity_spawned: i32,
    pub min_player_range: i32,
    pub max_player_range: i32,
    pub spawn_range_mode: i32,
    pub internal_capacity: i32,
    pub internal_charge: f64,
    pub recharge_per_hour: f64,
    pub last_charge_update_hours: f64,
    pub last_spawn_hours: f64,
    pub min_temp: f32,
    pub max_temp: f32,
    pub min_rain: f32,
    pub max_rain: f32,
    pub climate_mode: i32,
}

impl Default for SpawnerData {
    fn default() -> Self {
        Self {
            entity_codes: Vec::new(),
            area: [-3, 0, -3, 3, 3, 3],
            interval_hours: 0.0,
            max_count: 0,
            group_size: 1,
            remove_after_spawn_count: 0,
            initial_spawn_quantity: 0,
            spawn_only_after_import: true,
            was_imported: false,
            initial_quantity_spawned: 0,
            min_player_range: 0,
            max_player_range: -1,
            spawn_range_mode: 0,
            internal_capacity: 0,
            internal_charge: 0.0,
            recharge_per_hour: 0.0,
            last_charge_update_hours: 0.0,
            last_spawn_hours: 0.0,
            min_temp: -30.0,
            max_temp: 40.0,
            min_rain: 0.0,
            max_rain: 1.0,
            climate_mode: 0,
        }
    }
}

impl SpawnerData {
    pub fn to_tree(&self, spawned: &[i64]) -> Tree {
        vec![
            (
                "entityCodes".to_string(),
                Attr::StringArray(self.entity_codes.clone()),
            ),
            ("maxCount".to_string(), Attr::Int(self.max_count)),
            (
                "intervalHours".to_string(),
                Attr::Float(self.interval_hours),
            ),
            ("x1".to_string(), Attr::Int(self.area[0])),
            ("y1".to_string(), Attr::Int(self.area[1])),
            ("z1".to_string(), Attr::Int(self.area[2])),
            ("x2".to_string(), Attr::Int(self.area[3])),
            ("y2".to_string(), Attr::Int(self.area[4])),
            ("z2".to_string(), Attr::Int(self.area[5])),
            (
                "minPlayerRange".to_string(),
                Attr::Int(self.min_player_range),
            ),
            (
                "maxPlayerRange".to_string(),
                Attr::Int(self.max_player_range),
            ),
            (
                "spawnRangeMode".to_string(),
                Attr::Int(self.spawn_range_mode),
            ),
            (
                "spawnCount".to_string(),
                Attr::Int(self.remove_after_spawn_count),
            ),
            (
                "spawnOnlyAfterImport".to_string(),
                Attr::Bool(self.spawn_only_after_import),
            ),
            (
                "initialQuantitySpawned".to_string(),
                Attr::Int(self.initial_quantity_spawned),
            ),
            (
                "initialSpawnQuantity".to_string(),
                Attr::Int(self.initial_spawn_quantity),
            ),
            ("groupSize".to_string(), Attr::Int(self.group_size)),
            ("wasImported".to_string(), Attr::Bool(self.was_imported)),
            (
                "lastSpawnTotalHours".to_string(),
                Attr::Double(self.last_spawn_hours),
            ),
            (
                "internalCapacity".to_string(),
                Attr::Int(self.internal_capacity),
            ),
            (
                "internalCharge".to_string(),
                Attr::Double(self.internal_charge),
            ),
            (
                "rechargePerHour".to_string(),
                Attr::Double(self.recharge_per_hour),
            ),
            (
                "lastChargeUpdateTotalHours".to_string(),
                Attr::Double(self.last_charge_update_hours),
            ),
            ("minTemp".to_string(), Attr::Float(self.min_temp)),
            ("maxTemp".to_string(), Attr::Float(self.max_temp)),
            ("minRain".to_string(), Attr::Float(self.min_rain)),
            ("maxRain".to_string(), Attr::Float(self.max_rain)),
            ("climateMode".to_string(), Attr::Int(self.climate_mode)),
            (
                "spawnedEntities".to_string(),
                Attr::LongArray(spawned.to_vec()),
            ),
        ]
    }

    pub fn from_tree(tree: &Tree) -> Self {
        let mut data = Self::default();
        for (key, value) in tree {
            match (key.as_str(), value) {
                ("entityCodes", Attr::StringArray(codes)) => {
                    data.entity_codes = codes.clone();
                }
                ("maxCount", Attr::Int(value)) => data.max_count = *value,
                ("intervalHours", Attr::Float(value)) => data.interval_hours = *value,
                ("x1", Attr::Int(value)) => data.area[0] = *value,
                ("y1", Attr::Int(value)) => data.area[1] = *value,
                ("z1", Attr::Int(value)) => data.area[2] = *value,
                ("x2", Attr::Int(value)) => data.area[3] = *value,
                ("y2", Attr::Int(value)) => data.area[4] = *value,
                ("z2", Attr::Int(value)) => data.area[5] = *value,
                ("minPlayerRange", Attr::Int(value)) => data.min_player_range = *value,
                ("maxPlayerRange", Attr::Int(value)) => data.max_player_range = *value,
                ("spawnRangeMode", Attr::Int(value)) => data.spawn_range_mode = *value,
                ("spawnCount", Attr::Int(value)) => data.remove_after_spawn_count = *value,
                ("spawnOnlyAfterImport", Attr::Bool(value)) => {
                    data.spawn_only_after_import = *value;
                }
                ("initialQuantitySpawned", Attr::Int(value)) => {
                    data.initial_quantity_spawned = *value;
                }
                ("initialSpawnQuantity", Attr::Int(value)) => {
                    data.initial_spawn_quantity = *value;
                }
                ("groupSize", Attr::Int(value)) => data.group_size = *value,
                ("wasImported", Attr::Bool(value)) => data.was_imported = *value,
                ("lastSpawnTotalHours", Attr::Double(value)) => data.last_spawn_hours = *value,
                ("internalCapacity", Attr::Int(value)) => data.internal_capacity = *value,
                ("internalCharge", Attr::Double(value)) => data.internal_charge = *value,
                ("rechargePerHour", Attr::Double(value)) => data.recharge_per_hour = *value,
                ("lastChargeUpdateTotalHours", Attr::Double(value)) => {
                    data.last_charge_update_hours = *value;
                }
                ("minTemp", Attr::Float(value)) => data.min_temp = *value,
                ("maxTemp", Attr::Float(value)) => data.max_temp = *value,
                ("minRain", Attr::Float(value)) => data.min_rain = *value,
                ("maxRain", Attr::Float(value)) => data.max_rain = *value,
                ("climateMode", Attr::Int(value)) => data.climate_mode = *value,
                _ => {}
            }
        }
        data
    }
}

fn read_varint(data: &[u8], off: &mut usize) -> Result<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    while *off < data.len() {
        let byte = data[*off];
        *off += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
        if shift > 63 {
            break;
        }
    }
    bail!("truncated varint")
}

fn read_bytes<'a>(data: &'a [u8], off: &mut usize) -> Result<&'a [u8]> {
    let len = read_varint(data, off)? as usize;
    let end = off.saturating_add(len);
    if end > data.len() {
        bail!("truncated bytes field");
    }
    let bytes = &data[*off..end];
    *off = end;
    Ok(bytes)
}

fn read_fixed32(data: &[u8], off: &mut usize) -> Result<f32> {
    if *off + 4 > data.len() {
        bail!("truncated fixed32");
    }
    let bytes: [u8; 4] = data[*off..*off + 4].try_into().unwrap();
    *off += 4;
    Ok(f32::from_le_bytes(bytes))
}

fn read_fixed64(data: &[u8], off: &mut usize) -> Result<f64> {
    if *off + 8 > data.len() {
        bail!("truncated fixed64");
    }
    let bytes: [u8; 8] = data[*off..*off + 8].try_into().unwrap();
    *off += 8;
    Ok(f64::from_le_bytes(bytes))
}

fn skip_field(data: &[u8], off: &mut usize, wire: u64) -> Result<()> {
    match wire {
        0 => {
            read_varint(data, off)?;
        }
        1 => {
            if *off + 8 > data.len() {
                bail!("truncated fixed64");
            }
            *off += 8;
        }
        2 => {
            read_bytes(data, off)?;
        }
        5 => {
            if *off + 4 > data.len() {
                bail!("truncated fixed32");
            }
            *off += 4;
        }
        _ => bail!("unsupported wire type {wire}"),
    }
    Ok(())
}

fn parse_area(data: &[u8]) -> Result<[i32; 6]> {
    let mut area = SpawnerData::default().area;
    let mut off = 0;
    while off < data.len() {
        let key = read_varint(data, &mut off)?;
        let field = key >> 3;
        let wire = key & 7;
        if wire == 0 {
            let value = read_varint(data, &mut off)? as i32;
            match field {
                1 => area[0] = value,
                2 => area[1] = value,
                3 => area[2] = value,
                4 => area[3] = value,
                5 => area[4] = value,
                6 => area[5] = value,
                _ => {}
            }
        } else {
            skip_field(data, &mut off, wire)?;
        }
    }
    Ok(area)
}

/// Decode the protobuf-net `BESpawnerData` sent by the client.
pub fn decode(data: &[u8]) -> Result<SpawnerData> {
    let mut out = SpawnerData::default();
    let mut off = 0;
    while off < data.len() {
        let key = read_varint(data, &mut off)?;
        let field = key >> 3;
        let wire = key & 7;
        match field {
            1 => {
                if wire != 2 {
                    skip_field(data, &mut off, wire)?;
                    continue;
                }
                out.entity_codes
                    .push(String::from_utf8_lossy(read_bytes(data, &mut off)?).into());
            }
            2 => {
                if wire != 2 {
                    skip_field(data, &mut off, wire)?;
                    continue;
                }
                out.area = parse_area(read_bytes(data, &mut off)?)?;
            }
            3 => out.interval_hours = read_fixed32(data, &mut off)?,
            4 => out.max_count = read_varint(data, &mut off)? as i32,
            5 => out.group_size = read_varint(data, &mut off)? as i32,
            6 => out.remove_after_spawn_count = read_varint(data, &mut off)? as i32,
            7 => out.initial_spawn_quantity = read_varint(data, &mut off)? as i32,
            8 => out.spawn_only_after_import = read_varint(data, &mut off)? != 0,
            9 => out.was_imported = read_varint(data, &mut off)? != 0,
            10 => out.initial_quantity_spawned = read_varint(data, &mut off)? as i32,
            11 => out.min_player_range = read_varint(data, &mut off)? as i32,
            13 => out.internal_capacity = read_varint(data, &mut off)? as i32,
            14 => out.internal_charge = read_fixed64(data, &mut off)?,
            15 => out.recharge_per_hour = read_fixed64(data, &mut off)?,
            16 => out.last_charge_update_hours = read_fixed64(data, &mut off)?,
            17 => out.last_spawn_hours = read_fixed64(data, &mut off)?,
            18 => out.spawn_range_mode = read_varint(data, &mut off)? as i32,
            19 => out.max_player_range = read_varint(data, &mut off)? as i32,
            20 => out.min_temp = read_fixed32(data, &mut off)?,
            21 => out.max_temp = read_fixed32(data, &mut off)?,
            22 => out.min_rain = read_fixed32(data, &mut off)?,
            23 => out.max_rain = read_fixed32(data, &mut off)?,
            24 => out.climate_mode = read_varint(data, &mut off)? as i32,
            _ => skip_field(data, &mut off, wire)?,
        }
    }
    Ok(out)
}

/// Decode a spawner block entity stored in the official save.
pub fn from_block_entity(entity: &proto::BlockEntity) -> Option<SpawnerData> {
    let data = entity.data.as_deref()?;
    let (tree, _) = treeattr::decode(data).ok()?;
    Some(SpawnerData::from_tree(&tree))
}

/// Start ticking a spawner saved with a chunk (worldgen structures such as
/// trader camps, or a spawner from an earlier session) when that chunk
/// streams. Vanilla initializes every `BlockEntitySpawner` as its chunk
/// loads, so these tick without any player interaction. Spawners already
/// tracked keep their live state.
pub fn adopt_saved(state: &ServerState, entity: &proto::BlockEntity) {
    if entity.classname.as_deref() != Some("Spawner") {
        return;
    }
    let (Some(x), Some(y), Some(z)) = (entity.pos_x, entity.pos_y, entity.pos_z) else {
        return;
    };
    let pos = (x, y, z);
    let Some(data) = entity.data.as_deref() else {
        return;
    };
    let Ok((tree, _)) = treeattr::decode(data) else {
        return;
    };
    adopt_tree(state, pos, &tree);
}

/// Adopt a spawner placed by native worldgen. The generated column only keeps
/// the tree, so the block at `pos` must still be a `Spawner` block (a trader
/// spawner removes itself after its one spawn).
pub fn adopt_generated(state: &ServerState, pos: (i32, i32, i32), data: &[u8]) {
    if state.spawners.lock().expect("spawners lock").contains_key(&pos) {
        return;
    }
    let Some(assets) = state.assets.as_ref() else {
        return;
    };
    let id = crate::blocks::effective_block_id(state, pos);
    if assets.block(id).and_then(|b| b.entity_class.as_deref()) != Some("Spawner") {
        return;
    }
    let Ok((tree, _)) = treeattr::decode(data) else {
        return;
    };
    adopt_tree(state, pos, &tree);
}

fn adopt_tree(state: &ServerState, pos: (i32, i32, i32), tree: &Tree) {
    let mut spawners = state.spawners.lock().expect("spawners lock");
    if spawners.contains_key(&pos) {
        return;
    }
    let spawned = tree
        .iter()
        .find_map(|(key, value)| match (key.as_str(), value) {
            ("spawnedEntities", Attr::LongArray(ids)) => Some(ids.clone()),
            _ => None,
        })
        .unwrap_or_default();
    spawners.insert(
        pos,
        SpawnerState {
            data: SpawnerData::from_tree(tree),
            raw: Vec::new(),
            spawned,
        },
    );
}

/// Build a `Spawner` block entity for the vanilla save.
pub fn block_entity(
    state: &ServerState,
    pos: (i32, i32, i32),
    spawner: &SpawnerState,
) -> Option<proto::BlockEntity> {
    let assets = state.assets.as_ref()?;
    let id = crate::blocks::effective_block_id(state, pos);
    let block = assets.block(id)?;
    let classname = block.entity_class.clone()?;
    Some(proto::BlockEntity {
        classname: Some(classname),
        pos_x: Some(pos.0),
        pos_y: Some(pos.1),
        pos_z: Some(pos.2),
        data: Some(treeattr::encode(&spawner.data.to_tree(&spawner.spawned))),
    })
}

static RNG: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

fn next_random() -> f64 {
    let mut value = RNG.load(Ordering::Relaxed);
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    RNG.store(value, Ordering::Relaxed);
    (value >> 11) as f64 / (1u64 << 53) as f64
}

fn random_between(min: f64, max: f64) -> f64 {
    if max <= min {
        min
    } else {
        min + next_random() * (max - min)
    }
}

/// Tick every configured spawner. Called on the 2 s vanilla block-entity
/// cadence.
pub fn tick(state: &ServerState) {
    let now_hours = state.world.total_seconds() as f64 / 3600.0;
    let mut remove = Vec::new();
    let mut spawners = state.spawners.lock().expect("spawners lock");
    for (pos, spawner) in spawners.iter_mut() {
        // A worldgen spawner whose generated column was released from memory
        // is in an unloaded chunk: vanilla simply does not tick it. Keep it
        // until the column is reinstalled instead of reading air below.
        if state.world.edited_block(*pos).is_none()
            && !state.world.has_generated_column(
                pos.0.div_euclid(crate::flatworld::CHUNK_SIZE),
                pos.2.div_euclid(crate::flatworld::CHUNK_SIZE),
            )
        {
            continue;
        }
        // The player removed the block: stop tracking it.
        let id = crate::blocks::effective_block_id(state, *pos);
        let is_spawner = state
            .assets
            .as_ref()
            .and_then(|assets| assets.block(id))
            .and_then(|block| block.blockclass.as_deref())
            == Some("BlockSpawner");
        if !is_spawner {
            remove.push(*pos);
            continue;
        }
        if spawner.data.entity_codes.is_empty() {
            spawner.data.last_spawn_hours = now_hours;
            continue;
        }
        if spawner.data.spawn_only_after_import && !spawner.data.was_imported {
            continue;
        }
        spawner
            .spawned
            .retain(|entity_id| state.mobs.position(*entity_id).is_some());
        if spawner.data.max_count > 0 && spawner.spawned.len() >= spawner.data.max_count as usize {
            spawner.data.last_spawn_hours = now_hours;
            continue;
        }
        if spawner.data.spawn_range_mode > 0 {
            let Some(player) = state
                .world
                .players()
                .into_iter()
                .filter_map(|player| {
                    let position = player.position();
                    let dx = position.x - (pos.0 as f64 + 0.5);
                    let dz = position.z - (pos.2 as f64 + 0.5);
                    Some((dx * dx + dz * dz, position))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, position)| position)
            else {
                continue;
            };
            let dx = player.x - (pos.0 as f64 + 0.5);
            let dz = player.z - (pos.2 as f64 + 0.5);
            let distance = dx * dx + dz * dz;
            let min = spawner.data.min_player_range as f64;
            let max = spawner.data.max_player_range as f64;
            let in_range = match spawner.data.spawn_range_mode {
                1 => distance <= min * min,
                2 => max < 0.0 || distance >= max * max,
                3 => distance >= min * min && (max < 0.0 || distance <= max * max),
                _ => true,
            };
            if !in_range {
                continue;
            }
        }
        let due = spawner.data.initial_spawn_quantity > 0
            || now_hours - spawner.data.last_spawn_hours
                >= spawner.data.interval_hours.max(0.0) as f64;
        if !due {
            continue;
        }
        let index = (next_random() * spawner.data.entity_codes.len() as f64).floor() as usize;
        let raw_code = &spawner.data.entity_codes[index.min(spawner.data.entity_codes.len() - 1)];
        // The client GUI stores `AssetLocation.ToString()`, e.g.
        // `game:chicken-hen`; the server's entity registry uses bare codes.
        let code = raw_code
            .rsplit_once(':')
            .map(|(_, path)| path)
            .unwrap_or(raw_code)
            .to_string();
        if state.mobs.definition(&code).is_none() {
            tracing::warn!(
                "spawner at {}/{}/{} uses unknown entity {code}",
                pos.0,
                pos.1,
                pos.2
            );
            spawner.data.last_spawn_hours = now_hours;
            continue;
        }
        let x = pos.0 as f64
            + 0.5
            + random_between(spawner.data.area[0] as f64, spawner.data.area[3] as f64);
        let y = pos.1 as f64
            + 0.5
            + random_between(spawner.data.area[1] as f64, spawner.data.area[4] as f64);
        let z = pos.2 as f64
            + 0.5
            + random_between(spawner.data.area[2] as f64, spawner.data.area[5] as f64);
        let count = spawner.data.group_size.clamp(1, 16) as usize;
        let spawned = state.mobs.spawn_group(
            &code,
            Position {
                x,
                y,
                z,
                yaw: (next_random() * std::f64::consts::TAU) as f32,
                pitch: 0.0,
            },
            count,
        );
        if spawned.is_empty() {
            spawner.data.last_spawn_hours = now_hours;
            continue;
        }
        spawner
            .spawned
            .extend(spawned.iter().map(|spawn| spawn.entity_id));
        spawner.data.last_spawn_hours = now_hours;
        if spawner.data.initial_spawn_quantity > 0 {
            spawner.data.initial_spawn_quantity -= 1;
        }
        if spawner.data.remove_after_spawn_count > 0 {
            spawner.data.remove_after_spawn_count -= 1;
            if spawner.data.remove_after_spawn_count == 0 {
                state.world.set_block(*pos, 0);
                state.world.broadcast_block_edit(*pos, 0, None);
                state.worldsim.on_block_change(state, *pos);
                remove.push(*pos);
            }
        }
        tracing::info!(
            "spawner at {}/{}/{} spawned {}x {code}",
            pos.0,
            pos.1,
            pos.2,
            spawned.len()
        );
    }
    for pos in remove {
        spawners.remove(&pos);
    }
}

pub fn insert(state: &ServerState, pos: (i32, i32, i32), spawner: SpawnerState) {
    state
        .spawners
        .lock()
        .expect("spawners lock")
        .insert(pos, spawner);
}

pub fn get(state: &ServerState, pos: (i32, i32, i32)) -> Option<SpawnerState> {
    state
        .spawners
        .lock()
        .expect("spawners lock")
        .get(&pos)
        .cloned()
}

pub fn all(state: &ServerState) -> HashMap<(i32, i32, i32), SpawnerState> {
    state.spawners.lock().expect("spawners lock").clone()
}

/// Shared lock used by `ServerState`.
pub type SpawnerMap = Mutex<HashMap<(i32, i32, i32), SpawnerState>>;
