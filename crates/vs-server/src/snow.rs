//! Vanilla `WeatherSimulationSnowAccum` port.
//!
//! The server maintains one float of accumulated snow per map-chunk column.
//! Each weather region generates hourly 2x2x2 climate snapshots; when a chunk
//! is updated the snapshots since its own last update are summed, interpolated
//! at the column position and applied with the vanilla snow-layer/cover rules.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use vs_worldgen::noise::murmur_hash3;

use crate::blocks::effective_block_id;
use crate::session::ServerState;

pub const SNOW_LAYER_CODES: [&str; 3] = ["snowlayer-1", "snowlayer-2", "snowlayer-3"];
pub const SNOW_ACCUM_RESOLUTION: usize = 2;
const MAGIC: &[u8; 8] = b"VSSNOW01";
const SNOW_BLOCKS: i32 = 3;

#[derive(Debug, Clone)]
pub struct SnowChunk {
    pub accum: [f32; 1024],
    pub last_update_hours: f64,
    pub dirty: bool,
}

impl Default for SnowChunk {
    fn default() -> Self {
        Self {
            accum: [0.0; 1024],
            last_update_hours: 0.0,
            dirty: false,
        }
    }
}

#[derive(Default)]
struct QueueState {
    queue: VecDeque<(i32, i32)>,
    queued: HashSet<(i32, i32)>,
}

pub struct SnowAccum {
    chunks: Mutex<HashMap<(i32, i32), SnowChunk>>,
    queue: Mutex<QueueState>,
    region_hour_cache: Mutex<HashMap<(i32, i32), f64>>,
    /// Legacy `snow.bin` path, removed after migration.
    path: PathBuf,
    /// Official `.vcdbs` (or non-JSON development store).
    store: PathBuf,
    /// Import/remove the legacy `snow.bin`. False for `--new-world`.
    legacy: bool,
}

impl SnowAccum {
    pub fn new(world_dir: &Path) -> Self {
        Self::new_with_store(
            world_dir,
            crate::server_store::path_for_world(world_dir),
            true,
        )
    }

    /// `--new-world`: use `vsstate.db` and leave legacy `snow.bin` alone.
    pub fn new_for_new_world(world_dir: &Path) -> Self {
        Self::new_with_store(
            world_dir,
            crate::server_store::path_for_new_world(world_dir),
            false,
        )
    }

    fn new_with_store(world_dir: &Path, store: PathBuf, legacy: bool) -> Self {
        let path = world_dir.join("snow.bin");
        let chunks = crate::server_store::read(&store, crate::server_store::SNOW_KEY)
            .ok()
            .flatten()
            .and_then(|raw| decode_chunks(&raw).ok())
            .or_else(|| legacy.then(|| load_chunks(&path).ok()).flatten())
            .unwrap_or_default();
        Self {
            chunks: Mutex::new(chunks),
            queue: Mutex::new(QueueState::default()),
            region_hour_cache: Mutex::new(HashMap::new()),
            path,
            store,
            legacy,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn chunk(&self, cx: i32, cz: i32) -> SnowChunk {
        self.chunks
            .lock()
            .expect("snow chunks lock")
            .get(&(cx, cz))
            .cloned()
            .unwrap_or_default()
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.lock().expect("snow chunks lock").len()
    }

    fn enqueue(&self, cx: i32, cz: i32) {
        let mut queue = self.queue.lock().expect("snow queue lock");
        if queue.queued.insert((cx, cz)) {
            queue.queue.push_back((cx, cz));
        }
    }

    fn pop(&self) -> Option<(i32, i32)> {
        let mut queue = self.queue.lock().expect("snow queue lock");
        let key = queue.queue.pop_front()?;
        queue.queued.remove(&key);
        Some(key)
    }

    /// Vanilla enqueues every loaded map chunk every three seconds. This
    /// server only streams chunks around ready players, so the same set is
    /// derived from the radius the player actually has streamed. Using only
    /// `chunk_radius` left the outer ring (the client's larger view distance)
    /// without accumulated snow, which looked like a different season.
    pub fn enqueue_around_players(&self, state: &ServerState) {
        if !state.climate().snow_accum {
            return;
        }
        let mut cache = self
            .region_hour_cache
            .lock()
            .expect("snow region cache lock");
        let mut region_latest: HashMap<(i32, i32), f64> = HashMap::new();
        for player in state.world.players() {
            if !player.is_ready() {
                continue;
            }
            let radius = crate::session::stream_radius(state, player.as_ref());
            let (center_x, center_z) = crate::session::stream_center(player.as_ref());
            for dx in -radius..=radius {
                for dz in -radius..=radius {
                    let cx = center_x + dx;
                    let cz = center_z + dz;
                    let rx = (cx * 32).div_euclid(512);
                    let rz = (cz * 32).div_euclid(512);
                    let latest = *region_latest
                        .entry((rx, rz))
                        .or_insert_with(|| state.weather.snow_latest_hour(state, rx, rz));
                    let cached = cache.get(&(rx, rz)).copied().unwrap_or(f64::NEG_INFINITY);
                    if latest <= 0.0 {
                        continue;
                    }
                    if latest <= cached && self.chunk(cx, cz).last_update_hours >= latest {
                        continue;
                    }
                    self.enqueue(cx, cz);
                    if latest > cached {
                        cache.insert((rx, rz), latest);
                    }
                }
            }
        }
    }

    /// Process up to `budget` queued chunks, matching the vanilla main-thread
    /// batch of ten chunks per 100 ms.
    pub fn tick(&self, state: &ServerState, budget: usize) {
        for ((x, z), level) in state.world.take_snow_column_changes() {
            self.apply_column_change(x, z, level);
        }
        if !state.climate().snow_accum {
            return;
        }
        for _ in 0..budget {
            let Some((cx, cz)) = self.pop() else {
                break;
            };
            self.update_chunk(state, cx, cz);
        }
    }

    fn apply_column_change(&self, x: i32, z: i32, level: f32) {
        let cx = x.div_euclid(32);
        let cz = z.div_euclid(32);
        let index = x.rem_euclid(32) as usize + z.rem_euclid(32) as usize * 32;
        let mut chunks = self.chunks.lock().expect("snow chunks lock");
        if let Some(chunk) = chunks.get_mut(&(cx, cz)) {
            chunk.accum[index] = level;
            chunk.dirty = true;
        } else if level != 0.0 {
            let mut chunk = SnowChunk::default();
            chunk.accum[index] = level;
            chunk.dirty = true;
            chunks.insert((cx, cz), chunk);
        }
    }

    pub fn update_chunk(&self, state: &ServerState, cx: i32, cz: i32) {
        let mut chunk = self.chunk(cx, cz);
        let Some((sum, max_hours, rx, rz)) =
            state
                .weather
                .snow_chunk_update(state, cx, cz, chunk.last_update_hours)
        else {
            return;
        };
        let climate = state.climate();
        let year_hours = climate.days_per_year * climate.hours_per_day;
        let ignore_old_accum = max_hours - chunk.last_update_hours >= year_hours;
        let base_x = rx * 512;
        let base_z = rz * 512;
        let above_sea = (climate.map_size_y - climate.sea_level).max(1) as f32;
        let sea_level = climate.sea_level;
        let map_max_y = climate.map_size_y - 1;
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let layer_ids = SNOW_LAYER_CODES.map(|code| {
            assets
                .block_by_code(code)
                .and_then(|block| block.block_id)
                .unwrap_or(0)
        });

        for index in 0..1024usize {
            let x = cx * 32 + (index as i32 & 31);
            let z = cz * 32 + (index as i32 / 32);
            let Some(rain_height) = state.world.rain_height_at(x, z) else {
                continue;
            };
            let y = rain_height.clamp(0, map_max_y);
            let pos = (x, y, z);

            let mut block = solid_block_at(state, pos);
            let fluid = fluid_block_at(state, pos);
            if fluid != 0 {
                let fluid_liquid = assets
                    .block(fluid)
                    .map(|block| block.liquid_level.unwrap_or(0) > 0)
                    .unwrap_or(false);
                if !fluid_liquid {
                    block = fluid;
                } else if snow_level(assets, block) == 0.0 {
                    continue;
                }
            }

            let here_accum = chunk.accum[index];
            let block_snow_level = snow_level(assets, block);
            let effective_here = if !ignore_old_accum && here_accum == 0.0 {
                block_snow_level
            } else {
                here_accum
            };
            let rel_x = (x - base_x) as f32 / 512.0;
            let rel_y =
                (((y - sea_level) as f32) / above_sea).clamp(0.0, 1.0);
            let rel_z = (z - base_z) as f32 / 512.0;
            let now_accum = effective_here + lerp_snow(&sum, rel_x, rel_y, rel_z);
            chunk.accum[index] = now_accum.clamp(-1.0, SNOW_BLOCKS as f32 + 0.6);
            let here_should_level =
                now_accum - (murmur_hash3(x, 0, z).rem_euclid(150) as f32) / 300.0;
            let should_index_f =
                (here_should_level - 1.1).clamp(-1.0, SNOW_BLOCKS as f32 - 1.0);
            let should_index = if should_index_f < 0.0 {
                -1
            } else {
                should_index_f as i32
            };

            let place_y = (y + 1).min(map_max_y);
            let place_pos = (x, place_y, z);
            let mut up_block = solid_block_at(state, place_pos);
            let up_fluid = fluid_block_at(state, place_pos);
            if up_fluid != 0 {
                let fluid_liquid = assets
                    .block(up_fluid)
                    .map(|block| block.liquid_level.unwrap_or(0) > 0)
                    .unwrap_or(false);
                if !fluid_liquid {
                    up_block = up_fluid;
                } else if snow_level(assets, block) == 0.0 {
                    continue;
                }
            }
            let desired_snow = here_should_level.min(SNOW_BLOCKS as f32);
            let mut update: Option<((i32, i32, i32), i32)> = None;
            if let Some(new_block) =
                snow_covered_variant(assets, block, desired_snow, &layer_ids)
            {
                if block != new_block {
                    let replaceable = assets
                        .block(up_block)
                        .and_then(|block| block.replacable)
                        .unwrap_or(0);
                    if replaceable >= 6000 {
                        update = Some((pos, new_block));
                    }
                }
            } else if allow_snow_coverage(state, assets, pos, block) {
                if up_block != 0 {
                    if let Some(new_block) =
                        snow_covered_variant(assets, up_block, desired_snow, &layer_ids)
                    {
                        if up_block != new_block {
                            update = Some((place_pos, new_block));
                        }
                    }
                } else if should_index >= 0 {
                    let id = layer_ids
                        .get(should_index as usize)
                        .copied()
                        .unwrap_or(0);
                    if id != 0 {
                        update = Some((place_pos, id));
                    }
                }
            }

            if let Some((update_pos, new_block)) = update {
                // `processBlockUpdates` skips updates when the result is snow
                // but the stored column accumulation says there is none.
                if here_should_level > 0.0 || chunk.accum[index] != 0.0 {
                    perform_snow_level_update(
                        state,
                        assets,
                        update_pos,
                        new_block,
                        here_should_level,
                    );
                }
            }
        }
        chunk.last_update_hours = max_hours;
        chunk.dirty = true;
        self.chunks
            .lock()
            .expect("snow chunks lock")
            .insert((cx, cz), chunk);
    }

    /// Per-map-chunk state in the vanilla `ServerMapChunk` fields.
    pub fn native_states(&self) -> Vec<(i32, i32, [f32; 1024], f64)> {
        self.chunks
            .lock()
            .expect("snow chunks lock")
            .iter()
            .map(|(&(cx, cz), chunk)| (cx, cz, chunk.accum, chunk.last_update_hours))
            .collect()
    }

    /// Replace the in-memory snow map from official map-chunk rows.
    pub fn restore_native(&self, states: Vec<(i32, i32, [f32; 1024], f64)>) {
        let mut chunks = self.chunks.lock().expect("snow chunks lock");
        chunks.clear();
        for (cx, cz, accum, last_update_hours) in states {
            chunks.insert(
                (cx, cz),
                SnowChunk {
                    accum,
                    last_update_hours,
                    dirty: false,
                },
            );
        }
    }

    pub fn save(&self) -> Result<()> {
        let chunks = self.chunks.lock().expect("snow chunks lock");
        let mut raw = Vec::with_capacity(12 + chunks.len() * (16 + 4096));
        raw.extend_from_slice(MAGIC);
        raw.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
        for ((cx, cz), chunk) in chunks.iter() {
            raw.extend_from_slice(&cx.to_le_bytes());
            raw.extend_from_slice(&cz.to_le_bytes());
            raw.extend_from_slice(&chunk.last_update_hours.to_le_bytes());
            for value in chunk.accum {
                raw.extend_from_slice(&value.to_le_bytes());
            }
        }
        crate::server_store::write(
            &self.store,
            &[(crate::server_store::SNOW_KEY, &raw)],
        )?;
        if self.legacy && self.path.exists() {
            if let Err(err) = fs::remove_file(&self.path) {
                tracing::warn!("could not remove migrated {}: {err}", self.path.display());
            }
        }
        Ok(())
    }
}

/// Decode the uncompressed snow payload used inside the save store.
fn decode_chunks(raw: &[u8]) -> Result<HashMap<(i32, i32), SnowChunk>> {
    if raw.len() < 12 || &raw[..8] != MAGIC {
        anyhow::bail!("unknown snow accumulation header");
    }
    let count = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
    let mut chunks = HashMap::with_capacity(count);
    let mut offset = 12usize;
    for _ in 0..count {
        let header = raw
            .get(offset..offset + 16)
            .context("truncated snow chunk header")?;
        let cx = i32::from_le_bytes(header[0..4].try_into().unwrap());
        let cz = i32::from_le_bytes(header[4..8].try_into().unwrap());
        let last_update_hours = f64::from_le_bytes(header[8..16].try_into().unwrap());
        offset += 16;
        let values = raw
            .get(offset..offset + 4096)
            .context("truncated snow chunk values")?;
        let mut chunk = SnowChunk {
            last_update_hours,
            ..SnowChunk::default()
        };
        for (index, slot) in chunk.accum.iter_mut().enumerate() {
            let bytes = &values[index * 4..index * 4 + 4];
            *slot = f32::from_le_bytes(bytes.try_into().unwrap());
        }
        offset += 4096;
        chunks.insert((cx, cz), chunk);
    }
    Ok(chunks)
}

/// Read the legacy compressed `snow.bin` sidecar.
fn load_chunks(path: &Path) -> Result<HashMap<(i32, i32), SnowChunk>> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    let raw = zstd::stream::decode_all(Cursor::new(data))
        .with_context(|| format!("decompress {}", path.display()))?;
    decode_chunks(&raw).with_context(|| format!("parse {}", path.display()))
}

fn solid_block_at(state: &ServerState, pos: (i32, i32, i32)) -> i32 {
    if let Some(assets) = state.assets.as_deref() {
        if let Some(id) = state.world.edited_block(pos) {
            if let Some(block) = assets.block(id) {
                if id != 0 && crate::blocks::is_fluid_layer_block(block) {
                    return 0;
                }
            }
            return id;
        }
        if let Some(id) = state.world.official_solid_block(pos) {
            return id;
        }
        let id = effective_block_id(state, pos);
        if assets
            .block(id)
            .is_some_and(crate::blocks::is_fluid_layer_block)
        {
            0
        } else {
            id
        }
    } else {
        0
    }
}

fn fluid_block_at(state: &ServerState, pos: (i32, i32, i32)) -> i32 {
    if let Some(id) = state.world.liquid_edit(pos) {
        return id;
    }
    if state.world.official_solid_block(pos).is_some() {
        return state.world.official_fluid_block(pos).unwrap_or(0);
    }
    state
        .world
        .generated_fluid_block(pos)
        .filter(|id| *id != 0)
        .unwrap_or(0)
}

pub fn snow_level(assets: &vs_assets::AssetRegistry, id: i32) -> f32 {
    let Some(block) = assets.block(id) else {
        return 0.0;
    };
    let code = block.code.as_deref().unwrap_or("");
    let class = block.blockclass.as_deref().unwrap_or("");
    if class == "BlockSnow" || code == "snowblock" {
        return 8.0;
    }
    if class == "BlockSnowLayer" || code.starts_with("snowlayer-") {
        return code
            .rsplit('-')
            .next()
            .and_then(|value| value.parse::<f32>().ok())
            .unwrap_or(1.0);
    }
    if is_microblock_class(class) {
        // `BlockMicroBlock.GetSnowLevel`: 0.5 when covered, else 0.
        return if microblock_cover_level(code) > 0 { 0.5 } else { 0.0 };
    }
    for (token, level) in [("snow3", 3.0), ("snow2", 2.0), ("snow", 1.0)] {
        if code.split('-').any(|part| part == token) {
            return level;
        }
    }
    0.0
}

pub(crate) fn is_microblock_class(class: &str) -> bool {
    matches!(class, "BlockMicroBlock" | "BlockChisel")
}

/// Snow level a microblock variant code carries (`BlockMicroBlock.OnLoaded`
/// sets `snowLevel` 1/2/3 for the `-snow`, `-snow2`, `-snow3` codes).
pub(crate) fn microblock_cover_level(code: &str) -> i32 {
    let path = code.rsplit(':').next().unwrap_or(code);
    match path.split_once('-').map(|(_, rest)| rest) {
        Some("snow") => 1,
        Some("snow2") => 2,
        Some("snow3") => 3,
        _ => 0,
    }
}

/// `BlockMicroBlock.OnLoaded` variant lookup: `FirstCodePart()` plus
/// `""`, `-snow`, `-snow2` or `-snow3`.
pub(crate) fn microblock_variant(
    assets: &vs_assets::AssetRegistry,
    id: i32,
    level: i32,
) -> Option<i32> {
    let code = assets.block(id)?.code.as_deref()?;
    let first = first_code_part(code)?;
    let candidate = match level {
        0 => first.to_string(),
        1 => format!("{first}-snow"),
        n => format!("{first}-snow{n}"),
    };
    assets.block_by_code(&candidate)?.block_id
}

fn allow_snow_coverage(
    state: &ServerState,
    assets: &vs_assets::AssetRegistry,
    pos: (i32, i32, i32),
    id: i32,
) -> bool {
    let class = assets
        .block(id)
        .and_then(|block| block.blockclass.as_deref())
        .unwrap_or("");
    if is_microblock_class(class) {
        // `BlockMicroBlock.AllowSnowCoverage`: the BE's `sideAlmostSolid[UP]`.
        if let Some(micro) = state.world.microblock_at(pos) {
            return micro.side_almost_solid(4);
        }
    }
    assets
        .block(id)
        .and_then(|block| block.side_solid_flags.get(4))
        .copied()
        .unwrap_or(0)
        != 0
}

pub(crate) fn snow_covered_variant(
    assets: &vs_assets::AssetRegistry,
    id: i32,
    snow_level: f32,
    layer_ids: &[i32; 3],
) -> Option<i32> {
    let block = assets.block(id)?;
    let code = block.code.as_deref().unwrap_or("");
    let class = block.blockclass.as_deref().unwrap_or("");
    if is_microblock_class(class) {
        // `Block.GetSnowCoveredVariant` over the microblock-specific
        // `snowCovered1..3`/`notSnowCovered` set in `BlockMicroBlock.OnLoaded`.
        microblock_variant(assets, id, 1)?;
        for (threshold, level) in [(3.0, 3), (2.0, 2), (1.0, 1)] {
            if snow_level >= threshold {
                if let Some(variant) = microblock_variant(assets, id, level) {
                    return Some(variant);
                }
            }
        }
        return microblock_variant(assets, id, 0);
    }
    if class == "BlockSnowLayer" || code.starts_with("snowlayer-") {
        let level = snow_level as i32;
        if level <= 0 {
            return Some(0);
        }
        if level >= 8 {
            return assets
                .block_by_code("snowblock")
                .and_then(|block| block.block_id)
                .or(Some(id));
        }
        let index = (level as usize).clamp(1, 7) - 1;
        return assets
            .block_by_code(&format!("snowlayer-{}", index + 1))
            .and_then(|block| block.block_id)
            .or(Some(id));
    }
    if class == "BlockSnow" || code == "snowblock" {
        if snow_level <= 0.0 {
            return Some(0);
        }
        if snow_level >= 8.0 {
            return Some(id);
        }
        return layer_ids
            .get((snow_level as usize).clamp(1, 3) - 1)
            .copied()
            .filter(|id| *id != 0)
            .or(Some(id));
    }

    let parts: Vec<&str> = code.split('-').collect();
    let cover_index = parts
        .iter()
        .position(|part| matches!(*part, "free" | "snow" | "snow2" | "snow3"))?;
    let desired = if snow_level >= 3.0 {
        3
    } else if snow_level >= 2.0 {
        2
    } else if snow_level >= 1.0 {
        1
    } else {
        0
    };
    // Vanilla falls back to the next lower cover variant when a specific
    // snow-covered block does not exist.
    for level in (0..=desired).rev() {
        let token = match level {
            3 => "snow3",
            2 => "snow2",
            1 => "snow",
            _ => "free",
        };
        let mut candidate = parts.clone();
        candidate[cover_index] = token;
        let candidate = candidate.join("-");
        if let Some(block) = assets.block_by_code(&candidate) {
            return block.block_id;
        }
    }
    None
}

fn perform_snow_level_update(
    state: &ServerState,
    assets: &vs_assets::AssetRegistry,
    pos: (i32, i32, i32),
    new_block: i32,
    _snow_level: f32,
) {
    let here = effective_block_id(state, pos);
    if here == new_block {
        return;
    }
    let here_block = assets.block(here);
    let new_block_type = assets.block(new_block);
    let here_material_snow = here_block
        .and_then(|block| block.block_material)
        .unwrap_or(0)
        == 9;
    let same_first_part = here_block
        .and_then(|block| block.code.as_deref())
        .and_then(first_code_part)
        == new_block_type
            .and_then(|block| block.code.as_deref())
            .and_then(first_code_part);
    if here != 0 && !here_material_snow && !same_first_part {
        return;
    }
    let here_class = here_block
        .and_then(|block| block.blockclass.as_deref())
        .unwrap_or("");
    if is_microblock_class(here_class) {
        // `BlockMicroBlock.PerformSnowLevelUpdate` exchanges the block and
        // keeps the chiseled shape.
        state.world.exchange_block(pos, new_block);
        state.world.broadcast_block_exchange(pos, new_block, None);
    } else {
        state.world.set_block_snow_silent(pos, new_block);
        state.world.broadcast_block_edit(pos, new_block, None);
    }
}

fn first_code_part(code: &str) -> Option<&str> {
    code.split(':').next_back()?.split('-').next()
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// `FloatDataMap3D.GetLerped` for the 2x2x2 snow snapshot.
fn lerp_snow(values: &[f32; 8], x: f32, y: f32, z: f32) -> f32 {
    let x = x.clamp(0.0, 0.999_999);
    let y = y.clamp(0.0, 0.999_999);
    let z = z.clamp(0.0, 0.999_999);
    let ix = x as usize;
    let iy = y as usize;
    let iz = z as usize;
    let fx = x - ix as f32;
    let fy = y - iy as f32;
    let fz = z - iz as f32;
    let index = |x: usize, y: usize, z: usize| (y * SNOW_ACCUM_RESOLUTION + z) * SNOW_ACCUM_RESOLUTION + x;
    let lower = lerp(
        lerp(values[index(ix, iy, iz)], values[index(ix + 1, iy, iz)], fx),
        lerp(
            values[index(ix, iy, iz + 1)],
            values[index(ix + 1, iy, iz + 1)],
            fx,
        ),
        fz,
    );
    let upper = lerp(
        lerp(
            values[index(ix, iy + 1, iz)],
            values[index(ix + 1, iy + 1, iz)],
            fx,
        ),
        lerp(
            values[index(ix, iy + 1, iz + 1)],
            values[index(ix + 1, iy + 1, iz + 1)],
            fx,
        ),
        fz,
    );
    lerp(lower, upper, fy)
}

/// Run the vanilla snow queue on the 100 ms clock. Returns the chunk count
/// processed, used by the metrics loop.
pub fn tick(state: &std::sync::Arc<ServerState>, budget: usize) -> usize {
    if !state.climate().snow_accum {
        return 0;
    }
    let before = state.snow.chunk_count();
    state.snow.tick(state, budget);
    state.snow.chunk_count().saturating_sub(before)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn registry() -> vs_assets::AssetRegistry {
        vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
            .or_else(|_| vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame")))
            .expect("asset registry")
    }

    #[test]
    fn snow_layer_levels_and_covered_variants_match_vanilla() {
        let assets = registry();
        let one = assets
            .block_by_code("snowlayer-1")
            .and_then(|block| block.block_id)
            .unwrap();
        let three = assets
            .block_by_code("snowlayer-3")
            .and_then(|block| block.block_id)
            .unwrap();
        assert_eq!(snow_level(&assets, one), 1.0);
        assert_eq!(snow_level(&assets, three), 3.0);
        let layers = SNOW_LAYER_CODES.map(|code| {
            assets
                .block_by_code(code)
                .and_then(|block| block.block_id)
                .unwrap()
        });
        let two = assets
            .block_by_code("snowlayer-2")
            .and_then(|block| block.block_id)
            .unwrap();
        assert_eq!(
            snow_covered_variant(&assets, one, 2.0, &layers),
            Some(two)
        );
        assert_eq!(snow_covered_variant(&assets, one, 0.0, &layers), Some(0));
    }

    #[test]
    fn snow_snapshot_lerp_matches_float_data_map() {
        let mut values = [0.0f32; 8];
        for (index, value) in values.iter_mut().enumerate() {
            *value = index as f32;
        }
        // Corner (0,0,0).
        assert!((lerp_snow(&values, 0.0, 0.0, 0.0) - 0.0).abs() < 1e-6);
        // x=1, y=1, z=1 corner.
        assert!((lerp_snow(&values, 0.999, 0.999, 0.999) - 7.0).abs() < 0.01);
        // Midpoint in x only.
        assert!((lerp_snow(&values, 0.5, 0.0, 0.0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn snow_chunk_file_round_trips() {
        let dir = std::env::temp_dir().join(format!("vs-snow-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let manager = SnowAccum::new(&dir);
        let mut chunk = SnowChunk::default();
        chunk.last_update_hours = 12.5;
        chunk.accum[7] = -0.75;
        manager
            .chunks
            .lock()
            .unwrap()
            .insert((3, -4), chunk);
        manager.save().unwrap();
        let loaded = SnowAccum::new(&dir);
        let chunk = loaded.chunk(3, -4);
        assert_eq!(chunk.last_update_hours, 12.5);
        assert_eq!(chunk.accum[7], -0.75);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use std::sync::Arc;

    fn state_for_snow(tag: &str) -> (Arc<ServerState>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("vs-snow-state-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = clap::Parser::parse_from([
            "vs-server",
            "--flat-world",
            "--ground-y",
            "100",
        ]);
        let state = Arc::new(ServerState::new(
            config,
            crate::fixtures::Fixtures::default(),
            Some(Arc::new(super::tests::registry())),
            Arc::new(crate::world::World::load(&dir, false)),
            Arc::new(crate::metrics::Metrics::default()),
            None,
        ));
        (state, dir)
    }

    #[test]
    fn uploaded_snapshot_places_a_snow_layer_on_an_exposed_block() {
        let (state, dir) = state_for_snow("layer");
        let assets = state.assets.as_deref().unwrap();
        let stone = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .unwrap();
        state.world.set_time(0, 0);
        state.world.set_block((0, 100, 0), stone);
        let mut column = crate::world::GeneratedChunkData::default();
        column.rain_height = vec![100u16; 1024];
        state.world.set_generated_column(0, 0, column);

        let mut snapshot = crate::weather::SnowSnapshot::default();
        snapshot.total_hours = 0.5;
        snapshot.values = [3.0; 8];
        state
            .weather
            .test_push_snow_snapshot(&state, 0, 0, snapshot);
        state.snow.update_chunk(&state, 0, 0);

        let placed = state.world.block_at_or((0, 101, 0), 0);
        let code = assets
            .block(placed)
            .and_then(|block| block.code.as_deref())
            .unwrap_or("");
        assert!(
            code.starts_with("snowlayer-"),
            "expected a snow layer above the stone, got {code}"
        );
        let chunk = state.snow.chunk(0, 0);
        assert!(chunk.last_update_hours >= 0.5);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn snow_cover_updates_follow_first_code_part_and_material_rules() {
        let (state, dir) = state_for_snow("cover");
        let assets = state.assets.as_deref().unwrap();
        let free = assets
            .block_by_code("tallgrass-medium-free")
            .and_then(|block| block.block_id)
            .unwrap();
        let snow = assets
            .block_by_code("tallgrass-medium-snow")
            .and_then(|block| block.block_id)
            .unwrap();
        state.world.set_block((1, 101, 1), free);
        perform_snow_level_update(&state, assets, (1, 101, 1), snow, 1.0);
        assert_eq!(state.world.block_at_or((1, 101, 1), 0), snow);
        perform_snow_level_update(&state, assets, (1, 101, 1), free, 0.0);
        assert_eq!(state.world.block_at_or((1, 101, 1), 0), free);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

