//! Native world generation service for the live server.
//!
//! The comparison harness in `vs-worldgen/examples/generator_ref.rs` runs the
//! vanilla passes in the order the official server logged them. A live server
//! receives chunk requests in arbitrary order, so this module keeps the same
//! pass semantics inside a bounded chunk tile: every requested chunk is
//! generated together with the three-chunk halo vanilla passes need for
//! structures, trees and rivulets.
//!
//! Generation runs on one dedicated thread. That keeps the non-`Send` pass
//! state inside one place and gives deterministic RNG ordering for a tile.
//! The worker returns encoded `ServerChunk` fields, so large block columns can
//! be dropped as soon as a tile is complete.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use tokio::sync::oneshot;
use vs_proto as proto;

use vs_worldgen::blocklayers::BlockLayerConfigJson;
use vs_worldgen::blocklayers::{BlockRegistry, ChunkColumn, LakeBedLayer, Map2D};
use vs_worldgen::climate::ClimateConfig;
use vs_worldgen::deposits::DepositGenerator;
use vs_worldgen::deposits::DepositsFile;
use vs_worldgen::dungeons::{
    load_tiled_dungeon_config, DungeonLocation, DungeonPlaceTask, DungeonRegionState,
    TiledDungeonConfig,
};
use vs_worldgen::generator::{
    ColumnGenerator, ColumnWorld, GeneratorBlockIds, GeneratorConfig, PatchMap, RegionMaps,
};
use vs_worldgen::jsonpatch::JsonPatch;
use vs_worldgen::landforms::Landforms;
use vs_worldgen::noise::{DotNetRandom, LcgRandom};
use vs_worldgen::patches::BlockPatchConfig;
use vs_worldgen::ponds::PondSystem;
use vs_worldgen::postprocess::FloatingBlockCleaner;
use vs_worldgen::rivulets::RivuletSystem;
use vs_worldgen::rockstrata::RockStrataMaps;
use vs_worldgen::schematic::SchematicMetaBlocks;
use vs_worldgen::snow::apply_snow_layer;
use vs_worldgen::storygen::{
    build_story_forces, generate_story_locations, WorldGenStoryStructuresConfigJson,
};
use vs_worldgen::storyplace::StoryGen;
use vs_worldgen::structuregen::StructureGen;
use vs_worldgen::structures::WorldGenStructuresConfigJson;
use vs_worldgen::villages::{VillageGen, WorldGenVillagesConfigJson};

use crate::chunkcache::ChunkKey;
use crate::config::Config;
use crate::packets;
use crate::world::World;

const REGION_BLOCKS: i32 = 512;
const CHUNK_SIZE: i32 = 32;

const BLOCKS_PER_CHUNK: usize = 32 * 32 * 32;
/// Requested chunks are generated in tiles so a large join radius does not
/// allocate a full screen's worth of columns at once.
pub(crate) const TILE_CHUNKS: i32 = 9;
/// Encoded wire chunks kept for later requests (`cache_encoded`).
const MAX_ENCODED_CHUNKS: usize = 6144;
const ENCODED_EVICT_BATCH: usize = 512;
/// Chunks within this many chunks of a player (the streaming radius is at
/// most 10) survive eviction up to `MAX_ENCODED_CHUNKS_HARD`.
const ENCODED_KEEP_RADIUS: i32 = 12;
const MAX_ENCODED_CHUNKS_HARD: usize = 32768;
/// Base-terrain columns are ~2 MiB each. A join requests a map chunk for every
/// visible column, so caching all of them would pin hundreds of MiB for the
/// whole session. Keep only a small window around the latest request.
const MAX_CACHED_BASE_COLUMNS: usize = 64;
/// Drop lazily initialized worldgen state after this much idle time. The
/// schematics and tiled-dungeon caches are several hundred MiB, and a server
/// playing inside its saved region does not need them resident.
const DEFAULT_WORLDGEN_IDLE_UNLOAD_SECS: u64 = 30;

fn trim_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

#[derive(Clone, Copy)]
struct ScheduledColumn {
    current: i32,
    until: i32,
    flag: bool,
    prettified: bool,
}

/// Reproduce the vanilla chunk scheduler's TerrainFeatures order for a tile.
///
/// Vanilla queues each requested column and advances one worldgen pass at a
/// time. A pass above Terrain requires the 8 neighbours to have reached the
/// same pass (`ensurePrettyNeighbourhood`), which inserts dependency requests
/// with that pass as their `untilPass`. The indexed FIFO requeues blocked
/// columns at the tail. This is the order in which `GenDeposits`,
/// `GenStructures` and `GenVillages` actually run, and it matters because a
/// column's deposits only become visible when its own pass runs.
fn vanilla_feature_order(
    requested: &[(i32, i32)],
    min_x: i32,
    min_z: i32,
    max_x: i32,
    max_z: i32,
) -> Vec<(i32, i32)> {
    const DONE: i32 = 6;
    let mut queue: Vec<(i32, i32)> = Vec::new();
    let mut columns: HashMap<(i32, i32), ScheduledColumn> = HashMap::new();
    let mut done: HashSet<(i32, i32)> = HashSet::new();
    let mut order = Vec::new();

    fn run_until_done(
        target: (i32, i32),
        queue: &mut Vec<(i32, i32)>,
        columns: &mut HashMap<(i32, i32), ScheduledColumn>,
        done: &mut HashSet<(i32, i32)>,
        order: &mut Vec<(i32, i32)>,
        bounds: (i32, i32, i32, i32),
    ) {
        let (min_x, min_z, max_x, max_z) = bounds;
        let mut guard = 0usize;
        while columns
            .get(&target)
            .map(|column| column.current < DONE)
            .unwrap_or(false)
        {
            guard += 1;
            if guard > 1_000_000 {
                break;
            }
            // `CleanupRequestsQueue`: only consecutive flagged heads requeue.
            while let Some(&head) = queue.first() {
                if !columns
                    .get(&head)
                    .map(|column| column.flag)
                    .unwrap_or(false)
                {
                    break;
                }
                queue.remove(0);
                if let Some(column) = columns.get_mut(&head) {
                    column.flag = false;
                }
                queue.push(head);
            }
            if queue.is_empty() {
                break;
            }
            let end = queue.len();
            for index in 0..end {
                if index >= queue.len() {
                    break;
                }
                let key = queue[index];
                let Some(mut column) = columns.get(&key).copied() else {
                    continue;
                };
                if column.current >= DONE {
                    continue;
                }
                if column.current == 0 {
                    column.current = 1;
                }
                if column.current >= column.until {
                    column.flag = true;
                    columns.insert(key, column);
                    continue;
                }
                if column.current == 1 {
                    column.current = 2;
                    column.flag = true;
                    columns.insert(key, column);
                    continue;
                }
                let mut missing = false;
                'neighbours: for nx in (key.0 - 1)..=(key.0 + 1) {
                    for nz in (key.1 - 1)..=(key.1 + 1) {
                        if nx == key.0 && nz == key.1 {
                            continue;
                        }
                        if nx < min_x || nx > max_x || nz < min_z || nz > max_z {
                            continue;
                        }
                        let dependency = (nx, nz);
                        if !columns.contains_key(&dependency) {
                            if done.contains(&dependency) {
                                continue;
                            }
                            columns.insert(
                                dependency,
                                ScheduledColumn {
                                    current: 0,
                                    until: -1,
                                    flag: false,
                                    prettified: false,
                                },
                            );
                            queue.push(dependency);
                        }
                        let neighbour = columns.get_mut(&dependency).expect("inserted");
                        if neighbour.current < column.current {
                            if neighbour.until < column.current {
                                neighbour.until = column.current;
                            }
                            missing = true;
                            if column.prettified {
                                break 'neighbours;
                            }
                        }
                    }
                }
                column.prettified = true;
                if missing {
                    column.flag = true;
                    columns.insert(key, column);
                    continue;
                }
                if column.current == 2 {
                    order.push(key);
                }
                column.current += 1;
                column.flag = true;
                columns.insert(key, column);
            }
            // Done columns are removed from the active queue.
            let finished: Vec<(i32, i32)> = queue
                .iter()
                .copied()
                .filter(|key| {
                    columns
                        .get(key)
                        .map(|column| column.current >= DONE)
                        .unwrap_or(false)
                })
                .collect();
            if !finished.is_empty() {
                let finished: HashSet<(i32, i32)> = finished.into_iter().collect();
                queue.retain(|key| !finished.contains(key));
                for key in finished {
                    columns.remove(&key);
                    done.insert(key);
                }
            }
        }
    }

    let mut initial: Vec<(i32, i32)> = requested
        .iter()
        .copied()
        .filter(|&(x, z)| x >= min_x && x <= max_x && z >= min_z && z <= max_z)
        .collect();
    initial.sort_unstable_by_key(|&(x, z)| (x, z));
    initial.dedup();

    for target in initial {
        if done.contains(&target) {
            continue;
        }
        if let Some(column) = columns.get_mut(&target) {
            if column.until < DONE {
                column.until = DONE;
            }
        } else {
            columns.insert(
                target,
                ScheduledColumn {
                    current: 0,
                    until: DONE,
                    flag: false,
                    prettified: false,
                },
            );
            queue.push(target);
        }
        run_until_done(
            target,
            &mut queue,
            &mut columns,
            &mut done,
            &mut order,
            (min_x, min_z, max_x, max_z),
        );
    }
    order
}

// ---------------------------------------------------------------------------
// Asset-backed block registry
// ---------------------------------------------------------------------------

struct RegistryBlock {
    code: String,
    material: i32,
    fertility: i32,
    rain_permeable: bool,
    side_solid: [bool; 6],
    replaceable: i32,
    light_absorption: u8,
    /// Water, salt water, boiling water or lava (`is_liquid`).
    liquid: bool,
}

/// Registry blocks indexed directly by block id. Worldgen asks for block
/// properties once per carved or placed block, where a hashed lookup showed
/// up in profiles.
#[derive(Default)]
struct DenseBlocks {
    slots: Vec<Option<RegistryBlock>>,
    /// Negative ids, which never occur in vanilla assets.
    other: HashMap<i32, RegistryBlock>,
}

impl DenseBlocks {
    #[inline]
    fn get(&self, id: &i32) -> Option<&RegistryBlock> {
        match usize::try_from(*id) {
            Ok(index) => self.slots.get(index).and_then(Option::as_ref),
            Err(_) => self.other.get(id),
        }
    }

    fn insert(&mut self, id: i32, block: RegistryBlock) {
        match usize::try_from(id) {
            Ok(index) => {
                if self.slots.len() <= index {
                    self.slots.resize_with(index + 1, || None);
                }
                self.slots[index] = Some(block);
            }
            Err(_) => {
                self.other.insert(id, block);
            }
        }
    }

    fn iter(&self) -> impl Iterator<Item = (i32, &RegistryBlock)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(index, block)| Some((index as i32, block.as_ref()?)))
            .chain(self.other.iter().map(|(id, block)| (*id, block)))
    }
}

/// `BlockRegistry` adapter over the `ServerAssets` block table the client and
/// server already use. Worldgen stores the same numeric ids as the wire
/// protocol, so generated chunks need no remapping.
pub struct ServerBlockRegistry {
    blocks: DenseBlocks,
    codes: HashMap<String, i32>,
    matching: Mutex<HashMap<String, Vec<i32>>>,
    light_absorption: Vec<u8>,
}

impl ServerBlockRegistry {
    pub fn new(assets: Arc<vs_assets::AssetRegistry>) -> Self {
        let mut blocks = DenseBlocks::default();
        let mut codes = HashMap::with_capacity(assets.block_count());
        let max_id = assets
            .blocks()
            .map(|block| block.block_id.unwrap_or(0))
            .max()
            .unwrap_or(0)
            .max(0) as usize;
        let mut light_absorption = vec![0u8; max_id + 1];
        for block in assets.blocks() {
            let id = block.block_id.unwrap_or(0);
            let code = block.code.clone().unwrap_or_default();
            if !code.is_empty() {
                codes.insert(code.clone(), id);
            }
            let flags = &block.side_solid_flags;
            let side_solid = std::array::from_fn(|face| flags.get(face).copied().unwrap_or(0) != 0);
            let absorption = block.light_absorption.unwrap_or(0).clamp(0, 255) as u8;
            let liquid = is_liquid_code(&code);
            if let Some(slot) = light_absorption.get_mut(id.max(0) as usize) {
                *slot = absorption;
            }
            blocks.insert(
                id,
                RegistryBlock {
                    code,
                    material: block.block_material.unwrap_or(0),
                    fertility: block.fertility.unwrap_or(0),
                    rain_permeable: block.rain_permeable.unwrap_or(0) != 0,
                    side_solid,
                    replaceable: block.replacable.unwrap_or(0),
                    light_absorption: absorption,
                    liquid,
                },
            );
        }
        Self {
            blocks,
            codes,
            matching: Mutex::new(HashMap::new()),
            light_absorption,
        }
    }
}

fn is_liquid_code(code: &str) -> bool {
    code.starts_with("water-")
        || code.starts_with("saltwater-")
        || code.starts_with("boilingwater")
        || code.starts_with("lava-")
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let (mut pi, mut ti) = (0usize, 0usize);
    let (pb, tb) = (pattern.as_bytes(), text.as_bytes());
    let mut star = None;
    let mut matched = 0usize;
    while ti < tb.len() {
        if pi < pb.len() && (pb[pi] == b'?' || pb[pi] == tb[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pb.len() && pb[pi] == b'*' {
            star = Some(pi);
            matched = ti;
            pi += 1;
        } else if let Some(star_pos) = star {
            pi = star_pos + 1;
            matched += 1;
            ti = matched;
        } else {
            return false;
        }
    }
    while pi < pb.len() && pb[pi] == b'*' {
        pi += 1;
    }
    pi == pb.len()
}

impl BlockRegistry for ServerBlockRegistry {
    fn id(&self, code: &str) -> Option<i32> {
        let path = code.split_once(':').map(|(_, path)| path).unwrap_or(code);
        self.codes.get(path).copied()
    }

    fn code(&self, id: i32) -> Option<&str> {
        self.blocks.get(&id).map(|block| block.code.as_str())
    }

    fn material(&self, id: i32) -> i32 {
        if id == 0 {
            0
        } else {
            self.blocks
                .get(&id)
                .map(|block| block.material)
                .unwrap_or(0)
        }
    }

    fn fertility(&self, id: i32) -> i32 {
        self.blocks
            .get(&id)
            .map(|block| block.fertility)
            .unwrap_or(0)
    }

    fn light_absorption(&self, id: i32) -> i32 {
        self.light_absorption
            .get(id.max(0) as usize)
            .copied()
            .unwrap_or(0) as i32
    }

    fn light_absorption_table(&self) -> Option<&[u8]> {
        Some(&self.light_absorption)
    }

    fn is_liquid(&self, id: i32) -> bool {
        self.blocks.get(&id).is_some_and(|block| block.liquid)
    }

    fn fluid_code(&self, id: i32) -> Option<&str> {
        let code = self.blocks.get(&id)?.code.as_str();
        if code.starts_with("water-") {
            Some("water")
        } else if code.starts_with("saltwater-") {
            Some("saltwater")
        } else if code.starts_with("boilingwater") {
            Some("boilingwater")
        } else if code.starts_with("lava-") {
            Some("lava")
        } else {
            None
        }
    }

    fn rain_permeable(&self, id: i32) -> bool {
        self.blocks
            .get(&id)
            .map(|block| block.rain_permeable)
            .unwrap_or(false)
    }

    fn side_solid_up(&self, id: i32) -> bool {
        self.blocks
            .get(&id)
            .map(|block| block.side_solid[4])
            .unwrap_or(false)
    }

    fn side_solid(&self, id: i32, face: usize) -> bool {
        self.blocks
            .get(&id)
            .map(|block| block.side_solid[face.min(5)])
            .unwrap_or(false)
    }

    fn replaceable(&self, id: i32) -> i32 {
        if id == 0 {
            9999
        } else {
            self.blocks
                .get(&id)
                .map(|block| block.replaceable)
                .unwrap_or(0)
        }
    }

    fn blocks_matching(&self, pattern: &str) -> Vec<i32> {
        if let Some(cached) = self
            .matching
            .lock()
            .expect("block match cache poisoned")
            .get(pattern)
        {
            return cached.clone();
        }
        let mut result: Vec<i32> = self
            .blocks
            .iter()
            .filter(|(_, block)| wildcard_match(pattern, &block.code))
            .map(|(id, _)| id)
            .collect();
        result.sort_unstable();
        self.matching
            .lock()
            .expect("block match cache poisoned")
            .insert(pattern.to_string(), result.clone());
        result
    }
}

// ---------------------------------------------------------------------------
// Worker handle
// ---------------------------------------------------------------------------

fn fail_request(request: Request) {
    match request {
        Request::Chunks { keys, reply } => {
            let _ = reply.send(vec![None; keys.len()]);
        }
        Request::MapChunk { reply, .. } => {
            let _ = reply.send(None);
        }
        Request::MapChunks { keys, reply } => {
            let _ = reply.send(vec![None; keys.len()]);
        }
        Request::MapRegion { reply, .. } => {
            let _ = reply.send(None);
        }
        Request::Structures { reply } => {
            let _ = reply.send(Vec::new());
        }
        Request::StructuresAt { reply, .. } => {
            let _ = reply.send(Vec::new());
        }
        Request::SpawnStructure { reply, .. } => {
            let _ = reply.send(Err("World generation is not available.".to_string()));
        }
        Request::DebugMap { reply, .. } => {
            let _ = reply.send(Err("World generation is not available.".to_string()));
        }
        Request::TestVillage { reply, .. } => {
            let _ = reply.send(Err("World generation is not available.".to_string()));
        }
        Request::TestTree { reply, .. } => {
            let _ = reply.send(Err("World generation is not available.".to_string()));
        }
        Request::AltDimension { reply, .. } => {
            let _ = reply.send(Vec::new());
        }
        Request::StoryLocations { reply } => {
            let _ = reply.send(Vec::new());
        }
        Request::Prefetch { .. } | Request::Reinstall { .. } | Request::Forget { .. } => {}
    }
}

/// What an `AltDimension` request does to the timeswitch past.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AltDimensionMode {
    /// `Timeswitch.AttemptGeneration`: terrain plus the `-past` schematic.
    Generate,
    /// `CopyBlocksToAltDimension`: copy the present above `SeaLevel - 8`.
    Copy,
    /// `RelightAltDimension`: rebuild light from the existing past blocks.
    Relight,
}

/// `GenDevastationLayer.InitWorldGen`: only with `loreContent` and a
/// `devastationarea` story location. Block codes the registry lacks fall back
/// to `defaultRockCode` (`rock-granite`), like `GetBlockId`.
fn devastation_layer(
    registry: &(dyn BlockRegistry + Sync),
    assets_root: &std::path::Path,
    official: Option<&crate::official::OfficialWorld>,
    story_locations: &[vs_worldgen::story::StoryLocation],
    sea_level: i32,
) -> Option<vs_worldgen::devastation::DevastationLayer> {
    use vs_worldgen::devastation::{DevastationBlockIds, DevastationCracks, DevastationLayer};
    if !lore_content(official) {
        return None;
    }
    let location = story_locations
        .iter()
        .find(|location| location.code == "devastationarea")?;
    let png = std::fs::read(assets_root.join("survival/worldgen/devastationcracks.png")).ok()?;
    let Some((width, height, values)) = decode_png_blue(&png) else {
        tracing::warn!("devastationcracks.png could not be decoded");
        return None;
    };
    let default_rock = registry.id("rock-granite").unwrap_or(0);
    let id = |code: &str| registry.id(code).unwrap_or(default_rock);
    Some(DevastationLayer::new(
        location.center,
        location.generation_radius.unwrap_or(0),
        sea_level,
        DevastationCracks {
            width,
            height,
            values,
        },
        DevastationBlockIds {
            soil: std::array::from_fn(|i| id(&format!("devastatedsoil-{i}"))),
            growth: id("devastationgrowth-normal"),
        },
    ))
}

/// `World.Config.GetAsString("loreContent", "true").ToBool(true)`.
fn lore_content(official: Option<&crate::official::OfficialWorld>) -> bool {
    if let Some(official) = official {
        let bytes = official.world_config().to_vec();
        if let Ok((tree, _)) = crate::treeattr::decode(&bytes) {
            let tree = match tree
                .iter()
                .find(|(name, _)| name == "worldConfiguration")
                .map(|(_, value)| value)
            {
                Some(crate::treeattr::Attr::Tree(inner)) => inner.clone(),
                _ => tree,
            };
            if let Some(value) = tree
                .iter()
                .find(|(name, _)| name == "loreContent")
                .map(|(_, value)| value)
            {
                return match value {
                    crate::treeattr::Attr::Bool(value) => *value,
                    crate::treeattr::Attr::Str(value) => to_bool(value, true),
                    _ => true,
                };
            }
        }
    }
    match crate::config::world_configuration().get("loreContent") {
        Some(serde_json::Value::Bool(value)) => *value,
        Some(serde_json::Value::String(value)) => to_bool(value, true),
        _ => true,
    }
}

/// `StringUtil.ToBool`.
fn to_bool(text: &str, default: bool) -> bool {
    match text.to_lowercase().as_str() {
        "true" | "yes" | "1" => true,
        "false" | "no" | "0" => false,
        _ => default,
    }
}

/// Decode an 8-bit, non-interlaced PNG and keep `pixel & 0xFF` of the BGRA
/// `SKColor`, i.e. the blue channel (grey for greyscale images).
fn decode_png_blue(bytes: &[u8]) -> Option<(i32, i32, Vec<u8>)> {
    if bytes.len() < 8 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut pos = 8;
    let (mut width, mut height, mut color_type) = (0usize, 0usize, 0u8);
    let mut idat = Vec::new();
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data = bytes.get(pos + 8..pos + 8 + len)?;
        match kind {
            b"IHDR" => {
                width = u32::from_be_bytes(data[0..4].try_into().ok()?) as usize;
                height = u32::from_be_bytes(data[4..8].try_into().ok()?) as usize;
                if data[8] != 8 || data[12] != 0 {
                    return None;
                }
                color_type = data[9];
            }
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    let channels = match color_type {
        0 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&idat).ok()?;
    let stride = width * channels;
    if raw.len() < height * (stride + 1) {
        return None;
    }
    let mut prev = vec![0u8; stride];
    let mut line = vec![0u8; stride];
    let mut values = Vec::with_capacity(width * height);
    for row in 0..height {
        let start = row * (stride + 1);
        let filter = raw[start];
        line.copy_from_slice(&raw[start + 1..start + 1 + stride]);
        for i in 0..stride {
            let a = if i >= channels { line[i - channels] } else { 0 };
            let b = prev[i];
            let c = if i >= channels { prev[i - channels] } else { 0 };
            let predictor = match filter {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                4 => {
                    let p = i16::from(a) + i16::from(b) - i16::from(c);
                    let (pa, pb, pc) = (
                        (p - i16::from(a)).abs(),
                        (p - i16::from(b)).abs(),
                        (p - i16::from(c)).abs(),
                    );
                    if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    }
                }
                _ => return None,
            };
            line[i] = line[i].wrapping_add(predictor);
        }
        let blue = match color_type {
            0 | 4 => 0,
            _ => 2,
        };
        values.extend(line.chunks_exact(channels).map(|pixel| pixel[blue]));
        std::mem::swap(&mut prev, &mut line);
    }
    Some((width as i32, height as i32, values))
}

/// Code, `CenterPos` and `Location.Start` of a story structure.
#[derive(Debug, Clone)]
pub struct StoryLocationSummary {
    pub code: String,
    pub center: (i32, i32, i32),
    pub start: (i32, i32, i32),
    pub generation_radius: Option<i32>,
}

enum Request {
    Chunks {
        keys: Vec<ChunkKey>,
        reply: oneshot::Sender<Vec<Option<Arc<[u8]>>>>,
    },
    MapChunk {
        x: i32,
        z: i32,
        reply: oneshot::Sender<Option<proto::ServerMapChunk>>,
    },
    MapChunks {
        keys: Vec<(i32, i32)>,
        reply: oneshot::Sender<Vec<Option<proto::ServerMapChunk>>>,
    },
    MapRegion {
        x: i32,
        z: i32,
        reply: oneshot::Sender<Option<proto::MapRegion>>,
    },
    /// `/wgen structures list`: structure metadata from the loaded
    /// `structures.json` and its schematic files.
    Structures {
        reply: oneshot::Sender<Vec<vs_worldgen::structuregen::StructureInfo>>,
    },
    /// `/wgen pos structures`: generated structures whose bounding box
    /// contains this position.
    StructuresAt {
        pos: (i32, i32, i32),
        reply: oneshot::Sender<Vec<String>>,
    },
    /// `/wgen structures spawn`: paste a structure into the live world.
    SpawnStructure {
        index: usize,
        schematic: usize,
        rotation: usize,
        pos: (i32, i32, i32),
        reply: oneshot::Sender<Result<StructurePaste, String>>,
    },
    /// `/wgen region|regions|stitchclimate`: draw region noise maps to PNG.
    DebugMap {
        command: DebugMapCommand,
        reply: oneshot::Sender<Result<Vec<String>, String>>,
    },
    /// `/wgen testvillage`: up to 50 `GenVillage` attempts at a chunk.
    TestVillage {
        chunk_x: i32,
        chunk_z: i32,
        reply: oneshot::Sender<Result<StructurePaste, String>>,
    },
    /// `/wgen tree` / `/wgen treelineup` at a block position.
    TestTree {
        code: String,
        size: f32,
        pos: (i32, i32, i32),
        lineup: bool,
        reply: oneshot::Sender<Result<StructurePaste, String>>,
    },
    /// `GenDevastationLayer.GenerateDim2ChunkColumn` for every timeswitch
    /// column plus `Timeswitch.AttemptGeneration`'s past schematic. Replies
    /// with the internal (dimension 2) chunk keys that were generated.
    AltDimension {
        base: (i32, i32),
        size: i32,
        story_code: String,
        start: (i32, i32, i32),
        /// `/timeswitch copy`: copy the dimension-0 blocks instead of
        /// generating the past terrain and schematic.
        mode: AltDimensionMode,
        reply: oneshot::Sender<Vec<ChunkKey>>,
    },
    /// `GenStoryStructures.storyStructureInstances`: code, center and
    /// `Location` of every story structure the worker resolved.
    StoryLocations {
        reply: oneshot::Sender<Vec<StoryLocationSummary>>,
    },
    /// Generate chunks ahead of the player without a reply. The encoded
    /// fields stay in the worker cache for the next streaming request.
    Prefetch { keys: Vec<ChunkKey> },
    /// Put generated columns released by `World::retain_generated_columns`
    /// back from the encoded cache once a player is near them again.
    Reinstall { columns: Vec<(i32, i32)> },
    /// Drop cached columns/regions after `/wgen del` deleted save rows.
    Forget {
        columns: Vec<(i32, i32)>,
        regions: Vec<(i32, i32)>,
    },
}

/// Runtime toggles exposed by `/wgen decopass` and `/wgen gt`.
pub struct GenerationFlags {
    pub decoration: std::sync::atomic::AtomicBool,
    pub vegetation: std::sync::atomic::AtomicBool,
}

impl Default for GenerationFlags {
    fn default() -> Self {
        Self {
            decoration: std::sync::atomic::AtomicBool::new(true),
            vegetation: std::sync::atomic::AtomicBool::new(true),
        }
    }
}

#[derive(Clone)]
pub struct WorldGenHandle {
    tx: Sender<Request>,
    flags: Arc<GenerationFlags>,
}

impl WorldGenHandle {
    /// Start the worldgen worker lazily. The expensive pass state (schematic
    /// caches, tiled-dungeon config and region maps) is only built when the
    /// first chunk/map request actually needs native generation. A server
    /// playing inside an already-saved official world therefore keeps the
    /// idle footprint of a plain save reader.
    ///
    /// The registry is leaked because the pass objects hold
    /// `&dyn BlockRegistry` for the lifetime of the generation state; one
    /// registry per process is the intended shape.
    pub fn start(
        config: Config,
        assets: Arc<vs_assets::AssetRegistry>,
        official: Option<Arc<crate::official::OfficialWorld>>,
        vanilla_save: Option<Arc<crate::vcdb::VanillaSave>>,
        world: Arc<World>,
    ) -> Result<Self> {
        if !config.worldgen_assets.is_dir() {
            bail!(
                "worldgen assets directory does not exist: {}",
                config.worldgen_assets.display()
            );
        }
        let (tx, rx) = mpsc::channel();
        let flags = Arc::new(GenerationFlags::default());
        let worker_flags = Arc::clone(&flags);
        let idle_world = Arc::clone(&world);
        thread::Builder::new()
            .name("vs-worldgen".to_string())
            .spawn(move || {
                let idle_unload = std::env::var("VS_WORLDGEN_IDLE_SECS")
                    .ok()
                    .and_then(|value| value.parse::<u64>().ok())
                    .filter(|seconds| *seconds > 0)
                    .map(Duration::from_secs)
                    .unwrap_or(Duration::from_secs(DEFAULT_WORLDGEN_IDLE_UNLOAD_SECS));

                // One registry per process; reusing it keeps idle unload and
                // lazy re-initialization from leaking a new block table each
                // cycle. Building it is also deferred until the first request.
                let mut registry: Option<&'static (dyn BlockRegistry + Sync)> = None;
                let mut worker: Option<GenWorker> = None;
                loop {
                    let request = if worker.is_some() {
                        match rx.recv_timeout(idle_unload) {
                            Ok(request) => request,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                // Keep the expensive generator/schematic state
                                // warm while anyone is playing. A mid-session
                                // cold reinit otherwise costs 8-14 seconds on
                                // the first chunk after a pause.
                                if idle_world.players().iter().any(|player| player.is_ready()) {
                                    continue;
                                }
                                tracing::info!(
                                    "unloading idle worldgen worker after {}s without players",
                                    idle_unload.as_secs()
                                );
                                worker = None;
                                trim_allocator();
                                continue;
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        match rx.recv() {
                            Ok(request) => request,
                            Err(_) => break,
                        }
                    };
                    if worker.is_none() {
                        let registry = match registry {
                            Some(registry) => registry,
                            None => {
                                let created: &'static (dyn BlockRegistry + Sync) = Box::leak(
                                    Box::new(ServerBlockRegistry::new(Arc::clone(&assets))),
                                );
                                registry = Some(created);
                                created
                            }
                        };
                        match GenWorker::new(
                            config.clone(),
                            registry,
                            Arc::clone(&assets),
                            official.clone(),
                            vanilla_save.clone(),
                            Arc::clone(&world),
                            Arc::clone(&worker_flags),
                        ) {
                            Ok(initialized) => {
                                tracing::info!("native worldgen worker initialized lazily");
                                worker = Some(initialized);
                                // Schematic loading allocates and frees many
                                // small strings; hand the free pages back
                                // before the first terrain request.
                                trim_allocator();
                            }
                            Err(err) => {
                                tracing::error!("native worldgen initialization failed: {err:#}");
                                fail_request(request);
                                continue;
                            }
                        }
                    }
                    if let Some(worker) = worker.as_mut() {
                        let heavy = matches!(
                            &request,
                            Request::Chunks { .. }
                                | Request::Prefetch { .. }
                                | Request::MapChunk { .. }
                                | Request::MapChunks { .. }
                                | Request::MapRegion { .. }
                        );
                        worker.handle_request(request);
                        if heavy {
                            // Terrain requests allocate and release many
                            // multi-MiB columns. Return the freed pages instead
                            // of letting the allocator keep them resident.
                            trim_allocator();
                        }
                    }
                }
            })
            .context("spawn worldgen worker")?;
        Ok(Self { tx, flags })
    }

    pub fn chunks(&self, keys: &[ChunkKey]) -> Vec<Option<Arc<[u8]>>> {
        if keys.is_empty() {
            return Vec::new();
        }
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(Request::Chunks {
                keys: keys.to_vec(),
                reply,
            })
            .is_err()
        {
            return vec![None; keys.len()];
        }
        rx.blocking_recv()
            .unwrap_or_else(|_| vec![None; keys.len()])
    }

    pub fn map_chunk(&self, x: i32, z: i32) -> Option<proto::ServerMapChunk> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Request::MapChunk { x, z, reply }).is_err() {
            return None;
        }
        rx.blocking_recv().ok().flatten()
    }

    /// Generate several map chunks in one worker request. The first join asks
    /// for the whole visible map at once; batching lets the worker generate
    /// the missing base columns with all terrain threads instead of one at a
    /// time on the streaming task.
    pub fn map_chunks(&self, keys: &[(i32, i32)]) -> Vec<Option<proto::ServerMapChunk>> {
        if keys.is_empty() {
            return Vec::new();
        }
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(Request::MapChunks {
                keys: keys.to_vec(),
                reply,
            })
            .is_err()
        {
            return vec![None; keys.len()];
        }
        rx.blocking_recv()
            .unwrap_or_else(|_| vec![None; keys.len()])
    }

    /// Queue generation without waiting for the result. `chunks` on a later
    /// request will hit the worker's encoded cache. The short delay keeps an
    /// actively moving player's real chunk requests ahead of speculation.
    /// Rebuild released generated columns, from the worker's encoded cache
    /// or by generating the chunks again when they are no longer cached.
    pub fn reinstall(&self, columns: Vec<(i32, i32)>) {
        if !columns.is_empty() {
            let _ = self.tx.send(Request::Reinstall { columns });
        }
    }

    pub fn prefetch(&self, keys: &[ChunkKey]) {
        if keys.is_empty() {
            return;
        }
        let keys = keys.to_vec();
        let tx = self.tx.clone();
        let _ = thread::Builder::new()
            .name("vs-worldgen-prefetch".to_string())
            .spawn(move || {
                thread::sleep(std::time::Duration::from_millis(100));
                let _ = tx.send(Request::Prefetch { keys });
            });
    }

    pub fn set_decoration(&self, enabled: bool) {
        self.flags
            .decoration
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn set_vegetation(&self, enabled: bool) {
        self.flags
            .vegetation
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Forget worker caches after `/wgen` deleted save rows, so the next
    /// request regenerates the columns from scratch.
    pub fn forget(&self, columns: Vec<(i32, i32)>, regions: Vec<(i32, i32)>) {
        let _ = self.tx.send(Request::Forget { columns, regions });
    }

    /// Build the timeswitch past (dimension 2) around `base`. The encoded
    /// chunks stay in the worker cache and are written to the save.
    pub async fn generate_alt_dimension(
        &self,
        base: (i32, i32),
        size: i32,
        story_code: String,
        start: (i32, i32, i32),
        mode: AltDimensionMode,
    ) -> Vec<ChunkKey> {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(Request::AltDimension {
                base,
                size,
                story_code,
                start,
                mode,
                reply,
            })
            .is_err()
        {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    /// Story structure locations resolved by the worldgen worker.
    pub async fn story_locations(&self) -> Vec<StoryLocationSummary> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Request::StoryLocations { reply }).is_err() {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    pub async fn structures_at(&self, pos: (i32, i32, i32)) -> Vec<String> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Request::StructuresAt { pos, reply }).is_err() {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    /// `/wgen structures spawn`: resolve a structure paste against the live
    /// world. The caller applies the returned edits.
    pub async fn spawn_structure(
        &self,
        index: usize,
        schematic: usize,
        rotation: usize,
        pos: (i32, i32, i32),
    ) -> Result<StructurePaste, String> {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(Request::SpawnStructure {
                index,
                schematic,
                rotation,
                pos,
                reply,
            })
            .is_err()
        {
            return Err("World generation is not available.".to_string());
        }
        rx.await
            .unwrap_or_else(|_| Err("World generation is not available.".to_string()))
    }

    /// `/wgen tree` / `/wgen treelineup`: grow a tree against the live world.
    /// The caller applies the returned edits.
    pub async fn test_tree(
        &self,
        code: String,
        size: f32,
        pos: (i32, i32, i32),
        lineup: bool,
    ) -> Result<StructurePaste, String> {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(Request::TestTree {
                code,
                size,
                pos,
                lineup,
                reply,
            })
            .is_err()
        {
            return Err("World generation is not available.".to_string());
        }
        rx.await
            .unwrap_or_else(|_| Err("World generation is not available.".to_string()))
    }

    /// Run a `/wgen` debug map command; `Ok` carries the chat messages.
    pub async fn debug_map(&self, command: DebugMapCommand) -> Result<Vec<String>, String> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Request::DebugMap { command, reply }).is_err() {
            return Err("World generation is not available.".to_string());
        }
        rx.await
            .unwrap_or_else(|_| Err("World generation is not available.".to_string()))
    }

    /// `/wgen testvillage` at a chunk. `Ok` carries "Generated after N
    /// tries" and the edits; `Err` the failure message.
    pub async fn test_village(&self, chunk_x: i32, chunk_z: i32) -> Result<StructurePaste, String> {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(Request::TestVillage {
                chunk_x,
                chunk_z,
                reply,
            })
            .is_err()
        {
            return Err("World generation is not available.".to_string());
        }
        rx.await
            .unwrap_or_else(|_| Err("World generation is not available.".to_string()))
    }

    pub async fn structures(&self) -> Vec<vs_worldgen::structuregen::StructureInfo> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Request::Structures { reply }).is_err() {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    pub fn map_region(&self, x: i32, z: i32) -> Option<proto::MapRegion> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Request::MapRegion { x, z, reply }).is_err() {
            return None;
        }
        rx.blocking_recv().ok().flatten()
    }

    /// Terrain surface Y for a fresh-world spawn point.
    pub fn surface_y(&self, x: i32, z: i32) -> Option<i32> {
        let map = self.map_chunk(x.div_euclid(32), z.div_euclid(32))?;
        let bytes = map.terrain_height_map?;
        let index = ((x.rem_euclid(32) + z.rem_euclid(32) * 32) * 2) as usize;
        let raw = bytes.get(index..index + 2)?;
        Some(u16::from_le_bytes([raw[0], raw[1]]) as i32 + 1)
    }
}

// ---------------------------------------------------------------------------
// Generation state
// ---------------------------------------------------------------------------

pub(crate) struct GenWorker {
    config: GeneratorConfig,
    /// Extracted asset root (`Config.worldgen_assets`).
    assets_root: PathBuf,
    registry: &'static (dyn BlockRegistry + Sync),
    assets: Arc<vs_assets::AssetRegistry>,
    official: Option<Arc<crate::official::OfficialWorld>>,
    vanilla_save: Option<Arc<crate::vcdb::VanillaSave>>,
    world: Arc<World>,
    halo: i32,
    parallel_passes: bool,
    parallel_vegetation: bool,
    parallel_ponds: bool,
    parallel_rivulets: bool,
    spawn: (i32, i32, i32),

    generator: ColumnGenerator<'static>,
    /// Independent terrain generators used for the expensive base-column
    /// pass. Each has its own caches/RNG and is driven by one worker thread.
    base_generators: Vec<ColumnGenerator<'static>>,
    deposit_generators: Vec<DepositGenerator>,
    column_world: ColumnWorld<'static>,
    structures: StructureGen,
    villages: VillageGen,
    generated_structures: Vec<vs_worldgen::structuregen::GeneratedStructure>,
    saved_regions: HashMap<(i32, i32), Arc<crate::official::SavedRegionGeneration>>,
    /// Structures generated since the last save, by the map region of the
    /// chunk that generated them (`IMapRegion.AddGeneratedStructure`).
    pending_region_structures:
        HashMap<(i32, i32), Vec<vs_worldgen::structuregen::GeneratedStructure>>,
    authoritative_regions: std::collections::HashSet<(i32, i32)>,
    story: Option<StoryGen>,
    village_rng: LcgRandom,
    ponds: PondSystem,
    rivulets: RivuletSystem,
    pond_systems: Vec<PondSystem>,
    rivulet_systems: Vec<RivuletSystem>,
    cleaners: Vec<FloatingBlockCleaner>,
    lakebed: LakeBedLayer,
    snow_block_id: i32,
    snow_max_temp: i32,
    snow_transition: i32,
    snow_accum: bool,
    skip_every_chunk_row: i32,
    skip_every_chunk_row_width: i32,
    meta: SchematicMetaBlocks,
    flags: Arc<GenerationFlags>,

    region_maps: HashMap<(i32, i32), RegionMaps>,
    patch_maps: HashMap<(i32, i32), HashMap<String, PatchMap>>,
    landform_forces: Vec<vs_worldgen::storyforce::LandformForce>,
    climate_forces: Vec<vs_worldgen::storyforce::ClimateForce>,
    story_locations: Vec<vs_worldgen::story::StoryLocation>,

    dungeon_config: Option<Arc<TiledDungeonConfig>>,
    dungeon_regions: HashMap<(i32, i32), DungeonRegionState>,
    dungeon_locations: Vec<DungeonLocation>,

    /// Optional diagnostic directory for full-column TSV dumps.
    /// `VS_WORLDGEN_DUMP_TSV=<dir>` enables it without affecting normal runs.
    dump_dir: Option<PathBuf>,
    /// Base terrain columns are expensive and are needed twice: once for the
    /// MapChunk heightmaps and again for the chunk tile. Keep a bounded cache.
    base_cache: HashMap<(i32, i32), vs_worldgen::generator::GeneratedColumn>,
    /// Fully generated columns. Each chunk is generated exactly once; later
    /// moves reuse these columns instead of recomputing the entire halo.
    final_cache: HashMap<(i32, i32), vs_worldgen::generator::GeneratedColumn>,
    encoded: HashMap<ChunkKey, Arc<[u8]>>,
    /// Insertion order for `encoded`. Evicting the oldest quarter keeps a
    /// moving player's newly prefetched tiles and avoids the old full-cache
    /// clear that made the next request regenerate the whole visible area.
    encoded_order: VecDeque<ChunkKey>,
    map_chunks: HashMap<(i32, i32), proto::ServerMapChunk>,
    map_chunk_order: VecDeque<(i32, i32)>,
    map_regions: HashMap<(i32, i32), proto::MapRegion>,
    reported_claims: HashSet<(i32, i32, i32, i32, i32, i32)>,
    reported_unknown_blocks: HashSet<i32>,
    reported_meta_blocks: HashSet<String>,
    /// Vanilla's static `NoiseBase.Debug`. `/wgen testmap geoact` never
    /// clears it, so a later `testmap forest` also draws its climate layers.
    noise_debug: bool,
}

struct SchematicEntity {
    entity_id: i64,
    code: String,
    class_name: String,
    position: (f64, f64, f64),
    save: Vec<u8>,
    client: Vec<u8>,
}

fn dotnet_string(data: &[u8], offset: &mut usize) -> Option<String> {
    let length = crate::generic_entities::read_7bit(data, offset)?;
    let end = offset.checked_add(length)?;
    let value = data.get(*offset..end)?;
    *offset = end;
    Some(String::from_utf8_lossy(value).to_string())
}

fn worldgen_entity_id(seed: i64, start: (i32, i32, i32), index: usize) -> i64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |value: u64| {
        hash ^= value;
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    };
    mix(seed as u64);
    mix(start.0 as u32 as u64);
    mix(start.1 as u32 as u64);
    mix(start.2 as u32 as u64);
    mix(index as u64);
    5_000_000_000 + (hash & 0x7fff_ffff) as i64
}

/// Decode a schematic entity blob, move it to its world position and build
/// both the client sync payload and the save row.
fn prepare_schematic_entity(
    data: &str,
    start: (i32, i32, i32),
    seed: i64,
    index: usize,
) -> Option<SchematicEntity> {
    let decoded = vs_worldgen::dungeonmeta::decode_ascii85(data).ok()?;
    let mut offset = 0usize;
    let class_name = dotnet_string(&decoded, &mut offset)?;
    let _version = dotnet_string(&decoded, &mut offset)?;
    let data_offset = offset;
    let (tree_offset, tree_len) = crate::generic_entities::raw_tree_offsets(&decoded)?;
    let position_offset = tree_offset.checked_add(tree_len)?;
    let x = f64::from_le_bytes(
        decoded
            .get(position_offset..position_offset + 8)?
            .try_into()
            .ok()?,
    );
    let y = f64::from_le_bytes(
        decoded
            .get(position_offset + 8..position_offset + 16)?
            .try_into()
            .ok()?,
    );
    let z = f64::from_le_bytes(
        decoded
            .get(position_offset + 16..position_offset + 24)?
            .try_into()
            .ok()?,
    );
    let world_position = (
        f64::from(start.0) + x,
        f64::from(start.1) + y,
        f64::from(start.2) + z,
    );
    if !world_position.0.is_finite()
        || !world_position.1.is_finite()
        || !world_position.2.is_finite()
    {
        return None;
    }
    let entity_id = worldgen_entity_id(seed, start, index);
    let mut raw = decoded;
    // Patch EntityId.
    if data_offset + 8 > raw.len() {
        return None;
    }
    raw[data_offset..data_offset + 8].copy_from_slice(&entity_id.to_le_bytes());
    // Patch EntityPos.X/Y/Z (InternalY stays in dimension 0).
    raw[position_offset..position_offset + 8].copy_from_slice(&world_position.0.to_le_bytes());
    raw[position_offset + 8..position_offset + 16].copy_from_slice(&world_position.1.to_le_bytes());
    raw[position_offset + 16..position_offset + 24]
        .copy_from_slice(&world_position.2.to_le_bytes());
    // Patch PositionBeforeFalling.
    let falling = position_offset.checked_add(64)?;
    if falling + 24 > raw.len() {
        return None;
    }
    raw[falling..falling + 8].copy_from_slice(&world_position.0.to_le_bytes());
    raw[falling + 8..falling + 16].copy_from_slice(&world_position.1.to_le_bytes());
    raw[falling + 16..falling + 24].copy_from_slice(&world_position.2.to_le_bytes());
    // Code string follows EntityPos and PositionBeforeFalling.
    let mut code_offset = falling + 24;
    let code = dotnet_string(&raw, &mut code_offset)?;
    if code.is_empty() {
        return None;
    }
    let client =
        crate::generic_entities::raw_client_data(&raw, data_offset, tree_offset, tree_len, None)?;
    Some(SchematicEntity {
        entity_id,
        code,
        class_name,
        position: world_position,
        save: raw,
        client,
    })
}

impl GenWorker {
    fn new(
        config: Config,
        registry: &'static (dyn BlockRegistry + Sync),
        assets: Arc<vs_assets::AssetRegistry>,
        official: Option<Arc<crate::official::OfficialWorld>>,
        vanilla_save: Option<Arc<crate::vcdb::VanillaSave>>,
        world: Arc<World>,
        flags: Arc<GenerationFlags>,
    ) -> Result<Self> {
        let assets_root = config.worldgen_assets.clone();
        if !assets_root.is_dir() {
            bail!(
                "worldgen assets directory does not exist: {}",
                assets_root.display()
            );
        }
        let seed = config.seed as i64;
        let map_size_x = config.map_size_x;
        let map_size_y = config.map_size_y;
        let map_size_z = config.map_size_z;

        let patches = load_json_patches(&assets_root);
        let world_config = world_config_map(official.as_ref());
        let configured_bool = |key: &str, default: bool| match world_config.get(key) {
            Some(serde_json::Value::Bool(value)) => *value,
            Some(serde_json::Value::String(value)) => to_bool(value, default),
            _ => default,
        };
        let configured_f32 = |key: &str, default: f32| match world_config.get(key) {
            Some(serde_json::Value::Number(value)) => {
                value.as_f64().unwrap_or(default as f64) as f32
            }
            Some(serde_json::Value::String(value)) => value.parse().unwrap_or(default),
            _ => default,
        };
        let configured_i32 = |key: &str, default: i32| match world_config.get(key) {
            Some(serde_json::Value::Number(value)) => {
                value.as_i64().unwrap_or(default as i64) as i32
            }
            Some(serde_json::Value::String(value)) => value.parse().unwrap_or(default),
            _ => default,
        };
        let configured_str = |key: &str, default: &str| {
            world_config
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or(default)
                .to_string()
        };
        let block_layers: BlockLayerConfigJson = serde_json::from_value(patched_json(
            vs_worldgen::data::block_layers_json(),
            "blocklayers",
            "worldgen/blocklayers",
            &patches,
            &world_config,
        ))
        .context("parse patched blocklayers.json")?;
        let rock_strata = vs_worldgen::data::rock_strata();
        let deposits: DepositsFile = serde_json::from_value(patched_json(
            vs_worldgen::data::deposits_json(),
            "variants",
            "worldgen/deposits/",
            &patches,
            &world_config,
        ))
        .context("parse patched deposits.json")?;

        let starting_climate = configured_str("startingClimate", &config.starting_climate);
        let mut climate = ClimateConfig::realistic(
            seed,
            map_size_z,
            configured_i32("polarEquatorDistance", config.polar_equator_distance),
            &starting_climate,
        );
        climate.patchy = configured_str("worldClimate", &config.world_climate) == "patchy";
        climate.global_temperature = configured_f32("globalTemperature", config.global_temperature);
        climate.global_precipitation =
            configured_f32("globalPrecipitation", config.global_precipitation);
        climate.geologic_activity = configured_f32("geologicActivity", config.geologic_activity);

        let id = |code: &str| {
            registry
                .id(code)
                .ok_or_else(|| anyhow!("worldgen requires block '{code}' in ServerAssets"))
        };
        let generator_config = GeneratorConfig {
            seed,
            map_size_x,
            map_size_y,
            map_size_z,
            sea_level: config.sea_level,
            climate,
            landform_scale: configured_f32("landformScale", config.landform_scale),
            landcover: configured_f32("landcover", config.landcover),
            oceanscale: configured_f32("oceanscale", config.oceanscale),
            upheavel_commonness: configured_f32("upheavelCommonness", config.upheavel_commonness),
            region_x: (config.spawn_x as i32).div_euclid(REGION_BLOCKS),
            region_z: (config.spawn_z as i32).div_euclid(REGION_BLOCKS),
            block_ids: GeneratorBlockIds {
                mantle: id("mantle")?,
                rock: id("rock-granite")?,
                water: id("water-still-7")?,
                salt_water: id("saltwater-still-7")?,
                lake_ice: id("lakeice")?,
                basalt: id("rock-basalt")?,
                lava: id("lava-still-7")?,
                sludgy_gravel: id("sludgygravel")?,
                boiling_water: id("boilingwater-still-7")?,
            },
        };

        let global_forestation = configured_f32("globalForestation", config.global_forestation);
        let snow_accum = configured_bool("snowAccum", config.snow_accum);
        let mut generator = ColumnGenerator::new(
            generator_config.clone(),
            registry,
            &block_layers,
            &rock_strata,
            &deposits,
        );
        let block_patch_config = {
            let patch_json = patched_json(
                vs_worldgen::data::block_patches_json(),
                "patches",
                "worldgen/blockpatches/",
                &patches,
                &world_config,
            );
            let config: vs_worldgen::patches::BlockPatchConfigJson =
                serde_json::from_value(patch_json).context("parse patched blockpatches.json")?;
            let mut rnd = LcgRandom::new(seed - 87_698);
            BlockPatchConfig::from_value(config, registry, generator.rock_types(), &mut rnd)
        };
        generator.set_patch_config(block_patch_config.clone());
        generator.set_forest_mod(global_forestation);

        let story_config = load_patched_json5::<WorldGenStoryStructuresConfigJson>(
            &assets_root.join("survival/worldgen/storystructures.json"),
            "structures",
            "worldgen/storystructures",
            &patches,
            &world_config,
        )
        .ok();
        let story_locations = if let Some(official) = &official {
            let persisted = official.story_locations();
            if !persisted.is_empty() {
                persisted
                    .into_iter()
                    .map(|location| {
                        let mut story = vs_worldgen::story::StoryLocation::new(
                            location.code,
                            location.center,
                            (
                                (
                                    location.location.0,
                                    location.location.1,
                                    location.location.2,
                                ),
                                (
                                    location.location.3,
                                    location.location.4,
                                    location.location.5,
                                ),
                            ),
                            location.landform_radius,
                            location.generation_radius,
                            location.dir_x,
                            location.skip_generation_flags,
                        );
                        story.schematics_spawned = location.schematics_spawned;
                        story
                    })
                    .collect()
            } else if let Some(story_config) = &story_config {
                generate_story_locations(
                    story_config,
                    &assets_root,
                    seed,
                    map_size_x,
                    map_size_z,
                    config.sea_level,
                )
            } else {
                Vec::new()
            }
        } else if let Some(story_config) = &story_config {
            generate_story_locations(
                story_config,
                &assets_root,
                seed,
                map_size_x,
                map_size_z,
                config.sea_level,
            )
        } else {
            Vec::new()
        };
        let mut story_locations = story_locations;
        for location in &mut story_locations {
            if let Some(spawned) = world.story_schematics_spawned(&location.code) {
                location.schematics_spawned = spawned;
            }
        }
        generator.set_story_locations(story_locations.clone());
        let devastation = devastation_layer(
            registry,
            &assets_root,
            official.as_deref(),
            &story_locations,
            config.sea_level,
        )
        .map(Arc::new);
        generator.set_devastation(devastation.clone());
        let available_threads = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(4)
            .clamp(2, 32);
        // `GenTerra.maxThreads`: `HostedMode` caps generation at 4 threads.
        let available_threads = if config.hosted_mode {
            available_threads.min(4)
        } else {
            available_threads
        };
        let thread_count = std::env::var("VS_WORLDGEN_THREADS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(available_threads)
            .clamp(2, 32);
        let base_threads = std::env::var("VS_WORLDGEN_BASE_THREADS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(thread_count)
            .clamp(2, 32);
        let deposit_threads = std::env::var("VS_WORLDGEN_DEPOSIT_THREADS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(thread_count)
            .clamp(2, 32);
        tracing::info!(
            "worldgen threads: {thread_count} (base {base_threads}, deposits {deposit_threads})"
        );
        let mut base_generators = Vec::with_capacity(base_threads.saturating_sub(1));
        for _ in 1..base_threads {
            let mut extra = ColumnGenerator::new(
                generator_config.clone(),
                registry,
                &block_layers,
                &rock_strata,
                &deposits,
            );
            extra.set_story_locations(story_locations.clone());
            extra.set_devastation(devastation.clone());
            extra.set_patch_config(block_patch_config.clone());
            extra.set_forest_mod(global_forestation);
            base_generators.push(extra);
        }
        let mut deposit_generators = Vec::with_capacity(deposit_threads);
        for _ in 0..deposit_threads {
            deposit_generators.push(DepositGenerator::new(
                &deposits,
                seed,
                map_size_y,
                registry,
                generator_config.climate.clone(),
            ));
        }

        let (landform_forces, climate_forces) = match &story_config {
            Some(story_config) if !story_locations.is_empty() => build_story_forces(
                story_config,
                &story_locations,
                &Landforms::vanilla(map_size_y),
            ),
            _ => (Vec::new(), Vec::new()),
        };

        let structures_config = load_patched_json5::<WorldGenStructuresConfigJson>(
            &assets_root.join("survival/worldgen/structures.json"),
            "structures",
            "worldgen/structures",
            &patches,
            &world_config,
        )
        .context("load worldgen structures.json")?;
        let mut structures = StructureGen::new(
            structures_config.clone(),
            &assets_root,
            registry,
            generator.rock_types(),
            seed,
            (config.spawn_x, config.spawn_z),
            &block_layers,
        );
        // `GenStructures.initWorldGen`: with `loreContent` on, each story
        // structure may bring its own `worldgen/story/<code>/structures.json`.
        if lore_content(official.as_deref()) {
            if let Some(story_config) = &story_config {
                for story in &story_config.structures {
                    let path = assets_root
                        .join("survival/worldgen/story")
                        .join(&story.code)
                        .join("structures.json");
                    if !path.exists() {
                        continue;
                    }
                    match load_patched_json5::<WorldGenStructuresConfigJson>(
                        &path,
                        "structures",
                        "worldgen/story",
                        &patches,
                        &world_config,
                    ) {
                        Ok(config) => structures.add_story_structures(
                            &story.code,
                            config,
                            &assets_root,
                            registry,
                            generator.rock_types(),
                            seed,
                        ),
                        Err(error) => {
                            tracing::warn!("failed to load {}: {error:#}", path.display())
                        }
                    }
                }
            }
            if let Some(devastation) = &devastation {
                structures.set_devastation_soil(&devastation.soil_ids());
            }
        }
        let villages_config = load_patched_json5::<WorldGenVillagesConfigJson>(
            &assets_root.join("survival/worldgen/villages.json"),
            "villages",
            "worldgen/villages",
            &patches,
            &world_config,
        )
        .context("load worldgen villages.json")?;
        let villages = VillageGen::new(
            villages_config,
            &structures_config,
            &assets_root,
            registry,
            generator.rock_types(),
            seed,
        );

        let story = story_config.as_ref().map(|story_config| {
            let mut story = StoryGen::new(
                story_config,
                &story_locations,
                &assets_root,
                registry,
                generator.rock_types(),
                seed,
                &block_layers,
            );
            if let Some(official) = &official {
                for location in official.story_locations() {
                    if let Some(height) = location.worldgen_height {
                        story.set_worldgen_height(&location.code, height);
                    }
                    if let Some(code) = &location.rock_block_code {
                        if let Some(id) = registry.id(code) {
                            story.set_rock_block(&location.code, id);
                        }
                    }
                }
            }
            story
        });

        let lakebed = LakeBedLayer::from_json(&block_layers.lakebedlayer, registry);
        let initial_region = (generator_config.region_x, generator_config.region_z);
        let initial_saved = official
            .as_ref()
            .and_then(|official| official.region_generation(initial_region.0, initial_region.1));
        let mut initial_maps = if landform_forces.is_empty() && climate_forces.is_empty() {
            generator.region_maps().clone()
        } else {
            RegionMaps::generate_for_with_forces(
                &generator_config,
                initial_region.0,
                initial_region.1,
                &landform_forces,
                &climate_forces,
            )
        };
        if let Some(saved) = &initial_saved {
            Self::apply_saved_region_maps(&mut initial_maps, saved);
        }
        // Every generator must use the same authoritative initial-region maps
        // as `region_maps`/`column_world` (story landform/climate forces or a
        // saved region). Leaving the primary generator on its unforced
        // constructor maps made terrain depend on which worker built a chunk.
        generator.set_region_maps(initial_region.0, initial_region.1, initial_maps.clone());
        generator.set_region_climate(
            initial_region.0,
            initial_region.1,
            initial_maps.climate.clone(),
        );
        for base in &mut base_generators {
            base.set_region_maps(initial_region.0, initial_region.1, initial_maps.clone());
            base.set_region_climate(
                initial_region.0,
                initial_region.1,
                initial_maps.climate.clone(),
            );
        }
        for deposit in &mut deposit_generators {
            deposit.set_climate_map(initial_region, initial_maps.climate.clone());
        }
        if let Some(saved) = &initial_saved {
            if let Some(strata) = Self::saved_strata_maps(saved) {
                generator.set_strata_maps(initial_region.0, initial_region.1, strata.clone());
                for base in &mut base_generators {
                    base.set_strata_maps(initial_region.0, initial_region.1, strata.clone());
                }
            }
            let (ore_maps, vertical_top, vertical_bottom) = Self::saved_ore_maps(saved);
            generator.set_saved_region_ore_data(
                initial_region.0,
                initial_region.1,
                &ore_maps,
                vertical_top.clone(),
                vertical_bottom.clone(),
            );
            for deposit in &mut deposit_generators {
                deposit.set_saved_region_data(
                    (initial_region.0, initial_region.1),
                    &ore_maps,
                    vertical_top.clone(),
                    vertical_bottom.clone(),
                );
            }
        }
        let initial_authoritative = initial_saved
            .as_ref()
            .is_some_and(|saved| saved.created_game_version.as_deref() != Some("rust-1.22.7"));
        let item_assets = Arc::clone(&assets);
        let column_world = ColumnWorld::new(registry, map_size_y, config.sea_level)
            .with_item_lookup(Arc::new(move |code: &str| {
                item_assets.item_by_code(code).and_then(|item| item.item_id)
            }))
            .with_story_locations(story_locations.clone())
            .with_maps(
                map_size_x,
                map_size_z,
                seed,
                HashMap::from([(initial_region, initial_maps.clone())]),
            );

        let meta = SchematicMetaBlocks {
            filler: registry.id("meta-filler").unwrap_or(0),
            pathway: registry.id("meta-pathway").unwrap_or(0),
            underground: registry.id("meta-underground").unwrap_or(0),
            aboveground: registry.id("meta-aboveground").unwrap_or(0),
            connector: registry.id("meta-connector").unwrap_or(0),
        };

        let dungeon_config = load_tiled_dungeon_config(&assets_root, registry)
            .ok()
            .map(Arc::new);

        let spawn = (config.spawn_x, config.spawn_y, config.spawn_z);
        let snow_block_id = registry.id(&block_layers.snowlayer.block_code).unwrap_or(0);
        let snow_max_temp = block_layers.snowlayer.max_temp;
        let snow_transition = block_layers.snowlayer.transition_size;

        Ok(Self {
            config: generator_config,
            assets_root: assets_root.clone(),
            registry,
            assets,
            official,
            vanilla_save,
            world,
            halo: config.worldgen_halo.clamp(0, 8),
            parallel_passes: std::env::var_os("VS_WORLDGEN_SERIAL_PASSES").is_none(),
            parallel_vegetation: std::env::var_os("VS_WORLDGEN_SERIAL_VEGETATION").is_none()
                && std::env::var_os("VS_WORLDGEN_SERIAL_PASSES").is_none(),
            parallel_ponds: std::env::var_os("VS_WORLDGEN_SERIAL_PONDS").is_none()
                && std::env::var_os("VS_WORLDGEN_SERIAL_PASSES").is_none(),
            parallel_rivulets: std::env::var_os("VS_WORLDGEN_SERIAL_RIVULETS").is_none()
                && std::env::var_os("VS_WORLDGEN_SERIAL_PASSES").is_none(),
            spawn,
            generator,
            base_generators,
            deposit_generators,
            column_world,
            structures,
            villages,
            generated_structures: Vec::new(),
            pending_region_structures: HashMap::new(),
            saved_regions: initial_saved
                .map(|saved| HashMap::from([(initial_region, saved)]))
                .unwrap_or_default(),
            authoritative_regions: if initial_authoritative {
                std::collections::HashSet::from([initial_region])
            } else {
                std::collections::HashSet::new()
            },
            story,
            village_rng: LcgRandom::new(seed + 1090),
            ponds: PondSystem::new(seed),
            rivulets: RivuletSystem::new(seed),
            pond_systems: (0..thread_count).map(|_| PondSystem::new(seed)).collect(),
            rivulet_systems: (0..thread_count)
                .map(|_| RivuletSystem::new(seed))
                .collect(),
            cleaners: (0..thread_count)
                .map(|_| FloatingBlockCleaner::new())
                .collect(),
            lakebed,
            snow_block_id,
            snow_max_temp,
            snow_transition,
            snow_accum,
            skip_every_chunk_row: config.skip_every_chunk_row.max(0),
            skip_every_chunk_row_width: config.skip_every_chunk_row_width.max(0),
            meta,
            flags,
            region_maps: HashMap::from([(initial_region, initial_maps)]),
            patch_maps: HashMap::new(),
            landform_forces,
            climate_forces,
            story_locations,
            dungeon_config,
            dungeon_regions: HashMap::new(),
            dungeon_locations: Vec::new(),
            dump_dir: std::env::var_os("VS_WORLDGEN_DUMP_TSV").map(PathBuf::from),
            base_cache: HashMap::new(),
            final_cache: HashMap::new(),
            encoded: HashMap::new(),
            encoded_order: VecDeque::new(),
            map_chunks: HashMap::new(),
            map_chunk_order: VecDeque::new(),
            map_regions: HashMap::new(),
            reported_claims: HashSet::new(),
            reported_unknown_blocks: HashSet::new(),
            reported_meta_blocks: HashSet::new(),
            noise_debug: false,
        })
    }

    fn handle_request(&mut self, request: Request) {
        use std::panic::{catch_unwind, AssertUnwindSafe};
        match request {
            Request::Chunks { keys, reply } => {
                let result = catch_unwind(AssertUnwindSafe(|| self.generate_chunks(&keys)))
                    .unwrap_or_else(|_| {
                        tracing::error!("worldgen worker panicked while generating chunks");
                        vec![None; keys.len()]
                    });
                let _ = reply.send(result);
            }
            Request::MapChunk { x, z, reply } => {
                let result = catch_unwind(AssertUnwindSafe(|| self.map_chunk(x, z)))
                    .unwrap_or_else(|_| {
                        tracing::error!("worldgen worker panicked while generating map chunk");
                        None
                    });
                let _ = reply.send(result);
            }
            Request::MapChunks { keys, reply } => {
                let result = catch_unwind(AssertUnwindSafe(|| self.map_chunks(&keys)))
                    .unwrap_or_else(|_| {
                        tracing::error!(
                            "worldgen worker panicked while generating map chunk batch"
                        );
                        vec![None; keys.len()]
                    });
                let _ = reply.send(result);
            }
            Request::MapRegion { x, z, reply } => {
                let result = catch_unwind(AssertUnwindSafe(|| self.map_region(x, z)))
                    .unwrap_or_else(|_| {
                        tracing::error!("worldgen worker panicked while generating map region");
                        None
                    });
                let _ = reply.send(result);
            }
            Request::Prefetch { keys } => {
                let _ = catch_unwind(AssertUnwindSafe(|| self.generate_chunks(&keys)));
            }
            Request::Reinstall { columns } => {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    let sections = (self.config.map_size_y / CHUNK_SIZE).max(0);
                    // Columns near players must exist for server-side block
                    // lookups (charcoal pits, spawning, physics). Chunks that
                    // fell out of the encoded cache are generated again;
                    // generation is deterministic, and player edits live in
                    // their own layer.
                    let keys: Vec<ChunkKey> = columns
                        .iter()
                        .filter(|&&(x, z)| !self.world.has_generated_column(x, z))
                        .flat_map(|&(x, z)| (0..sections).map(move |cy| (x, cy, z)))
                        .collect();
                    if !keys.is_empty() {
                        self.generate_chunks(&keys);
                    }
                }));
            }
            Request::AltDimension {
                base,
                size,
                story_code,
                start,
                mode,
                reply,
            } => {
                let result = catch_unwind(AssertUnwindSafe(|| match mode {
                    AltDimensionMode::Generate => {
                        self.generate_alt_dimension(base, size, &story_code, start)
                    }
                    AltDimensionMode::Copy => self.copy_to_alt_dimension(base, size, false),
                    AltDimensionMode::Relight => self.copy_to_alt_dimension(base, size, true),
                }))
                .unwrap_or_else(|_| {
                    tracing::error!(
                        "worldgen worker panicked while generating the timeswitch past"
                    );
                    Vec::new()
                });
                let _ = reply.send(result);
            }
            Request::Structures { reply } => {
                let list = (0..self.structures.structure_codes().len())
                    .filter_map(|index| self.structures.structure_info(index))
                    .collect();
                let _ = reply.send(list);
            }
            Request::SpawnStructure {
                index,
                schematic,
                rotation,
                pos,
                reply,
            } => {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    self.spawn_structure(index, schematic, rotation, pos)
                }))
                .unwrap_or_else(|_| Err("Structure placement failed.".to_string()));
                let _ = reply.send(result);
            }
            Request::DebugMap { command, reply } => {
                let result = catch_unwind(AssertUnwindSafe(|| self.debug_map(command)))
                    .unwrap_or_else(|_| Err("Map generation failed.".to_string()));
                let _ = reply.send(result);
            }
            Request::TestVillage {
                chunk_x,
                chunk_z,
                reply,
            } => {
                let result = catch_unwind(AssertUnwindSafe(|| self.test_village(chunk_x, chunk_z)))
                    .unwrap_or_else(|_| Err("Village generation failed.".to_string()));
                let _ = reply.send(result);
            }
            Request::TestTree {
                code,
                size,
                pos,
                lineup,
                reply,
            } => {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    self.test_tree(&code, size, pos, lineup)
                }))
                .unwrap_or_else(|_| Err("Tree generation failed.".to_string()));
                let _ = reply.send(result);
            }
            Request::StoryLocations { reply } => {
                let locations = self
                    .story_locations
                    .iter()
                    .map(|location| StoryLocationSummary {
                        code: location.code.clone(),
                        center: location.center,
                        start: location.location.0,
                        generation_radius: location.generation_radius,
                    })
                    .collect();
                let _ = reply.send(locations);
            }
            Request::StructuresAt { pos, reply } => {
                let codes = self
                    .generated_structures
                    .iter()
                    .filter(|structure| {
                        pos.0 >= structure.x1
                            && pos.0 < structure.x2
                            && pos.1 >= structure.y1
                            && pos.1 < structure.y2
                            && pos.2 >= structure.z1
                            && pos.2 < structure.z2
                    })
                    .map(|structure| structure.code.clone())
                    .collect();
                let _ = reply.send(codes);
            }
            Request::Forget { columns, regions } => {
                let columns: std::collections::HashSet<(i32, i32)> = columns.into_iter().collect();
                self.encoded
                    .retain(|key, _| !columns.contains(&(key.0, key.2)));
                self.encoded_order
                    .retain(|key| !columns.contains(&(key.0, key.2)));
                self.base_cache.retain(|key, _| !columns.contains(key));
                self.final_cache.retain(|key, _| !columns.contains(key));
                for region in regions {
                    self.saved_regions.remove(&region);
                    self.authoritative_regions.remove(&region);
                    self.region_maps.remove(&region);
                    self.patch_maps.remove(&region);
                }
            }
        }
    }

    fn generate_chunks(&mut self, keys: &[ChunkKey]) -> Vec<Option<Arc<[u8]>>> {
        let mut results: HashMap<ChunkKey, Arc<[u8]>> = HashMap::new();
        let mut missing: Vec<ChunkKey> = Vec::new();
        for key in keys {
            if let Some(field) = self.encoded.get(key) {
                results.insert(*key, Arc::clone(field));
            } else if key.1 >= crate::dimensions::DIMENSION_CHUNKS || key.1 < 0 {
                // Other dimensions are never produced by terrain generation;
                // only `generate_alt_dimension` fills them.
                continue;
            } else if !missing.contains(key) {
                missing.push(*key);
            }
        }
        if !missing.is_empty() {
            let min_x = missing.iter().map(|key| key.0).min().unwrap_or(0);
            let max_x = missing.iter().map(|key| key.0).max().unwrap_or(0);
            let min_z = missing.iter().map(|key| key.2).min().unwrap_or(0);
            let max_z = missing.iter().map(|key| key.2).max().unwrap_or(0);
            let mut tile_x = min_x;
            while tile_x <= max_x {
                let x2 = (tile_x + TILE_CHUNKS - 1).min(max_x);
                let mut tile_z = min_z;
                while tile_z <= max_z {
                    let z2 = (tile_z + TILE_CHUNKS - 1).min(max_z);
                    let tile_keys: Vec<ChunkKey> = missing
                        .iter()
                        .copied()
                        .filter(|key| {
                            key.0 >= tile_x && key.0 <= x2 && key.2 >= tile_z && key.2 <= z2
                        })
                        .collect();
                    if !tile_keys.is_empty() {
                        self.generate_tile(tile_x, tile_z, x2, z2, &tile_keys, &mut results);
                    }
                    tile_z = z2 + 1;
                }
                tile_x = x2 + 1;
            }
        }
        self.reinstall_cached_columns(keys, &results);
        keys.iter().map(|key| results.get(key).cloned()).collect()
    }

    /// The server keeps generated columns only near players
    /// (`World::retain_generated_columns`), but this worker serves later
    /// requests for those chunks from its encoded cache. Without the column,
    /// block lookups read air there and its schematic block entities
    /// (trader spawners, ...) are never adopted when the chunk streams.
    /// Rebuild the column from the cached wire chunks instead.
    fn reinstall_cached_columns(
        &mut self,
        keys: &[ChunkKey],
        results: &HashMap<ChunkKey, Arc<[u8]>>,
    ) {
        let mut seen = HashSet::new();
        for key in keys {
            if key.1 < 0
                || key.1 >= crate::dimensions::DIMENSION_CHUNKS
                || !results.contains_key(key)
            {
                continue;
            }
            let (x, z) = (key.0, key.2);
            if !seen.insert((x, z)) || self.world.has_generated_column(x, z) {
                continue;
            }
            let skip = self.skip_every_chunk_row > 0
                && x.rem_euclid(self.skip_every_chunk_row + self.skip_every_chunk_row_width)
                    < self.skip_every_chunk_row_width;
            if skip {
                self.world
                    .set_generated_column(x, z, crate::world::GeneratedChunkData::default());
            } else if let Some(data) = self.generated_column_from_cache(x, z) {
                self.world.set_generated_column(x, z, data);
            }
        }
    }

    fn generated_column_from_cache(
        &mut self,
        x: i32,
        z: i32,
    ) -> Option<crate::world::GeneratedChunkData> {
        use prost::Message;
        let sections = (self.config.map_size_y / CHUNK_SIZE).max(0);
        let mut data = crate::world::GeneratedChunkData::default();
        for cy in 0..sections {
            let field = self.encoded.get(&(x, cy, z))?;
            let chunk = decode_chunk_field(field)?;
            data.solid.push(crate::world::shared_layer(
                &crate::official::decode_layer(chunk.blocks.as_deref()).ok()?,
            ));
            data.fluid.push(crate::world::shared_layer(
                &crate::official::decode_layer(chunk.liquids.as_deref()).ok()?,
            ));
            for entity in chunk.block_entities {
                if let (Some(px), Some(py), Some(pz), Some(bytes)) =
                    (entity.pos_x, entity.pos_y, entity.pos_z, entity.data)
                {
                    data.block_entities.insert((px, py, pz), bytes);
                }
            }
        }
        let map = self.build_map_chunk(x, z)?;
        data.rain_height = heightmap_values(map.rain_height_map.as_deref()?);
        data.terrain_height = heightmap_values(map.terrain_height_map.as_deref()?);
        Some(data)
    }

    /// `GenDevastationLayer.GenerateDim2ChunkColumn` over the whole
    /// `(2 * size + 1)^2` timeswitch area, then `Timeswitch.PlaceSchematic`
    /// of `story/<code>-past` at the story location start (dimension 2,
    /// `ReplaceAllNoAir` plus decors), sunlight, encoding and persistence.
    fn generate_alt_dimension(
        &mut self,
        base: (i32, i32),
        size: i32,
        story_code: &str,
        start: (i32, i32, i32),
    ) -> Vec<ChunkKey> {
        use crate::dimensions::{generate_dim2_column, Dim2TerrainIds};
        if size <= 0 {
            return Vec::new();
        }
        let registry = self.registry;
        let map_size_y = self.config.map_size_y;
        let ids = Dim2TerrainIds {
            mantle: registry.id("mantle").unwrap_or(0),
            rock: registry.id("rock-granite").unwrap_or(0),
            soil: registry.id("soil-medium-none").unwrap_or(0),
            topsoil: registry.id("soil-medium-normal").unwrap_or(0),
            grass_medium: registry.id("tallgrass-medium-free").unwrap_or(0),
            grass_tall: registry.id("tallgrass-tall-free").unwrap_or(0),
        };
        let item_assets = Arc::clone(&self.assets);
        let mut world = ColumnWorld::new(registry, map_size_y, self.config.sea_level)
            .with_item_lookup(Arc::new(move |code: &str| {
                item_assets.item_by_code(code).and_then(|item| item.item_id)
            }));
        let mut columns = Vec::new();
        for cx in base.0 - size..=base.0 + size {
            for cz in base.1 - size..=base.1 + size {
                // Vanilla passes the dimension-0 `WorldGenTerrainHeightMap`
                // of the chunk being generated.
                let heightmap_bytes = self
                    .official
                    .as_ref()
                    .and_then(|official| official.map_chunk(cx, cz))
                    .and_then(|map| map.terrain_height_map)
                    .or_else(|| {
                        self.map_chunk(cx, cz)
                            .and_then(|map| map.terrain_height_map)
                    });
                let Some(bytes) = heightmap_bytes else {
                    continue;
                };
                let heightmap: Vec<u16> = bytes
                    .chunks_exact(2)
                    .map(|raw| u16::from_le_bytes([raw[0], raw[1]]))
                    .collect();
                let mut column = ChunkColumn::new(map_size_y);
                generate_dim2_column(&mut column, cx, cz, &heightmap, ids);
                world.columns.insert(
                    (cx, cz),
                    vs_worldgen::generator::GeneratedColumn {
                        y_max: column.rain_height.iter().copied().max().unwrap_or(0) as i32,
                        column,
                        hot_springs: Vec::new(),
                        grass_rnd: LcgRandom::new(0),
                    },
                );
                columns.push((cx, cz));
            }
        }
        if columns.is_empty() {
            return Vec::new();
        }
        let pattern = format!("story/{story_code}-past");
        let remaps = vs_worldgen::structures::load_schematic_remaps(&self.assets_root);
        match vs_worldgen::structures::load_structure_schematics_with(
            &self.assets_root,
            &pattern,
            |code| {
                registry
                    .id(code)
                    .is_some_and(|id| registry.for_fluid_layer(id))
            },
        ) {
            Ok(loaded) if !loaded.is_empty() => {
                let (_, mut schematic) = loaded.into_iter().next().expect("non-empty");
                schematic.remap_legacy_codes(&remaps, registry);
                schematic.place(
                    &mut world,
                    start,
                    vs_worldgen::schematic::REPLACE_ALL_NO_AIR,
                );
            }
            _ => tracing::warn!("timeswitch: schematic {pattern} not found"),
        }
        // Dimension-2 entities keep the vanilla internal Y convention
        // (`Y + dimension * 32768`), the same offset used for block entities
        // and chunk keys below.
        let block_offset = crate::dimensions::ALT_WORLD * crate::dimensions::DIMENSION_BLOCKS;
        for column in world.columns.values_mut() {
            for (start, _) in &mut column.column.entities {
                start.1 += block_offset;
            }
        }
        self.finish_alt_dimension(&world, &columns, base)
    }

    /// `Timeswitch.CopyBlocksToAltDimension`: copy the dimension-0 blocks
    /// of the inner `(2 * size - 1)^2` columns from
    /// `max(0, (SeaLevel - 8) / 32 * 32)` up into dimension 2
    /// (`EnumReplaceMode.ReplaceAll`), keeping the past below that height,
    /// then relight and persist like the generator.
    fn copy_to_alt_dimension(
        &mut self,
        base: (i32, i32),
        size: i32,
        relight_only: bool,
    ) -> Vec<ChunkKey> {
        use crate::dimensions::{ALT_WORLD, DIMENSION_CHUNKS};
        if size <= 0 {
            return Vec::new();
        }
        let registry = self.registry;
        let map_size_y = self.config.map_size_y;
        let start_y = if relight_only {
            i32::MAX
        } else {
            ((self.config.sea_level - 8) / 32 * 32).max(0)
        };
        let y_count = (map_size_y / CHUNK_SIZE).max(1);
        let mut world = ColumnWorld::new(registry, map_size_y, self.config.sea_level);
        let mut columns = Vec::new();
        for cx in base.0 - size + 1..base.0 + size {
            for cz in base.1 - size + 1..base.1 + size {
                let mut column = ChunkColumn::new(map_size_y);
                for cy in 0..y_count {
                    let copy_from_present = cy * CHUNK_SIZE >= start_y;
                    let source_cy = if copy_from_present {
                        cy
                    } else {
                        cy + ALT_WORLD * DIMENSION_CHUNKS
                    };
                    let key = (cx, source_cy, cz);
                    let layers = self
                        .official
                        .as_ref()
                        .and_then(|official| official.chunk_block_layers(key));
                    let solid = layers
                        .as_ref()
                        .map(|(solid, _)| Arc::clone(solid))
                        .or_else(|| self.world.official_chunk_blocks(key));
                    let edits = self.world.block_edits_in_chunk(key);
                    let fluid_edits = self.world.liquid_edits_in_chunk(key);
                    for ly in 0..CHUNK_SIZE {
                        let y = cy * CHUNK_SIZE + ly;
                        for lz in 0..32 {
                            for lx in 0..32 {
                                let local = ((ly * 32 + lz) * 32 + lx) as usize;
                                let world_pos =
                                    (cx * 32 + lx, source_cy * CHUNK_SIZE + ly, cz * 32 + lz);
                                let id = edits.get(&world_pos).copied().unwrap_or_else(|| {
                                    solid
                                        .as_ref()
                                        .and_then(|blocks| blocks.get(local).copied())
                                        .unwrap_or(0)
                                });
                                let fluid =
                                    fluid_edits.get(&world_pos).copied().unwrap_or_else(|| {
                                        layers
                                            .as_ref()
                                            .and_then(|(_, fluid)| fluid.get(local).copied())
                                            .unwrap_or(0)
                                    });
                                let index = ChunkColumn::index(y, lx, lz);
                                column.solid[index] = id;
                                column.fluid[index] = fluid;
                            }
                        }
                    }
                }
                for lz in 0..32 {
                    for lx in 0..32 {
                        let top = (0..map_size_y)
                            .rev()
                            .find(|&y| column.solid[ChunkColumn::index(y, lx, lz)] != 0)
                            .unwrap_or(0);
                        let index = (lz * 32 + lx) as usize;
                        column.rain_height[index] = top as u16;
                        column.terrain_height[index] = top as u16;
                    }
                }
                world.columns.insert(
                    (cx, cz),
                    vs_worldgen::generator::GeneratedColumn {
                        y_max: column.rain_height.iter().copied().max().unwrap_or(0) as i32,
                        column,
                        hot_springs: Vec::new(),
                        grass_rnd: LcgRandom::new(0),
                    },
                );
                columns.push((cx, cz));
            }
        }
        self.finish_alt_dimension(&world, &columns, base)
    }

    /// Relight, encode, cache and persist dimension-2 columns.
    fn finish_alt_dimension(
        &mut self,
        world: &ColumnWorld,
        columns: &[(i32, i32)],
        base: (i32, i32),
    ) -> Vec<ChunkKey> {
        use crate::dimensions::{ALT_WORLD, DIMENSION_CHUNKS};
        let registry = self.registry;
        let map_size_y = self.config.map_size_y;
        let light = Self::compute_sunlight_region(
            &world.columns,
            &HashMap::new(),
            registry,
            map_size_y,
            columns,
        );
        let y_count = (map_size_y / CHUNK_SIZE).max(1);
        let offset = ALT_WORLD * DIMENSION_CHUNKS;
        let block_offset = ALT_WORLD * crate::dimensions::DIMENSION_BLOCKS;
        let mut unknown = HashSet::new();
        let mut meta = HashSet::new();
        let mut seen = vec![0u32; self.assets.max_block_id().max(0) as usize + 1];
        let mut stamp = 0u32;
        let mut save_rows = Vec::new();
        let mut generated = Vec::new();
        for (cx, cz) in columns {
            let Some(column) = world.columns.get(&(*cx, *cz)) else {
                continue;
            };
            let column_light = light.get(&(*cx, *cz)).map(Vec::as_slice);
            for cy in 0..y_count {
                stamp = stamp.wrapping_add(1).max(1);
                let (mut wire, save_entities) = Self::encode_chunk(
                    &self.assets,
                    (*cx, cy, *cz),
                    &column.column,
                    column_light,
                    0,
                    0,
                    &mut unknown,
                    &mut meta,
                    &mut seen,
                    stamp,
                    self.config.seed as i64,
                );
                let key = (*cx, cy + offset, *cz);
                wire.y = Some(key.1);
                for entity in &mut wire.block_entities {
                    entity.pos_y = entity.pos_y.map(|y| y + block_offset);
                }
                if let (Some(official), Some(_)) = (&self.official, &self.vanilla_save) {
                    if let Some(data) =
                        official.generated_chunk_save_bytes(key, &wire, &save_entities)
                    {
                        save_rows.push((key, data));
                    }
                }
                let field: Arc<[u8]> = Arc::from(packets::chunk_field(&wire));
                self.cache_encoded(key, field);
                generated.push(key);
            }
        }
        if let Some(save) = &self.vanilla_save {
            if let Err(err) = save.write_generated_chunks(&save_rows) {
                tracing::warn!("timeswitch could not persist past chunks: {err:#}");
            }
        }
        if let Some(official) = &self.official {
            official.register_chunk_keys(generated.iter().copied());
        }
        tracing::info!(
            "timeswitch: generated {} dimension 2 chunks around chunk {}/{}",
            generated.len(),
            base.0,
            base.1
        );
        generated
    }

    fn apply_saved_region_maps(
        maps: &mut RegionMaps,
        saved: &crate::official::SavedRegionGeneration,
    ) {
        fn replace(dst: &mut Vec<i32>, src: &Option<crate::official::SavedRegionMap>) {
            if let Some(src) = src {
                if src.data.len() == dst.len() {
                    dst.clear();
                    dst.extend_from_slice(&src.data);
                }
            }
        }
        replace(&mut maps.landform, &saved.landform);
        replace(&mut maps.climate, &saved.climate);
        replace(&mut maps.forest, &saved.forest);
        replace(&mut maps.shrub, &saved.bush);
        replace(&mut maps.beach, &saved.beach);
        replace(&mut maps.biome, &saved.biome);
        replace(&mut maps.geo, &saved.geologic_province);
        replace(&mut maps.upheaval, &saved.upheaval);
        replace(&mut maps.ocean, &saved.ocean);
    }

    pub(crate) fn saved_strata_maps(
        saved: &crate::official::SavedRegionGeneration,
    ) -> Option<RockStrataMaps> {
        let first = saved.rock_strata.first()?;
        let size = usize::try_from(first.size).ok()?;
        let pad = usize::try_from(first.top_left_padding).ok()?;
        if size == 0 || pad >= size || usize::try_from(first.bottom_right_padding).ok()? != pad {
            return None;
        }
        let mut maps = Vec::with_capacity(saved.rock_strata.len());
        for map in &saved.rock_strata {
            if usize::try_from(map.size).ok()? != size
                || usize::try_from(map.top_left_padding).ok()? != pad
                || usize::try_from(map.bottom_right_padding).ok()? != pad
                || map.data.len() != size * size
            {
                return None;
            }
            maps.push(map.data.clone());
        }
        Some(RockStrataMaps { maps, size, pad })
    }

    pub(crate) fn saved_ore_maps(
        saved: &crate::official::SavedRegionGeneration,
    ) -> (
        HashMap<String, Vec<i32>>,
        Option<Vec<i32>>,
        Option<Vec<i32>>,
    ) {
        const ORE_SIZE: usize = 33;
        const VERTICAL_SIZE: usize = 260;
        let mut ore = HashMap::new();
        for (code, map) in &saved.ore_maps {
            if map.data.len() == ORE_SIZE * ORE_SIZE {
                ore.insert(code.clone(), map.data.clone());
            }
        }
        let vertical = |map: &Option<crate::official::SavedRegionMap>| {
            map.as_ref()
                .filter(|map| map.data.len() == VERTICAL_SIZE * VERTICAL_SIZE)
                .map(|map| map.data.clone())
        };
        (
            ore,
            vertical(&saved.ore_map_vertical_distort_top),
            vertical(&saved.ore_map_vertical_distort_bottom),
        )
    }

    fn sync_base_region_maps(&mut self, min_x: i32, min_z: i32, max_x: i32, max_z: i32) {
        let region_chunks = REGION_BLOCKS / CHUNK_SIZE;
        let min_rx = min_x.div_euclid(region_chunks);
        let max_rx = max_x.div_euclid(region_chunks);
        let min_rz = min_z.div_euclid(region_chunks);
        let max_rz = max_z.div_euclid(region_chunks);
        for rz in min_rz..=max_rz {
            for rx in min_rx..=max_rx {
                if let Some(maps) = self.region_maps.get(&(rx, rz)).cloned() {
                    for generator in &mut self.base_generators {
                        generator.set_region_maps(rx, rz, maps.clone());
                    }
                }
            }
        }
    }

    /// Generate the base terrain columns for one tile. This pass is pure per
    /// column and dominates generation time, so give each CPU an independent
    /// `ColumnGenerator` and keep the remaining passes single-threaded.
    fn fill_base_columns(
        &mut self,
        min_x: i32,
        min_z: i32,
        max_x: i32,
        max_z: i32,
    ) -> Vec<(i32, i32)> {
        self.sync_base_region_maps(min_x, min_z, max_x, max_z);
        let mut work = Vec::new();
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                if let Some(column) = self.final_cache.remove(&(x, z)) {
                    self.column_world.insert(x, z, column);
                } else {
                    work.push((x, z));
                }
            }
        }
        let mut new_columns = Vec::with_capacity(work.len());
        let mut generate = Vec::new();
        for (x, z) in work {
            new_columns.push((x, z));
            if let Some(base) = self.base_cache.remove(&(x, z)) {
                self.column_world.insert(x, z, base);
            } else {
                generate.push((x, z));
            }
        }
        if generate.is_empty() {
            return new_columns;
        }
        let generated = self.generate_base_columns_parallel(generate);
        for ((x, z), column) in generated {
            // These columns are immediately finalized by the remaining
            // passes, so keep only one copy.
            self.column_world.insert(x, z, column);
        }
        new_columns
    }

    /// Generate base columns with one independent `ColumnGenerator` per CPU.
    /// The result is left in `base_cache`, so a preceding map-chunk batch and
    /// the following terrain tile share the same work.
    fn generate_base_columns_parallel(
        &mut self,
        work: Vec<(i32, i32)>,
    ) -> Vec<((i32, i32), vs_worldgen::generator::GeneratedColumn)> {
        if work.is_empty() {
            return Vec::new();
        }
        let min_x = work.iter().map(|key| key.0).min().unwrap_or(0);
        let max_x = work.iter().map(|key| key.0).max().unwrap_or(0);
        let min_z = work.iter().map(|key| key.1).min().unwrap_or(0);
        let max_z = work.iter().map(|key| key.1).max().unwrap_or(0);
        self.sync_base_region_maps(min_x, min_z, max_x, max_z);

        // A full generated column is several MiB. Keep only enough base
        // columns for the current tile plus one short look-ahead.
        let keep = MAX_CACHED_BASE_COLUMNS.saturating_sub(work.len());
        while self.base_cache.len() > keep {
            let Some(key) = self.base_cache.keys().next().copied() else {
                break;
            };
            self.base_cache.remove(&key);
        }

        let mut generated = Vec::with_capacity(work.len());
        if self.base_generators.is_empty() || work.len() < 2 {
            for (x, z) in work {
                generated.push(((x, z), self.generator.generate_base(x, z)));
            }
        } else {
            let mut generators: Vec<&mut ColumnGenerator<'static>> = Vec::new();
            generators.push(&mut self.generator);
            generators.extend(self.base_generators.iter_mut());
            let thread_count = generators.len().min(work.len());
            // Columns vary a lot in cost; hand them out one at a time so no
            // worker idles behind a statically assigned slow slice.
            let next = std::sync::atomic::AtomicUsize::new(0);
            let (next, work) = (&next, &work);
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(thread_count);
                for generator in generators.into_iter().take(thread_count) {
                    handles.push(scope.spawn(move || {
                        let mut out = Vec::new();
                        loop {
                            let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(&(x, z)) = work.get(index) else {
                                break;
                            };
                            out.push(((x, z), generator.generate_base(x, z)));
                        }
                        out
                    }));
                }
                for handle in handles {
                    generated.extend(handle.join().expect("worldgen base column worker"));
                }
            });
        }
        generated
    }

    /// Insert a base-terrain column while keeping the cache bounded. Evicts
    /// the column farthest from the newly inserted one (the current request
    /// centre), which keeps the look-ahead around a moving player.
    fn cache_base_column(
        &mut self,
        key: (i32, i32),
        column: vs_worldgen::generator::GeneratedColumn,
    ) {
        self.base_cache.insert(key, column);
        while self.base_cache.len() > MAX_CACHED_BASE_COLUMNS {
            let farthest = self
                .base_cache
                .keys()
                .copied()
                .max_by_key(|&(x, z)| (x - key.0).abs() + (z - key.1).abs());
            let Some(farthest) = farthest else {
                break;
            };
            self.base_cache.remove(&farthest);
        }
    }

    /// `GenVegetationAndPatches` is per-chunk deterministic, but trees and
    /// patches can write into neighbouring columns. Generate every chunk
    /// against a read-only snapshot in parallel, then replay the recorded
    /// writes in the original serial chunk order. Rare overlapping plants at
    /// chunk borders may resolve in a different order than the serial pass;
    /// `VS_WORLDGEN_SERIAL_PASSES=1` restores the exact serial order.
    fn apply_vegetation_parallel(&mut self, columns: &[(i32, i32)]) {
        use vs_worldgen::chunk_overlay::{ChunkOverlay, ChunkWrites};

        let thread_count = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(4)
            .clamp(1, 32)
            .min(columns.len().max(1));
        let mut queues: Vec<Vec<(i32, i32)>> = (0..thread_count).map(|_| Vec::new()).collect();
        for (index, key) in columns.iter().copied().enumerate() {
            queues[index % thread_count].push(key);
        }
        let overlays: HashMap<(i32, i32), ChunkWrites> = {
            let base = &self.column_world;
            let generator = &self.generator;
            let generated = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(thread_count);
                for queue in queues {
                    handles.push(scope.spawn(move || {
                        queue
                            .into_iter()
                            .map(|(x, z)| {
                                let mut overlay = ChunkOverlay::new(base);
                                generator.apply_vegetation(&mut overlay, x, z);
                                ((x, z), overlay.into_writes())
                            })
                            .collect::<Vec<_>>()
                    }));
                }
                let mut output = Vec::with_capacity(columns.len());
                for handle in handles {
                    output.extend(handle.join().expect("worldgen vegetation worker"));
                }
                output
            });
            generated.into_iter().collect()
        };
        let mut overlays = overlays;
        for &key in columns {
            if let Some(writes) = overlays.remove(&key) {
                self.column_world.apply_chunk_writes(writes);
            }
        }
    }

    fn apply_postprocess_parallel(&mut self, columns: &[(i32, i32)]) {
        use vs_worldgen::chunk_overlay::{ChunkOverlay, ChunkWrites};

        let thread_count = self.cleaners.len().min(columns.len().max(1)).max(1);
        let mut queues: Vec<Vec<(i32, i32)>> = (0..thread_count).map(|_| Vec::new()).collect();
        for (index, key) in columns.iter().copied().enumerate() {
            queues[index % thread_count].push(key);
        }
        let overlays: HashMap<(i32, i32), ChunkWrites> = {
            let base = &self.column_world;
            let generator = &self.generator;
            let generated = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(thread_count);
                for (cleaner, queue) in self.cleaners.iter_mut().zip(queues) {
                    handles.push(scope.spawn(move || {
                        queue
                            .into_iter()
                            .map(|(x, z)| {
                                let mut overlay = ChunkOverlay::new(base);
                                generator.apply_postprocess(&mut overlay, cleaner, x, z);
                                ((x, z), overlay.into_writes())
                            })
                            .collect::<Vec<_>>()
                    }));
                }
                let mut output = Vec::with_capacity(columns.len());
                for handle in handles {
                    output.extend(handle.join().expect("worldgen postprocess worker"));
                }
                output
            });
            generated.into_iter().collect()
        };
        let mut overlays = overlays;
        for &key in columns {
            if let Some(writes) = overlays.remove(&key) {
                self.column_world.apply_chunk_writes(writes);
            }
        }
    }

    fn apply_ponds_parallel(&mut self, columns: &[(i32, i32)]) {
        use vs_worldgen::chunk_overlay::{ChunkOverlay, ChunkWrites};

        let thread_count = self.pond_systems.len().min(columns.len().max(1)).max(1);
        let mut queues: Vec<Vec<(i32, i32)>> = (0..thread_count).map(|_| Vec::new()).collect();
        for (index, key) in columns.iter().copied().enumerate() {
            queues[index % thread_count].push(key);
        }
        let overlays: HashMap<(i32, i32), ChunkWrites> = {
            let base = &self.column_world;
            let generator = &self.generator;
            let lakebed = &self.lakebed;
            let generated = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(thread_count);
                for (ponds, queue) in self.pond_systems.iter_mut().zip(queues) {
                    handles.push(scope.spawn(move || {
                        queue
                            .into_iter()
                            .map(|(x, z)| {
                                let mut overlay = ChunkOverlay::new(base);
                                generator.apply_ponds(&mut overlay, ponds, lakebed, x, z);
                                ((x, z), overlay.into_writes())
                            })
                            .collect::<Vec<_>>()
                    }));
                }
                let mut output = Vec::with_capacity(columns.len());
                for handle in handles {
                    output.extend(handle.join().expect("worldgen pond worker"));
                }
                output
            });
            generated.into_iter().collect()
        };
        let mut overlays = overlays;
        for &key in columns {
            if let Some(writes) = overlays.remove(&key) {
                self.column_world.apply_chunk_writes(writes);
            }
        }
    }

    fn apply_rivulets_parallel(&mut self, columns: &[(i32, i32)]) {
        use vs_worldgen::chunk_overlay::{ChunkOverlay, ChunkWrites};

        let thread_count = self.rivulet_systems.len().min(columns.len().max(1)).max(1);
        let mut queues: Vec<Vec<(i32, i32)>> = (0..thread_count).map(|_| Vec::new()).collect();
        for (index, key) in columns.iter().copied().enumerate() {
            queues[index % thread_count].push(key);
        }
        let overlays: HashMap<(i32, i32), ChunkWrites> = {
            let base = &self.column_world;
            let generator = &self.generator;
            let generated = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(thread_count);
                for (rivulets, queue) in self.rivulet_systems.iter_mut().zip(queues) {
                    handles.push(scope.spawn(move || {
                        queue
                            .into_iter()
                            .map(|(x, z)| {
                                let mut overlay = ChunkOverlay::new(base);
                                generator.apply_rivulets(&mut overlay, rivulets, x, z);
                                ((x, z), overlay.into_writes())
                            })
                            .collect::<Vec<_>>()
                    }));
                }
                let mut output = Vec::with_capacity(columns.len());
                for handle in handles {
                    output.extend(handle.join().expect("worldgen rivulet worker"));
                }
                output
            });
            generated.into_iter().collect()
        };
        let mut overlays = overlays;
        for &key in columns {
            if let Some(writes) = overlays.remove(&key) {
                self.column_world.apply_chunk_writes(writes);
            }
        }
    }

    fn apply_deposits_parallel(&mut self, columns: &[(i32, i32)]) {
        struct SendPtr(*mut ChunkColumn);
        // SAFETY: the pointer targets one distinct value in
        // `column_world.columns`; the map is not mutated while workers run.
        unsafe impl Send for SendPtr {}
        unsafe impl Sync for SendPtr {}

        let rain_heights: HashMap<(i32, i32), Vec<u16>> = columns
            .iter()
            .filter_map(|&(x, z)| {
                self.column_world
                    .columns
                    .get(&(x, z))
                    .map(|generated| ((x, z), generated.column.rain_height.clone()))
            })
            .collect();
        let rain_heights_ref = &rain_heights;
        let mut targets = Vec::new();
        for &(x, z) in columns {
            if let Some(column) = self.column_world.columns.get_mut(&(x, z)) {
                targets.push(((x, z), SendPtr(&mut column.column as *mut ChunkColumn)));
            }
        }
        if targets.is_empty() {
            return;
        }
        let threads = self.deposit_generators.len().min(targets.len()).max(1);
        let registry = self.registry;
        // Each attempt reseeds `deposit_rand`, so generators are
        // interchangeable and columns can be handed out dynamically.
        let next = std::sync::atomic::AtomicUsize::new(0);
        let (next, targets) = (&next, &targets);
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(threads);
            for generator in self.deposit_generators.iter_mut().take(threads) {
                handles.push(scope.spawn(move || {
                    while let Some(((x, z), column)) =
                        targets.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    {
                        // SAFETY: each target is a different HashMap value.
                        let column = unsafe { &mut *column.0 };
                        generator.apply(
                            *x,
                            *z,
                            column,
                            registry,
                            (
                                x.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
                                z.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
                            ),
                            rain_heights_ref,
                        );
                    }
                }));
            }
            for handle in handles {
                handle.join().expect("worldgen deposit worker");
            }
        });
    }

    /// Finish `withBlockCallback` saltpeter placements after every source
    /// deposit in the tile has been applied. This mirrors
    /// `BlockFullCoating.TryPlaceBlockForWorldGen`: height band, liquid and
    /// replaceability checks, then the face variant from the six neighbours.
    fn apply_pending_coatings(&mut self, columns: &[(i32, i32)]) {
        let height = self.column_world.map_size_y as f32;
        let low = 16.0 / 255.0 * height;
        let high = 70.0 / 255.0 * height;
        const FACES: [((i32, i32, i32), usize, char); 6] = [
            ((0, 0, -1), 2, 'n'),
            ((1, 0, 0), 3, 'e'),
            ((0, 0, 1), 0, 's'),
            ((-1, 0, 0), 1, 'w'),
            ((0, 1, 0), 5, 'u'),
            ((0, -1, 0), 4, 'd'),
        ];
        for &(chunk_x, chunk_z) in columns {
            let Some(pending) = self
                .column_world
                .column_mut(chunk_x, chunk_z)
                .map(|column| std::mem::take(&mut column.pending_coatings))
            else {
                continue;
            };
            if pending.is_empty() {
                continue;
            }
            let mut placements = Vec::new();
            for (lx, y, lz) in pending {
                let wx = chunk_x * 32 + lx;
                let wz = chunk_z * 32 + lz;
                let yf = y as f32;
                if yf < low || yf > high {
                    continue;
                }
                let block_id = self.column_world.raw_solid(wx, y, wz);
                if self.registry.replaceable(block_id) < 6000
                    || self.column_world.raw_fluid(wx, y, wz) != 0
                    || self.registry.is_liquid(block_id)
                {
                    continue;
                }
                let mut facings = String::new();
                for ((dx, dy, dz), opposite, code) in FACES {
                    let neighbour = self.column_world.raw_solid(wx + dx, y + dy, wz + dz);
                    if self.registry.side_solid(neighbour, opposite) {
                        facings.push(code);
                    }
                }
                if facings.is_empty() {
                    continue;
                }
                let code = format!("saltpeter-{facings}");
                if let Some(id) = self.registry.id(&code) {
                    placements.push((lx, y, lz, id));
                }
            }
            if placements.is_empty() {
                continue;
            }
            if let Some(column) = self.column_world.column_mut(chunk_x, chunk_z) {
                for (lx, y, lz, id) in placements {
                    column.set_deposit_block(lx, y, lz, id);
                }
            }
        }
    }

    fn evict_final_cache(&mut self, min_x: i32, min_z: i32, max_x: i32, max_z: i32) {
        // Keep enough columns for the next chunk move without letting the
        // cache grow with exploration. Fifteen columns of margin around a
        // nine-chunk tile already covers the maximum halo the passes use.
        const MARGIN: i32 = 1;
        const MAX_FINAL_COLUMNS: usize = 144;
        self.final_cache.retain(|&(x, z), _| {
            x >= min_x - MARGIN && x <= max_x + MARGIN && z >= min_z - MARGIN && z <= max_z + MARGIN
        });
        let center = ((min_x + max_x) / 2, (min_z + max_z) / 2);
        while self.final_cache.len() > MAX_FINAL_COLUMNS {
            let farthest = self
                .final_cache
                .keys()
                .copied()
                .max_by_key(|&(x, z)| (x - center.0).abs() + (z - center.1).abs());
            let Some(farthest) = farthest else {
                break;
            };
            self.final_cache.remove(&farthest);
        }
    }

    /// Record the structures generated by chunk `(x, z)` since `before`
    /// against that chunk's map region.
    /// `DoGenStructures` side effects: build-protection land claims and the
    /// story locations' `SchematicsSpawned` counters.
    fn flush_structure_side_effects(&mut self) {
        let claims: Vec<vs_worldgen::dungeons::DungeonClaim> = self
            .structures
            .take_claims()
            .into_iter()
            .filter(|claim| self.reported_claims.insert(claim.area))
            .map(|claim| vs_worldgen::dungeons::DungeonClaim {
                areas: vec![claim.area],
                description: claim.description.unwrap_or_default(),
                protection_level: claim.protection_level,
                owner: claim.owner.unwrap_or_default(),
                allow_use_everyone: claim.allow_use_everyone,
                allow_traverse_everyone: claim.allow_traverse_everyone,
            })
            .collect();
        if !claims.is_empty() {
            self.world.add_dungeon_claims(&claims);
        }
        for location in &self.column_world.story_locations {
            if !location.schematics_spawned.is_empty() {
                self.world
                    .set_story_schematics_spawned(&location.code, &location.schematics_spawned);
            }
        }
    }

    fn note_region_structures(&mut self, x: i32, z: i32, before: usize) {
        if self.generated_structures.len() <= before {
            return;
        }
        let region = (
            x.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
            z.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
        );
        self.pending_region_structures
            .entry(region)
            .or_default()
            .extend_from_slice(&self.generated_structures[before..]);
    }

    /// Append pending structures to map regions that already have a saved
    /// row, then forget them.
    fn persist_region_structures(&mut self) {
        let pending = std::mem::take(&mut self.pending_region_structures);
        let Some(save) = &self.vanilla_save else {
            return;
        };
        let rows: Vec<((i32, i32), Vec<Vec<u8>>)> = pending
            .iter()
            .map(|(region, structures)| {
                (
                    *region,
                    structures
                        .iter()
                        .map(|structure| {
                            crate::official::encode_generated_structure(&saved_structure(structure))
                        })
                        .collect(),
                )
            })
            .collect();
        match save.append_map_region_structures(&rows) {
            Ok(changed) => {
                if let Some(official) = &self.official {
                    for (region_x, region_z) in changed {
                        official.invalidate_map_region(region_x, region_z);
                    }
                }
            }
            Err(err) => tracing::warn!("worldgen could not persist region structures: {err:#}"),
        }
    }

    fn save_region_rows(&self, columns: &[(i32, i32)]) -> Vec<((i32, i32), Vec<u8>)> {
        use crate::official::{SavedRegionGeneration, SavedRegionMap};
        use vs_worldgen::rockstrata::RockStrataMaps;

        let mut regions = std::collections::HashSet::new();
        for &(x, z) in columns {
            regions.insert((
                x.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
                z.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
            ));
        }
        let mut rows = Vec::new();
        for (rx, rz) in regions {
            // Existing official regions remain authoritative and are never
            // overwritten by our own generated maps.
            if self.saved_regions.contains_key(&(rx, rz)) {
                continue;
            }
            if self
                .official
                .as_ref()
                .and_then(|official| official.region_generation(rx, rz))
                .is_some()
            {
                continue;
            }
            let Some(maps) = self.region_maps.get(&(rx, rz)) else {
                continue;
            };
            let map = |data: &[i32], size: i32, pad: i32, bottom: i32| SavedRegionMap {
                data: data.to_vec(),
                size,
                top_left_padding: pad,
                bottom_right_padding: bottom,
            };
            let strata: Vec<SavedRegionMap> = self
                .generator
                .strata_maps_for(rx, rz)
                .map(|RockStrataMaps { maps, size, pad }| {
                    maps.iter()
                        .map(|data| SavedRegionMap {
                            data: data.clone(),
                            size: *size as i32,
                            top_left_padding: *pad as i32,
                            bottom_right_padding: *pad as i32,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut ore_maps_raw = HashMap::new();
            let mut vertical_top = None;
            let mut vertical_bottom = None;
            for generator in &self.deposit_generators {
                let (ore, top, bottom) = generator.region_ore_data((rx, rz));
                ore_maps_raw.extend(ore);
                vertical_top = vertical_top.or(top);
                vertical_bottom = vertical_bottom.or(bottom);
            }
            let (ore, top, bottom) = self.generator_region_ore_data(rx, rz);
            ore_maps_raw.extend(ore);
            vertical_top = vertical_top.or(top);
            vertical_bottom = vertical_bottom.or(bottom);
            let mut patch_maps = HashMap::new();
            if let Some(patches) = self.patch_maps.get(&(rx, rz)) {
                for (code, patch) in patches {
                    patch_maps.insert(
                        code.clone(),
                        SavedRegionMap {
                            data: patch.data.clone(),
                            size: patch.size as i32,
                            top_left_padding: patch.pad as i32,
                            bottom_right_padding: 1,
                        },
                    );
                }
            }
            let structures = self
                .pending_region_structures
                .get(&(rx, rz))
                .map(|structures| structures.iter().map(saved_structure).collect())
                .unwrap_or_default();
            let data = SavedRegionGeneration {
                landform: Some(map(&maps.landform, 40, 4, 4)),
                forest: Some(map(&maps.forest, 17, 0, 1)),
                climate: Some(map(&maps.climate, 20, 2, 2)),
                geologic_province: Some(map(&maps.geo, 14, 3, 3)),
                bush: Some(map(&maps.shrub, 33, 0, 1)),
                biome: Some(map(&maps.biome, 17, 0, 1)),
                beach: Some(map(&maps.beach, 33, 0, 1)),
                upheaval: Some(map(&maps.upheaval, 22, 3, 3)),
                ocean: Some(map(&maps.ocean, 26, 5, 5)),
                rock_strata: strata,
                ore_maps: ore_maps_raw
                    .into_iter()
                    .map(|(code, data)| {
                        (
                            code,
                            SavedRegionMap {
                                data,
                                size: 33,
                                top_left_padding: 0,
                                bottom_right_padding: 1,
                            },
                        )
                    })
                    .collect(),
                ore_map_vertical_distort_top: vertical_top.map(|data| SavedRegionMap {
                    data,
                    size: 260,
                    top_left_padding: 2,
                    bottom_right_padding: 2,
                }),
                ore_map_vertical_distort_bottom: vertical_bottom.map(|data| SavedRegionMap {
                    data,
                    size: 260,
                    top_left_padding: 2,
                    bottom_right_padding: 2,
                }),
                generated_structures: structures,
                block_patch_maps: patch_maps,
                worldgen_version: Some(3),
                created_game_version: Some("1.22.7".to_string()),
            };
            rows.push(((rx, rz), crate::official::encode_region_generation(&data)));
        }
        rows
    }

    fn generator_region_ore_data(
        &self,
        rx: i32,
        rz: i32,
    ) -> (
        HashMap<String, Vec<i32>>,
        Option<Vec<i32>>,
        Option<Vec<i32>>,
    ) {
        self.generator.region_ore_data((rx, rz))
    }

    fn replay_saved_structures(
        &mut self,
        area_min_x: i32,
        area_min_z: i32,
        area_max_x: i32,
        area_max_z: i32,
        post_pass: bool,
    ) {
        if self.saved_regions.is_empty() {
            return;
        }
        let region_chunks = REGION_BLOCKS / CHUNK_SIZE;
        let min_rx = area_min_x.div_euclid(region_chunks);
        let max_rx = area_max_x.div_euclid(region_chunks);
        let min_rz = area_min_z.div_euclid(region_chunks);
        let max_rz = area_max_z.div_euclid(region_chunks);
        let x1 = area_min_x * CHUNK_SIZE;
        let z1 = area_min_z * CHUNK_SIZE;
        let x2 = (area_max_x + 1) * CHUNK_SIZE;
        let z2 = (area_max_z + 1) * CHUNK_SIZE;
        let mut placements = Vec::new();
        for rz in min_rz..=max_rz {
            for rx in min_rx..=max_rx {
                // Official regions already contain their final blocks and are
                // replayed exactly. Regions written by this server regenerate
                // missing chunks normally; replaying their saved structure
                // list too would duplicate every structure after a restart.
                if !self.authoritative_regions.contains(&(rx, rz)) {
                    continue;
                }
                let Some(saved) = self.saved_regions.get(&(rx, rz)) else {
                    continue;
                };
                for structure in &saved.generated_structures {
                    if structure.x2 <= x1
                        || structure.x1 >= x2
                        || structure.z2 <= z1
                        || structure.z1 >= z2
                    {
                        continue;
                    }
                    placements.push(vs_worldgen::structuregen::SavedStructurePlacement {
                        code: structure.code.clone(),
                        group: structure.group.clone(),
                        x1: structure.x1,
                        y1: structure.y1,
                        z1: structure.z1,
                        x2: structure.x2,
                        y2: structure.y2,
                        z2: structure.z2,
                        suppress_trees: structure.suppress_trees_and_shrubs,
                        suppress_rivulet: structure.suppress_rivulets,
                    });
                }
            }
        }
        for saved in placements {
            let mut placed =
                self.structures
                    .place_recorded(&mut self.column_world, &saved, post_pass);
            if !placed {
                let layers = self.structures.block_layers();
                placed = self.villages.place_recorded(
                    &mut self.column_world,
                    &saved,
                    post_pass,
                    layers,
                    &self.meta,
                );
            }
            if !placed {
                if std::env::var_os("VS_STRUC_DEBUG").is_some() {
                    eprintln!(
                        "replay skipped {} at {:?}",
                        saved.code,
                        (saved.x1, saved.y1, saved.z1)
                    );
                }
                continue;
            }
            let duplicate = self.generated_structures.iter().any(|other| {
                other.code == saved.code
                    && other.x1 == saved.x1
                    && other.y1 == saved.y1
                    && other.z1 == saved.z1
            });
            if !duplicate {
                self.generated_structures
                    .push(vs_worldgen::structuregen::GeneratedStructure {
                        code: saved.code,
                        group: saved.group,
                        x1: saved.x1,
                        y1: saved.y1,
                        z1: saved.z1,
                        x2: saved.x2,
                        y2: saved.y2,
                        z2: saved.z2,
                        suppress_trees: saved.suppress_trees,
                        suppress_rivulet: saved.suppress_rivulet,
                    });
            }
        }
    }

    fn generate_tile(
        &mut self,
        min_x: i32,
        min_z: i32,
        max_x: i32,
        max_z: i32,
        requested: &[ChunkKey],
        results: &mut HashMap<ChunkKey, Arc<[u8]>>,
    ) {
        let halo = self.halo;
        let area_min_x = min_x - halo;
        let area_max_x = max_x + halo;
        let area_min_z = min_z - halo;
        let area_max_z = max_z + halo;
        let started = std::time::Instant::now();
        tracing::debug!(
            "worldgen tile {min_x}..{max_x}/{min_z}..{max_z} requested {} column(s)",
            requested.len()
        );
        self.column_world.columns.clear();
        self.ensure_regions(area_min_x, area_min_z, area_max_x, area_max_z);
        tracing::debug!(
            "worldgen tile {min_x}..{max_x}/{min_z}..{max_z}: region maps ready in {:?}",
            started.elapsed()
        );
        self.ensure_dungeon_regions(area_min_x, area_min_z, area_max_x, area_max_z);
        tracing::debug!(
            "worldgen tile {min_x}..{max_x}/{min_z}..{max_z}: dungeons ready in {:?}",
            started.elapsed()
        );

        let new_columns = self.fill_base_columns(area_min_x, area_min_z, area_max_x, area_max_z);
        tracing::debug!(
            "worldgen tile {min_x}..{max_x}/{min_z}..{max_z}: base columns ready in {:?} ({} new of {} area)",
            started.elapsed(),
            new_columns.len(),
            (area_max_x - area_min_x + 1) * (area_max_z - area_min_z + 1)
        );
        // TerrainFeatures, in vanilla ExecuteOrder order.
        let mut phase = std::time::Instant::now();
        // Post-processing removes floating blocks based on a 41^3 search
        // area that crosses chunk borders. Its decisions depend on earlier
        // chunks' removals, so keep it serial for exact parity.
        {
            let column_world = &mut self.column_world;
            let generator = &self.generator;
            let cleaners = &mut self.cleaners;
            for &(x, z) in &new_columns {
                generator.apply_postprocess(column_world, &mut cleaners[0], x, z);
            }
        }
        tracing::debug!("worldgen pass postprocess: {:?}", phase.elapsed());
        phase = std::time::Instant::now();
        for &(x, z) in &new_columns {
            self.generator
                .apply_hot_springs(&mut self.column_world, x, z);
        }
        tracing::debug!("worldgen pass hotsprings: {:?}", phase.elapsed());
        phase = std::time::Instant::now();
        self.place_dungeons(&new_columns);
        tracing::debug!("worldgen pass dungeons: {:?}", phase.elapsed());
        phase = std::time::Instant::now();
        // Deposits are generated for the whole tile up front (the expensive
        // part is parallelised), but each column keeps its pre-deposit blocks
        // until its own TerrainFeatures turn. Structure checks in an earlier
        // column then match vanilla: a meta-block in a neighbouring column
        // does not see that neighbour's ore yet.
        for &(x, z) in &new_columns {
            self.column_world.hide_deposits(x, z);
        }
        self.apply_deposits_parallel(&new_columns);
        self.apply_pending_coatings(&new_columns);
        tracing::debug!("worldgen pass deposits: {:?}", phase.elapsed());
        phase = std::time::Instant::now();
        // Saved official regions already contain their final deposits when the
        // recorded structures were placed, so replay sees the published layer.
        for &(x, z) in &new_columns {
            if self.authoritative_regions.contains(&(
                x.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
                z.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
            )) {
                self.column_world.publish_deposits(x, z);
            }
        }
        self.replay_saved_structures(area_min_x, area_min_z, area_max_x, area_max_z, false);
        // Vanilla advances columns through TerrainFeatures in its indexed FIFO
        // scheduler; reproduce that order, then append any tile columns the
        // simulation did not need.
        let area_columns: HashSet<(i32, i32)> = new_columns.iter().copied().collect();
        let mut requested_columns: Vec<(i32, i32)> = requested
            .iter()
            .map(|key| (key.0, key.2))
            // Vanilla does not enqueue columns that are already fully loaded.
            .filter(|key| area_columns.contains(key))
            .collect();
        requested_columns.sort_unstable();
        requested_columns.dedup();
        let mut structure_order = vanilla_feature_order(
            &requested_columns,
            area_min_x,
            area_min_z,
            area_max_x,
            area_max_z,
        );
        structure_order.retain(|key| area_columns.contains(key));
        let scheduled: HashSet<(i32, i32)> = structure_order.iter().copied().collect();
        let mut unscheduled: Vec<(i32, i32)> = new_columns
            .iter()
            .copied()
            .filter(|key| !scheduled.contains(key))
            .collect();
        unscheduled.sort_unstable_by_key(|&(x, z)| (x, z));
        structure_order.extend(unscheduled);
        let is_authoritative = |world: &Self, x: i32, z: i32| {
            world.authoritative_regions.contains(&(
                x.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
                z.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
            ))
        };
        for &(x, z) in &structure_order {
            // Publishing happens even for authoritative regions so later
            // passes read the real deposit layer.
            self.column_world.publish_deposits(x, z);
            if is_authoritative(self, x, z) {
                continue;
            }
            let before = self.generated_structures.len();
            self.structures.generate_chunk(
                &mut self.column_world,
                x,
                z,
                false,
                &mut self.generated_structures,
            );
            self.villages.generate_chunk(
                &mut self.column_world,
                x,
                z,
                false,
                &mut self.village_rng,
                (self.spawn.0, self.spawn.2),
                self.structures.block_layers(),
                &self.meta,
                &mut self.generated_structures,
            );
            self.note_region_structures(x, z, before);
        }
        for &(x, z) in &new_columns {
            self.column_world.publish_deposits(x, z);
        }
        tracing::debug!(
            "worldgen pass structures-pre/villages-pre: {:?}",
            phase.elapsed()
        );
        phase = std::time::Instant::now();
        if self.parallel_ponds && new_columns.len() >= 2 {
            self.apply_ponds_parallel(&new_columns);
        } else {
            for &(x, z) in &new_columns {
                self.generator.apply_ponds(
                    &mut self.column_world,
                    &mut self.ponds,
                    &self.lakebed,
                    x,
                    z,
                );
            }
        }
        tracing::debug!("worldgen pass ponds: {:?}", phase.elapsed());
        phase = std::time::Instant::now();
        self.replay_saved_structures(area_min_x, area_min_z, area_max_x, area_max_z, true);
        for &(x, z) in &structure_order {
            if is_authoritative(self, x, z) {
                continue;
            }
            let before = self.generated_structures.len();
            self.structures.generate_chunk(
                &mut self.column_world,
                x,
                z,
                true,
                &mut self.generated_structures,
            );
            self.villages.generate_chunk(
                &mut self.column_world,
                x,
                z,
                true,
                &mut self.village_rng,
                (self.spawn.0, self.spawn.2),
                self.structures.block_layers(),
                &self.meta,
                &mut self.generated_structures,
            );
            self.note_region_structures(x, z, before);
        }
        self.flush_structure_side_effects();
        tracing::debug!(
            "worldgen pass structures-post/villages-post: {:?}",
            phase.elapsed()
        );
        phase = std::time::Instant::now();
        // Vanilla requests a dependency halo for terrain, structures and
        // ponds, but those dependency columns skip decoration. Only the
        // explicitly requested columns place story, vegetation and rivulets.
        let requested_set: HashSet<(i32, i32)> = requested_columns.iter().copied().collect();
        let mut decorated_columns: Vec<(i32, i32)> = structure_order
            .iter()
            .copied()
            .filter(|key| requested_set.contains(key) && area_columns.contains(key))
            .collect();
        if let Some(story) = &mut self.story {
            for &(x, z) in &decorated_columns {
                story.place_chunk(&mut self.column_world, x, z);
            }
        }
        tracing::debug!("worldgen pass story: {:?}", phase.elapsed());
        phase = std::time::Instant::now();
        if !self
            .flags
            .decoration
            .load(std::sync::atomic::Ordering::Relaxed)
            || !self
                .flags
                .vegetation
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            decorated_columns.clear();
        }
        if self.parallel_vegetation && decorated_columns.len() >= 2 {
            self.apply_vegetation_parallel(&decorated_columns);
        } else {
            for &(x, z) in &decorated_columns {
                self.generator
                    .apply_vegetation(&mut self.column_world, x, z);
            }
        }
        tracing::debug!("worldgen pass vegetation: {:?}", phase.elapsed());
        phase = std::time::Instant::now();
        if self.parallel_rivulets && decorated_columns.len() >= 2 {
            self.apply_rivulets_parallel(&decorated_columns);
        } else {
            for &(x, z) in &decorated_columns {
                self.generator
                    .apply_rivulets(&mut self.column_world, &mut self.rivulets, x, z);
            }
        }
        tracing::debug!("worldgen pass rivulets: {:?}", phase.elapsed());

        // Snow is a NeighbourSunLightFlood pass and only changes the chunk
        // being generated. `snowAccum=false` disables the worldgen layer.
        if self.snow_accum {
            for key in requested.iter().copied() {
                if let Some(column) = self.column_world.column_mut(key.0, key.2) {
                    if let Some(region) = self.region_maps.get(&(
                        key.0.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
                        key.2.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
                    )) {
                        let climate = Map2D::new(&region.climate, 20, 2, 16);
                        let mut rnd = DotNetRandom::new(self.config.seed as i32);
                        apply_snow_layer(
                            column,
                            climate,
                            key.0,
                            key.2,
                            &mut rnd,
                            self.registry,
                            self.snow_block_id,
                            self.snow_max_temp,
                            self.snow_transition,
                        );
                    }
                }
            }
        }

        tracing::debug!(
            "worldgen tile {min_x}..{max_x}/{min_z}..{max_z}: passes ready in {:?}",
            started.elapsed()
        );
        if let Some(dir) = &self.dump_dir {
            for key in requested.iter().copied().filter(|key| key.1 == 0) {
                if let Some(column) = self.column_world.column(key.0, key.2) {
                    let _ = std::fs::create_dir_all(dir);
                    let path = dir.join(format!("final_{}_{}.tsv", key.0, key.2));
                    let mut out = String::new();
                    for y in 0..column.map_size_y {
                        for z in 0..32 {
                            for x in 0..32 {
                                let solid = column.get_block(x, y, z);
                                let fluid = column.get_fluid(x, y, z);
                                if solid != 0 || fluid != 0 {
                                    out.push_str(&format!("{x} {y} {z} {solid} {fluid}\n"));
                                }
                            }
                        }
                    }
                    let _ = std::fs::write(path, out);
                }
            }
        }
        let mut installed = HashSet::new();
        for key in requested.iter().copied() {
            if installed.insert((key.0, key.2)) {
                if let Some(column) = self.column_world.column(key.0, key.2) {
                    let skip = self.skip_every_chunk_row > 0
                        && key.0.rem_euclid(
                            self.skip_every_chunk_row + self.skip_every_chunk_row_width,
                        ) < self.skip_every_chunk_row_width;
                    if skip {
                        // Vanilla leaves skipped rows as empty, sunlight-only
                        // chunks; do not expose the generated terrain through
                        // collision, snow or random ticks.
                        self.world.set_generated_column(
                            key.0,
                            key.2,
                            crate::world::GeneratedChunkData::default(),
                        );
                    } else {
                        self.world.set_generated_column(
                            key.0,
                            key.2,
                            generated_chunk_data(column, key.0, key.2),
                        );
                    }
                }
            }
        }
        let requested_columns: Vec<(i32, i32)> = requested
            .iter()
            .map(|key| (key.0, key.2))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let light_started = std::time::Instant::now();
        let light = self.compute_sunlight(&requested_columns);
        tracing::debug!(
            "worldgen tile light ready in {:?} ({} columns)",
            light_started.elapsed(),
            light.len()
        );
        let encode_started = std::time::Instant::now();
        let mut save_rows = Vec::new();
        let mut by_column: HashMap<(i32, i32), Vec<ChunkKey>> = HashMap::new();
        for key in requested.iter().copied() {
            by_column.entry((key.0, key.2)).or_default().push(key);
        }
        // Take the requested columns out of the shared world for the parallel
        // encode step. This also avoids cloning each two-megabyte column and
        // keeps the finalized columns for the cache.
        let mut jobs: Vec<(
            (i32, i32),
            Vec<ChunkKey>,
            vs_worldgen::generator::GeneratedColumn,
        )> = Vec::with_capacity(by_column.len());
        for ((chunk_x, chunk_z), keys) in by_column {
            if let Some(column) = self.column_world.columns.remove(&(chunk_x, chunk_z)) {
                jobs.push(((chunk_x, chunk_z), keys, column));
            }
        }
        let thread_count = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(4)
            .clamp(1, 32)
            .min(jobs.len().max(1));
        let mut queues: Vec<Vec<_>> = (0..thread_count).map(|_| Vec::new()).collect();
        for (index, job) in jobs.into_iter().enumerate() {
            queues[index % thread_count].push(job);
        }
        let assets = &self.assets;
        let light_ref = &light;
        let skip_every = self.skip_every_chunk_row;
        let skip_width = self.skip_every_chunk_row_width;
        let seed = self.config.seed as i64;
        let encoded = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(thread_count);
            for queue in queues {
                handles.push(scope.spawn(move || {
                    let mut unknown = HashSet::new();
                    let mut meta = HashSet::new();
                    let mut seen = vec![0u32; assets.max_block_id().max(0) as usize + 1];
                    let mut stamp = 0u32;
                    let mut output = Vec::with_capacity(queue.len());
                    for ((chunk_x, chunk_z), keys, column) in queue {
                        for id in column.column.decor.values() {
                            report_block_id(assets, *id, &mut unknown, &mut meta);
                        }
                        let column_light = light_ref.get(&(chunk_x, chunk_z)).map(Vec::as_slice);
                        let mut wires = Vec::with_capacity(keys.len());
                        for key in keys {
                            stamp = stamp.wrapping_add(1).max(1);
                            let (wire, save_entities) = Self::encode_chunk(
                                assets,
                                key,
                                &column.column,
                                column_light,
                                skip_every,
                                skip_width,
                                &mut unknown,
                                &mut meta,
                                &mut seen,
                                stamp,
                                seed,
                            );
                            wires.push((key, wire, save_entities));
                        }
                        output.push(((chunk_x, chunk_z), column, wires));
                    }
                    (output, unknown, meta)
                }));
            }
            let mut output = Vec::new();
            let mut unknown = HashSet::new();
            let mut meta = HashSet::new();
            for handle in handles {
                let (part, part_unknown, part_meta) =
                    handle.join().expect("worldgen chunk encoder");
                output.extend(part);
                unknown.extend(part_unknown);
                meta.extend(part_meta);
            }
            (output, unknown, meta)
        });
        let (encoded_columns, unknown_blocks, meta_blocks) = encoded;
        self.reported_unknown_blocks.extend(unknown_blocks);
        self.reported_meta_blocks.extend(meta_blocks);
        for ((chunk_x, chunk_z), column, wires) in encoded_columns {
            self.final_cache.insert((chunk_x, chunk_z), column);
            for (key, wire, save_entities) in wires {
                if let Some(official) = &self.official {
                    if self.vanilla_save.is_some() {
                        if let Some(data) =
                            official.generated_chunk_save_bytes(key, &wire, &save_entities)
                        {
                            save_rows.push((key, data));
                        }
                    }
                }
                let field: Arc<[u8]> = Arc::from(packets::chunk_field(&wire));
                self.cache_encoded(key, Arc::clone(&field));
                results.insert(key, field);
            }
        }
        tracing::debug!(
            "worldgen tile encode+install ready in {:?} ({} save rows)",
            encode_started.elapsed(),
            save_rows.len()
        );
        let persist_started = std::time::Instant::now();
        if let Some(save) = &self.vanilla_save {
            if let Err(err) = save.write_generated_chunks(&save_rows) {
                tracing::warn!("worldgen could not persist generated chunks: {err:#}");
            }
            let region_rows = self.save_region_rows(&new_columns);
            match save.write_generated_map_regions(&region_rows) {
                Ok(_) => {
                    if let Some(official) = &self.official {
                        for ((region_x, region_z), _) in &region_rows {
                            official.invalidate_map_region(*region_x, *region_z);
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!("worldgen could not persist map regions: {err:#}");
                }
            }
        }
        self.persist_region_structures();
        tracing::debug!(
            "worldgen tile persist ready in {:?}",
            persist_started.elapsed()
        );
        for z in area_min_z..=area_max_z {
            for x in area_min_x..=area_max_x {
                if let Some(column) = self.column_world.columns.remove(&(x, z)) {
                    // The finalized column supersedes the base copy; keeping
                    // both would double the column cache footprint.
                    self.base_cache.remove(&(x, z));
                    self.final_cache.insert((x, z), column);
                }
            }
        }
        self.evict_final_cache(min_x, min_z, max_x, max_z);
        let margin = 16 * CHUNK_SIZE;
        self.generated_structures.retain(|structure| {
            !(structure.x2 <= area_min_x * CHUNK_SIZE - margin
                || structure.x1 >= (area_max_x + 1) * CHUNK_SIZE + margin
                || structure.z2 <= area_min_z * CHUNK_SIZE - margin
                || structure.z1 >= (area_max_z + 1) * CHUNK_SIZE + margin)
        });
        let elapsed = started.elapsed();
        if elapsed.as_secs_f32() >= 2.0 {
            tracing::info!("worldgen tile {min_x}..{max_x}/{min_z}..{max_z} ready in {elapsed:?}");
        }
        self.column_world.columns.clear();
    }

    // ------------------------------------------------------------------
    // Map regions and patch maps
    // ------------------------------------------------------------------

    /// Vanilla `WgenCommands.OnCmdRegion`, `OnCmdRegions*` and `OnCmdStitch`.
    fn debug_map(&mut self, command: DebugMapCommand) -> Result<Vec<String>, String> {
        use crate::debugmap::{self, DrawMode};
        let io = |error: std::io::Error| format!("Could not write map: {error}");
        let region_chunks = REGION_BLOCKS / CHUNK_SIZE;
        match command {
            DebugMapCommand::Region {
                region_x,
                region_z,
                sub,
                lerp,
                ore,
            } => {
                let (cx, cz) = (region_x * region_chunks, region_z * region_chunks);
                self.ensure_regions(cx, cz, cx, cz);
                let maps = self
                    .region_maps
                    .get(&(region_x, region_z))
                    .cloned()
                    .ok_or_else(|| "Region maps are not available.".to_string())?;
                let mut messages = Vec::new();
                let mut draw_region = |mode: DrawMode,
                                       data: &[i32],
                                       top_left: usize,
                                       bottom_right: usize,
                                       prefix: &str,
                                       scale: usize|
                 -> Result<(), String> {
                    let size = (data.len() as f64).sqrt() as usize;
                    let inner = size.saturating_sub(top_left + bottom_right);
                    if lerp {
                        let lerped = debugmap::bilerp_color_map(data, size, top_left, inner, scale);
                        let out = inner * scale;
                        debugmap::draw(
                            mode,
                            &lerped,
                            out,
                            out,
                            &format!("{prefix}-{region_x}-{region_z}-l"),
                        )
                        .map_err(io)?;
                        messages.push(format!("Lerped {prefix} map generated."));
                    } else {
                        debugmap::draw(
                            mode,
                            data,
                            size,
                            size,
                            &format!("{prefix}-{region_x}-{region_z}"),
                        )
                        .map_err(io)?;
                        messages.push(format!("Original {prefix} map generated."));
                    }
                    Ok(())
                };
                match sub.as_str() {
                    "climate" => draw_region(DrawMode::Rgb, &maps.climate, 2, 2, "climate", 32)?,
                    "ore" => {
                        let code = ore.unwrap_or_else(|| "limonite".to_string());
                        let Some(map) = self.generator.debug_ore_map(&code, (region_x, region_z))
                        else {
                            return Err(format!(
                                "Mapregion does not contain an ore map for ore {code}"
                            ));
                        };
                        draw_region(DrawMode::Rgb, &map, 0, 1, &format!("ore-{code}"), 16)?;
                    }
                    "forest" => draw_region(
                        DrawMode::FirstByteGrayscale,
                        &maps.forest,
                        0,
                        1,
                        "forest",
                        32,
                    )?,
                    "upheavel" => draw_region(
                        DrawMode::FirstByteGrayscale,
                        &maps.upheaval,
                        3,
                        3,
                        "upheavel",
                        64,
                    )?,
                    "ocean" => {
                        draw_region(DrawMode::FirstByteGrayscale, &maps.ocean, 5, 5, "ocean", 32)?
                    }
                    // Vanilla 1.22.7 has no creature type with a spawn map
                    // code, so `AnimalSpawnMaps` is always empty.
                    "animal" => {}
                    "oretopdistort" => {
                        // `GenDeposits.OnMapRegionGen` sets
                        // `depositVerticalDistortScale = 2` before this runs.
                        let map = self.generator.debug_vertical_top((region_x, region_z));
                        draw_region(DrawMode::FirstByteGrayscale, &map, 2, 2, "oretopdistort", 2)?;
                    }
                    "patches" => {
                        self.ensure_patch_maps(region_x, region_z);
                        let mut patches: Vec<(String, PatchMap)> = self
                            .patch_maps
                            .get(&(region_x, region_z))
                            .map(|maps| {
                                maps.iter()
                                    .map(|(code, map)| (code.clone(), map.clone()))
                                    .collect()
                            })
                            .unwrap_or_default();
                        patches.sort_by(|a, b| a.0.cmp(&b.0));
                        for (code, map) in patches {
                            let bottom_right = map.pad.max(1);
                            draw_region(
                                DrawMode::FirstByteGrayscale,
                                &map.data,
                                map.pad,
                                bottom_right,
                                &code,
                                32,
                            )?;
                        }
                        messages.push("Patch maps generated".to_string());
                    }
                    "rockstrata" => {
                        let strata = self.generator.debug_strata_maps(region_x, region_z);
                        for (index, map) in strata.maps.iter().enumerate() {
                            draw_region(
                                DrawMode::FirstByteGrayscale,
                                map,
                                strata.pad,
                                strata.pad,
                                &format!("rockstrata{index}"),
                                16,
                            )?;
                        }
                    }
                    "gprov" => draw_region(DrawMode::ProvinceRgb, &maps.geo, 3, 3, "province", 64)?,
                    "gprovi" | "landformi" => {
                        let province = sub == "gprovi";
                        let (data, pad, scale, blur, colors) = if province {
                            (&maps.geo, 3usize, 64usize, 2, debugmap::province_colors())
                        } else {
                            (
                                &maps.landform,
                                4usize,
                                16usize,
                                1,
                                debugmap::landform_colors(),
                            )
                        };
                        let size = (data.len() as f64).sqrt() as usize;
                        let inner = size - 2 * pad;
                        let out_size = (inner + pad - 1) * scale;
                        let map = vs_worldgen::weighted_map::LerpedWeightedIndex2DMap::new(
                            data, size, blur, pad as i32, pad as i32,
                        );
                        let mut out = vec![0i32; out_size * out_size];
                        for x in 0..out_size {
                            for z in 0..out_size {
                                let entries =
                                    map.lerped_at(x as f32 / scale as f32, z as f32 / scale as f32);
                                let indexed: Vec<i32> = entries
                                    .iter()
                                    .map(|entry| colors.get(entry.index).copied().unwrap_or(0))
                                    .collect();
                                let weights: Vec<f32> =
                                    entries.iter().map(|entry| entry.weight).collect();
                                out[z * out_size + x] = debugmap::color_average(&indexed, &weights);
                            }
                        }
                        if province {
                            debugmap::draw(
                                DrawMode::ProvinceRgb,
                                &out,
                                out_size,
                                out_size,
                                &format!("geoprovince-lerped-{region_x}-{region_z}"),
                            )
                            .map_err(io)?;
                            messages.push("done".to_string());
                        } else {
                            debugmap::draw(
                                DrawMode::LandformRgb,
                                &out,
                                out_size,
                                out_size,
                                &format!("landform-lerped-{region_x}-{region_z}"),
                            )
                            .map_err(io)?;
                            messages.push("Landform map done".to_string());
                        }
                    }
                    "landform" => {
                        draw_region(DrawMode::LandformRgb, &maps.landform, 4, 4, "landform", 16)?
                    }
                    other => return Err(format!("Unknown region map '{other}'.")),
                }
                Ok(messages)
            }
            DebugMapCommand::Regions {
                region_x,
                region_z,
                kind,
                radius,
                ore,
            } => {
                let radius = radius.max(0);
                let code = ore.unwrap_or_else(|| "limonite".to_string());
                let inner = match kind.as_str() {
                    "ore" => 32usize,
                    _ => 16usize,
                };
                if kind == "ore"
                    && self
                        .generator
                        .debug_ore_map(&code, (region_x, region_z))
                        .is_none()
                {
                    return Ok(vec![format!(
                        "Mapregion does not contain an ore map for ore {code}"
                    )]);
                }
                let len = (2 * radius as usize + 1) * inner;
                let mut out = vec![0i32; len * len];
                for dx in -radius..=radius {
                    for dz in -radius..=radius {
                        let (rx, rz) = (region_x + dx, region_z + dz);
                        let (data, pad) = match kind.as_str() {
                            "ore" => match self.generator.debug_ore_map(&code, (rx, rz)) {
                                Some(map) => (map, 0usize),
                                None => {
                                    return Ok(vec![format!(
                                        "Mapregion does not contain an ore map for ore {code}"
                                    )])
                                }
                            },
                            other => {
                                let (cx, cz) = (rx * region_chunks, rz * region_chunks);
                                self.ensure_regions(cx, cz, cx, cz);
                                let Some(maps) = self.region_maps.get(&(rx, rz)) else {
                                    continue;
                                };
                                if other == "climate" {
                                    (maps.climate.clone(), 2)
                                } else {
                                    (maps.upheaval.clone(), 3)
                                }
                            }
                        };
                        let size = (data.len() as f64).sqrt() as usize;
                        let base_x = (dx + radius) as usize * inner;
                        let base_z = (dz + radius) as usize * inner;
                        for px in 0..inner {
                            for pz in 0..inner {
                                out[(pz + base_z) * len + px + base_x] =
                                    data.get((pz + pad) * size + px + pad).copied().unwrap_or(0);
                            }
                        }
                    }
                }
                let (name, message) = match kind.as_str() {
                    "ore" => (
                        format!("ore-{code}around-{region_x}-{region_z}"),
                        format!("{code} ore map generated."),
                    ),
                    "climate" => (
                        format!("climates-{region_x}-{region_z}-{radius}"),
                        "climate map generated.".to_string(),
                    ),
                    _ => (
                        format!("upheavels-{region_x}-{region_z}-{radius}"),
                        "upheavel map generated.".to_string(),
                    ),
                };
                debugmap::draw(DrawMode::Rgb, &out, len, len, &name).map_err(io)?;
                Ok(vec![message])
            }
            DebugMapCommand::Genmap {
                region_x,
                region_z,
                kind,
                fac,
                size,
            } => self.genmap(region_x, region_z, &kind, fac, size),
            DebugMapCommand::Testmap {
                kind,
                chunk,
                size,
                ore,
            } => self.testmap(&kind, chunk, size, ore),
            DebugMapCommand::Stitch { region_x, region_z } => {
                let size = 16usize;
                let pad = 2usize;
                let stitch = size * 3;
                let mut out = vec![0i32; stitch * stitch];
                for dx in -1..=1 {
                    for dz in -1..=1 {
                        let map = vs_worldgen::climate::generate_climate_map(
                            &self.config.climate,
                            region_x + dx,
                            region_z + dz,
                        );
                        let map_size = size + 2 * pad;
                        for px in 0..size {
                            for py in 0..size {
                                let y = (dz + 1) as usize * size + py;
                                let x = (dx + 1) as usize * size + px;
                                out[y * stitch + x] = map[(py + pad) * map_size + px + pad];
                            }
                        }
                    }
                }
                debugmap::draw(DrawMode::Rgb, &out, stitch, stitch, "climated-3x3-stitch")
                    .map_err(io)?;
                Ok(Vec::new())
            }
        }
    }

    /// The debug draws `GenMaps.initWorldGen` makes while `NoiseBase.Debug` is
    /// set: every `/wgen genmap` except `ore` re-runs it.
    fn init_world_gen_draws(&self) -> Result<(), String> {
        use crate::debugmap::{draw, DrawMode};
        use vs_worldgen::climate::{debug_climate_layers, ClimateNoise, NoiseClimateRealistic};
        let io = |error: std::io::Error| format!("Could not write map: {error}");
        let config = &self.config;
        let (raw, wobbled) = debug_climate_layers(
            ClimateNoise::Realistic(NoiseClimateRealistic::new(&config.climate)),
            config.seed + 1,
            0,
            0,
            512,
            512,
        );
        draw(DrawMode::Rgb, &raw, 512, 512, "Climate 1 - Noise").map_err(io)?;
        draw(
            DrawMode::Rgb,
            &wobbled,
            512,
            512,
            "Climate 2 - Perlin Wobble",
        )
        .map_err(io)?;
        let provinces = vs_worldgen::geology::GeoProvinceMapGenerator::new(config.seed)
            .gen_layer(0, 0, 512, 512);
        draw(
            DrawMode::ProvinceRgb,
            &provinces,
            512,
            512,
            "Geologic Province 1 - WobbleProvinces",
        )
        .map_err(io)?;
        let landforms = vs_worldgen::landforms::LandformMapGenerator::new(
            config.seed,
            config.map_size_y,
            config.landform_scale,
            &config.climate,
        )
        .gen_layer(0, 0, 512, 512);
        draw(
            DrawMode::LandformRgb,
            &landforms,
            512,
            512,
            "Landforms 1 - Wobble Landforms",
        )
        .map_err(io)?;
        Ok(())
    }

    /// Vanilla `WgenCommands.OnCmdGenmap*`: draw a 512x512 layer centred
    /// on the caller's region.
    fn genmap(
        &mut self,
        region_x: i32,
        region_z: i32,
        kind: &str,
        fac: Option<f32>,
        size: i32,
    ) -> Result<Vec<String>, String> {
        use crate::debugmap::{draw, DrawMode};
        use vs_worldgen::climate::{debug_climate_layers, ClimateNoise, NoiseClimateRealistic};
        let io = |error: std::io::Error| format!("Could not write map: {error}");
        if kind == "ore" {
            // `OnCmdGenmapOre` only toggles `NoiseBase.Debug`.
            self.noise_debug = false;
            return Ok(Vec::new());
        }
        self.init_world_gen_draws()?;
        let config = self.config.clone();
        let start = |noise_size: i32| (region_x * noise_size - 256, region_z * noise_size - 256);
        let message = match kind {
            "climate" => {
                let (x, z) = start(512 / 32);
                let mut climate = config.climate.clone();
                if let Some(fac) = fac {
                    climate.geologic_activity = fac;
                }
                let (_, map) = debug_climate_layers(
                    ClimateNoise::Realistic(NoiseClimateRealistic::new(&climate)),
                    config.seed + 1,
                    x,
                    z,
                    512,
                    512,
                );
                match fac {
                    Some(fac) => {
                        draw(
                            DrawMode::FirstByteGrayscale,
                            &map,
                            512,
                            512,
                            &format!("climatemap-{fac}"),
                        )
                        .map_err(io)?;
                        "Geo activity map generated"
                    }
                    None => {
                        draw(DrawMode::Rgb, &map, 512, 512, "climatemap").map_err(io)?;
                        "Climate map generated"
                    }
                }
            }
            // The freshly built `MapLayerWobbledForest` has no input map, so
            // vanilla's `GenLayer` throws a NullReferenceException here.
            "forest" => {
                // The throw skips `NoiseBase.Debug = false`.
                self.noise_debug = true;
                return Err(command_exception(
                    "Object reference not set to an instance of an object.",
                ));
            }
            "upheavel" => {
                let (x, z) = start(512 / 64);
                let map = vs_worldgen::upheaval::UpheavalMapGenerator::new(
                    config.seed,
                    config.upheavel_commonness,
                    64,
                )
                .gen_layer(x, z, size, size);
                draw(
                    DrawMode::FirstByteGrayscale,
                    &map,
                    size as usize,
                    size as usize,
                    "upheavelmap",
                )
                .map_err(io)?;
                "Upheavel map generated"
            }
            "mushroom" => {
                let (x, z) = start(512 / 32);
                let map = vs_worldgen::patches::MapLayerWobbled::new(
                    config.seed + 112_897,
                    2,
                    0.9,
                    32.0,
                    4000.0,
                    -3000,
                )
                .gen_layer(x, z, 512, 512);
                draw(DrawMode::FirstByteGrayscale, &map, 512, 512, "mushroom").map_err(io)?;
                "Mushroom maps generated"
            }
            "gprov" => {
                let (x, z) = start(512 / 64);
                let map = vs_worldgen::geology::GeoProvinceMapGenerator::new(config.seed)
                    .gen_layer(x, z, 512, 512);
                draw(DrawMode::ProvinceRgb, &map, 512, 512, "gprovmap").map_err(io)?;
                "Province map generated"
            }
            "landform" => {
                let (x, z) = start(512 / 16);
                let map = vs_worldgen::landforms::LandformMapGenerator::new(
                    config.seed,
                    config.map_size_y,
                    config.landform_scale,
                    &config.climate,
                )
                .gen_layer(x, z, 512, 512);
                draw(DrawMode::LandformRgb, &map, 512, 512, "landformmap").map_err(io)?;
                "Landforms map generated"
            }
            "ocean" => {
                let (x, z) = start(512 / 32);
                let map = vs_worldgen::ocean::OceanMapGenerator::new(
                    config.seed,
                    config.map_size_x,
                    config.map_size_z,
                    config.landcover,
                    config.oceanscale,
                )
                .gen_layer(x, z, 512, 512);
                draw(DrawMode::FirstByteGrayscale, &map, 512, 512, "oceanmap").map_err(io)?;
                "Ocean map generated"
            }
            other => return Err(format!("Unknown genmap '{other}'.")),
        };
        self.noise_debug = false;
        Ok(vec![message.to_string()])
    }

    /// Vanilla `WgenCommands.OnCmdClimate` .. `OnCmdRockstrata`: debug maps
    /// at the origin from the fixed `_seed`.
    fn testmap(
        &mut self,
        kind: &str,
        chunk: Option<(i32, i32)>,
        size: i32,
        ore: (f32, f32, f32),
    ) -> Result<Vec<String>, String> {
        use crate::debugmap::{draw, DrawMode};
        use vs_worldgen::climate::{
            debug_climate_layers, ClimateConfig, ClimateNoise, NoiseClimatePatchy,
            NoiseClimateRealistic,
        };
        let io = |error: std::io::Error| format!("Could not write map: {error}");
        let seed = TESTMAP_SEED;
        let config = self.config.clone();
        let draw_climate = |raw: &[i32], wobbled: &[i32]| -> Result<(), String> {
            draw(DrawMode::Rgb, raw, 512, 512, "Climate 1 - Noise").map_err(io)?;
            draw(
                DrawMode::Rgb,
                wobbled,
                512,
                512,
                "Climate 2 - Perlin Wobble",
            )
            .map_err(io)?;
            Ok(())
        };
        // `new NoiseClimateRealistic(_seed, ..., 6, 14)`: default multipliers
        // and `geologicActivityInv = 10`.
        let realistic = || {
            ClimateNoise::Realistic(NoiseClimateRealistic::new(&ClimateConfig {
                seed,
                map_size_z: config.map_size_z,
                polar_equator_distance: config.climate.polar_equator_distance,
                starting_min_temp: 6,
                starting_max_temp: 14,
                global_temperature: 1.0,
                global_precipitation: 1.0,
                geologic_activity: 0.1,
                patchy: false,
            }))
        };
        let message = match kind {
            "climate" => {
                let (raw, wobbled) = debug_climate_layers(
                    ClimateNoise::Patchy(NoiseClimatePatchy::new(seed)),
                    seed,
                    0,
                    0,
                    512,
                    512,
                );
                draw_climate(&raw, &wobbled)?;
                self.noise_debug = false;
                "Patchy climate map generated"
            }
            "geoact" | "climater" => {
                let (raw, wobbled) = debug_climate_layers(realistic(), seed, 0, 0, 512, 512);
                draw_climate(&raw, &wobbled)?;
                let (_, map) = debug_climate_layers(realistic(), seed, 0, 0, 128, 2048);
                if kind == "geoact" {
                    // `OnCmdGeoact` leaves `NoiseBase.Debug` set.
                    self.noise_debug = true;
                    if !(1..=2048).contains(&size) {
                        return Err(command_exception(if size > 2048 {
                            "Index was outside the bounds of the array."
                        } else {
                            "Value does not fall within the expected range."
                        }));
                    }
                    draw(
                        DrawMode::FirstByteGrayscale,
                        &map,
                        128,
                        size as usize,
                        "geoactivity",
                    )
                    .map_err(io)?;
                    "Geologic activity map generated"
                } else {
                    draw(DrawMode::Rgb, &map, 128, 2048, "realisticlimate").map_err(io)?;
                    self.noise_debug = false;
                    "Realistic climate map generated"
                }
            }
            "forest" => {
                let (raw, climate) = debug_climate_layers(
                    ClimateNoise::Patchy(NoiseClimatePatchy::new(seed)),
                    seed,
                    0,
                    0,
                    512,
                    512,
                );
                if self.noise_debug {
                    draw_climate(&raw, &climate)?;
                }
                // GetForestMapGen(_seed + 1) adds one more.
                let map = vs_worldgen::forest::ForestMapGenerator::new(seed + 2, 32)
                    .gen_layer(0, 0, 512, 512, &climate, 512, 0, 512, 512);
                draw(
                    DrawMode::FirstByteGrayscale,
                    &map,
                    512,
                    512,
                    "Forest 1 - Forest",
                )
                .map_err(io)?;
                self.noise_debug = false;
                "Forest map generated"
            }
            "upheavel" => {
                let map = vs_worldgen::upheaval::UpheavalMapGenerator::new(
                    seed,
                    config.upheavel_commonness,
                    64,
                )
                .gen_layer(0, 0, size, size);
                draw(
                    DrawMode::FirstByteGrayscale,
                    &map,
                    size as usize,
                    size as usize,
                    "Geoupheavel 1",
                )
                .map_err(io)?;
                self.noise_debug = false;
                "Geo upheavel map generated"
            }
            "ocean" => {
                let (x, z) = chunk.unwrap_or((0, 0));
                let map = vs_worldgen::ocean::OceanMapGenerator::new(
                    seed,
                    config.map_size_x,
                    config.map_size_z,
                    config.landcover,
                    config.oceanscale,
                )
                .gen_layer(x, z, size, size);
                draw(
                    DrawMode::FirstByteGrayscale,
                    &map,
                    size as usize,
                    size as usize,
                    &format!("Ocean 1-{x}-{z}"),
                )
                .map_err(io)?;
                self.noise_debug = false;
                "Ocean map generated"
            }
            "ore" => {
                let (raw, wobbled) =
                    vs_worldgen::oremap::debug_ore_layers(seed, ore.0, ore.1, ore.2);
                draw(DrawMode::Rgb, &raw, 512, 512, "Ore 1 - Noise").map_err(io)?;
                draw(DrawMode::Rgb, &wobbled, 512, 512, "Ore 1 - Perlin Wobble").map_err(io)?;
                self.noise_debug = false;
                "ore map generated"
            }
            "oretopdistort" => {
                // `GenDeposits.OnMapRegionGen` has already lowered
                // `depositVerticalDistortScale` to 2 on a running server.
                let map = vs_worldgen::oremap::vertical_distort_layer(seed, 2, 0, 0, 512, 512);
                draw(DrawMode::Rgb, &map, 512, 512, "Vertical Distort").map_err(io)?;
                self.noise_debug = false;
                "Ore top distort map generated"
            }
            "wind" => {
                let map = vs_worldgen::debugmaps::debug_wind_layer(seed + 1, 0, 0, 512, 512);
                draw(DrawMode::Rgb, &map, 512, 512, "Wind 1 - Wind").map_err(io)?;
                self.noise_debug = false;
                "Wind map generated"
            }
            "gprov" => {
                // `GeoProvinceMapGenerator::new` adds the 3 GenMaps passes.
                let map = vs_worldgen::geology::GeoProvinceMapGenerator::new(seed - 3)
                    .gen_layer(0, 0, 512, 512);
                draw(
                    DrawMode::ProvinceRgb,
                    &map,
                    512,
                    512,
                    "Geologic Province 1 - WobbleProvinces",
                )
                .map_err(io)?;
                self.noise_debug = false;
                "Province map generated"
            }
            "landform" => {
                // GetLandformMapGen(_seed + 1) adds 12.
                let map = vs_worldgen::landforms::LandformMapGenerator::with_climate(
                    seed + 13,
                    config.map_size_y,
                    config.landform_scale,
                    ClimateNoise::Patchy(NoiseClimatePatchy::new(seed)),
                )
                .gen_layer(0, 0, 512, 512);
                draw(
                    DrawMode::LandformRgb,
                    &map,
                    512,
                    512,
                    "Landforms 1 - Wobble Landforms",
                )
                .map_err(io)?;
                self.noise_debug = false;
                "Landforms map generated"
            }
            "rockstrata" => {
                let layers = self.generator.debug_strata_layers(0, 0, 512);
                let strata = vs_worldgen::data::rock_strata();
                for (layer, variant) in layers.iter().zip(&strata.variants) {
                    draw(
                        DrawMode::FirstByteGrayscale,
                        layer,
                        512,
                        512,
                        &format!("Rockstrata-{}", short_code(&variant.blockcode)),
                    )
                    .map_err(io)?;
                }
                self.noise_debug = false;
                "Rockstrata maps generated"
            }
            other => return Err(format!("Unknown testmap '{other}'.")),
        };
        Ok(vec![message.to_string()])
    }

    /// Vanilla `WgenCommands.OnCmdTestVillage`: pick a random village type up
    /// to 50 times and run `GenStructures.GenVillage` at the chunk. The
    /// worker's `ColumnWorld` temporarily holds live-world copies of the
    /// surrounding columns; the changed cells become the returned edits.
    fn test_village(&mut self, chunk_x: i32, chunk_z: i32) -> Result<StructurePaste, String> {
        // Candidate centres stay within 24 blocks of the chunk centre and
        // village schematics are smaller than a chunk, so three chunks of
        // margin cover every write.
        const WINDOW: i32 = 3;
        let count = self.villages.village_count();
        if count == 0 {
            return Err("Unable to generate, likely not flat enough here.".to_string());
        }
        self.ensure_regions(
            chunk_x - WINDOW,
            chunk_z - WINDOW,
            chunk_x + WINDOW,
            chunk_z + WINDOW,
        );
        let map_size_y = self.column_world.map_size_y;
        let mut keys = Vec::new();
        for cz in chunk_z - WINDOW..=chunk_z + WINDOW {
            for cx in chunk_x - WINDOW..=chunk_x + WINDOW {
                keys.push((cx, cz));
            }
        }
        let mut originals = Vec::with_capacity(keys.len());
        let mut snapshots = HashMap::with_capacity(keys.len());
        for key in &keys {
            let top_rock = self
                .final_cache
                .get(key)
                .or_else(|| self.base_cache.get(key))
                .map(|column| column.column.top_rock.clone());
            let column = live_column(&self.world, *key, map_size_y, top_rock);
            snapshots.insert(*key, (column.solid.clone(), column.fluid.clone()));
            let previous = self.column_world.columns.insert(
                *key,
                vs_worldgen::generator::GeneratedColumn {
                    column,
                    y_max: map_size_y - 1,
                    hot_springs: Vec::new(),
                    grass_rnd: LcgRandom::new(self.column_world.world_seed),
                },
            );
            originals.push((*key, previous));
        }
        let mut result = Err("Unable to generate, likely not flat enough here.".to_string());
        let before = self.generated_structures.len();
        for attempt in 0..50 {
            let index = ((crate::world::world_random() * count as f64) as usize).min(count - 1);
            if self.villages.gen_village(
                &mut self.column_world,
                index,
                chunk_x,
                chunk_z,
                (self.spawn.0, self.spawn.2),
                self.structures.block_layers(),
                &self.meta,
                &mut self.generated_structures,
            ) {
                result = Ok(format!("Generated after {} tries", attempt + 1));
                break;
            }
        }
        self.note_region_structures(chunk_x, chunk_z, before);
        self.persist_region_structures();
        let mut paste = StructurePaste::default();
        for (key, previous) in originals {
            let live = match previous {
                Some(previous) => self.column_world.columns.insert(key, previous),
                None => self.column_world.columns.remove(&key),
            };
            let (Some(live), Some((solid, fluid))) = (live, snapshots.get(&key)) else {
                continue;
            };
            column_edits(&live.column, key, solid, fluid, &mut paste);
        }
        result.map(|message| {
            paste.message = message;
            paste
        })
    }

    /// Vanilla `WgenCommands.TestTree` / `TreeLineup`: run a tree generator
    /// through a bulk accessor over the live world. Reads are not staged
    /// (`ReadFromStagedByDefault` is off), so the lineup's cleared box and a
    /// tree's own earlier blocks are invisible to the generator.
    fn test_tree(
        &mut self,
        code: &str,
        size: f32,
        pos: (i32, i32, i32),
        lineup: bool,
    ) -> Result<StructurePaste, String> {
        use vs_worldgen::treegen::{TreeGen, TreeGenParams};
        let supplier = self.generator.tree_supplier();
        let Some(index) = supplier.generator_for_code(code) else {
            if lineup {
                // `sapi.World.TreeGenerators[treeName]` throws.
                return Err(command_exception(&format!(
                    "The given key 'game:{code}' was not present in the dictionary."
                )));
            }
            return Ok(StructurePaste {
                message: "Cannot generate this tree, no such generator found".to_string(),
                ..StructurePaste::default()
            });
        };
        let tree = TreeGen::new(supplier.generators[index].clone(), self.registry);
        let column_world = &self.column_world;
        let mut world = LiveTreeWorld {
            world: &self.world,
            registry: self.registry,
            map_size: (
                column_world.map_size_x,
                column_world.map_size_y,
                column_world.map_size_z,
            ),
            solids: HashMap::new(),
            order: Vec::new(),
        };
        // `new NormalRandom()`: an unseeded generator.
        let mut rand = LcgRandom::new((crate::world::world_random() * i64::MAX as f64) as i64);
        let message = if lineup {
            let size = 12;
            for dx in -2 * size..2 * size {
                for dz in -size..size {
                    for dy in 0..2 * size {
                        world.set((pos.0 + dx, pos.1 + dy, pos.2 + dz), 0);
                    }
                }
            }
            let params = TreeGenParams {
                size: 1.0,
                ..TreeGenParams::default()
            };
            for dx in [0, -9, 9] {
                let at = (pos.0 + dx, pos.1 - 1, pos.2);
                rand.init_position_seed(at.0, at.2);
                tree.grow_tree(&mut world, at, params, &mut rand);
            }
            String::new()
        } else {
            let mut at = pos;
            while self.world.solid_layer(at) == 0 && at.1 > 1 {
                at.1 -= 1;
            }
            let params = TreeGenParams {
                size,
                skip_forest_floor: true,
                ..TreeGenParams::default()
            };
            rand.init_position_seed(at.0, at.2);
            tree.grow_tree(&mut world, at, params, &mut rand);
            format!("game:{code} size {size} generated.")
        };
        Ok(StructurePaste {
            message,
            solids: world
                .order
                .iter()
                .map(|pos| (*pos, world.solids[pos]))
                .collect(),
            ..StructurePaste::default()
        })
    }

    /// Vanilla `WgenCommandsExt.OnStructuresSpawn` against the live world.
    fn spawn_structure(
        &mut self,
        index: usize,
        schematic: usize,
        rotation: usize,
        pos: (i32, i32, i32),
    ) -> Result<StructurePaste, String> {
        let chunk_x = pos.0.div_euclid(CHUNK_SIZE);
        let chunk_z = pos.2.div_euclid(CHUNK_SIZE);
        self.ensure_regions(chunk_x, chunk_z, chunk_x, chunk_z);
        let base_cache = &self.base_cache;
        let final_cache = &self.final_cache;
        let top_rock = |x: i32, z: i32| -> i32 {
            let key = (x.div_euclid(CHUNK_SIZE), z.div_euclid(CHUNK_SIZE));
            let index = (z.rem_euclid(CHUNK_SIZE) * CHUNK_SIZE + x.rem_euclid(CHUNK_SIZE)) as usize;
            final_cache
                .get(&key)
                .or_else(|| base_cache.get(&key))
                .and_then(|column| column.column.top_rock.get(index).copied())
                .unwrap_or(0)
        };
        let column_world = &self.column_world;
        let mut live = LiveSchematicWorld {
            world: &self.world,
            registry: self.registry,
            item_lookup: column_world.item_lookup.clone(),
            top_rock: &top_rock,
            map_size: (
                column_world.map_size_x,
                column_world.map_size_y,
                column_world.map_size_z,
            ),
            sea_level: column_world.sea_level,
            world_seed: column_world.world_seed,
            solids: HashMap::new(),
            fluids: HashMap::new(),
            solid_order: Vec::new(),
            fluid_order: Vec::new(),
            decors: Vec::new(),
            block_entities: Vec::new(),
            rain: HashMap::new(),
        };
        let message = self.structures.spawn_structure(
            &mut live,
            index,
            schematic,
            rotation,
            pos,
            |cx, cz| column_world.climate_corners(cx, cz),
        )?;
        Ok(live.into_paste(message))
    }

    fn ensure_regions(&mut self, min_x: i32, min_z: i32, max_x: i32, max_z: i32) {
        let region_chunks = REGION_BLOCKS / CHUNK_SIZE;
        let min_rx = min_x.div_euclid(region_chunks);
        let max_rx = max_x.div_euclid(region_chunks);
        let min_rz = min_z.div_euclid(region_chunks);
        let max_rz = max_z.div_euclid(region_chunks);
        // Region and patch maps are large and are cloned into every
        // ColumnGenerator. Keep only the active window plus one neighbour.
        let keep_min_rx = min_rx - 2;
        let keep_max_rx = max_rx + 2;
        let keep_min_rz = min_rz - 2;
        let keep_max_rz = max_rz + 2;
        let keep = |rx: i32, rz: i32| {
            rx >= keep_min_rx && rx <= keep_max_rx && rz >= keep_min_rz && rz <= keep_max_rz
        };
        self.region_maps.retain(|(rx, rz), _| keep(*rx, *rz));
        self.patch_maps.retain(|(rx, rz), _| keep(*rx, *rz));
        self.column_world
            .regions
            .retain(|(rx, rz), _| keep(*rx, *rz));
        self.column_world
            .patch_maps_by_region
            .retain(|(rx, rz), _| keep(*rx, *rz));
        self.generator
            .retain_region_maps(keep_min_rx, keep_max_rx, keep_min_rz, keep_max_rz);
        for generator in &mut self.base_generators {
            generator.retain_region_maps(keep_min_rx, keep_max_rx, keep_min_rz, keep_max_rz);
        }
        for generator in &mut self.deposit_generators {
            generator.retain_regions(keep_min_rx, keep_max_rx, keep_min_rz, keep_max_rz);
        }
        let missing: Vec<(i32, i32)> = (min_rz..=max_rz)
            .flat_map(|rz| (min_rx..=max_rx).map(move |rx| (rx, rz)))
            .filter(|key| !self.region_maps.contains_key(key))
            .collect();
        if missing.is_empty() {
            return;
        }
        // A region that already exists in the official save is authoritative:
        // vanilla reuses its biome/climate/strata/ore maps and generated
        // structures for every chunk generated later inside it. Regenerating
        // those layers would diverge from the save, especially after a game
        // version changed its worldgen defaults.
        let saved: Vec<(
            (i32, i32),
            Option<Arc<crate::official::SavedRegionGeneration>>,
        )> = missing
            .iter()
            .map(|&(rx, rz)| {
                (
                    (rx, rz),
                    self.official
                        .as_ref()
                        .and_then(|official| official.region_generation(rx, rz)),
                )
            })
            .collect();
        // Region maps are pure functions of seed/region and dominate the
        // first join near a region corner, so generate them in parallel.
        let threads = saved.len().min(8).max(1);
        let per_thread = saved.len().div_ceil(threads);
        let generated: Vec<(
            (i32, i32),
            RegionMaps,
            Option<Arc<crate::official::SavedRegionGeneration>>,
        )> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(threads);
            for chunk in saved.chunks(per_thread) {
                let config = &self.config;
                let landform_forces = &self.landform_forces;
                let climate_forces = &self.climate_forces;
                handles.push(scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|((rx, rz), saved)| {
                            let mut maps =
                                if landform_forces.is_empty() && climate_forces.is_empty() {
                                    RegionMaps::generate_for(config, *rx, *rz)
                                } else {
                                    RegionMaps::generate_for_with_forces(
                                        config,
                                        *rx,
                                        *rz,
                                        landform_forces,
                                        climate_forces,
                                    )
                                };
                            // Saved regions must use their persisted
                            // landform/climate/biome maps. Regenerating them
                            // from the current config can differ from the
                            // maps that produced the neighbouring old chunks,
                            // which shows up as a season/terrain seam.
                            if let Some(saved) = saved {
                                Self::apply_saved_region_maps(&mut maps, saved);
                            }
                            ((*rx, *rz), maps, saved.clone())
                        })
                        .collect::<Vec<_>>()
                }));
            }
            handles
                .into_iter()
                .flat_map(|handle| handle.join().expect("worldgen region map worker"))
                .collect()
        });
        for ((rx, rz), maps, saved) in generated {
            self.region_maps.insert((rx, rz), maps.clone());
            self.generator.set_region_maps(rx, rz, maps.clone());
            self.generator
                .set_region_climate(rx, rz, maps.climate.clone());
            for generator in &mut self.base_generators {
                generator.set_region_maps(rx, rz, maps.clone());
                generator.set_region_climate(rx, rz, maps.climate.clone());
            }
            for generator in &mut self.deposit_generators {
                generator.set_climate_map((rx, rz), maps.climate.clone());
            }
            self.column_world.regions.insert((rx, rz), maps);
            if let Some(saved) = saved {
                if let Some(strata) = Self::saved_strata_maps(&saved) {
                    self.generator.set_strata_maps(rx, rz, strata.clone());
                    for generator in &mut self.base_generators {
                        generator.set_strata_maps(rx, rz, strata.clone());
                    }
                }
                let (ore_maps, vertical_top, vertical_bottom) = Self::saved_ore_maps(&saved);
                self.generator.set_saved_region_ore_data(
                    rx,
                    rz,
                    &ore_maps,
                    vertical_top.clone(),
                    vertical_bottom.clone(),
                );
                for generator in &mut self.deposit_generators {
                    generator.set_saved_region_data(
                        (rx, rz),
                        &ore_maps,
                        vertical_top.clone(),
                        vertical_bottom.clone(),
                    );
                }
                // Official regions already have their final structure set;
                // regenerate none of it. Underground rows are replayed
                // separately. Regions written by this server keep normal
                // structure/village generation for chunks that were never
                // generated, while reusing their saved maps/strata/ore data.
                if saved.created_game_version.as_deref() != Some("rust-1.22.7") {
                    self.authoritative_regions.insert((rx, rz));
                }
                self.saved_regions.insert((rx, rz), saved);
            }
            if !self.patch_maps.contains_key(&(rx, rz)) {
                self.ensure_patch_maps(rx, rz);
            }
        }
    }

    fn ensure_patch_maps(&mut self, rx: i32, rz: i32) {
        if self.patch_maps.contains_key(&(rx, rz)) {
            return;
        }
        let mut maps: HashMap<String, PatchMap> = HashMap::new();
        if let Some(official) = &self.official {
            for (code, map) in official.block_patch_maps(rx, rz) {
                maps.insert(
                    code,
                    PatchMap {
                        size: map.size.unwrap_or(17).max(1) as usize,
                        pad: map.top_left_padding.unwrap_or(0).max(0) as usize,
                        data: map.data,
                    },
                );
            }
        }
        // A fresh region has no persisted patch maps. Vanilla seeds these
        // from `.NET` string hashes, which are process-randomized; use the
        // stable non-randomized hash so a given seed/region is reproducible.
        let mut missing: Vec<String> = self
            .generator
            .patch_config()
            .patches
            .iter()
            .filter_map(|patch| patch.map_code.clone())
            .filter(|code| !maps.contains_key(code))
            .collect();
        missing.sort();
        missing.dedup();
        for code in missing {
            let hash = vs_worldgen::oremap::non_randomized_hash_code(&code);
            let layer = vs_worldgen::patches::MapLayerWobbled::new(
                self.config.seed + 112_897 + hash as i64,
                2,
                0.9,
                REGION_BLOCKS as f32 / 16.0,
                4000.0,
                -2500,
            );
            let noise_size = REGION_BLOCKS / 32;
            maps.insert(
                code,
                PatchMap {
                    size: (noise_size + 1) as usize,
                    pad: 0,
                    data: layer.gen_layer(
                        rx * noise_size,
                        rz * noise_size,
                        (noise_size + 1) as usize,
                        (noise_size + 1) as usize,
                    ),
                },
            );
        }
        self.column_world
            .patch_maps_by_region
            .insert((rx, rz), maps.clone());
        self.patch_maps.insert((rx, rz), maps);
    }

    // ------------------------------------------------------------------
    // Dungeons
    // ------------------------------------------------------------------

    fn ensure_dungeon_regions(&mut self, min_x: i32, min_z: i32, max_x: i32, max_z: i32) {
        let Some(config) = self.dungeon_config.clone() else {
            return;
        };
        let region_chunks = REGION_BLOCKS / CHUNK_SIZE;
        let min_rx = min_x.div_euclid(region_chunks);
        let max_rx = max_x.div_euclid(region_chunks);
        let min_rz = min_z.div_euclid(region_chunks);
        let max_rz = max_z.div_euclid(region_chunks);
        for rz in min_rz..=max_rz {
            for rx in min_rx..=max_rx {
                if self.dungeon_regions.contains_key(&(rx, rz)) {
                    continue;
                }
                if let Some(state) = self.world.dungeon_region(rx, rz) {
                    for location in &state.locations {
                        if !self.dungeon_locations.iter().any(|known| {
                            known.position == location.position && known.code == location.code
                        }) {
                            self.dungeon_locations.push(location.clone());
                        }
                    }
                    self.dungeon_regions.insert((rx, rz), state);
                    continue;
                }
                self.ensure_regions(
                    rx * region_chunks,
                    rz * region_chunks,
                    (rx + 1) * region_chunks - 1,
                    (rz + 1) * region_chunks - 1,
                );
                self.ensure_patch_maps(rx, rz);
                let maps = self
                    .region_maps
                    .get(&(rx, rz))
                    .cloned()
                    .unwrap_or_else(|| RegionMaps::generate_for(&self.config, rx, rz));
                let started = std::time::Instant::now();
                let selected = config.generate_region(
                    self.config.seed,
                    rx,
                    rz,
                    self.config.sea_level,
                    self.spawn,
                    &self.story_locations,
                    &maps,
                    &self.dungeon_locations,
                    (
                        self.config.map_size_x,
                        self.config.map_size_y,
                        self.config.map_size_z,
                    ),
                );
                let selected_dungeon = selected.is_some();
                let state = if let Some((task, location)) = selected {
                    self.dungeon_locations.push(location.clone());
                    DungeonRegionState {
                        tasks: vec![task],
                        locations: vec![location],
                    }
                } else {
                    DungeonRegionState::default()
                };
                tracing::debug!(
                    "worldgen dungeon region {rx}/{rz} selected={selected_dungeon} in {:?}",
                    started.elapsed()
                );
                self.world.set_dungeon_region(rx, rz, state.clone());
                self.dungeon_regions.insert((rx, rz), state);
            }
        }
    }

    fn place_dungeons(&mut self, columns: &[(i32, i32)]) {
        let Some(config) = self.dungeon_config.clone() else {
            return;
        };
        let region_chunks = REGION_BLOCKS / CHUNK_SIZE;
        let mut claims = Vec::new();
        for &(x, z) in columns {
            let region = (x.div_euclid(region_chunks), z.div_euclid(region_chunks));
            let Some(state) = self.dungeon_regions.get_mut(&region) else {
                continue;
            };
            for task in &mut state.tasks {
                let Some(index) = config.dungeons_by_code.get(&task.code).copied() else {
                    continue;
                };
                let dungeon = &config.dungeons[index];
                if !task_intersects_chunk(task, x, z) {
                    continue;
                }
                let rock_id = task
                    .rock_block_code
                    .as_deref()
                    .and_then(|code| self.registry.id(code))
                    .unwrap_or_else(|| self.registry.id("rock-granite").unwrap_or(0));
                dungeon.place_chunk(
                    &mut self.column_world,
                    task,
                    x,
                    z,
                    &self.meta,
                    self.structures.block_layers(),
                    rock_id,
                    self.registry,
                );
                claims.extend(dungeon.chunk_claims(task, x, z));
            }
        }
        if !claims.is_empty() {
            let filtered: Vec<_> = claims
                .into_iter()
                .filter(|claim| {
                    claim
                        .areas
                        .first()
                        .map(|area| self.reported_claims.insert(*area))
                        .unwrap_or(false)
                })
                .collect();
            if !filtered.is_empty() {
                self.world.add_dungeon_claims(&filtered);
            }
        }
        // `place_chunk` lazily creates surface/staircase tasks; persist the
        // updated state so a restart does not duplicate entrances.
        let mut states: Vec<((i32, i32), DungeonRegionState)> = self
            .dungeon_regions
            .iter()
            .map(|(region, state)| (*region, state.clone()))
            .collect();
        states.sort_by_key(|(region, _)| *region);
        for (region, state) in states {
            self.world.set_dungeon_region(region.0, region.1, state);
        }
    }

    // ------------------------------------------------------------------
    // Map chunks
    // ------------------------------------------------------------------

    fn map_chunk(&mut self, x: i32, z: i32) -> Option<proto::ServerMapChunk> {
        if let Some(map) = self.map_chunks.get(&(x, z)) {
            return Some(map.clone());
        }
        self.ensure_regions(x, z, x, z);
        self.ensure_patch_maps(
            x.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
            z.div_euclid(REGION_BLOCKS / CHUNK_SIZE),
        );
        if !self.base_cache.contains_key(&(x, z))
            && !self.final_cache.contains_key(&(x, z))
            && !self.column_world.columns.contains_key(&(x, z))
        {
            let generated = self.generate_base_columns_parallel(vec![(x, z)]);
            for (key, column) in generated {
                self.cache_base_column(key, column);
            }
        }
        self.build_map_chunk(x, z)
    }

    fn map_chunk_from_column(
        x: i32,
        z: i32,
        column: &vs_worldgen::generator::GeneratedColumn,
    ) -> proto::ServerMapChunk {
        proto::ServerMapChunk {
            chunk_x: Some(x),
            chunk_z: Some(z),
            ymax: Some(column.y_max),
            rain_height_map: Some(heightmap_bytes(&column.column.rain_height)),
            terrain_height_map: Some(heightmap_bytes(&column.column.terrain_height)),
            structures: None,
            moddata: None,
        }
    }

    fn build_map_chunk(&mut self, x: i32, z: i32) -> Option<proto::ServerMapChunk> {
        if let Some(map) = self.map_chunks.get(&(x, z)) {
            return Some(map.clone());
        }
        let column = self
            .column_world
            .columns
            .get(&(x, z))
            .or_else(|| self.final_cache.get(&(x, z)))
            .or_else(|| self.base_cache.get(&(x, z)))?;
        let map = Self::map_chunk_from_column(x, z, column);
        self.cache_map_chunk((x, z), map.clone());
        Some(map)
    }

    /// Store an encoded chunk, evicting the oldest entries instead of wiping
    /// the whole cache. A clear forced the next movement request to regenerate
    /// every visible column, which is exactly the multi-second stall a flying
    /// player sees as "chunks stopped generating".
    fn cache_encoded(&mut self, key: ChunkKey, field: Arc<[u8]>) {
        if self.encoded.insert(key, field).is_none() {
            self.encoded_order.push_back(key);
        }
        // Evict in batches so the player scan runs once per batch, not once
        // per inserted chunk.
        if self.encoded.len() > MAX_ENCODED_CHUNKS + ENCODED_EVICT_BATCH {
            self.evict_encoded();
        }
    }

    /// Trim the encoded cache back to `MAX_ENCODED_CHUNKS`, oldest first,
    /// but keep chunks within `ENCODED_KEEP_RADIUS` of a player. Without a
    /// save file this cache is the only copy of generated terrain. Plain FIFO
    /// eviction once the prefetch ring outgrew the cap dropped the area
    /// players were standing in, so every respawn or rejoin regenerated the
    /// spawn tiles and evicted something else in turn: worldgen never went
    /// idle. Vanilla keeps chunks loaded near players and never regenerates
    /// them. `MAX_ENCODED_CHUNKS_HARD` still bounds memory when players are
    /// spread over more terrain than that.
    fn evict_encoded(&mut self) {
        let players: Vec<(i32, i32)> = self
            .world
            .players()
            .iter()
            .map(|player| {
                let p = player.position();
                (
                    (p.x / CHUNK_SIZE as f64).floor() as i32,
                    (p.z / CHUNK_SIZE as f64).floor() as i32,
                )
            })
            .collect();
        let near_player = |key: &ChunkKey| {
            players.iter().any(|(px, pz)| {
                (key.0 - px).abs() <= ENCODED_KEEP_RADIUS
                    && (key.2 - pz).abs() <= ENCODED_KEEP_RADIUS
            })
        };
        let mut kept = Vec::new();
        let mut scanned = 0;
        let budget = self.encoded_order.len();
        while self.encoded.len() > MAX_ENCODED_CHUNKS && scanned < budget {
            let Some(old) = self.encoded_order.pop_front() else {
                break;
            };
            scanned += 1;
            if !self.encoded.contains_key(&old) {
                continue;
            }
            if near_player(&old) {
                kept.push(old);
            } else {
                self.encoded.remove(&old);
            }
        }
        // Kept entries go back to the front: they are still the oldest, and
        // become evictable again once no player is near them.
        for key in kept.into_iter().rev() {
            self.encoded_order.push_front(key);
        }
        while self.encoded.len() > MAX_ENCODED_CHUNKS_HARD {
            let Some(old) = self.encoded_order.pop_front() else {
                break;
            };
            self.encoded.remove(&old);
        }
    }

    fn cache_map_chunk(&mut self, key: (i32, i32), map: proto::ServerMapChunk) {
        const MAX_MAP_CHUNKS: usize = 4096;
        if self.map_chunks.insert(key, map).is_none() {
            self.map_chunk_order.push_back(key);
        }
        while self.map_chunks.len() > MAX_MAP_CHUNKS {
            let Some(old) = self.map_chunk_order.pop_front() else {
                break;
            };
            self.map_chunks.remove(&old);
        }
    }

    /// Generate a batch of map chunks for one client area update.
    fn map_chunks(&mut self, keys: &[(i32, i32)]) -> Vec<Option<proto::ServerMapChunk>> {
        if keys.is_empty() {
            return Vec::new();
        }
        let min_x = keys.iter().map(|key| key.0).min().unwrap_or(0);
        let max_x = keys.iter().map(|key| key.0).max().unwrap_or(0);
        let min_z = keys.iter().map(|key| key.1).min().unwrap_or(0);
        let max_z = keys.iter().map(|key| key.1).max().unwrap_or(0);
        self.ensure_regions(min_x, min_z, max_x, max_z);
        let region_chunks = REGION_BLOCKS / CHUNK_SIZE;
        let mut regions = HashSet::new();
        for key in keys {
            regions.insert((
                key.0.div_euclid(region_chunks),
                key.1.div_euclid(region_chunks),
            ));
        }
        for (rx, rz) in regions {
            self.ensure_patch_maps(rx, rz);
        }

        let mut work = Vec::new();
        for key in keys {
            if self.map_chunks.contains_key(key)
                || self.final_cache.contains_key(key)
                || self.column_world.columns.contains_key(key)
                || self.base_cache.contains_key(key)
            {
                continue;
            }
            work.push(*key);
        }
        if !work.is_empty() {
            work.sort_unstable();
            work.dedup();
            // A join asks for every visible map chunk at once. Generating all
            // of those 2 MiB columns in one batch pinned the full visible map
            // in RAM, so build the height maps in small batches and keep only
            // the bounded base cache for the chunk stream that follows.
            const MAP_CHUNK_BATCH: usize = 32;
            for batch in work.chunks(MAP_CHUNK_BATCH) {
                let generated = self.generate_base_columns_parallel(batch.to_vec());
                for (key, column) in generated {
                    if !self.map_chunks.contains_key(&key) {
                        let map = Self::map_chunk_from_column(key.0, key.1, &column);
                        self.cache_map_chunk(key, map);
                    }
                    self.cache_base_column(key, column);
                }
            }
        }
        keys.iter()
            .map(|key| {
                self.map_chunks
                    .get(key)
                    .cloned()
                    .or_else(|| self.build_map_chunk(key.0, key.1))
            })
            .collect()
    }

    fn map_region(&mut self, x: i32, z: i32) -> Option<proto::MapRegion> {
        if let Some(region) = self.map_regions.get(&(x, z)) {
            return Some(region.clone());
        }
        let started = std::time::Instant::now();
        self.ensure_regions(
            x * (REGION_BLOCKS / CHUNK_SIZE),
            z * (REGION_BLOCKS / CHUNK_SIZE),
            (x + 1) * (REGION_BLOCKS / CHUNK_SIZE) - 1,
            (z + 1) * (REGION_BLOCKS / CHUNK_SIZE) - 1,
        );
        // Dungeon pregeneration can be expensive and must not delay the
        // map-region packet or the initial chunk stream. Chunk generation
        // creates the region dungeon state; map markers can be sent later.
        let maps = self.region_maps.get(&(x, z))?.clone();
        let mut generated_structures = Vec::new();
        if let Some(state) = self.dungeon_regions.get(&(x, z)) {
            for task in &state.tasks {
                for structure in &task.generated_structures {
                    generated_structures.push(proto::GeneratedStructure {
                        x1: Some(structure.x1),
                        y1: Some(structure.y1),
                        z1: Some(structure.z1),
                        x2: Some(structure.x2),
                        y2: Some(structure.y2),
                        z2: Some(structure.z2),
                        code: Some(structure.code.clone()),
                        group: structure.group.clone(),
                    });
                }
            }
        }
        let region = proto::MapRegion {
            region_x: Some(x),
            region_z: Some(z),
            landform_map: Some(int_map(&maps.landform, 40, 4, 4)),
            forest_map: Some(int_map(&maps.forest, 17, 0, 1)),
            climate_map: Some(int_map(&maps.climate, 20, 2, 2)),
            geologic_province_map: Some(int_map(&maps.geo, 14, 3, 3)),
            generated_structures,
            moddata: Some(Vec::new()),
            ocean_map: Some(int_map(&maps.ocean, 26, 5, 5)),
        };
        self.map_regions.insert((x, z), region.clone());
        if self.map_regions.len() > 64 {
            self.map_regions.clear();
            self.map_regions.insert((x, z), region.clone());
        }
        tracing::debug!(
            "worldgen map region {x}/{z} ready in {:?}",
            started.elapsed()
        );
        Some(region)
    }

    // ------------------------------------------------------------------
    // Chunk encoding
    // ------------------------------------------------------------------

    /// Compute vanilla sunlight for every requested chunk column.
    ///
    /// `ChunkIlluminator.Sunlight` writes the incoming sun level top-down and
    /// `SunlightFlood` spreads it into shadowed air. Running the same two
    /// passes over a one-chunk margin produces the same per-block light values
    /// as the official server. A 22-level light can travel at most 22 blocks
    /// horizontally, so one chunk of margin is enough for the requested tile.
    /// Compute per-block sunlight for the requested columns. Large tiles are
    /// split into 3x3-chunk groups so the per-block passes run on several
    /// cores; the groups overlap by the one-chunk light margin and their
    /// results are merged.
    fn compute_sunlight(&self, requested: &[(i32, i32)]) -> HashMap<(i32, i32), Vec<u8>> {
        if !self.parallel_passes || requested.len() < 16 {
            return Self::compute_sunlight_region(
                &self.column_world.columns,
                &self.final_cache,
                self.registry,
                self.config.map_size_y,
                requested,
            );
        }
        let mut groups: HashMap<(i32, i32), Vec<(i32, i32)>> = HashMap::new();
        for &key in requested {
            groups
                .entry((key.0.div_euclid(3), key.1.div_euclid(3)))
                .or_default()
                .push(key);
        }
        if groups.len() < 2 {
            return Self::compute_sunlight_region(
                &self.column_world.columns,
                &self.final_cache,
                self.registry,
                self.config.map_size_y,
                requested,
            );
        }
        let groups: Vec<Vec<(i32, i32)>> = groups.into_values().collect();
        let thread_count = groups.len().min(9).max(1);
        let mut queues: Vec<Vec<Vec<(i32, i32)>>> = (0..thread_count).map(|_| Vec::new()).collect();
        for (index, group) in groups.into_iter().enumerate() {
            queues[index % thread_count].push(group);
        }
        let columns = &self.column_world.columns;
        let final_cache = &self.final_cache;
        let registry = self.registry;
        let map_size_y = self.config.map_size_y;
        let maps = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(thread_count);
            for queue in queues {
                handles.push(scope.spawn(move || {
                    let mut output = Vec::new();
                    for group in queue {
                        output.extend(Self::compute_sunlight_region(
                            columns,
                            final_cache,
                            registry,
                            map_size_y,
                            &group,
                        ));
                    }
                    output
                }));
            }
            let mut output = Vec::new();
            for handle in handles {
                output.extend(handle.join().expect("worldgen sunlight worker"));
            }
            output
        });
        maps.into_iter().collect()
    }

    fn compute_sunlight_region(
        world_columns: &vs_worldgen::generator::ColumnMap,
        final_cache: &HashMap<(i32, i32), vs_worldgen::generator::GeneratedColumn>,
        registry: &(dyn BlockRegistry + Sync),
        map_size_y: i32,
        requested: &[(i32, i32)],
    ) -> HashMap<(i32, i32), Vec<u8>> {
        const SUN_BRIGHTNESS: i32 = 22;
        let started = std::time::Instant::now();
        let Some(first) = requested.first().copied() else {
            return HashMap::new();
        };
        let min_x = requested.iter().map(|c| c.0).min().unwrap_or(first.0) - 1;
        let max_x = requested.iter().map(|c| c.0).max().unwrap_or(first.0) + 1;
        let min_z = requested.iter().map(|c| c.1).min().unwrap_or(first.1) - 1;
        let max_z = requested.iter().map(|c| c.1).max().unwrap_or(first.1) + 1;
        let w = ((max_x - min_x + 1) * CHUNK_SIZE) as usize;
        let d = ((max_z - min_z + 1) * CHUNK_SIZE) as usize;
        let h = map_size_y.max(0) as usize;
        if h == 0 || w == 0 || d == 0 {
            return HashMap::new();
        }
        let plane = w * d;

        let mut columns: Vec<Option<&vs_worldgen::generator::GeneratedColumn>> = vec![None; w * d];
        for cz in 0..(d / CHUNK_SIZE as usize) {
            for cx in 0..(w / CHUNK_SIZE as usize) {
                let key = (min_x + cx as i32, min_z + cz as i32);
                let column = world_columns.get(&key).or_else(|| final_cache.get(&key));
                let Some(column) = column else {
                    continue;
                };
                for z in 0..CHUNK_SIZE as usize {
                    for x in 0..CHUNK_SIZE as usize {
                        columns
                            [(cz * CHUNK_SIZE as usize + z) * w + cx * CHUNK_SIZE as usize + x] =
                            Some(column);
                    }
                }
            }
        }

        let table = registry.light_absorption_table();
        let absorb = |id: i32| -> i32 {
            if let Some(table) = table {
                table.get(id.max(0) as usize).copied().unwrap_or(0) as i32
            } else {
                registry.light_absorption(id)
            }
        };

        let grid_done = started.elapsed();
        let mut light = vec![0u8; plane * h];
        // `Sunlight`: walk every column downwards. The block that first
        // absorbs more than the remaining sunlight keeps the incoming value;
        // everything below stays 0 and is filled by the flood pass. Start at
        // the highest actual block rather than the rain/terrain height: tree
        // canopies and placed structures can sit above both maps, and those
        // cells still need the incoming skylight value.
        let mut max_start = 0usize;
        for z in 0..d {
            for x in 0..w {
                let column = columns[z * w + x];
                let base = z * w + x;
                let lx = x % CHUNK_SIZE as usize;
                let lz = z % CHUNK_SIZE as usize;
                let start = match column {
                    Some(column) => {
                        let mut top = 0usize;
                        let mut found = false;
                        for y in (0..h).rev() {
                            let index = y * 1024 + lz * 32 + lx;
                            if column.column.solid[index] != 0 || column.column.fluid[index] != 0 {
                                top = y;
                                found = true;
                                break;
                            }
                        }
                        if found {
                            (top + 1).min(h)
                        } else {
                            0
                        }
                    }
                    None => h,
                };
                max_start = max_start.max(start.saturating_sub(1));
                for y in start..h {
                    light[base + y * plane] = SUN_BRIGHTNESS as u8;
                }
                let mut sun = SUN_BRIGHTNESS;
                for y in (0..start).rev() {
                    let (solid, fluid) = match column {
                        Some(column) => {
                            let index = y * 1024 + lz * 32 + lx;
                            (column.column.solid[index], column.column.fluid[index])
                        }
                        None => (0, 0),
                    };
                    light[base + y * plane] = sun.max(0) as u8;
                    let absorption = absorb(solid).max(absorb(fluid));
                    if absorption > sun {
                        break;
                    }
                    sun -= absorption;
                    if sun <= 0 {
                        break;
                    }
                }
            }
        }

        let initial_done = started.elapsed();
        let block_at = |x: usize, y: usize, z: usize| -> (i32, i32) {
            columns[z * w + x]
                .map(|column| {
                    let index = y * 1024 + (z % 32) * 32 + (x % 32);
                    (column.column.solid[index], column.column.fluid[index])
                })
                .unwrap_or((0, 0))
        };

        // Seed `SunlightFlood` at shadow boundaries. Vanilla only checks the
        // four horizontal neighbours here; vertical spreading happens in the
        // flood itself, which also enters overhangs and cave mouths.
        let mut stack: Vec<(usize, usize, usize)> = Vec::new();
        for y in 0..=max_start.min(h.saturating_sub(1)) {
            for z in 0..d {
                for x in 0..w {
                    let index = (y * d + z) * w + x;
                    let level = light[index] as i32;
                    if level <= 1 {
                        continue;
                    }
                    // `spread` below is at most `level - 1`, so a cell whose
                    // neighbours are all at least that bright cannot seed.
                    // This skips the block lookups for open sky.
                    let upper = level - 1;
                    let maybe_darker = (x > 0 && (light[index - 1] as i32) < upper)
                        || (x + 1 < w && (light[index + 1] as i32) < upper)
                        || (z > 0 && (light[index - w] as i32) < upper)
                        || (z + 1 < d && (light[index + w] as i32) < upper);
                    if !maybe_darker {
                        continue;
                    }
                    let (solid, fluid) = block_at(x, y, z);
                    let spread = level - absorb(solid).max(absorb(fluid)) - 1;
                    if spread <= 0 {
                        continue;
                    }
                    let darker = (x > 0 && (light[index - 1] as i32) < spread)
                        || (x + 1 < w && (light[index + 1] as i32) < spread)
                        || (z > 0 && (light[index - w] as i32) < spread)
                        || (z + 1 < d && (light[index + w] as i32) < spread);
                    if darker {
                        stack.push((x, y, z));
                    }
                }
            }
        }

        let seeded = stack.len();
        let seed_done = started.elapsed();
        while let Some((x, y, z)) = stack.pop() {
            let index = (y * d + z) * w + x;
            let (solid, fluid) = block_at(x, y, z);
            let spread = light[index] as i32 - absorb(solid).max(absorb(fluid)) - 1;
            if spread <= 0 {
                continue;
            }
            let spread = spread as u8;
            if x > 0 {
                let target = index - 1;
                if light[target] < spread {
                    light[target] = spread;
                    stack.push((x - 1, y, z));
                }
            }
            if x + 1 < w {
                let target = index + 1;
                if light[target] < spread {
                    light[target] = spread;
                    stack.push((x + 1, y, z));
                }
            }
            if z > 0 {
                let target = index - w;
                if light[target] < spread {
                    light[target] = spread;
                    stack.push((x, y, z - 1));
                }
            }
            if z + 1 < d {
                let target = index + w;
                if light[target] < spread {
                    light[target] = spread;
                    stack.push((x, y, z + 1));
                }
            }
            if y > 0 {
                let target = index - plane;
                if light[target] < spread {
                    light[target] = spread;
                    stack.push((x, y - 1, z));
                }
            }
            if y + 1 < h {
                let target = index + plane;
                if light[target] < spread {
                    light[target] = spread;
                    stack.push((x, y + 1, z));
                }
            }
        }

        // Safety net for canopy pockets. A leaf/log column can block the
        // vertical sunlight path while the surrounding air is lit, and the
        // vanilla-style seed above only starts from cells with a horizontal
        // darker neighbour. Fill any remaining dark transparent cell near
        // the surface from its lit transparent neighbours, then let the same
        // six-neighbour flood propagate the value outwards.
        let mut dark_fix: Vec<(usize, usize, usize)> = Vec::new();
        let surface_bottom = max_start.saturating_sub(64);
        for y in surface_bottom..=max_start.min(h.saturating_sub(1)) {
            for z in 0..d {
                for x in 0..w {
                    let index = (y * d + z) * w + x;
                    if light[index] != 0 {
                        continue;
                    }
                    let mut best = 0i32;
                    if x > 0 {
                        best = best.max(light[index - 1] as i32);
                    }
                    if x + 1 < w {
                        best = best.max(light[index + 1] as i32);
                    }
                    if z > 0 {
                        best = best.max(light[index - w] as i32);
                    }
                    if z + 1 < d {
                        best = best.max(light[index + w] as i32);
                    }
                    if y > 0 {
                        best = best.max(light[index - plane] as i32);
                    }
                    if y + 1 < h {
                        best = best.max(light[index + plane] as i32);
                    }
                    // Neighbours first: most dark cells here are rock with
                    // dark neighbours, and this skips their block lookup.
                    if best <= 1 {
                        continue;
                    }
                    let (solid, fluid) = block_at(x, y, z);
                    if absorb(solid).max(absorb(fluid)) >= SUN_BRIGHTNESS {
                        continue;
                    }
                    light[index] = (best - 1) as u8;
                    dark_fix.push((x, y, z));
                }
            }
        }
        while let Some((x, y, z)) = dark_fix.pop() {
            let index = (y * d + z) * w + x;
            let spread = light[index] as i32 - 1;
            if spread <= 0 {
                continue;
            }
            let spread = spread as u8;
            let mut push = |nx: usize, ny: usize, nz: usize| {
                let target = (ny * d + nz) * w + nx;
                if light[target] >= spread {
                    return;
                }
                let (solid, fluid) = block_at(nx, ny, nz);
                if absorb(solid).max(absorb(fluid)) >= SUN_BRIGHTNESS {
                    return;
                }
                light[target] = spread;
                dark_fix.push((nx, ny, nz));
            };
            if x > 0 {
                push(x - 1, y, z);
            }
            if x + 1 < w {
                push(x + 1, y, z);
            }
            if z > 0 {
                push(x, y, z - 1);
            }
            if z + 1 < d {
                push(x, y, z + 1);
            }
            if y > 0 {
                push(x, y - 1, z);
            }
            if y + 1 < h {
                push(x, y + 1, z);
            }
        }

        tracing::debug!(
            "worldgen light {min_x}..{max_x}/{min_z}..{max_z}: grid={grid_done:?} initial={initial_done:?} seed={seed_done:?} seeded={seeded} flood={:?}",
            started.elapsed()
        );
        let mut out = HashMap::with_capacity(requested.len());
        for &(chunk_x, chunk_z) in requested {
            let gx = ((chunk_x - min_x) * CHUNK_SIZE) as usize;
            let gz = ((chunk_z - min_z) * CHUNK_SIZE) as usize;
            if gx + 32 > w || gz + 32 > d {
                continue;
            }
            let mut column_light = vec![0u8; h * 1024];
            for y in 0..h {
                for z in 0..32 {
                    let src = (y * d + gz + z) * w + gx;
                    let dst = y * 1024 + z * 32;
                    column_light[dst..dst + 32].copy_from_slice(&light[src..src + 32]);
                }
            }
            out.insert((chunk_x, chunk_z), column_light);
        }
        tracing::debug!(
            "worldgen light {min_x}..{max_x}/{min_z}..{max_z}: extract={:?} total={:?}",
            started.elapsed(),
            started.elapsed()
        );
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_chunk(
        assets: &vs_assets::AssetRegistry,
        key: ChunkKey,
        column: &ChunkColumn,
        column_light: Option<&[u8]>,
        skip_every: i32,
        skip_width: i32,
        unknown_blocks: &mut HashSet<i32>,
        meta_blocks: &mut HashSet<String>,
        seen: &mut [u32],
        stamp: u32,
        seed: i64,
    ) -> (proto::ServerChunk, Vec<Vec<u8>>) {
        // `SkipEveryChunkRow`: vanilla leaves matching chunk-X rows empty
        // (sunlight only) without running worldgen passes.
        let skip = skip_every > 0 && key.0.rem_euclid(skip_every + skip_width) < skip_width;
        let sections = (column.map_size_y.div_euclid(CHUNK_SIZE)).max(0) as i32;
        let section = key.1.clamp(0, sections.saturating_sub(1));
        let base_y = section * CHUNK_SIZE;
        let start = (base_y * CHUNK_SIZE * CHUNK_SIZE) as usize;
        let end = start + BLOCKS_PER_CHUNK;
        let solid = &column.solid[start..end.min(column.solid.len())];
        let fluid = &column.fluid[start..end.min(column.fluid.len())];
        let mut blocks = Vec::with_capacity(BLOCKS_PER_CHUNK);
        blocks.extend_from_slice(solid);
        if blocks.len() < BLOCKS_PER_CHUNK {
            blocks.resize(BLOCKS_PER_CHUNK, 0);
        }
        let mut liquids = Vec::with_capacity(BLOCKS_PER_CHUNK);
        liquids.extend_from_slice(fluid);
        if liquids.len() < BLOCKS_PER_CHUNK {
            liquids.resize(BLOCKS_PER_CHUNK, 0);
        }
        if skip {
            blocks.fill(0);
            liquids.fill(0);
        }
        let empty = blocks.iter().all(|id| *id == 0) && liquids.iter().all(|id| *id == 0);
        let mut unique_ids = Vec::with_capacity(64);
        for &id in blocks.iter().chain(&liquids) {
            if id == 0 {
                continue;
            }
            let id_index = id.max(0) as usize;
            match seen.get_mut(id_index) {
                Some(slot) if *slot == stamp => {}
                Some(slot) => {
                    *slot = stamp;
                    unique_ids.push(id);
                }
                None => unique_ids.push(id),
            }
        }
        for id in unique_ids {
            report_block_id(assets, id, unknown_blocks, meta_blocks);
        }
        let blocks_wire = crate::official::encode_layer(&blocks);
        let liquids_wire = crate::official::encode_layer(&liquids);

        // Vanilla stores sunlight as a palette-compressed per-block layer
        // (`ChunkDataLayer.CompressSeparate`): one bit plane per palette index
        // bit, then the palette itself, both zstd-compressed. `compute_sunlight`
        // supplies the same values as `ChunkIlluminator.Sunlight` plus
        // `SunlightFlood`, so shaded ground under trees keeps its graded light
        // instead of turning into black patches.
        let section_start = (base_y * CHUNK_SIZE * CHUNK_SIZE) as usize;
        let section_end = section_start + BLOCKS_PER_CHUNK;
        let (light, light_sat) = if skip {
            encode_light_section(&vec![31u8; BLOCKS_PER_CHUNK])
        } else {
            match column_light.and_then(|column_light| column_light.get(section_start..section_end))
            {
                Some(section) => encode_light_section(section),
                None => {
                    tracing::debug!(
                        "worldgen chunk {}/{}/{} has no sunlight map; using surface fallback",
                        key.0,
                        key.1,
                        key.2
                    );
                    fallback_light_section(column, base_y)
                }
            }
        };

        let mut decors_pos = Vec::new();
        let mut decors_ids = Vec::new();
        for ((x, y, z, face), id) in column.decor.iter().filter(|_| !skip) {
            if *y as i32 >= base_y && (*y as i32) < base_y + CHUNK_SIZE {
                let index =
                    ((*y as i32 - base_y) * CHUNK_SIZE + *z as i32) * CHUNK_SIZE + *x as i32;
                decors_pos.push(index + decor_face_index(*face as i32));
                decors_ids.push(*id);
            }
        }
        let mut entities = Vec::new();
        let mut save_entities = Vec::new();
        for (index, ((start_x, start_y, start_z), data)) in column.entities.iter().enumerate() {
            if skip {
                break;
            }
            let start = (*start_x, *start_y, *start_z);
            let Some(entity) = prepare_schematic_entity(data, start, seed, index) else {
                continue;
            };
            let ex = entity.position.0.floor() as i32;
            let ey = entity.position.1.floor() as i32;
            let ez = entity.position.2.floor() as i32;
            if ex.div_euclid(CHUNK_SIZE) != key.0
                || ez.div_euclid(CHUNK_SIZE) != key.2
                || ey.div_euclid(CHUNK_SIZE) != key.1
            {
                continue;
            }
            entities.push(proto::Entity {
                entity_type: Some(entity.code.clone()),
                entity_id: Some(entity.entity_id),
                simulation_range: Some(128),
                data: Some(entity.client),
            });
            save_entities.push(entity.save);
        }
        let mut block_entities = Vec::new();
        for ((x, y, z), data) in column.block_entities.iter().filter(|_| !skip) {
            if *y as i32 >= base_y && (*y as i32) < base_y + CHUNK_SIZE {
                let index =
                    ((*y as i32 - base_y) * CHUNK_SIZE + *z as i32) * CHUNK_SIZE + *x as i32;
                let id = blocks[index as usize];
                let classname = assets
                    .block(id)
                    .and_then(|block| block.entity_class.clone());
                let Some(classname) = classname else {
                    continue;
                };
                let bytes = vs_worldgen::dungeonmeta::decode_ascii85(data)
                    .unwrap_or_else(|_| data.as_bytes().to_vec());
                block_entities.push(proto::BlockEntity {
                    classname: Some(classname),
                    pos_x: Some(key.0 * CHUNK_SIZE + *x as i32),
                    pos_y: Some(*y as i32),
                    pos_z: Some(key.2 * CHUNK_SIZE + *z as i32),
                    data: Some(bytes),
                });
            }
        }
        (
            proto::ServerChunk {
                blocks: Some(blocks_wire),
                light: Some(light),
                light_sat: Some(light_sat),
                liquids: Some(liquids_wire),
                light_positions: Vec::new(),
                x: Some(key.0),
                y: Some(key.1),
                z: Some(key.2),
                entities,
                block_entities,
                moddata: Some(Vec::new()),
                empty: Some(i32::from(empty)),
                decors_pos,
                decors_ids,
                compver: Some(2),
            },
            save_entities,
        )
    }
}

/// Edits produced by a live structure paste, applied by the server thread.
#[derive(Debug, Default)]
pub struct StructurePaste {
    pub message: String,
    pub solids: Vec<((i32, i32, i32), i32)>,
    pub fluids: Vec<((i32, i32, i32), i32)>,
    /// `(pos, faceAndSubposition, block id)`.
    pub decors: Vec<((i32, i32, i32), i32, i32)>,
    pub block_entities: Vec<((i32, i32, i32), Vec<u8>)>,
}

/// The saved form of a generated structure: vanilla codes are
/// `<schematic file>/<config code>`.
fn saved_structure(
    structure: &vs_worldgen::structuregen::GeneratedStructure,
) -> crate::official::SavedGeneratedStructure {
    let (file, config) = structure
        .code
        .rsplit_once('/')
        .map(|(file, config)| (file.rsplit('/').next().unwrap_or(file), config))
        .unwrap_or((structure.code.as_str(), ""));
    crate::official::SavedGeneratedStructure {
        code: format!("{file}/{config}"),
        group: structure.group.clone(),
        x1: structure.x1,
        y1: structure.y1,
        z1: structure.z1,
        x2: structure.x2,
        y2: structure.y2,
        z2: structure.z2,
        suppress_rivulets: structure.suppress_rivulet,
        suppress_trees_and_shrubs: structure.suppress_trees,
    }
}

/// `TreeWorld` over a vanilla bulk block accessor on the live world: writes
/// are staged in order, reads see only the live world.
struct LiveTreeWorld<'a> {
    world: &'a World,
    registry: &'a (dyn BlockRegistry + Sync),
    map_size: (i32, i32, i32),
    solids: HashMap<(i32, i32, i32), i32>,
    order: Vec<(i32, i32, i32)>,
}

impl LiveTreeWorld<'_> {
    fn set(&mut self, pos: (i32, i32, i32), id: i32) {
        if !(0..self.map_size.1).contains(&pos.1) {
            return;
        }
        if self.solids.insert(pos, id).is_none() {
            self.order.push(pos);
        }
    }
}

impl vs_worldgen::treegen::TreeWorld for LiveTreeWorld<'_> {
    fn tree_get_block(&self, x: i32, y: i32, z: i32) -> i32 {
        self.world.solid_layer((x, y, z))
    }

    fn tree_set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.set((x, y, z), id);
    }

    fn tree_map_size(&self) -> (i32, i32, i32) {
        self.map_size
    }

    fn tree_rain_height(&self, x: i32, z: i32) -> i32 {
        self.world.rain_height_at(x, z).unwrap_or(0)
    }

    fn tree_get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        self.world.fluid_layer((x, y, z))
    }

    fn tree_is_side_solid(&self, x: i32, y: i32, z: i32, face: i32) -> bool {
        self.registry
            .side_solid(self.world.solid_layer((x, y, z)), face as usize)
    }
}

/// `SchematicWorld` over the live server world, standing in for vanilla's
/// `api.World.BlockAccessor` during `/wgen structures spawn`. Writes go to an
/// overlay so later reads in the same paste see them.
struct LiveSchematicWorld<'a> {
    world: &'a World,
    registry: &'a (dyn BlockRegistry + Sync),
    item_lookup: Option<Arc<dyn Fn(&str) -> Option<i32> + Send + Sync>>,
    top_rock: &'a dyn Fn(i32, i32) -> i32,
    map_size: (i32, i32, i32),
    sea_level: i32,
    world_seed: i64,
    solids: HashMap<(i32, i32, i32), i32>,
    fluids: HashMap<(i32, i32, i32), i32>,
    solid_order: Vec<(i32, i32, i32)>,
    fluid_order: Vec<(i32, i32, i32)>,
    decors: Vec<((i32, i32, i32), i32, i32)>,
    block_entities: Vec<((i32, i32, i32), Vec<u8>)>,
    rain: HashMap<(i32, i32), i32>,
}

impl LiveSchematicWorld<'_> {
    fn into_paste(self, message: String) -> StructurePaste {
        StructurePaste {
            message,
            solids: self
                .solid_order
                .iter()
                .map(|pos| (*pos, self.solids[pos]))
                .collect(),
            fluids: self
                .fluid_order
                .iter()
                .map(|pos| (*pos, self.fluids[pos]))
                .collect(),
            decors: self.decors,
            block_entities: self.block_entities,
        }
    }
}

impl vs_worldgen::schematic::SchematicWorld for LiveSchematicWorld<'_> {
    fn is_valid_pos(&self, x: i32, y: i32, z: i32) -> bool {
        (0..self.map_size.1).contains(&y)
            && (0..self.map_size.0).contains(&x)
            && (0..self.map_size.2).contains(&z)
    }

    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        self.solids
            .get(&(x, y, z))
            .copied()
            .unwrap_or_else(|| self.world.solid_layer((x, y, z)))
    }

    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        self.fluids
            .get(&(x, y, z))
            .copied()
            .unwrap_or_else(|| self.world.fluid_layer((x, y, z)))
    }

    fn get_most_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        let solid = self.get_solid(x, y, z);
        if solid != 0 {
            solid
        } else {
            self.get_fluid(x, y, z)
        }
    }

    fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if self.solids.insert((x, y, z), id).is_none() {
            self.solid_order.push((x, y, z));
        }
    }

    fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if self.fluids.insert((x, y, z), id).is_none() {
            self.fluid_order.push((x, y, z));
        }
    }

    fn set_decor(&mut self, x: i32, y: i32, z: i32, face_and_subposition: i32, id: i32) {
        self.decors.push(((x, y, z), face_and_subposition, id));
    }

    fn spawn_block_entity(&mut self, x: i32, y: i32, z: i32, data: &str) {
        let bytes = vs_worldgen::dungeonmeta::decode_ascii85(data)
            .unwrap_or_else(|_| data.as_bytes().to_vec());
        self.block_entities.push(((x, y, z), bytes));
    }

    fn block_id(&self, raw_code: &str) -> Option<i32> {
        let path = raw_code.split_once(':').map(|(_, p)| p).unwrap_or(raw_code);
        self.registry.id(path)
    }

    fn item_id(&self, raw_code: &str) -> Option<i32> {
        let path = raw_code.split_once(':').map(|(_, p)| p).unwrap_or(raw_code);
        self.item_lookup.as_ref().and_then(|lookup| lookup(path))
    }

    fn world_seed(&self) -> i64 {
        self.world_seed
    }

    fn replaceable(&self, id: i32) -> i32 {
        self.registry.replaceable(id)
    }

    fn is_fluid_layer(&self, id: i32) -> bool {
        self.registry.for_fluid_layer(id)
    }

    fn top_rock_id(&self, x: i32, z: i32) -> i32 {
        (self.top_rock)(x, z)
    }

    fn material(&self, id: i32) -> i32 {
        self.registry.material(id)
    }

    fn side_solid(&self, id: i32, face: usize) -> bool {
        self.registry.side_solid(id, face)
    }

    fn rain_permeable(&self, id: i32) -> bool {
        self.registry.rain_permeable(id)
    }

    fn rain_height(&self, x: i32, z: i32) -> i32 {
        self.rain
            .get(&(x, z))
            .copied()
            .or_else(|| self.world.rain_height_at(x, z))
            .unwrap_or(0)
    }

    fn set_rain_height(&mut self, x: i32, z: i32, y: i32) {
        self.rain.insert((x, z), y);
    }

    fn registry(&self) -> Option<&dyn vs_worldgen::blocklayers::BlockRegistry> {
        Some(self.registry)
    }

    fn map_size_y(&self) -> i32 {
        self.map_size.1
    }

    fn sea_level(&self) -> i32 {
        self.sea_level
    }

    fn terrain_height_at(&self, x: i32, z: i32) -> i32 {
        self.world.terrain_height_at(x, z).unwrap_or(0)
    }
}

/// A `/wgen` debug map command for the worldgen worker.
#[derive(Debug, Clone)]
pub enum DebugMapCommand {
    /// `/wgen region <sub> [dolerp] [orename]`.
    Region {
        region_x: i32,
        region_z: i32,
        sub: String,
        lerp: bool,
        ore: Option<String>,
    },
    /// `/wgen regions ore|upheavel|climate [radius] [orename]`.
    Regions {
        region_x: i32,
        region_z: i32,
        kind: String,
        radius: i32,
        ore: Option<String>,
    },
    /// `/wgen stitchclimate`.
    Stitch { region_x: i32, region_z: i32 },
    /// `/wgen genmap <kind> [arg]`; `fac` is the climate geologic activity
    /// override, `size` the upheavel size.
    Genmap {
        region_x: i32,
        region_z: i32,
        kind: String,
        fac: Option<f32>,
        size: i32,
    },
    /// `/wgen testmap <kind> [args]`.
    Testmap {
        kind: String,
        /// The caller's chunk (`ocean` only), `None` from the console.
        chunk: Option<(i32, i32)>,
        size: i32,
        ore: (f32, f32, f32),
    },
}

/// `WgenCommands._seed`: vanilla's testmaps use this constant, not the world seed.
const TESTMAP_SEED: i64 = 1_239_123_912;

/// The message vanilla's command dispatcher sends when a handler throws.
fn command_exception(message: &str) -> String {
    format!("An Exception was thrown while executing Command: {message}. Check error log for more detail.")
}

/// `BlockCode.ToShortString()` with `:` replaced by `-`.
fn short_code(code: &str) -> String {
    code.strip_prefix("game:").unwrap_or(code).replace(':', "-")
}

/// A `ChunkColumn` copy of a live-world column (blocks, fluids, height
/// maps) for running worldgen passes against the current world.
fn live_column(
    world: &World,
    key: (i32, i32),
    map_size_y: i32,
    top_rock: Option<Vec<i32>>,
) -> ChunkColumn {
    let mut column = ChunkColumn::new(map_size_y);
    let base_x = key.0 * CHUNK_SIZE;
    let base_z = key.1 * CHUNK_SIZE;
    for z in 0..CHUNK_SIZE {
        for x in 0..CHUNK_SIZE {
            let (wx, wz) = (base_x + x, base_z + z);
            let index = (z * CHUNK_SIZE + x) as usize;
            column.rain_height[index] = world.rain_height_at(wx, wz).unwrap_or(0).max(0) as u16;
            column.terrain_height[index] =
                world.terrain_height_at(wx, wz).unwrap_or(0).max(0) as u16;
        }
    }
    let cells = (CHUNK_SIZE * CHUNK_SIZE * CHUNK_SIZE) as usize;
    for section in 0..map_size_y.div_euclid(CHUNK_SIZE) {
        let (solid, fluid) = world.chunk_layers((key.0, section, key.1));
        let start = section as usize * cells;
        column.solid[start..start + cells].copy_from_slice(&solid);
        column.fluid[start..start + cells].copy_from_slice(&fluid);
    }
    if let Some(top_rock) = top_rock {
        column.top_rock = top_rock;
    }
    column
}

/// Append the cells of `after` that differ from the `solid`/`fluid`
/// snapshot, plus its decors and block entities, as world edits.
fn column_edits(
    after: &ChunkColumn,
    key: (i32, i32),
    solid: &[i32],
    fluid: &[i32],
    paste: &mut StructurePaste,
) {
    let base_x = key.0 * CHUNK_SIZE;
    let base_z = key.1 * CHUNK_SIZE;
    let world_pos = |cell: usize| {
        let cell = cell as i32;
        let x = cell % CHUNK_SIZE;
        let z = (cell / CHUNK_SIZE) % CHUNK_SIZE;
        let y = cell / (CHUNK_SIZE * CHUNK_SIZE);
        (base_x + x, y, base_z + z)
    };
    for (cell, (now, before)) in after.solid.iter().zip(solid).enumerate() {
        if now != before {
            paste.solids.push((world_pos(cell), *now));
        }
    }
    for (cell, (now, before)) in after.fluid.iter().zip(fluid).enumerate() {
        if now != before {
            paste.fluids.push((world_pos(cell), *now));
        }
    }
    let mut decors: Vec<_> = after.decor.iter().collect();
    decors.sort();
    for ((x, y, z, face), id) in decors {
        paste.decors.push((
            (base_x + *x as i32, *y as i32, base_z + *z as i32),
            *face as i32,
            *id,
        ));
    }
    let mut entities: Vec<_> = after.block_entities.iter().collect();
    entities.sort();
    for ((x, y, z), data) in entities {
        let bytes = vs_worldgen::dungeonmeta::decode_ascii85(data)
            .unwrap_or_else(|_| data.as_bytes().to_vec());
        paste
            .block_entities
            .push(((base_x + *x as i32, *y as i32, base_z + *z as i32), bytes));
    }
}

/// Load vanilla server-side JSON patches from every `patches` directory in
/// the extracted asset tree.
fn load_json_patches(assets_root: &Path) -> Vec<JsonPatch> {
    fn visit(dir: &Path, patches: &mut Vec<JsonPatch>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                if path.file_name().and_then(|name| name.to_str()) == Some("patches") {
                    let Ok(files) = std::fs::read_dir(&path) else {
                        continue;
                    };
                    for file in files.flatten() {
                        let file_path = file.path();
                        if file_path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                            continue;
                        }
                        let Ok(text) = std::fs::read_to_string(&file_path) else {
                            continue;
                        };
                        match json5::from_str::<Vec<JsonPatch>>(&text) {
                            Ok(mut parsed) => patches.append(&mut parsed),
                            Err(err) => tracing::warn!(
                                "worldgen JSON patch {} ignored: {err}",
                                file_path.display()
                            ),
                        }
                    }
                } else {
                    visit(&path, patches);
                }
            }
        }
    }
    let mut patches = Vec::new();
    visit(assets_root, &mut patches);
    patches
}

fn attr_to_json(attr: &crate::treeattr::Attr) -> Option<serde_json::Value> {
    use crate::treeattr::Attr;
    Some(match attr {
        Attr::Int(value) => (*value).into(),
        Attr::Long(value) => (*value).into(),
        Attr::Double(value) => serde_json::Number::from_f64(*value)?.into(),
        Attr::Float(value) => serde_json::Number::from_f64(f64::from(*value))?.into(),
        Attr::Str(value) => value.clone().into(),
        Attr::Bool(value) => (*value).into(),
        Attr::StringArray(values) => {
            serde_json::Value::Array(values.iter().map(|v| Value::String(v.clone())).collect())
        }
        Attr::IntArray(values) => {
            serde_json::Value::Array(values.iter().map(|v| Value::from(*v)).collect())
        }
        Attr::LongArray(values) => {
            serde_json::Value::Array(values.iter().map(|v| Value::from(*v)).collect())
        }
        Attr::FloatArray(values) => serde_json::Value::Array(
            values
                .iter()
                .filter_map(|v| serde_json::Number::from_f64(f64::from(*v)))
                .map(Value::Number)
                .collect(),
        ),
        Attr::DoubleArray(values) => serde_json::Value::Array(
            values
                .iter()
                .filter_map(|v| serde_json::Number::from_f64(*v))
                .map(Value::Number)
                .collect(),
        ),
        Attr::BoolArray(values) => {
            serde_json::Value::Array(values.iter().map(|v| Value::from(*v)).collect())
        }
        Attr::Tree(tree) => tree_to_json(tree)?,
        Attr::TreeArray(trees) => {
            serde_json::Value::Array(trees.iter().filter_map(tree_to_json).collect())
        }
        Attr::ItemStack(_) | Attr::ByteArray(_) => return None,
    })
}

fn tree_to_json(tree: &crate::treeattr::Tree) -> Option<serde_json::Value> {
    let mut object = serde_json::Map::new();
    for (key, attr) in tree {
        if let Some(value) = attr_to_json(attr) {
            object.insert(key.clone(), value);
        }
    }
    Some(serde_json::Value::Object(object))
}

/// `WorldConfig.WorldConfiguration` from the official save, falling back to
/// the server config file for new worlds.
fn world_config_map(
    official: Option<&Arc<crate::official::OfficialWorld>>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut map = crate::config::world_configuration();
    if let Some(official) = official {
        if let Ok((tree, _)) = crate::treeattr::decode(official.world_config()) {
            let nested = tree
                .iter()
                .find_map(|(key, value)| {
                    if key == "worldConfiguration" {
                        if let crate::treeattr::Attr::Tree(inner) = value {
                            return Some(inner.clone());
                        }
                    }
                    None
                })
                .unwrap_or(tree);
            if let Some(serde_json::Value::Object(official_map)) = tree_to_json(&nested) {
                for (key, value) in official_map {
                    map.insert(key, value);
                }
            }
        }
    }
    map
}

fn patched_json(
    text: &str,
    container: &str,
    base_path: &str,
    patches: &[JsonPatch],
    world_config: &serde_json::Map<String, serde_json::Value>,
) -> Value {
    let mut root: Value = json5::from_str(text).unwrap_or(Value::Null);
    vs_worldgen::jsonpatch::apply_merged_patches(
        &mut root,
        container,
        base_path,
        patches,
        world_config,
    );
    root
}

fn load_patched_json5<T: serde::de::DeserializeOwned>(
    path: &Path,
    container: &str,
    base_path: &str,
    patches: &[JsonPatch],
    world_config: &serde_json::Map<String, serde_json::Value>,
) -> Result<T> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read worldgen config {}", path.display()))?;
    let root = serde_json::from_value(patched_json(
        &text,
        container,
        base_path,
        patches,
        world_config,
    ))
    .with_context(|| format!("deserialize patched worldgen config {}", path.display()))?;
    Ok(root)
}

fn load_json5<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read worldgen config {}", path.display()))?;
    json5::from_str(&text).with_context(|| format!("parse worldgen config {}", path.display()))
}

fn generated_chunk_data(
    column: &ChunkColumn,
    chunk_x: i32,
    chunk_z: i32,
) -> crate::world::GeneratedChunkData {
    let sections = (column.map_size_y.div_euclid(CHUNK_SIZE)).max(0) as usize;
    let mut solid = Vec::with_capacity(sections);
    let mut fluid = Vec::with_capacity(sections);
    for section in 0..sections {
        let start = section * BLOCKS_PER_CHUNK;
        let end = (start + BLOCKS_PER_CHUNK).min(column.solid.len());
        solid.push(crate::world::shared_layer(&column.solid[start..end]));
        fluid.push(crate::world::shared_layer(&column.fluid[start..end]));
    }
    let mut block_entities = HashMap::new();
    for ((x, y, z), data) in &column.block_entities {
        let bytes = vs_worldgen::dungeonmeta::decode_ascii85(data)
            .unwrap_or_else(|_| data.as_bytes().to_vec());
        block_entities.insert(
            (
                chunk_x * CHUNK_SIZE + *x as i32,
                *y as i32,
                chunk_z * CHUNK_SIZE + *z as i32,
            ),
            bytes,
        );
    }
    crate::world::GeneratedChunkData {
        solid,
        fluid,
        rain_height: column.rain_height.clone(),
        terrain_height: column.terrain_height.clone(),
        block_entities,
    }
}

fn int_map(
    data: &[i32],
    size: usize,
    padding: usize,
    bottom_right_padding: usize,
) -> proto::IntMap {
    proto::IntMap {
        data: data.to_vec(),
        size: Some(size as i32),
        top_left_padding: Some(padding as i32),
        bottom_right_padding: Some(bottom_right_padding as i32),
    }
}

fn heightmap_values(bytes: &[u8]) -> Vec<u16> {
    bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect()
}

/// Inverse of `packets::chunk_field`: the `ServerChunk` inside one encoded
/// `Server.Chunks` field.
fn decode_chunk_field(field: &[u8]) -> Option<proto::ServerChunk> {
    use prost::Message;
    let mut offset = 1;
    let mut length = 0usize;
    let mut shift = 0;
    loop {
        let byte = *field.get(offset)?;
        offset += 1;
        length |= ((byte & 0x7f) as usize) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    proto::ServerChunk::decode(field.get(offset..offset + length)?).ok()
}

fn heightmap_bytes(values: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 2);
    for value in values {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn task_intersects_chunk(task: &DungeonPlaceTask, chunk_x: i32, chunk_z: i32) -> bool {
    let (x1, _, z1, x2, _, z2) = task.boundaries;
    !(x2 <= chunk_x * CHUNK_SIZE
        || x1 >= (chunk_x + 1) * CHUNK_SIZE
        || z2 <= chunk_z * CHUNK_SIZE
        || z1 >= (chunk_z + 1) * CHUNK_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_chunk_field_decodes_back_to_column_data() {
        let mut blocks = vec![0i32; BLOCKS_PER_CHUNK];
        blocks[0] = 5;
        blocks[BLOCKS_PER_CHUNK - 1] = 1234;
        let wire = proto::ServerChunk {
            blocks: Some(crate::official::encode_layer(&blocks)),
            liquids: Some(crate::official::encode_layer(&vec![0; BLOCKS_PER_CHUNK])),
            block_entities: vec![proto::BlockEntity {
                classname: Some("Spawner".into()),
                pos_x: Some(522788),
                pos_y: Some(113),
                pos_z: Some(516327),
                data: Some(vec![1, 2, 3]),
            }],
            ..Default::default()
        };
        let field = packets::chunk_field(&wire);
        let chunk = decode_chunk_field(&field).expect("decodes");
        assert_eq!(
            crate::official::decode_layer(chunk.blocks.as_deref()).unwrap(),
            blocks
        );
        assert_eq!(chunk.block_entities[0].pos_x, Some(522788));
        assert_eq!(
            chunk.block_entities[0].data.as_deref(),
            Some(&[1u8, 2, 3][..])
        );
        assert_eq!(heightmap_values(&heightmap_bytes(&[7, 300])), vec![7, 300]);
    }

    fn png_chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0; 4]);
    }

    #[test]
    fn png_decode_keeps_blue_channel_through_filters() {
        // 2x2 RGB: row 0 unfiltered, row 1 with the Sub filter.
        let raw = [0u8, 1, 2, 3, 4, 5, 6, 1, 7, 8, 9, 1, 1, 1];
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        png_chunk(&mut png, b"IHDR", &ihdr);
        png_chunk(
            &mut png,
            b"IDAT",
            &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6),
        );
        png_chunk(&mut png, b"IEND", &[]);
        let (width, height, values) = super::decode_png_blue(&png).expect("decodes");
        assert_eq!((width, height), (2, 2));
        assert_eq!(values, vec![3, 6, 9, 10]);
    }

    fn block(id: i32, code: &str) -> proto::BlockType {
        proto::BlockType {
            block_id: Some(id),
            code: Some(code.to_string()),
            block_material: Some(id % 3),
            fertility: Some(id % 5),
            rain_permeable: Some(i32::from(id == 0)),
            side_solid_flags: vec![1, 1, 1, 1, 1, 1],
            replacable: Some(if id == 0 { 9999 } else { 0 }),
            ..Default::default()
        }
    }

    #[test]
    fn registry_matches_vanilla_wildcards() {
        let assets = vs_assets::AssetRegistry::from_assets(proto::ServerAssets {
            blocks: vec![
                block(0, "air"),
                block(1, "rock-granite"),
                block(2, "rock-basalt"),
                block(3, "soil-medium-normal"),
            ],
            ..Default::default()
        });
        let registry = ServerBlockRegistry::new(Arc::new(assets));
        assert_eq!(registry.id("rock-granite"), Some(1));
        assert_eq!(registry.id("game:rock-granite"), Some(1));
        assert_eq!(registry.blocks_matching("rock-*"), vec![1, 2]);
        assert!(registry.blocks_matching("water-*").is_empty());
        assert_eq!(registry.replaceable(0), 9999);
    }

    #[test]
    fn structure_block_entity_materials_are_remapped() {
        let assets = Arc::new(
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .expect("asset registry"),
        );
        let registry = ServerBlockRegistry::new(Arc::clone(&assets));
        let remaps = vs_worldgen::structures::load_schematic_remaps(std::path::Path::new(
            "../../extracted-client/assets",
        ));
        let Ok(text) = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
                "../../extracted-client/assets/survival/worldgen/schematics/surface/agricultural/common/farmer-shed3.json",
            ),
        ) else {
            return;
        };
        let mut schematic =
            vs_worldgen::schematic::BlockSchematic::from_json_with(&text, |_| false).unwrap();
        schematic.remap_legacy_codes(&remaps, &registry);
        let lookup = |code: &str| {
            let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
            registry.id(path)
        };
        let expected_cobble = registry.id("cobblestone-granite").unwrap();
        let expected_layer = registry.id("meta-blocklayer").unwrap();
        let mut saw_microblock = false;
        for angle in [0, 90, 180, 270] {
            let rotated = schematic.rotated(angle, |_| false, lookup);
            for data in rotated.block_entities.values() {
                let vs_worldgen::schematic::SchematicBlockEntityData::Tree(encoded) = data else {
                    continue;
                };
                let tree = encoded.decode();
                let Some((_, crate::treeattr::Attr::IntArray(materials))) =
                    tree.iter().find(|(key, _)| key == "materials")
                else {
                    continue;
                };
                saw_microblock = true;
                for id in materials {
                    assert!(
                        assets.block(*id).is_some(),
                        "angle {angle}: block entity material {id} is not in the asset registry"
                    );
                }
                assert!(
                    materials.contains(&expected_cobble),
                    "angle {angle}: microblock material was not remapped to cobblestone-granite: {materials:?}"
                );
                assert!(
                    materials.contains(&expected_layer),
                    "angle {angle}: microblock material was not remapped to meta-blocklayer: {materials:?}"
                );
            }
        }
        assert!(
            saw_microblock,
            "farmer-shed3 should contain microblock entities"
        );
    }

    #[test]
    fn wgen_structures_spawn_pastes_into_the_live_world() {
        let Ok(assets) =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
        else {
            return;
        };
        let assets_root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extracted-client/assets");
        let Ok(config) = load_json5::<WorldGenStructuresConfigJson>(
            &assets_root.join("survival/worldgen/structures.json"),
        ) else {
            return;
        };
        let registry: &'static ServerBlockRegistry =
            Box::leak(Box::new(ServerBlockRegistry::new(Arc::new(assets))));
        let granite = registry.id("rock-granite").expect("granite");
        let rock_types = vec![("granite".to_string(), granite)];
        let block_layers = vs_worldgen::data::block_layers();
        let gates = config
            .structures
            .iter()
            .position(|structure| structure.code == "gates")
            .expect("gates structure");
        let structures = StructureGen::new(
            config,
            &assets_root,
            registry,
            &rock_types,
            42,
            (512_000, 512_000),
            &block_layers,
        );
        let dir = std::env::temp_dir().join(format!(
            "vs-wgen-spawn-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let world = World::load(&dir, false);
        let top_rock = |_: i32, _: i32| granite;
        let mut live = LiveSchematicWorld {
            world: &world,
            registry,
            item_lookup: None,
            top_rock: &top_rock,
            map_size: (1_024_000, 256, 1_024_000),
            sea_level: 110,
            world_seed: 42,
            solids: HashMap::new(),
            fluids: HashMap::new(),
            solid_order: Vec::new(),
            fluid_order: Vec::new(),
            decors: Vec::new(),
            block_entities: Vec::new(),
            rain: HashMap::new(),
        };
        let pos = (512_000, 60, 512_000);
        let out_of_range = structures.spawn_structure(&mut live, gates, 999, 0, pos, |_, _| [0; 4]);
        assert!(out_of_range
            .unwrap_err()
            .starts_with("schematicNum is out of range: 0-"));
        let message = structures
            .spawn_structure(&mut live, gates, 0, 0, pos, |_, _| [0; 4])
            .expect("placement");
        assert!(
            message.starts_with("placing structure: common :: "),
            "{message}"
        );
        assert!(message.ends_with(" placement: Underground"), "{message}");
        let paste = live.into_paste(message);
        assert!(
            !paste.solids.is_empty(),
            "the translocator schematic places blocks"
        );
        let translocator = paste.solids.iter().any(|(_, id)| {
            registry
                .code(*id)
                .is_some_and(|code| code.contains("translocator"))
        });
        assert!(translocator, "the pasted blocks include the translocator");
        for (pos, _) in &paste.solids {
            assert!((pos.0 - 512_000).abs() < 64 && (pos.2 - 512_000).abs() < 64);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wgen_genmap_testmap_and_tree_commands() {
        let Ok(assets) =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
        else {
            return;
        };
        let mut config = <Config as clap::Parser>::parse_from(["vs-server"]);
        config.worldgen_assets =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extracted/assets");
        if !config.worldgen_assets.is_dir() {
            return;
        }
        let assets = Arc::new(assets);
        let registry: &'static (dyn BlockRegistry + Sync) =
            Box::leak(Box::new(ServerBlockRegistry::new(Arc::clone(&assets))));
        let dir = std::env::temp_dir().join(format!("vs-wgen-genmap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let world = Arc::new(World::load(&dir, false));
        let live = Arc::clone(&world);
        let mut worker = GenWorker::new(
            config,
            registry,
            assets,
            None,
            None,
            world,
            Arc::new(GenerationFlags::default()),
        )
        .expect("worker");
        let check = |name: &str, width: u32, height: u32| {
            let path = std::path::PathBuf::from(format!("map-{name}.png"));
            let bytes = std::fs::read(&path).unwrap_or_else(|_| panic!("{name} written"));
            std::fs::remove_file(&path).ok();
            assert_eq!(&bytes[16..20], &width.to_be_bytes(), "{name} width");
            assert_eq!(&bytes[20..24], &height.to_be_bytes(), "{name} height");
        };
        let genmap = |kind: &str, fac: Option<f32>, size: i32| DebugMapCommand::Genmap {
            region_x: 0,
            region_z: 0,
            kind: kind.to_string(),
            fac,
            size,
        };
        let testmap = |kind: &str, size: i32| DebugMapCommand::Testmap {
            kind: kind.to_string(),
            chunk: None,
            size,
            ore: (1.0, 1.0, 0.0),
        };
        assert_eq!(
            worker.debug_map(genmap("ore", None, 512)).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            worker.debug_map(genmap("climate", None, 512)).unwrap(),
            vec!["Climate map generated".to_string()]
        );
        check("climatemap", 512, 512);
        check("Geologic Province 1 - WobbleProvinces", 512, 512);
        check("Landforms 1 - Wobble Landforms", 512, 512);
        assert_eq!(
            worker.debug_map(genmap("upheavel", None, 64)).unwrap(),
            vec!["Upheavel map generated".to_string()]
        );
        check("upheavelmap", 64, 64);
        assert!(worker
            .debug_map(genmap("forest", None, 512))
            .unwrap_err()
            .starts_with("An Exception was thrown while executing Command: Object reference"));
        // The thrown forest genmap left `NoiseBase.Debug` set.
        assert!(worker.noise_debug);
        assert_eq!(
            worker.debug_map(testmap("forest", 512)).unwrap(),
            vec!["Forest map generated".to_string()]
        );
        check("Forest 1 - Forest", 512, 512);
        check("Climate 1 - Noise", 512, 512);
        check("Climate 2 - Perlin Wobble", 512, 512);
        assert!(!worker.noise_debug);
        assert_eq!(
            worker.debug_map(testmap("geoact", 300)).unwrap(),
            vec!["Geologic activity map generated".to_string()]
        );
        check("geoactivity", 128, 300);
        assert!(worker.noise_debug);
        worker.debug_map(testmap("wind", 512)).unwrap();
        check("Wind 1 - Wind", 512, 512);
        worker.debug_map(testmap("ore", 512)).unwrap();
        check("Ore 1 - Noise", 512, 512);
        check("Ore 1 - Perlin Wobble", 512, 512);
        worker.debug_map(testmap("landform", 512)).unwrap();
        check("Landforms 1 - Wobble Landforms", 512, 512);
        assert_eq!(
            worker.debug_map(testmap("rockstrata", 512)).unwrap(),
            vec!["Rockstrata maps generated".to_string()]
        );
        // Strata sharing a rock overwrite each other's map, as in vanilla.
        let codes: std::collections::BTreeSet<String> = vs_worldgen::data::rock_strata()
            .variants
            .iter()
            .map(|variant| short_code(&variant.blockcode))
            .collect();
        for code in codes {
            check(&format!("Rockstrata-{code}"), 512, 512);
        }
        // `/wgen tree` walks down to the first solid block and grows there.
        let soil = registry.id("soil-medium-none").expect("soil");
        let ground = (100_000, 50, 100_000);
        live.set_block(ground, soil);
        let paste = worker
            .test_tree("englishoak", 1.0, (ground.0, 80, ground.2), false)
            .expect("tree");
        assert_eq!(paste.message, "game:englishoak size 1 generated.");
        assert!(paste.solids.iter().any(|((x, y, z), id)| {
            (*x, *z) == (ground.0, ground.2)
                && *y > ground.1
                && registry
                    .code(*id)
                    .is_some_and(|code| code.starts_with("log-"))
        }));
        assert_eq!(
            worker
                .test_tree("nosuchtree", 1.0, ground, false)
                .unwrap()
                .message,
            "Cannot generate this tree, no such generator found"
        );
        assert!(worker
            .test_tree("nosuchtree", 1.0, ground, true)
            .unwrap_err()
            .contains("The given key 'game:nosuchtree' was not present in the dictionary."));
        let lineup = worker
            .test_tree("englishoak", 1.0, (ground.0, 51, ground.2), true)
            .unwrap();
        assert!(lineup.message.is_empty());
        // The 48x24x24 cleared box, with three trees grown into it.
        assert!(lineup.solids.len() >= 48 * 24 * 24);
        assert!(lineup.solids.iter().any(|(_, id)| *id != 0));
        for name in [
            "Climate 1 - Noise",
            "Climate 2 - Perlin Wobble",
            "Geologic Province 1 - WobbleProvinces",
            "Landforms 1 - Wobble Landforms",
        ] {
            std::fs::remove_file(format!("map-{name}.png")).ok();
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn wgen_region_debug_maps_write_pngs() {
        let Ok(assets) =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
        else {
            return;
        };
        let mut config = <Config as clap::Parser>::parse_from(["vs-server"]);
        config.worldgen_assets =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extracted/assets");
        if !config.worldgen_assets.is_dir() {
            return;
        }
        let assets = Arc::new(assets);
        let registry: &'static (dyn BlockRegistry + Sync) =
            Box::leak(Box::new(ServerBlockRegistry::new(Arc::clone(&assets))));
        let dir = std::env::temp_dir().join(format!("vs-wgen-debugmap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let world = Arc::new(World::load(&dir, false));
        let mut worker = GenWorker::new(
            config,
            registry,
            assets,
            None,
            None,
            world,
            Arc::new(GenerationFlags::default()),
        )
        .expect("worker");
        // Region 3,4 is unique to this test so parallel tests never collide.
        let region = |sub: &str, lerp: bool, ore: Option<&str>| DebugMapCommand::Region {
            region_x: 3,
            region_z: 4,
            sub: sub.to_string(),
            lerp,
            ore: ore.map(str::to_string),
        };
        let check = |name: &str, size: u32| {
            let path = std::path::PathBuf::from(format!("map-{name}.png"));
            let bytes = std::fs::read(&path).unwrap_or_else(|_| panic!("{name} written"));
            std::fs::remove_file(&path).ok();
            assert_eq!(&bytes[16..20], &size.to_be_bytes(), "{name} width");
        };
        assert_eq!(
            worker.debug_map(region("climate", false, None)).unwrap(),
            vec!["Original climate map generated.".to_string()]
        );
        check("climate-3-4", 20);
        assert_eq!(
            worker.debug_map(region("climate", true, None)).unwrap(),
            vec!["Lerped climate map generated.".to_string()]
        );
        check("climate-3-4-l", 512);
        worker.debug_map(region("landform", false, None)).unwrap();
        check("landform-3-4", 40);
        worker.debug_map(region("gprovi", false, None)).unwrap();
        check("geoprovince-lerped-3-4", (8 + 3 - 1) * 64);
        assert_eq!(
            worker.debug_map(region("ore", false, Some("nosuchore"))),
            Err("Mapregion does not contain an ore map for ore nosuchore".to_string())
        );
        worker.debug_map(region("ore", false, None)).unwrap();
        check("ore-limonite-3-4", 33);
        worker
            .debug_map(region("oretopdistort", false, None))
            .unwrap();
        check("oretopdistort-3-4", 260);
        assert_eq!(
            worker
                .debug_map(DebugMapCommand::Regions {
                    region_x: 3,
                    region_z: 4,
                    kind: "upheavel".to_string(),
                    radius: 1,
                    ore: None,
                })
                .unwrap(),
            vec!["upheavel map generated.".to_string()]
        );
        check("upheavels-3-4-1", 48);
        worker
            .debug_map(DebugMapCommand::Stitch {
                region_x: 3,
                region_z: 4,
            })
            .unwrap();
        check("climated-3x3-stitch", 48);
    }

    #[test]
    fn wgen_testvillage_generates_on_flat_live_terrain() {
        let Ok(assets) =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
        else {
            return;
        };
        let assets_root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extracted-client/assets");
        let (Ok(structures_config), Ok(villages_config)) = (
            load_json5::<WorldGenStructuresConfigJson>(
                &assets_root.join("survival/worldgen/structures.json"),
            ),
            load_json5::<WorldGenVillagesConfigJson>(
                &assets_root.join("survival/worldgen/villages.json"),
            ),
        ) else {
            return;
        };
        let registry: &'static ServerBlockRegistry =
            Box::leak(Box::new(ServerBlockRegistry::new(Arc::new(assets))));
        let granite = registry.id("rock-granite").expect("granite");
        let soil = registry.id("soil-medium-normal").expect("soil");
        let rock_types = vec![("granite".to_string(), granite)];
        let mut villages = VillageGen::new(
            villages_config,
            &structures_config,
            &assets_root,
            registry,
            &rock_types,
            42,
        );
        let block_layers = vs_worldgen::data::block_layers();
        let structures = StructureGen::new(
            structures_config,
            &assets_root,
            registry,
            &rock_types,
            42,
            (0, 0),
            &block_layers,
        );
        let dir = std::env::temp_dir().join(format!(
            "vs-wgen-village-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let world = World::load(&dir, false);
        let map_size_y = 256;
        let surface = 100;
        let (chunk_x, chunk_z) = (500, 500);
        let mut section_solid = Vec::new();
        for section in 0..map_size_y / CHUNK_SIZE {
            let mut cells = vec![0; BLOCKS_PER_CHUNK];
            for (cell, id) in cells.iter_mut().enumerate() {
                let y = section * CHUNK_SIZE + cell as i32 / (CHUNK_SIZE * CHUNK_SIZE);
                *id = if y < surface {
                    granite
                } else if y == surface {
                    soil
                } else {
                    0
                };
            }
            section_solid.push(Arc::<[i32]>::from(cells));
        }
        let empty: Arc<[i32]> = Arc::from(vec![0; BLOCKS_PER_CHUNK]);
        let mut column_world = ColumnWorld::new(registry, map_size_y, 110);
        column_world.map_size_x = 1_024_000;
        column_world.map_size_z = 1_024_000;
        let mut snapshots = HashMap::new();
        for cz in chunk_z - 3..=chunk_z + 3 {
            for cx in chunk_x - 3..=chunk_x + 3 {
                world.set_generated_column(
                    cx,
                    cz,
                    crate::world::GeneratedChunkData {
                        solid: section_solid.clone(),
                        fluid: vec![Arc::clone(&empty); (map_size_y / CHUNK_SIZE) as usize],
                        rain_height: vec![surface as u16; 1024],
                        terrain_height: vec![surface as u16; 1024],
                        block_entities: HashMap::new(),
                    },
                );
                if (cx, cz) == (chunk_x + 3, chunk_z + 3) {
                    // A saved block edit must show through the bulk read.
                    let pos = (cx * CHUNK_SIZE + 5, surface + 1, cz * CHUNK_SIZE + 6);
                    world.set_block(pos, granite);
                    assert_eq!(world.solid_layer(pos), granite);
                }
                let column = live_column(&world, (cx, cz), map_size_y, Some(vec![granite; 1024]));
                if (cx, cz) == (chunk_x + 3, chunk_z + 3) {
                    assert_eq!(column.get_block(5, surface + 1, 6), granite);
                }
                assert_eq!(column.get_block(3, surface, 7), soil);
                assert_eq!(column.terrain_height[0], surface as u16);
                snapshots.insert((cx, cz), (column.solid.clone(), column.fluid.clone()));
                column_world.columns.insert(
                    (cx, cz),
                    vs_worldgen::generator::GeneratedColumn {
                        column,
                        y_max: map_size_y - 1,
                        hot_springs: Vec::new(),
                        grass_rnd: LcgRandom::new(42),
                    },
                );
            }
        }
        let meta = SchematicMetaBlocks::default();
        let mut generated = Vec::new();
        let success = (0..villages.village_count() * 10).any(|attempt| {
            villages.gen_village(
                &mut column_world,
                attempt % villages.village_count(),
                chunk_x,
                chunk_z,
                (0, 0),
                structures.block_layers(),
                &meta,
                &mut generated,
            )
        });
        assert!(success, "a village fits on perfectly flat terrain");
        assert!(!generated.is_empty());
        let mut paste = StructurePaste::default();
        for (key, (solid, fluid)) in &snapshots {
            column_edits(
                &column_world.columns[key].column,
                *key,
                solid,
                fluid,
                &mut paste,
            );
        }
        assert!(paste.solids.len() > 100, "{} solids", paste.solids.len());
        for (pos, id) in &paste.solids {
            assert_ne!(world.solid_layer(*pos), *id, "only changed cells are edits");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore]
    fn scan_all_schematic_microblock_materials() {
        fn collect(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().and_then(|value| value.to_str()) == Some("json") {
                    out.push(path);
                }
            }
        }
        let assets = Arc::new(
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .expect("asset registry"),
        );
        let registry = ServerBlockRegistry::new(Arc::clone(&assets));
        let remaps = vs_worldgen::structures::load_schematic_remaps(std::path::Path::new(
            "../../extracted-client/assets",
        ));
        let lookup = |code: &str| {
            let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
            registry.id(path)
        };
        let mut files = Vec::new();
        for domain in ["game", "survival"] {
            collect(
                &std::path::Path::new("../../extracted-client/assets")
                    .join(domain)
                    .join("worldgen/schematics"),
                &mut files,
            );
        }
        let mut checked = 0usize;
        for path in files {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(mut schematic) =
                vs_worldgen::schematic::BlockSchematic::from_json_with(&text, |_| false)
            else {
                continue;
            };
            schematic.remap_legacy_codes(&remaps, &registry);
            let rotated = schematic.rotated(0, |_| false, lookup);
            for data in rotated.block_entities.values() {
                let vs_worldgen::schematic::SchematicBlockEntityData::Tree(encoded) = data else {
                    continue;
                };
                let tree = encoded.decode();
                let Some((_, crate::treeattr::Attr::IntArray(materials))) =
                    tree.iter().find(|(key, _)| key == "materials")
                else {
                    continue;
                };
                for id in materials {
                    assert!(
                        assets.block(*id).is_some(),
                        "{}: material {id} is not a registered block",
                        path.display()
                    );
                }
                checked += 1;
            }
        }
        eprintln!("checked {checked} microblock entities with valid materials");
    }

    #[test]
    fn feature_order_matches_vanilla_scheduler() {
        const EXPECTED: &str = "\
16128,16128 16127,16127 16127,16128 16127,16129 16128,16127 16128,16129 16129,16127 16129,16128
16129,16129 16126,16126 16126,16127 16126,16128 16127,16126 16128,16126 16126,16129 16126,16130
16127,16130 16128,16130 16129,16126 16129,16130 16130,16126 16130,16127 16130,16128 16130,16129
16130,16130 16125,16125 16125,16126 16125,16127 16126,16125 16127,16125 16125,16128 16125,16129
16128,16125 16129,16125 16125,16130 16125,16131 16126,16131 16127,16131 16128,16131 16129,16131
16130,16125 16130,16131 16131,16125 16131,16126 16131,16127 16131,16128 16131,16129 16131,16130
16131,16131 16125,16132 16126,16132 16127,16132 16128,16132 16129,16132 16130,16132 16131,16132
16125,16133 16126,16133 16127,16133 16128,16133 16129,16133 16130,16133 16131,16133 16125,16134
16126,16134 16127,16134 16128,16134 16129,16134 16130,16134 16131,16134 16125,16135 16126,16135
16127,16135 16128,16135 16129,16135 16130,16135 16131,16135 16125,16136 16126,16136 16127,16136
16128,16136 16129,16136 16130,16136 16131,16136 16125,16137 16126,16137 16127,16137 16128,16137
16129,16137 16130,16137 16131,16137 16125,16138 16126,16138 16127,16138 16128,16138 16129,16138
16130,16138 16131,16138 16125,16139 16126,16139 16127,16139 16128,16139 16129,16139 16130,16139
16131,16139 16132,16125 16132,16126 16132,16127 16132,16128 16132,16129 16132,16130 16132,16131
16132,16132 16132,16133 16132,16134 16132,16135 16132,16136 16132,16137 16132,16138 16132,16139
16133,16125 16133,16126 16133,16127 16133,16128 16133,16129 16133,16130 16133,16131 16133,16132
16133,16133 16133,16134 16133,16135 16133,16136 16133,16137 16133,16138 16133,16139 16134,16125
16134,16126 16134,16127 16134,16128 16134,16129 16134,16130 16134,16131 16134,16132 16134,16133
16134,16134 16134,16135 16134,16136 16134,16137 16134,16138 16134,16139 16135,16125 16135,16126
16135,16127 16135,16128 16135,16129 16135,16130 16135,16131 16135,16132 16135,16133 16135,16134
16135,16135 16135,16136 16135,16137 16135,16138 16135,16139 16136,16125 16136,16126 16136,16127
16136,16128 16136,16129 16136,16130 16136,16131 16136,16132 16136,16133 16136,16134 16136,16135
16136,16136 16136,16137 16136,16138 16136,16139 16137,16125 16137,16126 16137,16127 16137,16128
16137,16129 16137,16130 16137,16131 16137,16132 16137,16133 16137,16134 16137,16135 16137,16136
16137,16137 16137,16138 16137,16139 16138,16125 16138,16126 16138,16127 16138,16128 16138,16129
16138,16130 16138,16131 16138,16132 16138,16133 16138,16134 16138,16135 16138,16136 16138,16137
16138,16138 16138,16139 16139,16125 16139,16126 16139,16127 16139,16128 16139,16129 16139,16130
16139,16131 16139,16132 16139,16133 16139,16134 16139,16135 16139,16136 16139,16137 16139,16138
16139,16139 ";
        let expected: Vec<(i32, i32)> = EXPECTED
            .split_whitespace()
            .map(|pair| {
                let (x, z) = pair.split_once(',').unwrap();
                (x.parse().unwrap(), z.parse().unwrap())
            })
            .collect();
        let requested: Vec<(i32, i32)> = (16128..=16136)
            .flat_map(|x| (16128..=16136).map(move |z| (x, z)))
            .collect();
        let order = vanilla_feature_order(&requested, 16125, 16125, 16139, 16139);
        assert_eq!(order.len(), expected.len());
        assert_eq!(order, expected);
    }

    #[test]
    fn decor_face_index_packs_face_high_bits() {
        assert_eq!(decor_face_index(0), 0);
        assert_eq!(decor_face_index(5), 5 << 24);
        assert_eq!(decor_face_index(6), 6 << 24);
    }

    #[test]
    fn sunlight_bitsize_matches_vanilla_calc_bitsize() {
        assert_eq!(light_bitsize(0), 0);
        assert_eq!(light_bitsize(1), 1);
        assert_eq!(light_bitsize(2), 1);
        assert_eq!(light_bitsize(3), 2);
        assert_eq!(light_bitsize(4), 2);
        assert_eq!(light_bitsize(5), 3);
        assert_eq!(light_bitsize(16), 4);
        assert_eq!(light_bitsize(23), 5);
    }

    #[test]
    fn light_section_keeps_the_implicit_zero_palette_entry() {
        let light = vec![22u8; BLOCKS_PER_CHUNK];
        let (data, palette) = encode_light_section(&light);
        let palette = zstd::stream::decode_all(std::io::Cursor::new(palette)).unwrap();
        let palette: Vec<i32> = palette
            .chunks_exact(4)
            .map(|chunk| i32::from_le_bytes(chunk.try_into().unwrap()))
            .collect();
        assert_eq!(palette, vec![0, 22]);
        let data = zstd::stream::decode_all(std::io::Cursor::new(data)).unwrap();
        assert_eq!(data.len(), 4096);
        assert!(data.iter().all(|byte| *byte == 0xFF));
    }

    #[test]
    fn light_section_round_trips_through_vanilla_format() {
        let mut light = vec![0u8; BLOCKS_PER_CHUNK];
        for (index, value) in light.iter_mut().enumerate() {
            *value = (index % 23) as u8;
        }
        let (data, palette) = encode_light_section(&light);
        let data = zstd::stream::decode_all(std::io::Cursor::new(data)).unwrap();
        let palette = zstd::stream::decode_all(std::io::Cursor::new(palette)).unwrap();
        let palette: Vec<i32> = palette
            .chunks_exact(4)
            .map(|chunk| i32::from_le_bytes(chunk.try_into().unwrap()))
            .collect();
        let mut expected = vec![0];
        expected.extend((1..23).rev());
        assert_eq!(palette, expected);
        assert_eq!(data.len(), 5 * 4096);
        let mut decoded = Vec::with_capacity(BLOCKS_PER_CHUNK);
        for index in 0..BLOCKS_PER_CHUNK {
            let word = index / 32;
            let bit = index % 32;
            let mut palette_index = 0usize;
            for plane in 0..5 {
                let offset = plane * 4096 + word * 4;
                let value = u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap());
                palette_index |= (((value >> bit) & 1) as usize) << plane;
            }
            decoded.push(palette[palette_index] as u8);
        }
        assert_eq!(decoded, light);
    }

    #[test]
    fn runtime_worldgen_patches_change_deposit_rates() {
        let assets_root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extracted/assets");
        if !assets_root.is_dir() {
            return;
        }
        let patches = load_json_patches(&assets_root);
        assert!(!patches.is_empty());
        let mut config = serde_json::Map::new();
        config.insert(
            "surfaceCopperDeposits".to_string(),
            serde_json::json!("0.05"),
        );
        config.insert(
            "globalDepositSpawnRate".to_string(),
            serde_json::json!("1.6"),
        );
        let root = patched_json(
            vs_worldgen::data::deposits_json(),
            "variants",
            "worldgen/deposits/",
            &patches,
            &config,
        );
        let deposits: vs_worldgen::deposits::DepositsFile =
            serde_json::from_value(root).expect("patched deposits");
        assert!((deposits.chance_multiplier - 1.6).abs() < 1e-6);
        let surface = deposits
            .variants
            .iter()
            .find(|variant| {
                variant.code == "surfacecopper" && variant.generator.contains("disc-followsurface")
            })
            .expect("surface copper deposit");
        assert!((surface.tries_per_chunk - 0.05).abs() < 1e-6);
    }

    #[test]
    fn lore_content_false_disables_lore_block_patches() {
        let assets_root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extracted/assets");
        if !assets_root.is_dir() {
            return;
        }
        let patches = load_json_patches(&assets_root);
        let mut config = serde_json::Map::new();
        config.insert("loreContent".to_string(), serde_json::json!("false"));
        let root = patched_json(
            vs_worldgen::data::block_patches_json(),
            "patches",
            "worldgen/blockpatches/",
            &patches,
            &config,
        );
        let _patched: vs_worldgen::patches::BlockPatchConfigJson =
            serde_json::from_value(root.clone()).expect("patched block patches");
        let lore = root
            .get("patches")
            .and_then(serde_json::Value::as_array)
            .expect("block patches")
            .iter()
            .filter(|patch| {
                patch.get("_file").and_then(serde_json::Value::as_str) == Some("lorecontent.json")
            })
            .collect::<Vec<_>>();
        assert!(!lore.is_empty(), "expected lore-content block patches");
        assert!(lore
            .iter()
            .any(|patch| patch.get("chance").and_then(serde_json::Value::as_f64) == Some(0.0)));
        assert!(lore
            .iter()
            .any(|patch| patch.get("chance").and_then(serde_json::Value::as_f64) == Some(1.0)));
    }

    #[test]
    fn worldgen_chunk_packet_carries_generated_entities() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../extracted/assets/survival/worldgen/schematics/underground/small/s-art-treasury.json",
        );
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let Ok(document) = json5::from_str::<serde_json::Value>(&text) else {
            return;
        };
        let Some(data) = document
            .get("Entities")
            .and_then(serde_json::Value::as_array)
            .and_then(|entities| entities.first())
            .and_then(serde_json::Value::as_str)
        else {
            return;
        };
        let assets = vs_assets::AssetRegistry::from_assets(proto::ServerAssets {
            blocks: vec![block(0, "air")],
            ..Default::default()
        });
        let mut column = ChunkColumn::new(256);
        column.add_entity((512_000, 100, 512_000), data);
        let mut unknown = HashSet::new();
        let mut meta = HashSet::new();
        let mut seen = vec![0u32; 8];
        let (wire, save_entities) = GenWorker::encode_chunk(
            &assets,
            (16_000, 3, 16_000),
            &column,
            None,
            0,
            0,
            &mut unknown,
            &mut meta,
            &mut seen,
            1,
            42,
        );
        assert_eq!(
            wire.entities.len(),
            1,
            "chunk should carry the schematic entity"
        );
        assert_eq!(save_entities.len(), 1);
        let expected = prepare_schematic_entity(data, (512_000, 100, 512_000), 42, 0).unwrap();
        assert_eq!(wire.entities[0].entity_id, Some(expected.entity_id));
    }

    #[test]
    fn lore_content_false_disables_structures_and_villages() {
        let assets_root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extracted/assets");
        if !assets_root.is_dir() {
            return;
        }
        let patches = load_json_patches(&assets_root);
        let mut config = serde_json::Map::new();
        config.insert("loreContent".to_string(), serde_json::json!("false"));
        let structures: vs_worldgen::structures::WorldGenStructuresConfigJson = load_patched_json5(
            &assets_root.join("survival/worldgen/structures.json"),
            "structures",
            "worldgen/structures",
            &patches,
            &config,
        )
        .expect("patched structures");
        assert_eq!(structures.chance_multiplier, 0.0);
        let villages: vs_worldgen::villages::WorldGenVillagesConfigJson = load_patched_json5(
            &assets_root.join("survival/worldgen/villages.json"),
            "villages",
            "worldgen/villages",
            &patches,
            &config,
        )
        .expect("patched villages");
        assert_eq!(villages.chance_multiplier, 0.0);
    }

    #[test]
    fn schematic_entities_are_moved_into_world_space_and_client_layout() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../extracted/assets/survival/worldgen/schematics/underground/small/s-art-treasury.json",
        );
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let Ok(document) = json5::from_str::<serde_json::Value>(&text) else {
            return;
        };
        let Some(data) = document
            .get("Entities")
            .and_then(serde_json::Value::as_array)
            .and_then(|entities| entities.first())
            .and_then(serde_json::Value::as_str)
        else {
            return;
        };
        let entity = prepare_schematic_entity(data, (512_000, 100, 512_000), 42, 0)
            .expect("schematic entity");
        assert!(!entity.code.is_empty());
        assert!(!entity.class_name.is_empty());
        assert!(entity.entity_id >= 5_000_000_000);
        assert_eq!(
            i64::from_le_bytes(entity.client[..8].try_into().unwrap()),
            entity.entity_id
        );
        // The client tree starts after the 8-byte entity id; the position
        // follows the watched tree.
        let (_, client_tree_len) =
            crate::treeattr::decode(&entity.client[8..]).expect("client tree");
        let position = 8 + client_tree_len;
        let x = f64::from_le_bytes(entity.client[position..position + 8].try_into().unwrap());
        let y = f64::from_le_bytes(
            entity.client[position + 8..position + 16]
                .try_into()
                .unwrap(),
        );
        let z = f64::from_le_bytes(
            entity.client[position + 16..position + 24]
                .try_into()
                .unwrap(),
        );
        assert!(x >= 512_000.0 && x < 512_100.0, "{x}");
        assert!(y >= 100.0 && y < 200.0, "{y}");
        assert!(z >= 512_000.0 && z < 512_100.0, "{z}");
        assert!(entity.save.len() > 16 && entity.client.len() > 16);
    }
}

/// Fallback sunlight for a section whose per-block light map is missing.
/// Matches the old surface model so a chunk can never render pitch black just
/// because the lighting pass did not include it.
fn fallback_light_section(column: &ChunkColumn, base_y: i32) -> (Vec<u8>, Vec<u8>) {
    let mut bits = vec![0u8; BLOCKS_PER_CHUNK / 8];
    for ly in 0..CHUNK_SIZE {
        let y = base_y + ly;
        for z in 0..CHUNK_SIZE {
            for x in 0..CHUNK_SIZE {
                let index = ((ly * CHUNK_SIZE + z) * CHUNK_SIZE + x) as usize;
                let column_index = (z * CHUNK_SIZE + x) as usize;
                let surface = column.rain_height[column_index]
                    .max(column.terrain_height[column_index]) as i32;
                if y >= surface.saturating_sub(8) || y > surface {
                    bits[index / 8] |= 1 << (index % 8);
                }
            }
        }
    }
    let light = zstd::bulk::compress(&bits, -3).unwrap_or_default();
    let mut palette = Vec::with_capacity(8);
    palette.extend_from_slice(&0i32.to_le_bytes());
    palette.extend_from_slice(&22i32.to_le_bytes());
    let light_sat = zstd::bulk::compress(&palette, -3).unwrap_or_default();
    (light, light_sat)
}

/// `ChunkDataLayer.CalcBitsize`: number of palette-index bits for a palette.
fn light_bitsize(palette_count: usize) -> usize {
    if palette_count <= 1 {
        return palette_count;
    }
    (usize::BITS - (palette_count - 1).leading_zeros()) as usize
}

/// `ChunkDataLayer.CompressSeparate` for one 32x32x32 sunlight section.
pub(crate) fn encode_light_section(light: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut present = [false; 32];
    for &value in light {
        present[(value as usize).min(31)] = true;
    }
    // Vanilla's `ChunkDataLayer` palette always reserves index 0 for zero.
    // A section with a single non-zero value (for example clear sky at sun
    // level 22) must therefore carry [0, value], not [value]. With a one-entry
    // palette the client's `DecompressSeparate` selects `GetFromBits0`, which
    // returns 0 for every cell and renders whole sections black.
    let mut palette = vec![0i32];
    palette.extend(
        (1..32)
            .rev()
            .filter(|value| present[*value])
            .map(|value| value as i32),
    );
    let bitsize = light_bitsize(palette.len());
    let mut index_of = [0u8; 32];
    for (index, value) in palette.iter().enumerate() {
        index_of[*value as usize] = index as u8;
    }
    let mut words = vec![0u32; bitsize * 1024];
    for (index, &value) in light.iter().enumerate() {
        let palette_index = index_of[value as usize] as u32;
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

fn report_block_id(
    assets: &vs_assets::AssetRegistry,
    id: i32,
    unknown_blocks: &mut HashSet<i32>,
    meta_blocks: &mut HashSet<String>,
) {
    if id == 0 {
        return;
    }
    match assets.block(id) {
        Some(block) => {
            if let Some(code) = block.code.as_deref() {
                if code.starts_with("meta-") && meta_blocks.insert(code.to_string()) {
                    tracing::warn!("worldgen still contains meta block {code}");
                }
            }
        }
        None => {
            if unknown_blocks.insert(id) {
                tracing::warn!("worldgen references unknown block id {id}");
            }
        }
    }
}

/// `DecorBits.FaceAndSubpositionToIndex`.
pub(crate) fn decor_face_index(face_and_subposition: i32) -> i32 {
    let mut sub_position = face_and_subposition / 6;
    let rotation = (sub_position >> 12) & 7;
    sub_position &= 0xFFF;
    let face = face_and_subposition % 6;
    let (face_index, sub_index) = if sub_position < 256 {
        (face + (sub_position & 0x1F) * 6, sub_position & 0xE0)
    } else {
        (face + 192, 224)
    };
    (face_index << 24) + ((sub_index + rotation) << 16)
}
