//! Server-side relighting after block edits: a port of vanilla
//! `ServerSystemRelight` and the incremental `ChunkIlluminator` updates
//! (`UpdateSunLight`, `PlaceBlockLight`, `RemoveBlockLight`,
//! `UpdateBlockLight`).
//!
//! `World` queues an `UpdateLightingTask` for every block edit. A server
//! thread drains the queue every 10 ms, as vanilla's separate-thread tick
//! does, updating per-chunk light layers seeded from the chunk's own light
//! data. Updated layers are written into saved chunks and answer server
//! sunlight queries.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::sync::{Arc, Mutex, RwLock};

use prost::Message;

use crate::world::World;

type ChunkKey = (i32, i32, i32);

const CHUNK_SIZE: i32 = 32;
const CHUNK_VOLUME: usize = 32 * 32 * 32;
const VISITED_CENTER: usize = 125_023;
const VISITED_LEN: usize = 250_047;

/// `BlockFacing.ALLNORMALI`: north, east, south, west, up, down.
const NORMALS: [(i32, i32, i32); 6] = [
    (0, 0, -1),
    (1, 0, 0),
    (0, 0, 1),
    (-1, 0, 0),
    (0, 1, 0),
    (0, -1, 0),
];

/// `TileSideEnum.GetOpposite`.
fn opposite(side: usize) -> i32 {
    (side ^ (2 - side / 4)) as i32
}

/// `Block.LightAbsorption` and `Block.LightHsv` indexed by block id.
#[derive(Default)]
pub struct LightProps {
    absorption: Vec<u8>,
    hsv: Vec<[u8; 3]>,
}

impl LightProps {
    pub fn from_assets(assets: &vs_assets::AssetRegistry) -> Self {
        let max_id = assets
            .assets
            .blocks
            .iter()
            .filter_map(|block| block.block_id)
            .max()
            .unwrap_or(0)
            .max(0) as usize;
        let mut props = Self {
            absorption: vec![0; max_id + 1],
            hsv: vec![[0; 3]; max_id + 1],
        };
        for block in &assets.assets.blocks {
            let Some(id) = block.block_id.filter(|id| *id >= 0) else {
                continue;
            };
            let id = id as usize;
            props.absorption[id] = block.light_absorption.unwrap_or(0).clamp(0, 255) as u8;
            let channel = |index: usize| {
                block
                    .light_hsv
                    .get(index)
                    .copied()
                    .unwrap_or(0)
                    .clamp(0, 255) as u8
            };
            props.hsv[id] = [channel(0), channel(1), channel(2)];
        }
        props
    }

    #[cfg(test)]
    pub fn from_tables(absorption: Vec<u8>, hsv: Vec<[u8; 3]>) -> Self {
        Self { absorption, hsv }
    }

    fn absorption(&self, id: i32) -> i32 {
        usize::try_from(id)
            .ok()
            .and_then(|id| self.absorption.get(id))
            .copied()
            .unwrap_or(0) as i32
    }

    fn hsv(&self, id: i32) -> [u8; 3] {
        usize::try_from(id)
            .ok()
            .and_then(|id| self.hsv.get(id))
            .copied()
            .unwrap_or([0; 3])
    }
}

/// Returns the `ServerChunk` field (tag 1 + length + body) for a chunk the
/// server has loaded, or `None` when the chunk is not available.
pub type ChunkFieldSource = Arc<dyn Fn(ChunkKey) -> Option<Arc<[u8]>> + Send + Sync>;

struct LightConfig {
    props: LightProps,
    source: ChunkFieldSource,
    map_size_x: i32,
    map_size_y: i32,
    map_size_z: i32,
    sun_brightness: i32,
}

struct ChunkLight {
    light: Vec<i32>,
    /// `IWorldChunk.LightPositions`, in insertion order.
    positions: Vec<i32>,
    dirty: bool,
}

/// `UpdateLightingTask`.
#[derive(Debug, Clone, Copy)]
struct LightingTask {
    old_block_id: i32,
    new_block_id: i32,
    pos: (i32, i32, i32),
}

/// One chunk's updated light layer, encoded for the save.
pub struct SavedChunkLight {
    pub light: Vec<u8>,
    pub light_sat: Vec<u8>,
    pub light_positions: Vec<i32>,
}

#[derive(Default)]
pub struct LightStore {
    config: RwLock<Option<Arc<LightConfig>>>,
    chunks: Mutex<HashMap<ChunkKey, ChunkLight>>,
    tasks: Mutex<VecDeque<LightingTask>>,
}

impl LightStore {
    pub fn configure(
        &self,
        props: LightProps,
        source: ChunkFieldSource,
        map_size: (i32, i32, i32),
        sun_brightness: i32,
    ) {
        *self.config.write().expect("relight config") = Some(Arc::new(LightConfig {
            props,
            source,
            map_size_x: map_size.0,
            map_size_y: map_size.1,
            map_size_z: map_size.2,
            sun_brightness,
        }));
    }

    fn enabled(&self) -> bool {
        self.config.read().expect("relight config").is_some()
    }

    /// `ServerWorldMap.UpdateLighting`.
    pub fn enqueue(&self, old_block_id: i32, new_block_id: i32, pos: (i32, i32, i32)) {
        if !self.enabled() {
            return;
        }
        self.tasks
            .lock()
            .expect("relight tasks")
            .push_back(LightingTask {
                old_block_id,
                new_block_id,
                pos,
            });
    }

    #[cfg(test)]
    pub fn has_pending(&self) -> bool {
        !self.tasks.lock().expect("relight tasks").is_empty()
    }

    /// `ServerSystemRelight.ProcessLightingQueue`.
    pub fn process(&self, world: &World) {
        let Some(config) = self.config.read().expect("relight config").clone() else {
            return;
        };
        loop {
            let Some(task) = self.tasks.lock().expect("relight tasks").pop_front() else {
                break;
            };
            let (x, y, z) = task.pos;
            // `WorldMap.IsValidPos`: Y is the internal Y, and positions past
            // the map edge are only valid in other dimensions.
            if (x | y | z) < 0
                || ((x >= config.map_size_x || z >= config.map_size_z)
                    && y < crate::dimensions::DIMENSION_BLOCKS)
            {
                continue;
            }
            let mut chunks = self.chunks.lock().expect("relight chunks");
            let mut illuminator = Illuminator::new(&config, world, &mut chunks);
            illuminator.process_task(task);
        }
    }

    /// Current sunlight (0..31) at a position, when the chunk was relit.
    pub fn sunlight_at(&self, pos: (i32, i32, i32)) -> Option<u8> {
        let key = chunk_key(pos);
        let chunks = self.chunks.lock().expect("relight chunks");
        let chunk = chunks.get(&key)?;
        Some((chunk.light[local_index(pos)] & 0x1F) as u8)
    }

    /// Current block light brightness (0..31) at a position, when relit.
    #[allow(dead_code)]
    pub fn block_light_at(&self, pos: (i32, i32, i32)) -> Option<u8> {
        let chunks = self.chunks.lock().expect("relight chunks");
        let chunk = chunks.get(&chunk_key(pos))?;
        Some(((chunk.light[local_index(pos)] >> 5) & 0x1F) as u8)
    }

    /// Chunks whose light changed since the last save, with their encoded
    /// light layer. Marks them saved.
    pub fn take_dirty(&self) -> HashMap<ChunkKey, SavedChunkLight> {
        let mut chunks = self.chunks.lock().expect("relight chunks");
        let mut out = HashMap::new();
        for (key, chunk) in chunks.iter_mut() {
            if !chunk.dirty {
                continue;
            }
            chunk.dirty = false;
            let (light, light_sat) = encode_light_values(&chunk.light);
            out.insert(
                *key,
                SavedChunkLight {
                    light,
                    light_sat,
                    light_positions: chunk.positions.clone(),
                },
            );
        }
        out
    }

    /// Put back light layers whose save failed so the next save retries.
    pub fn mark_dirty(&self, keys: impl IntoIterator<Item = ChunkKey>) {
        let mut chunks = self.chunks.lock().expect("relight chunks");
        for key in keys {
            if let Some(chunk) = chunks.get_mut(&key) {
                chunk.dirty = true;
            }
        }
    }
}

fn chunk_key(pos: (i32, i32, i32)) -> ChunkKey {
    (
        pos.0.div_euclid(CHUNK_SIZE),
        pos.1.div_euclid(CHUNK_SIZE),
        pos.2.div_euclid(CHUNK_SIZE),
    )
}

fn local_index(pos: (i32, i32, i32)) -> usize {
    ((pos.1.rem_euclid(CHUNK_SIZE) * CHUNK_SIZE + pos.2.rem_euclid(CHUNK_SIZE)) * CHUNK_SIZE
        + pos.0.rem_euclid(CHUNK_SIZE)) as usize
}

/// Light fields of a `Packet_ServerChunk`; other fields are skipped.
#[derive(Clone, PartialEq, Message)]
struct ChunkLightFields {
    #[prost(bytes = "vec", optional, tag = "2")]
    light: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "3")]
    light_sat: Option<Vec<u8>>,
    #[prost(int32, repeated, packed = "false", tag = "9")]
    light_positions: Vec<i32>,
}

fn read_varint(bytes: &[u8], offset: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *bytes.get(*offset)?;
        *offset += 1;
        value |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

/// Decode the light layer of a `ServerChunk` field.
fn chunk_light_from_field(field: &[u8]) -> Option<ChunkLight> {
    let mut offset = 0;
    let tag = read_varint(field, &mut offset)?;
    if tag != (1 << 3) | 2 {
        return None;
    }
    let len = read_varint(field, &mut offset)? as usize;
    let body = field.get(offset..offset.checked_add(len)?)?;
    let fields = ChunkLightFields::decode(body).ok()?;
    let light = decode_light_values(fields.light.as_deref(), fields.light_sat.as_deref())
        .unwrap_or_else(|| vec![0; CHUNK_VOLUME]);
    let mut positions = Vec::new();
    for position in fields.light_positions {
        if !positions.contains(&position) {
            positions.push(position);
        }
    }
    Some(ChunkLight {
        light,
        positions,
        dirty: false,
    })
}

/// `ChunkDataLayer.DecompressSeparate` for a light layer: zstd bit planes in
/// `light` and a zstd int palette in `light_sat`. A missing layer reads as
/// zero, as does a one-entry palette (`GetFromBits0`).
pub(crate) fn decode_light_values(light: Option<&[u8]>, light_sat: Option<&[u8]>) -> Option<Vec<i32>> {
    let sat = light_sat.filter(|bytes| !bytes.is_empty());
    let Some(sat) = sat else {
        return Some(vec![0; CHUNK_VOLUME]);
    };
    let palette_bytes = zstd::stream::decode_all(Cursor::new(sat)).ok()?;
    let palette: Vec<i32> = palette_bytes
        .chunks_exact(4)
        .map(|c| i32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    if palette.len() <= 1 {
        return Some(vec![0; CHUNK_VOLUME]);
    }
    let bitsize = (usize::BITS - (palette.len() - 1).leading_zeros()) as usize;
    let planes = zstd::stream::decode_all(Cursor::new(light?)).ok()?;
    if planes.len() < bitsize * 4096 {
        return None;
    }
    let mut out = vec![0i32; CHUNK_VOLUME];
    for (index, value) in out.iter_mut().enumerate() {
        let word = index / 32;
        let bit = index % 32;
        let mut palette_index = 0usize;
        for plane in 0..bitsize {
            let offset = plane * 4096 + word * 4;
            let w = u32::from_le_bytes(planes[offset..offset + 4].try_into().unwrap());
            palette_index |= (((w >> bit) & 1) as usize) << plane;
        }
        *value = palette.get(palette_index).copied().unwrap_or(0);
    }
    Some(out)
}

/// `ChunkDataLayer.CompressSeparate` for a full light layer. The palette
/// always starts with 0. An all-dark layer is written as empty bytes, as for
/// generated chunks without light.
pub(crate) fn encode_light_values(light: &[i32]) -> (Vec<u8>, Vec<u8>) {
    let mut palette = vec![0i32];
    let mut index_of: HashMap<i32, u32> = HashMap::from([(0, 0)]);
    for &value in light {
        if let std::collections::hash_map::Entry::Vacant(entry) = index_of.entry(value) {
            entry.insert(palette.len() as u32);
            palette.push(value);
        }
    }
    if palette.len() == 1 {
        return (Vec::new(), Vec::new());
    }
    let bitsize = (usize::BITS - (palette.len() - 1).leading_zeros()) as usize;
    let mut words = vec![0u32; bitsize * 1024];
    for (index, value) in light.iter().enumerate() {
        let palette_index = index_of[value];
        let word = index / 32;
        let bit = 1u32 << (index % 32);
        for plane in 0..bitsize {
            if (palette_index >> plane) & 1 != 0 {
                words[plane * 1024 + word] |= bit;
            }
        }
    }
    let mut planes = Vec::with_capacity(words.len() * 4);
    for word in words {
        planes.extend_from_slice(&word.to_le_bytes());
    }
    let mut palette_bytes = Vec::with_capacity(palette.len() * 4);
    for value in palette {
        palette_bytes.extend_from_slice(&value.to_le_bytes());
    }
    (
        zstd::bulk::compress(&planes, -3).unwrap_or_default(),
        zstd::bulk::compress(&palette_bytes, -3).unwrap_or_default(),
    )
}

/// `QueueOfInt`, including its ring-buffer growth and the
/// `EnqueueIfLarger` scan over the occupied slots.
struct QueueOfInt {
    count: usize,
    max_size: usize,
    tail: usize,
    head: usize,
    array: Vec<i32>,
}

fn pack(a: i32, b: i32, c: i32, d: i32) -> i32 {
    (a.wrapping_add(128))
        .wrapping_add(b.wrapping_add(128) << 8)
        .wrapping_add(c.wrapping_add(128) << 16)
        .wrapping_add(d.wrapping_shl(24))
}

impl QueueOfInt {
    fn new() -> Self {
        Self {
            count: 0,
            max_size: 27,
            tail: 0,
            head: 0,
            array: vec![0; 27],
        }
    }

    fn enqueue4(&mut self, a: i32, b: i32, c: i32, d: i32) {
        self.enqueue(pack(a, b, c, d));
    }

    fn enqueue(&mut self, value: i32) {
        if self.count == self.max_size {
            self.expand();
        }
        let slot = self.tail % self.max_size;
        self.array[slot] = value;
        self.tail += 1;
        self.count += 1;
    }

    fn enqueue_if_larger4(&mut self, a: i32, b: i32, c: i32, d: i32) {
        self.enqueue_if_larger(pack(a, b, c, d));
    }

    fn enqueue_if_larger(&mut self, value: i32) {
        let h = self.head % self.max_size;
        let t = self.tail % self.max_size;
        let matching = value & 0xFF_FFFF;
        let found = if t >= h {
            (h..t).find(|&i| self.array[i] & 0xFF_FFFF == matching)
        } else {
            (0..t)
                .chain(h..self.array.len())
                .find(|&i| self.array[i] & 0xFF_FFFF == matching)
        };
        match found {
            Some(i) => {
                if (self.array[i] & 0x1F00_0000) < (value & 0x1F00_0000) {
                    self.array[i] = value;
                }
            }
            None => self.enqueue(value),
        }
    }

    fn dequeue(&mut self) -> i32 {
        self.count -= 1;
        let value = self.array[self.head % self.max_size];
        self.head += 1;
        value
    }

    fn expand(&mut self) {
        self.head %= self.max_size;
        let old = self.max_size;
        self.max_size = self.max_size * 2 + 1;
        let mut array = vec![0; self.max_size];
        if self.head == 0 {
            array[..old].copy_from_slice(&self.array[..old]);
        } else {
            let first = old - self.head;
            array[..first].copy_from_slice(&self.array[self.head..old]);
            array[first..old].copy_from_slice(&self.array[..self.head]);
        }
        self.array = array;
        self.head = 0;
        self.tail = self.count;
    }
}

/// `FastSetOfInts`.
#[derive(Default)]
struct FastSetOfInts {
    set: Vec<i32>,
}

impl FastSetOfInts {
    fn add4(&mut self, a: i32, b: i32, c: i32, d: i32) {
        let value = pack(a, b, c, d);
        if !self.set.contains(&value) {
            self.set.push(value);
        }
    }

    fn remove_if_matches(&mut self, a: i32, b: i32, c: i32, d: i32) {
        let value = pack(a, b, c, d);
        if let Some(index) = self.set.iter().rposition(|v| *v == value) {
            self.set.remove(index);
        }
    }
}

/// `LightSourcesAtBlock`.
#[derive(Default)]
struct LightSourcesAtBlock {
    hsvs: Vec<[u8; 3]>,
}

impl LightSourcesAtBlock {
    fn add(&mut self, h: u8, s: u8, v: u8) {
        if self.hsvs.len() <= 14 {
            self.hsvs.push([h, s, v]);
        }
    }
}

/// `ColorUtil.HsvToRgb`.
fn hsv_to_rgb(h: i32, s: i32, v: i32) -> i32 {
    if v == 0 {
        return 0;
    }
    if s == 0 {
        return (v << 16) | (v << 8) | v;
    }
    let region = h / 43;
    let remainder = (h - region * 43) * 6;
    let p = (v * (255 - s)) >> 8;
    let q = (v * (255 - ((s * remainder) >> 8))) >> 8;
    let t = (v * (255 - ((s * (255 - remainder)) >> 8))) >> 8;
    match region {
        0 => (v << 16) | (t << 8) | p,
        1 => (q << 16) | (v << 8) | p,
        2 => (p << 16) | (v << 8) | t,
        3 => (p << 16) | (q << 8) | v,
        4 => (t << 16) | (p << 8) | v,
        _ => (v << 16) | (p << 8) | q,
    }
}

/// `ColorUtil.Rgb2Hsv(float, float, float)`.
fn rgb_to_hsv(mut r: f32, mut g: f32, mut b: f32) -> i32 {
    let mut k = 0f32;
    if g < b {
        std::mem::swap(&mut g, &mut b);
        k = -1.0;
    }
    if r < g {
        std::mem::swap(&mut r, &mut g);
        k = -1.0 / 3.0 - k;
    }
    let chroma = r - g.min(b);
    ((255.0 * (k + (g - b) / (6.0 * chroma + 1e-20)).abs()) as i32)
        | (((255.0 * chroma / (r + 1e-20)) as i32) << 8)
        | ((r as i32) << 16)
}

const HUE_QUANTITIES: i32 = 64;
const SAT_QUANTITIES: i32 = 8;

struct Illuminator<'a> {
    config: &'a LightConfig,
    world: &'a World,
    chunks: &'a mut HashMap<ChunkKey, ChunkLight>,
    /// Chunks the source could not provide during this task.
    missing: HashSet<ChunkKey>,
    /// Solid and fluid layers read once per task.
    blocks: HashMap<ChunkKey, (Vec<i32>, Vec<i32>)>,
    visited: Vec<i32>,
    iteration: i32,
    visited_nodes: Vec<((i32, i32, i32), LightSourcesAtBlock)>,
    visited_index: HashMap<(i32, i32, i32), usize>,
}

impl<'a> Illuminator<'a> {
    fn new(
        config: &'a LightConfig,
        world: &'a World,
        chunks: &'a mut HashMap<ChunkKey, ChunkLight>,
    ) -> Self {
        Self {
            config,
            world,
            chunks,
            missing: HashSet::new(),
            blocks: HashMap::new(),
            visited: vec![0; VISITED_LEN],
            iteration: 0,
            visited_nodes: Vec::new(),
            visited_index: HashMap::new(),
        }
    }

    /// `GetUnpackedChunkFast`: whether the chunk at chunk coordinates is
    /// available, loading its light layer on first use.
    fn has_chunk(&mut self, key: ChunkKey) -> bool {
        if self.chunks.contains_key(&key) {
            return true;
        }
        if self.missing.contains(&key) {
            return false;
        }
        let loaded = (self.config.source)(key).and_then(|field| chunk_light_from_field(&field));
        match loaded {
            Some(chunk) => {
                self.chunks.insert(key, chunk);
                true
            }
            None => {
                self.missing.insert(key);
                false
            }
        }
    }

    fn has_chunk_at(&mut self, x: i32, y: i32, z: i32) -> bool {
        self.has_chunk(chunk_key((x, y, z)))
    }

    fn light(&self, pos: (i32, i32, i32)) -> i32 {
        self.chunks
            .get(&chunk_key(pos))
            .map(|chunk| chunk.light[local_index(pos)])
            .unwrap_or(0)
    }

    fn set_light(&mut self, pos: (i32, i32, i32), value: i32) {
        if let Some(chunk) = self.chunks.get_mut(&chunk_key(pos)) {
            let slot = &mut chunk.light[local_index(pos)];
            if *slot != value {
                *slot = value;
                chunk.dirty = true;
            }
        }
    }

    fn sunlight(&self, pos: (i32, i32, i32)) -> i32 {
        self.light(pos) & 0x1F
    }

    /// `SetSunlight` / `SetSunlight_Buffered`.
    fn set_sunlight(&mut self, pos: (i32, i32, i32), level: i32) {
        let value = (self.light(pos) & -32) | level;
        self.set_light(pos, value);
    }

    fn blocklight(&self, pos: (i32, i32, i32)) -> i32 {
        (self.light(pos) >> 5) & 0x1F
    }

    /// `SetBlocklight` / `SetBlocklight_Buffered`.
    fn set_blocklight(&mut self, pos: (i32, i32, i32), value: i32) {
        let value = (self.light(pos) & 0x1F) | value;
        self.set_light(pos, value);
    }

    fn layers(&mut self, key: ChunkKey) -> &(Vec<i32>, Vec<i32>) {
        let world = self.world;
        self.blocks
            .entry(key)
            .or_insert_with(|| world.chunk_layers(key))
    }

    /// `chunk.Data[index3d]`: the solid block id.
    fn solid(&mut self, pos: (i32, i32, i32)) -> i32 {
        let index = local_index(pos);
        self.layers(chunk_key(pos)).0.get(index).copied().unwrap_or(0)
    }

    /// `WorldChunk.GetLightAbsorptionAt`.
    fn absorption_at(&mut self, pos: (i32, i32, i32)) -> i32 {
        let index = local_index(pos);
        let (solid, fluid) = {
            let layers = self.layers(chunk_key(pos));
            (
                layers.0.get(index).copied().unwrap_or(0),
                layers.1.get(index).copied().unwrap_or(0),
            )
        };
        let props = &self.config.props;
        if solid == 0 {
            return props.absorption(fluid);
        }
        let solid_absorb = props.absorption(solid);
        if fluid == 0 {
            return solid_absorb;
        }
        solid_absorb.max(props.absorption(fluid))
    }

    /// `ServerSystemRelight.ProcessLightingTask` for a block change.
    fn process_task(&mut self, task: LightingTask) {
        let (x, y, z) = task.pos;
        let props = &self.config.props;
        let old_hsv = props.hsv(task.old_block_id);
        let new_hsv = props.hsv(task.new_block_id);
        let old_absorb = props.absorption(task.old_block_id);
        let new_absorb = props.absorption(task.new_block_id);
        if old_hsv[2] > 0 {
            self.remove_block_light(old_hsv, x, y, z);
        }
        if new_hsv[2] > 0 {
            self.place_block_light(new_hsv, x, y, z);
        }
        if old_hsv[2] == 0 && new_hsv[2] == 0 && old_absorb != new_absorb {
            self.update_block_light(old_absorb, new_absorb, x, y, z);
        }
        if new_absorb != old_absorb {
            self.update_sun_light(x, y, z, old_absorb, new_absorb);
        }
    }

    /// `ChunkIlluminator.IsValidPos`.
    fn is_valid_pos(&self, x: i32, y: i32, z: i32) -> bool {
        x >= 0
            && y >= 0
            && z >= 0
            && x < self.config.map_size_x
            && y % 32768 <= self.config.map_size_y
            && z <= self.config.map_size_z
    }

    fn sun_light_level_at(&mut self, x: i32, y: i32, z: i32) -> i32 {
        if !self.has_chunk_at(x, y, z) {
            return self.config.sun_brightness;
        }
        self.sunlight((x, y, z))
    }

    fn set_sun_light_level_at(&mut self, x: i32, y: i32, z: i32, level: i32) {
        if self.has_chunk_at(x, y, z) {
            self.set_sunlight((x, y, z), level);
        }
    }

    fn sun_light_from_neighbour(&mut self, x: i32, y: i32, z: i32, directly_illuminated: bool) -> i32 {
        let floor = y / 32768 * 32768;
        let mut best = 0;
        for (i, (fx, fy, fz)) in NORMALS.iter().enumerate() {
            let (nx, ny, nz) = (x + fx, y + fy, z + fz);
            if (nx | nz) >= 0
                && ny >= floor
                && nx < self.config.map_size_x
                && ny < self.config.map_size_y + floor
                && nz < self.config.map_size_z
                && self.has_chunk_at(nx, ny, nz)
            {
                let absorb = self.absorption_at((nx, ny, nz));
                let step = if i == 4 && directly_illuminated { 0 } else { 1 };
                best = best.max(self.sunlight((nx, ny, nz)) - absorb - step);
            }
        }
        best
    }

    /// `ChunkIlluminator.UpdateSunLight`.
    fn update_sun_light(&mut self, x: i32, y: i32, z: i32, old_absorb: i32, new_absorb: i32) {
        if new_absorb == old_absorb {
            return;
        }
        let floor = y / 32768 * 32768;
        let (mx, my, mz) = (
            self.config.map_size_x,
            self.config.map_size_y,
            self.config.map_size_z,
        );
        if x < 0 || y < 0 || z < 0 || x >= mx || y >= floor + my || z >= mz {
            return;
        }
        let mut need_spread = QueueOfInt::new();
        let directly = self.is_directly_illuminated(x, y, z);
        let center = (x, y, z);
        if new_absorb > old_absorb {
            if !self.has_chunk_at(x, y, z) {
                return;
            }
            let old_level = self.sunlight(center);
            self.set_sunlight(center, 0);
            let mut unhandled = QueueOfInt::new();
            for (i, (fx, fy, fz)) in NORMALS.iter().enumerate() {
                let (nx, ny, nz) = (x + fx, y + fy, z + fz);
                if nx >= 0 && ny >= floor && nz >= 0 && nx < mx && ny < floor + my && nz < mz {
                    let neib_w = old_level - old_absorb - 1 + i32::from(directly && i == 5);
                    let neib_now = self.sun_light_level_at(nx, ny, nz);
                    if neib_w >= neib_now {
                        unhandled.enqueue4(*fx, *fy, *fz, neib_w + ((opposite(i) + 1) << 5));
                    }
                }
            }
            self.clear_sunlight_at(&mut unhandled, center, directly, &mut need_spread);
        }
        let from_neighbours = self.sun_light_from_neighbour(x, y, z, directly);
        need_spread.enqueue4(0, 0, 0, from_neighbours);
        self.spread_sunlight_at(&mut need_spread, center, directly);
        if y > 0 {
            let below = self.sun_light_from_neighbour(x, y - 1, z, directly);
            self.set_sun_light_level_at(x, y - 1, z, below);
        }
        if new_absorb > old_absorb {
            for (fx, fy, fz) in NORMALS {
                let (nx, ny, nz) = (x + fx, y + fy, z + fz);
                if self.is_valid_pos(nx, ny, nz) {
                    let lit = self.is_directly_illuminated(nx, ny, nz);
                    let neib = self.sun_light_from_neighbour(nx, ny, nz, lit);
                    if neib > self.sun_light_level_at(nx, ny, nz) {
                        self.set_sun_light_level_at(nx, ny, nz, neib);
                    }
                }
            }
        }
    }

    /// `ChunkIlluminator.IsDirectlyIlluminated`.
    fn is_directly_illuminated(&mut self, x: i32, mut y: i32, z: i32) -> bool {
        let sun = self.config.sun_brightness;
        let mut total = 0;
        let own = self.sun_light_level_at(x, y, z);
        while y < self.config.map_size_y {
            y += 1;
            if !self.has_chunk_at(x, y, z) {
                break;
            }
            let level = self.sunlight((x, y, z));
            total += self.absorption_at((x, y, z));
            if sun - total < own {
                return false;
            }
            if level == sun {
                return true;
            }
            if own > level {
                return false;
            }
        }
        sun - total == own
    }

    fn unpack_offset(packed: i32, center: (i32, i32, i32)) -> (i32, i32, i32) {
        (
            (packed & 0xFF) - 128 + center.0,
            ((packed >> 8) & 0xFF) - 128 + center.1,
            ((packed >> 16) & 0xFF) - 128 + center.2,
        )
    }

    fn outside_map(&self, x: i32, y: i32, z: i32) -> bool {
        (x | y | z) < 0
            || x >= self.config.map_size_x
            || y >= self.config.map_size_y
            || z >= self.config.map_size_z
    }

    /// `ChunkIlluminator.SpreadSunlightAt`.
    fn spread_sunlight_at(&mut self, queue: &mut QueueOfInt, center: (i32, i32, i32), directly: bool) {
        while queue.count > 0 {
            let packed = queue.dequeue();
            let level = (packed >> 24) & 0x1F;
            if level == 0 {
                continue;
            }
            let (x, y, z) = Self::unpack_offset(packed, center);
            if !self.has_chunk_at(x, y, z) {
                continue;
            }
            self.set_sunlight((x, y, z), level);
            let absorb = self.absorption_at((x, y, z));
            if level - absorb <= 0 {
                continue;
            }
            let direction_in = ((packed >> 29) & 7) - 1;
            for (i, (fx, fy, fz)) in NORMALS.iter().enumerate() {
                if i as i32 == direction_in {
                    continue;
                }
                let (nx, ny, nz) = (x + fx, y + fy, z + fz);
                if self.outside_map(nx, ny, nz) || !self.has_chunk_at(nx, ny, nz) {
                    continue;
                }
                let step = if !directly || nx != center.0 || nz != center.2 || i != 5 {
                    1
                } else {
                    0
                };
                let spread = level - absorb - step;
                if self.sunlight((nx, ny, nz)) < spread {
                    queue.enqueue_if_larger4(
                        nx - center.0,
                        ny - center.1,
                        nz - center.2,
                        spread + ((opposite(i) + 1) << 5),
                    );
                }
            }
        }
    }

    /// `ChunkIlluminator.ClearSunlightAt`.
    fn clear_sunlight_at(
        &mut self,
        queue: &mut QueueOfInt,
        center: (i32, i32, i32),
        directly: bool,
        retained: &mut QueueOfInt,
    ) {
        let mut need_spread = FastSetOfInts::default();
        while queue.count > 0 {
            let packed = queue.dequeue();
            let (x, y, z) = Self::unpack_offset(packed, center);
            if !self.has_chunk_at(x, y, z) {
                continue;
            }
            let neib_old = self.sunlight((x, y, z));
            if neib_old != 0 {
                need_spread.remove_if_matches(x - center.0, y - center.1, z - center.2, neib_old);
            }
            self.set_sunlight((x, y, z), 0);
            let absorb = self.absorption_at((x, y, z));
            let old_light = ((packed >> 24) & 0x1F) - absorb;
            if old_light <= 0 {
                continue;
            }
            let direction_in = ((packed >> 29) & 7) - 1;
            for (i, (fx, fy, fz)) in NORMALS.iter().enumerate() {
                if i as i32 == direction_in {
                    continue;
                }
                let (nx, ny, nz) = (x + fx, y + fy, z + fz);
                if self.outside_map(nx, ny, nz) || !self.has_chunk_at(nx, ny, nz) {
                    continue;
                }
                let bonus = i32::from(directly && nx == center.0 && nz == center.2 && i == 5);
                let spread = old_light - 1 + bonus;
                if spread <= 0 {
                    continue;
                }
                let neib = self.sunlight((nx, ny, nz));
                if neib != 0 {
                    if neib <= spread {
                        queue.enqueue_if_larger4(
                            nx - center.0,
                            ny - center.1,
                            nz - center.2,
                            spread + ((opposite(i) + 1) << 5),
                        );
                    } else {
                        need_spread.add4(nx - center.0, ny - center.1, nz - center.2, neib);
                    }
                }
            }
        }
        for value in need_spread.set {
            retained.enqueue(value);
        }
    }

    fn add_light_position(&mut self, pos: (i32, i32, i32)) {
        let index = local_index(pos) as i32;
        if let Some(chunk) = self.chunks.get_mut(&chunk_key(pos)) {
            if !chunk.positions.contains(&index) {
                chunk.positions.push(index);
                chunk.dirty = true;
            }
        }
    }

    fn remove_light_position(&mut self, pos: (i32, i32, i32)) {
        let index = local_index(pos) as i32;
        if let Some(chunk) = self.chunks.get_mut(&chunk_key(pos)) {
            if let Some(slot) = chunk.positions.iter().position(|v| *v == index) {
                chunk.positions.remove(slot);
                chunk.dirty = true;
            }
        }
    }

    /// `ChunkIlluminator.PlaceBlockLight`.
    fn place_block_light(&mut self, hsv: [u8; 3], x: i32, y: i32, z: i32) {
        if !self.has_chunk_at(x, y, z) {
            return;
        }
        self.add_light_position((x, y, z));
        self.update_light_at(i32::from(hsv[2]), x, y, z);
    }

    /// `ChunkIlluminator.RemoveBlockLight`.
    fn remove_block_light(&mut self, hsv: [u8; 3], x: i32, y: i32, z: i32) {
        if !self.has_chunk_at(x, y, z) {
            return;
        }
        self.remove_light_position((x, y, z));
        let mut base = i32::from(hsv[2]);
        if base == 18 {
            base = 20;
        }
        let range = base - self.absorption_at((x, y, z)) - 1;
        self.spread_darkness(range, x, y, z);
        self.update_light_at(base, x, y, z);
    }

    /// `ChunkIlluminator.UpdateBlockLight`.
    fn update_block_light(&mut self, old_absorb: i32, new_absorb: i32, x: i32, y: i32, z: i32) {
        if !self.has_chunk_at(x, y, z) {
            return;
        }
        let v = self.blocklight((x, y, z));
        if old_absorb == new_absorb || v == 0 {
            return;
        }
        if new_absorb > old_absorb {
            self.spread_darkness(v - old_absorb - 1, x, y, z);
        }
        self.update_light_at(v, x, y, z);
    }

    /// `ChunkIlluminator.UpdateLightAt`.
    fn update_light_at(&mut self, range: i32, x: i32, y: i32, z: i32) {
        self.visited_nodes.clear();
        self.visited_index.clear();
        let sources = self.nearby_light_sources(x, y, z, range);
        for (sx, sy, sz) in sources {
            self.collect_light_values(sx, sy, sz, x, y, z, range);
        }
        let nodes = std::mem::take(&mut self.visited_nodes);
        for (pos, sources) in &nodes {
            self.recalc_block_light(*pos, sources);
        }
    }

    fn next_iteration(&mut self) -> i32 {
        self.iteration += 1;
        self.iteration
    }

    /// `ChunkIlluminator.SpreadDarkness`.
    fn spread_darkness(&mut self, range: i32, x: i32, y: i32, z: i32) {
        if range <= 0 {
            return;
        }
        let (mx, my, mz) = (
            self.config.map_size_x,
            self.config.map_size_y,
            self.config.map_size_z,
        );
        let mut queue = QueueOfInt::new();
        queue.enqueue(0x1F_1F1F | (range << 24));
        let near_edge = x < range - 1 || z < range - 1 || x >= mx - range + 1 || z >= mz - range + 1;
        if !self.has_chunk_at(x, y, z) {
            return;
        }
        self.set_blocklight((x, y, z), 0);
        let iteration = self.next_iteration();
        let (bx, by, bz) = (x - 31, y - 31, z - 31);
        self.visited[VISITED_CENTER] = iteration;
        while queue.count > 0 {
            let packed = queue.dequeue();
            for (fx, fy, fz) in NORMALS {
                let ox = (packed & 0xFF) + fx;
                let oy = ((packed >> 8) & 0xFF) + fy;
                let oz = ((packed >> 16) & 0xFF) + fz;
                let visited_index = ox + (oy * 63 + oz) * 63;
                let Some(slot) = usize::try_from(visited_index)
                    .ok()
                    .filter(|index| *index < VISITED_LEN)
                else {
                    continue;
                };
                if self.visited[slot] == iteration {
                    continue;
                }
                self.visited[slot] = iteration;
                let (nx, ny, nz) = (ox + bx, oy + by, oz + bz);
                if ny < 0
                    || ny % 32768 >= my
                    || (near_edge && (nx < 0 || nz < 0 || nx >= mx || nz >= mz))
                {
                    continue;
                }
                if !self.has_chunk_at(nx, ny, nz) {
                    continue;
                }
                if self.blocklight((nx, ny, nz)) > 0 {
                    self.set_blocklight((nx, ny, nz), 0);
                }
                let next = (packed >> 24) - self.absorption_at((nx, ny, nz)) - 1;
                if next > 0 {
                    queue.enqueue(ox | (oy << 8) | (oz << 16) | (next << 24));
                }
            }
        }
    }

    fn visit(&mut self, pos: (i32, i32, i32), h: u8, s: u8, v: u8) {
        let index = match self.visited_index.get(&pos) {
            Some(index) => *index,
            None => {
                self.visited_nodes.push((pos, LightSourcesAtBlock::default()));
                let index = self.visited_nodes.len() - 1;
                self.visited_index.insert(pos, index);
                index
            }
        };
        self.visited_nodes[index].1.add(h, s, v);
    }

    /// `ChunkIlluminator.CollectLightValuesForLightSource`.
    #[allow(clippy::too_many_arguments)]
    fn collect_light_values(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        for_x: i32,
        for_y: i32,
        for_z: i32,
        for_range: i32,
    ) {
        if (x | y | z) < 0 || !self.has_chunk_at(x, y, z) {
            return;
        }
        let block = self.solid((x, y, z));
        let [h, s, v] = self.config.props.hsv(block);
        let (mx, my, mz) = (
            self.config.map_size_x,
            self.config.map_size_y,
            self.config.map_size_z,
        );
        let mut queue = QueueOfInt::new();
        queue.enqueue(0x1F_1F1F | (i32::from(v) << 24));
        self.visit((x, y, z), h, s, v);
        let v = i32::from(v);
        let near_edge = x < v - 1 || z < v - 1 || x >= mx - v + 1 || z >= mz - v + 1;
        let iteration = self.next_iteration();
        let (bx, by, bz) = (x - 31, y - 31, z - 31);
        self.visited[VISITED_CENTER] = iteration;
        while queue.count > 0 {
            let packed = queue.dequeue();
            let ox = (packed & 0xFF) + bx;
            let oy = ((packed >> 8) & 0xFF) + by;
            let oz = ((packed >> 16) & 0xFF) + bz;
            if !self.has_chunk_at(ox, oy, oz) {
                continue;
            }
            let spread = (packed >> 24) - self.absorption_at((ox, oy, oz)) - 1;
            if spread <= 0 {
                continue;
            }
            for (fx, fy, fz) in NORMALS {
                let (nx, ny, nz) = (ox + fx, oy + fy, oz + fz);
                let visited_index = ((ny - by) * 63 + nz - bz) * 63 + nx - bx;
                let Some(slot) = usize::try_from(visited_index)
                    .ok()
                    .filter(|index| *index < VISITED_LEN)
                else {
                    continue;
                };
                if self.visited[slot] == iteration {
                    continue;
                }
                self.visited[slot] = iteration;
                if ny >= 0
                    && ny % 32768 < my
                    && (!near_edge || (nx >= 0 && nz >= 0 && nx < mx && nz < mz))
                    && (nx - for_x).abs() + (ny - for_y).abs() + (nz - for_z).abs()
                        < for_range + spread
                {
                    queue.enqueue((nx - bx) | ((ny - by) << 8) | ((nz - bz) << 16) | (spread << 24));
                    self.visit((nx, ny, nz), h, s, spread as u8);
                }
            }
        }
    }

    /// `ChunkIlluminator.RecalcBlockLightAtPos`.
    fn recalc_block_light(&mut self, pos: (i32, i32, i32), sources: &LightSourcesAtBlock) {
        if !self.has_chunk_at(pos.0, pos.1, pos.2) {
            return;
        }
        let mut total = 0f32;
        let mut max_bright = 0;
        for [_, _, v] in &sources.hsvs {
            max_bright = max_bright.max(i32::from(*v));
            total += f32::from(*v);
        }
        if max_bright == 0 {
            self.set_blocklight(pos, 0);
            return;
        }
        let (mut r, mut g, mut b) = (0.5f32, 0.5f32, 0.5f32);
        for [h, s, v] in &sources.hsvs {
            let rgb = hsv_to_rgb(i32::from(*h) * 4, i32::from(*s) * 32, i32::from(*v) * 8);
            let weight = f32::from(*v) / total;
            r += (rgb >> 16) as f32 * weight;
            g += ((rgb >> 8) & 0xFF) as f32 * weight;
            b += (rgb & 0xFF) as f32 * weight;
        }
        let hsv = rgb_to_hsv(r, g, b);
        let h_bits = (((hsv & 0xFF) as f32 / 4.0 + 0.5) as i32).min(HUE_QUANTITIES - 1);
        let s_bits = ((((hsv >> 8) & 0xFF) as f32 / 32.0 + 0.5) as i32).min(SAT_QUANTITIES - 1);
        self.set_blocklight(pos, (max_bright << 5) | (h_bits << 10) | (s_bits << 16));
    }

    /// `ChunkIlluminator.LoadNearbyLightSources`.
    fn nearby_light_sources(&mut self, x: i32, y: i32, z: i32, range: i32) -> Vec<(i32, i32, i32)> {
        let mut out = Vec::new();
        let (cx0, cy0, cz0) = chunk_key((x, y, z));
        for cx in -1..=1 {
            for cy in -1..=1 {
                for cz in -1..=1 {
                    let key = (cx0 + cx, cy0 + cy, cz0 + cz);
                    if !self.has_chunk(key) {
                        continue;
                    }
                    let positions = self.chunks[&key].positions.clone();
                    for index in positions {
                        let ly = key.1 * CHUNK_SIZE + index / (CHUNK_SIZE * CHUNK_SIZE);
                        let lz = key.2 * CHUNK_SIZE + index / CHUNK_SIZE % CHUNK_SIZE;
                        let lx = key.0 * CHUNK_SIZE + index % CHUNK_SIZE;
                        let distance = (x - lx).abs() + (y - ly).abs() + (z - lz).abs();
                        let emitter = self.solid((lx, ly, lz));
                        if i32::from(self.config.props.hsv(emitter)[2]) + range > distance {
                            out.push((lx, ly, lz));
                        }
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_values_round_trip_through_the_layer_format() {
        let mut light = vec![22i32; CHUNK_VOLUME];
        light[5] = 7 | (14 << 5) | (3 << 10) | (2 << 16);
        light[100] = 0;
        let (bits, palette) = encode_light_values(&light);
        assert_eq!(decode_light_values(Some(&bits), Some(&palette)).unwrap(), light);
        let (bits, palette) = encode_light_values(&vec![0; CHUNK_VOLUME]);
        assert!(bits.is_empty() && palette.is_empty());
    }

    #[test]
    fn queue_of_int_grows_and_replaces_larger_values() {
        let mut queue = QueueOfInt::new();
        for i in 0..100 {
            queue.enqueue4(i % 50, 0, 0, 1);
        }
        queue.enqueue_if_larger4(3, 0, 0, 9);
        let mut values = Vec::new();
        while queue.count > 0 {
            values.push(queue.dequeue());
        }
        assert_eq!(values.len(), 100);
        assert_eq!((values[3] >> 24) & 0x1F, 9);
    }

    fn sunlit_field() -> Arc<[u8]> {
        let (light, light_sat) = encode_light_values(&vec![22; CHUNK_VOLUME]);
        let body = ChunkLightFields {
            light: Some(light),
            light_sat: Some(light_sat),
            light_positions: Vec::new(),
        }
        .encode_to_vec();
        let mut field = vec![(1 << 3) | 2];
        let mut len = body.len();
        while len >= 0x80 {
            field.push((len as u8) | 0x80);
            len >>= 7;
        }
        field.push(len as u8);
        field.extend_from_slice(&body);
        Arc::from(field)
    }

    #[test]
    fn block_edits_relight_sun_and_block_light() {
        let dir = std::env::temp_dir().join(format!("vs-relight-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let world = World::load(&dir, false);
        let field = sunlit_field();
        // 0 = air, 1 = opaque stone, 2 = torch (V 14).
        let props = LightProps::from_tables(vec![0, 99, 0], vec![[0; 3], [0; 3], [4, 2, 14]]);
        world.light_store.configure(
            props,
            Arc::new(move |key: ChunkKey| (key.1 >= 0 && key.1 < 8).then(|| Arc::clone(&field))),
            (1024, 256, 1024),
            22,
        );

        world.set_block((5, 50, 5), 1);
        assert!(world.light_store.has_pending());
        world.light_store.process(&world);
        // Vanilla stores the neighbour-derived level inside the opaque block
        // itself; the shadow lands below it.
        assert_eq!(world.light_store.sunlight_at((5, 50, 5)), Some(22));
        assert_eq!(world.light_store.sunlight_at((5, 49, 5)), Some(21));
        assert_eq!(world.saved_sunlight_at((5, 49, 5)), Some(21));

        world.set_block((5, 50, 5), 0);
        world.light_store.process(&world);
        assert_eq!(world.light_store.sunlight_at((5, 50, 5)), Some(22));
        assert_eq!(world.light_store.sunlight_at((5, 49, 5)), Some(22));

        world.set_block((40, 40, 40), 2);
        world.light_store.process(&world);
        assert_eq!(world.light_store.block_light_at((40, 40, 40)), Some(14));
        assert_eq!(world.light_store.block_light_at((41, 40, 40)), Some(13));
        assert_eq!(world.light_store.block_light_at((40, 40, 50)), Some(4));

        let saved = world.light_store.take_dirty();
        let chunk = saved.get(&(1, 1, 1)).expect("relit chunk is dirty");
        assert_eq!(chunk.light_positions, vec![local_index((40, 40, 40)) as i32]);
        let decoded = decode_light_values(Some(&chunk.light), Some(&chunk.light_sat)).unwrap();
        assert_eq!((decoded[local_index((40, 40, 40))] >> 5) & 0x1F, 14);

        world.set_block((40, 40, 40), 0);
        world.light_store.process(&world);
        assert_eq!(world.light_store.block_light_at((40, 40, 40)), Some(0));
        assert_eq!(world.light_store.block_light_at((41, 40, 40)), Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hsv_round_trip_matches_vanilla_color_util() {
        assert_eq!(hsv_to_rgb(0, 0, 0), 0);
        assert_eq!(hsv_to_rgb(0, 0, 200), 0xC8C8C8);
        let hsv = rgb_to_hsv(200.0, 100.0, 50.0);
        assert_eq!(hsv >> 16, 200);
    }
}
