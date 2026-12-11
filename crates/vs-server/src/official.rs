//! Read-only loader for official Vintage Story save games (`.vcdbs`).
//!
//! Official saves are SQLite databases. The `gamedata` table contains a
//! protobuf-net `SaveGame`, and the `chunk` table contains protobuf-net
//! `ServerChunk` records. The saved block/light/liquid byte arrays use the
//! same compressed layer format that is sent to clients, so they can be
//! reused directly in `Packet_ServerChunk`; the block layer is additionally
//! decoded for server-side collision and block interaction.
//!
//! `mapchunk`/`mapregion` rows are decoded into the client map packets, and
//! `playerdata` rows are imported for players the Rust world has not seen yet
//! (spawn point, game mode, move speed and player inventories).
//!
//! Saved non-player entities and block entities are imported as well.
//!
//! Chunks written with chunk data version 0 (deflate, flat `ushort` arrays)
//! or 1 are upgraded like `ServerChunk.UpdateForVersion` on load.
//!
//! Chunks of every dimension are loaded under their internal chunk Y
//! (`cy + dimension * 1024`); entities of the normal world and the
//! timeswitch past keep their internal Y.
//!
//! missing feature: mini-dimension (WorldEdit/vehicle) entities and modded
//! block/item classes are not imported. See `docs/missing-features.md`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{bail, Context, Result};
use prost::Message;
use rusqlite::{params, Connection, OpenFlags};
use tracing::{debug, info, warn};
use vs_assets::AssetRegistry;
use vs_proto as proto;

#[cfg(test)]
use crate::flatworld;
use crate::packets;
use crate::survival::SurvivalState;
use crate::treeattr;
use crate::world::{PlayerInventory, Position, ReinforcementState, SavedCharacter, World};

pub type ChunkKey = (i32, i32, i32);

const CHUNK_SIZE: i32 = 32;
const BLOCKS_PER_CHUNK: usize = 32 * 32 * 32;
const MAX_CACHE_CHUNKS: usize = 1024;
const MAX_MAP_CACHE: usize = 4096;
/// Official server reads chunks from a surprisingly small connection pool.
/// A handful of read-only handles keeps join/chunk loading from serializing on
/// one mutex without opening a database handle per chunk.
const READ_CONNECTIONS: usize = 4;
const DEFAULT_MAP_SIZE_X: i32 = 1_024_000;
const DEFAULT_MAP_SIZE_Y: i32 = 256;
const DEFAULT_MAP_SIZE_Z: i32 = 1_024_000;

#[derive(Debug, Clone, Default)]
pub struct OfficialSaveInfo {
    pub map_size_x: i32,
    pub map_size_y: i32,
    pub map_size_z: i32,
    pub seed: Option<i32>,
    pub total_seconds: Option<i64>,
    pub total_seconds_start: Option<i64>,
    pub savegame_identifier: Option<String>,
    pub last_saved_game_version: Option<String>,
    pub world_name: Option<String>,
    pub play_style: Option<String>,
    pub world_config: Vec<u8>,
    pub hours_per_day: f32,
    pub default_spawn: Option<(i32, Option<i32>, i32)>,
    pub land_claims: Vec<crate::claims::Claim>,
}

/// A persisted `StoryStructureLocation` from `SaveGame` moddata.
#[derive(Debug, Clone, Default)]
pub struct StoryLocationInfo {
    pub code: String,
    pub center: (i32, i32, i32),
    pub location: (i32, i32, i32, i32, i32, i32),
    pub landform_radius: i32,
    pub generation_radius: Option<i32>,
    pub dir_x: i32,
    pub worldgen_height: Option<i32>,
    pub rock_block_code: Option<String>,
    pub did_generate: bool,
    pub skip_generation_flags: HashMap<i32, i32>,
    /// `StoryStructureLocation.DidGenerateAdditional` (timeswitch past).
    pub did_generate_additional: bool,
    /// `StoryStructureLocation.SchematicsSpawned`.
    pub schematics_spawned: HashMap<String, i32>,
}

#[derive(Debug, Clone, Default)]
pub struct OfficialPlayerData {
    pub spawn: Option<(i32, Option<i32>, i32)>,
    /// Last entity position (x, y, z, yaw, pitch) from `EntityPlayerSerialized`.
    pub join_position: Option<Position>,
    pub character: Option<SavedCharacter>,
    pub game_mode: Option<i32>,
    pub move_speed: Option<f32>,
    pub active_slot: Option<i32>,
    pub inventories: HashMap<String, Vec<u8>>,
    /// Hunger, temperature, wetness, stability and current health from the
    /// saved player entity.
    pub survival: Option<SurvivalState>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ImportStats {
    pub players: usize,
    pub inventories: usize,
    pub spawns: usize,
    pub game_modes: usize,
    pub move_speeds: usize,
    pub characters: usize,
    pub survivals: usize,
    pub positions: usize,
}

#[derive(Debug, Clone)]
struct IdRemap {
    ids: Vec<i32>,
    fallback: i32,
    identity: bool,
    /// local id -> save id, built alongside `ids`.
    inverse: Vec<i32>,
}

impl IdRemap {
    fn identity() -> Self {
        Self {
            ids: Vec::new(),
            fallback: 0,
            identity: true,
            inverse: Vec::new(),
        }
    }

    fn map(&self, id: i32) -> i32 {
        if self.identity {
            return id;
        }
        if id < 0 {
            return self.fallback;
        }
        self.ids.get(id as usize).copied().unwrap_or(self.fallback)
    }

    fn inverse(&self, local_id: i32) -> i32 {
        if self.identity {
            return local_id;
        }
        if local_id < 0 {
            return 0;
        }
        self.inverse
            .get(local_id as usize)
            .copied()
            .unwrap_or(local_id)
    }
}

#[derive(Clone, Copy)]
enum Layer {
    Merged,
    Solid,
    Fluid,
}

pub struct OfficialChunk {
    pub field: Arc<[u8]>,
    /// Solid block layer merged with the fluid layer for live collision.
    pub blocks: Arc<[i32]>,
    /// Original solid block layer (fluids stay in their own layer).
    pub solid_blocks: Arc<[i32]>,
    /// Original fluid layer in local block ids.
    pub fluid_blocks: Arc<[i32]>,
    /// Decor positions/ids exactly as forwarded in the chunk field. The server
    /// keeps these so decor breaking can send an updated `SetDecors` packet.
    pub decor_pos: Vec<i32>,
    pub decor_ids: Vec<i32>,
    /// Block entities decoded from the save. Kept so server systems can
    /// reconstruct state that is not persisted by the Rust world (for
    /// example knapping surfaces placed in the official save).
    pub block_entities: Vec<proto::BlockEntity>,
    /// `reinforcements` chunk moddata decoded into world positions. The save
    /// stores these in a per-chunk protobuf dictionary keyed by a packed
    /// local index; the Rust world imports each chunk once.
    pub reinforcements: Vec<((i32, i32, i32), ReinforcementState)>,
    /// Saved per-block sunlight (`ChunkData` light layer, low 5 bits), when
    /// the save carries a light layer for this chunk.
    pub sunlight: Option<Arc<[u8]>>,
}

/// One entity decoded from the official save's chunk entity list.
#[derive(Debug, Clone)]
pub struct ImportedEntity {
    /// Original save entity id.
    pub entity_id: i64,
    /// Entity code (`pig-eurasian-adult-male`, `drifter-normal`, `item`, ...).
    pub code: String,
    /// .NET entity class name (`EntityAgent`, `EntityProjectile`, ...).
    pub class_name: String,
    pub position: Position,
    pub motion: (f64, f64, f64),
    pub health: f32,
    pub alive: bool,
    /// Item stack for `EntityItem` entries.
    pub stack: Option<proto::ItemStack>,
    /// Projectile stack for `EntityProjectile`/`EntityThrownItem`.
    pub projectile_stack: Option<proto::ItemStack>,
    /// Encoded watched-attribute tree (ids already remapped).
    pub attributes: Option<Vec<u8>>,
    /// Seconds the entity has existed. The official save stores network ticks,
    /// not entity age; imported entities restart their lifetime.
    pub age_seconds: f64,
    /// Complete original `ServerChunk.EntitiesSerialized` entry. Kept so
    /// unsupported/dead entity classes round-trip through the save unchanged.
    pub raw: Vec<u8>,
    /// Byte range of the watched-attribute tree inside `raw`.
    pub tree_offset: usize,
    pub tree_len: usize,
}

struct CacheState {
    entries: HashMap<ChunkKey, Arc<OfficialChunk>>,
    order: VecDeque<ChunkKey>,
}

pub struct OfficialWorld {
    path: PathBuf,
    info: OfficialSaveInfo,
    connections: Vec<Mutex<Connection>>,
    next_connection: AtomicUsize,
    chunks: RwLock<CacheState>,
    chunk_keys: RwLock<HashSet<ChunkKey>>,
    chunk_columns: RwLock<HashSet<(i32, i32)>>,
    has_map_chunks: bool,
    has_map_regions: bool,
    has_player_data: bool,
    block_remap: IdRemap,
    item_remap: IdRemap,
    /// Local block ids that belong in the save's liquid layer.
    fluid_ids: HashSet<i32>,
    /// `BlockChunkDataLayer.UpdateToFluidsLayer` actions for chunks saved
    /// before chunk data version 2, keyed by local block id.
    fluid_upgrades: HashMap<i32, FluidUpgrade>,
    /// Local block ids whose `SideSolid.SidesAndBase` is true, matching the
    /// vanilla `Block.DisplacesLiquids` check used when a solid block is set.
    full_solid_ids: HashSet<i32>,
    /// Local block ids that can own a block entity.
    block_entity_ids: HashSet<i32>,
    map_chunks: RwLock<HashMap<(i32, i32), Option<proto::ServerMapChunk>>>,
    map_regions: RwLock<HashMap<(i32, i32), Option<proto::MapRegion>>>,
    region_generation: RwLock<HashMap<(i32, i32), Option<Arc<SavedRegionGeneration>>>>,
    climate_maps: RwLock<HashMap<(i32, i32), Option<Arc<ClimateMap>>>>,
}

#[derive(Debug)]
struct ClimateMap {
    data: Arc<[i32]>,
    size: i32,
    top_left_padding: i32,
    bottom_right_padding: i32,
}

/// Worldgen climate sampled from a saved MapRegion's climate map.
#[derive(Debug, Clone, Copy)]
pub struct ClimateSample {
    /// Yearly average temperature in degrees Celsius at the requested height.
    pub worldgen_temperature: f32,
    /// Rainfall, 0..1, at the requested height.
    pub rainfall: f32,
}

#[derive(Clone, PartialEq, Message)]
struct SaveGameProto {
    #[prost(int32, optional, tag = "1")]
    map_size_x: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    map_size_y: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    map_size_z: Option<i32>,
    #[prost(int32, optional, tag = "7")]
    seed: Option<i32>,
    #[prost(int64, optional, tag = "12")]
    total_game_seconds: Option<i64>,
    #[prost(int64, optional, tag = "38")]
    total_game_seconds_start: Option<i64>,
    #[prost(float, optional, tag = "25")]
    hours_per_day: Option<f32>,
    #[prost(bytes = "vec", optional, tag = "31")]
    world_config: Option<Vec<u8>>,
    #[prost(string, optional, tag = "13")]
    world_name: Option<String>,
    #[prost(string, optional, tag = "21")]
    last_saved_game_version: Option<String>,
    #[prost(string, optional, tag = "29")]
    play_style: Option<String>,
    #[prost(string, optional, tag = "34")]
    savegame_identifier: Option<String>,
    #[prost(message, repeated, tag = "11")]
    mod_data: Vec<ChunkModEntry>,
    #[prost(message, repeated, tag = "27")]
    land_claims: Vec<LandClaimProto>,
    #[prost(message, optional, tag = "40")]
    default_spawn: Option<PlayerSpawnProto>,
}

#[derive(Clone, PartialEq, Message)]
struct LandClaimProto {
    #[prost(message, repeated, tag = "1")]
    areas: Vec<CuboidiProto>,
    #[prost(int32, optional, tag = "2")]
    protection_level: Option<i32>,
    #[prost(string, optional, tag = "4")]
    owner_uid: Option<String>,
    #[prost(string, optional, tag = "6")]
    owner_name: Option<String>,
    #[prost(string, optional, tag = "7")]
    description: Option<String>,
    #[prost(map = "string, int32", tag = "9")]
    permitted: HashMap<String, i32>,
    #[prost(map = "string, string", tag = "10")]
    permitted_names: HashMap<String, String>,
    #[prost(bool, optional, tag = "11")]
    allow_use_everyone: Option<bool>,
    #[prost(bool, optional, tag = "12")]
    allow_traverse_everyone: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct CuboidiProto {
    #[prost(int32, optional, tag = "1")]
    x1: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    y1: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    z1: Option<i32>,
    #[prost(int32, optional, tag = "4")]
    x2: Option<i32>,
    #[prost(int32, optional, tag = "5")]
    y2: Option<i32>,
    #[prost(int32, optional, tag = "6")]
    z2: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct PlayerSpawnProto {
    #[prost(int32, optional, tag = "1")]
    x: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    y: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    z: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct ChunkModEntry {
    #[prost(string, optional, tag = "1")]
    pub(crate) key: Option<String>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub(crate) value: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct SavedCodeEntry {
    #[prost(int32, optional, tag = "1")]
    id: Option<i32>,
    #[prost(string, optional, tag = "2")]
    code: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct SavedCodeMap {
    #[prost(message, repeated, tag = "1")]
    entries: Vec<SavedCodeEntry>,
}

#[derive(Clone, PartialEq, Message)]
struct SaveChunkProto {
    #[prost(bytes = "vec", optional, tag = "1")]
    blocks: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "2")]
    light: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "3")]
    light_sat: Option<Vec<u8>>,
    #[prost(uint32, optional, tag = "5")]
    entities_count: Option<u32>,
    #[prost(bytes = "vec", repeated, tag = "6")]
    entities: Vec<Vec<u8>>,
    #[prost(uint32, optional, tag = "7")]
    block_entities_count: Option<u32>,
    #[prost(bytes = "vec", repeated, tag = "8")]
    block_entities: Vec<Vec<u8>>,
    #[prost(message, repeated, tag = "9")]
    moddata: Vec<ChunkModEntry>,
    #[prost(int32, repeated, packed = "false", tag = "10")]
    light_positions: Vec<i32>,
    #[prost(bool, optional, tag = "13")]
    empty_before_save: Option<bool>,
    #[prost(bytes = "vec", optional, tag = "14")]
    decors: Option<Vec<u8>>,
    #[prost(int32, optional, tag = "15")]
    saved_compression_version: Option<i32>,
    #[prost(bytes = "vec", optional, tag = "16")]
    liquids: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct SavedMapChunkProto {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub(crate) moddata: Option<Vec<u8>>,
    #[prost(uint32, repeated, packed = "false", tag = "3")]
    pub(crate) rain_height_map: Vec<u32>,
    #[prost(uint32, repeated, packed = "false", tag = "7")]
    pub(crate) terrain_height_map: Vec<u32>,
    #[prost(uint32, optional, tag = "10")]
    pub(crate) ymax: Option<u32>,
    #[prost(float, repeated, packed = "true", tag = "18")]
    pub(crate) snow_accum: Vec<f32>,
}

#[derive(Clone, PartialEq, Message)]
struct SavedIntMapProto {
    #[prost(int32, repeated, packed = "true", tag = "1")]
    data: Vec<i32>,
    #[prost(int32, optional, tag = "2")]
    size: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    top_left_padding: Option<i32>,
    #[prost(int32, optional, tag = "4")]
    bottom_right_padding: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct SavedStoryLocationsProto {
    #[prost(message, repeated, tag = "1")]
    entries: Vec<SavedStoryLocationEntry>,
}

#[derive(Clone, PartialEq, Message)]
struct SavedStoryLocationEntry {
    #[prost(string, optional, tag = "1")]
    key: Option<String>,
    #[prost(message, optional, tag = "2")]
    value: Option<SavedStoryLocation>,
}

#[derive(Clone, PartialEq, Message)]
struct SavedStoryLocation {
    #[prost(string, optional, tag = "1")]
    code: Option<String>,
    #[prost(message, optional, tag = "2")]
    center_pos: Option<SavedBlockPos>,
    #[prost(bool, optional, tag = "3")]
    did_generate: Option<bool>,
    #[prost(message, optional, tag = "4")]
    location: Option<CuboidiProto>,
    #[prost(int32, optional, tag = "5")]
    landform_radius: Option<i32>,
    #[prost(int32, optional, tag = "6")]
    generation_radius: Option<i32>,
    #[prost(int32, optional, tag = "7")]
    dir_x: Option<i32>,
    #[prost(int32, optional, tag = "8")]
    worldgen_height: Option<i32>,
    #[prost(string, optional, tag = "9")]
    rock_block_code: Option<String>,
    #[prost(map = "int32, int32", tag = "10")]
    skip_generation_flags: HashMap<i32, i32>,
    #[prost(bool, optional, tag = "11")]
    did_generate_additional: Option<bool>,
    #[prost(map = "string, int32", tag = "12")]
    schematics_spawned: HashMap<String, i32>,
}

#[derive(Clone, PartialEq, Message)]
struct SavedBlockPos {
    #[prost(int32, optional, tag = "1")]
    x: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    y: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    z: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct SavedMapRegionProto {
    #[prost(message, optional, tag = "1")]
    landform_map: Option<SavedIntMapProto>,
    #[prost(message, optional, tag = "2")]
    forest_map: Option<SavedIntMapProto>,
    #[prost(message, optional, tag = "3")]
    climate_map: Option<SavedIntMapProto>,
    #[prost(message, optional, tag = "4")]
    geologic_province_map: Option<SavedIntMapProto>,
    #[prost(message, optional, tag = "5")]
    bush_map: Option<SavedIntMapProto>,
    #[prost(message, optional, tag = "6")]
    biome_map: Option<SavedIntMapProto>,
    #[prost(map = "string, message", tag = "8")]
    ore_maps: HashMap<String, SavedIntMapProto>,
    #[prost(message, repeated, tag = "9")]
    mod_data: Vec<ChunkModEntry>,
    #[prost(message, repeated, tag = "11")]
    generated_structures: Vec<SavedGeneratedStructureProto>,
    #[prost(message, repeated, tag = "12")]
    rock_strata: Vec<SavedIntMapProto>,
    #[prost(message, optional, tag = "13")]
    ore_map_vertical_distort_top: Option<SavedIntMapProto>,
    #[prost(message, optional, tag = "14")]
    ore_map_vertical_distort_bottom: Option<SavedIntMapProto>,
    #[prost(message, optional, tag = "15")]
    beach_map: Option<SavedIntMapProto>,
    #[prost(map = "string, message", tag = "16")]
    block_patch_maps: HashMap<String, SavedIntMapProto>,
    #[prost(message, optional, tag = "17")]
    upheaval_map: Option<SavedIntMapProto>,
    #[prost(message, optional, tag = "18")]
    ocean_map: Option<SavedIntMapProto>,
    #[prost(int32, optional, tag = "19")]
    worldgen_version: Option<i32>,
    #[prost(string, optional, tag = "20")]
    created_game_version: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct SavedCuboidiProto {
    #[prost(int32, optional, tag = "1")]
    x1: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    y1: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    z1: Option<i32>,
    #[prost(int32, optional, tag = "4")]
    x2: Option<i32>,
    #[prost(int32, optional, tag = "5")]
    y2: Option<i32>,
    #[prost(int32, optional, tag = "6")]
    z2: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct SavedGeneratedStructureProto {
    #[prost(string, optional, tag = "1")]
    code: Option<String>,
    #[prost(string, optional, tag = "2")]
    group: Option<String>,
    #[prost(message, optional, tag = "3")]
    location: Option<SavedCuboidiProto>,
    #[prost(bool, optional, tag = "4")]
    suppress_rivulets: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    suppress_trees_and_shrubs: Option<bool>,
}

/// Raw map data from a saved `ServerMapRegion`.
#[derive(Debug, Clone)]
pub struct SavedRegionMap {
    pub data: Vec<i32>,
    pub size: i32,
    pub top_left_padding: i32,
    pub bottom_right_padding: i32,
}

impl SavedRegionMap {
    fn from_proto(map: &SavedIntMapProto) -> Self {
        // Map data is a block-independent integer layer. The save's runtime
        // block ids are not stored here, so no remap is needed.
        Self {
            data: map.data.clone(),
            size: map.size.unwrap_or(0),
            top_left_padding: map.top_left_padding.unwrap_or(0),
            bottom_right_padding: map.bottom_right_padding.unwrap_or(0),
        }
    }
}

/// A generated structure row stored in a saved map region.
#[derive(Debug, Clone)]
pub struct SavedGeneratedStructure {
    pub code: String,
    pub group: Option<String>,
    pub x1: i32,
    pub y1: i32,
    pub z1: i32,
    pub x2: i32,
    pub y2: i32,
    pub z2: i32,
    pub suppress_rivulets: bool,
    pub suppress_trees_and_shrubs: bool,
}

/// Saved generation data for one map region. `None` maps mean the save did
/// not persist that layer (older saves); callers fall back to generation.
#[derive(Debug, Clone, Default)]
pub struct SavedRegionGeneration {
    pub landform: Option<SavedRegionMap>,
    pub forest: Option<SavedRegionMap>,
    pub climate: Option<SavedRegionMap>,
    pub geologic_province: Option<SavedRegionMap>,
    pub bush: Option<SavedRegionMap>,
    pub biome: Option<SavedRegionMap>,
    pub beach: Option<SavedRegionMap>,
    pub upheaval: Option<SavedRegionMap>,
    pub ocean: Option<SavedRegionMap>,
    pub rock_strata: Vec<SavedRegionMap>,
    pub ore_maps: HashMap<String, SavedRegionMap>,
    pub ore_map_vertical_distort_top: Option<SavedRegionMap>,
    pub ore_map_vertical_distort_bottom: Option<SavedRegionMap>,
    pub generated_structures: Vec<SavedGeneratedStructure>,
    pub block_patch_maps: HashMap<String, SavedRegionMap>,
    pub worldgen_version: Option<i32>,
    pub created_game_version: Option<String>,
}

fn saved_map_to_proto(map: &SavedRegionMap) -> SavedIntMapProto {
    SavedIntMapProto {
        data: map.data.clone(),
        size: Some(map.size),
        top_left_padding: Some(map.top_left_padding),
        bottom_right_padding: Some(map.bottom_right_padding),
    }
}

/// Encode a map-region row for a region generated by this server. It contains
/// the same layers vanilla stores, so later chunks (and a vanilla server using
/// the same save) see a consistent region.
fn generated_structure_proto(structure: &SavedGeneratedStructure) -> SavedGeneratedStructureProto {
    SavedGeneratedStructureProto {
        code: Some(structure.code.clone()),
        group: structure.group.clone(),
        location: Some(SavedCuboidiProto {
            x1: Some(structure.x1),
            y1: Some(structure.y1),
            z1: Some(structure.z1),
            x2: Some(structure.x2),
            y2: Some(structure.y2),
            z2: Some(structure.z2),
        }),
        suppress_rivulets: Some(structure.suppress_rivulets),
        suppress_trees_and_shrubs: Some(structure.suppress_trees_and_shrubs),
    }
}

/// One `ServerMapRegion.GeneratedStructures` element.
pub(crate) fn encode_generated_structure(structure: &SavedGeneratedStructure) -> Vec<u8> {
    use prost::Message;
    generated_structure_proto(structure).encode_to_vec()
}

/// `(code, X1, Y1, Z1)` of an encoded `GeneratedStructure`.
pub(crate) fn generated_structure_key(data: &[u8]) -> Option<(String, i32, i32, i32)> {
    use prost::Message;
    let proto = SavedGeneratedStructureProto::decode(data).ok()?;
    let loc = proto.location.unwrap_or_default();
    Some((
        proto.code.unwrap_or_default(),
        loc.x1.unwrap_or(0),
        loc.y1.unwrap_or(0),
        loc.z1.unwrap_or(0),
    ))
}

/// protobuf-net root `List<Vec3i>`: repeated field 1 of `Vec3i { X=1, Y=2, Z=3 }`.
#[derive(Clone, PartialEq, Message)]
struct Vec3iListProto {
    #[prost(message, repeated, tag = "1")]
    items: Vec<Vec3iProto>,
}

#[derive(Clone, PartialEq, Message)]
struct Vec3iProto {
    #[prost(int32, tag = "1")]
    x: i32,
    #[prost(int32, tag = "2")]
    y: i32,
    #[prost(int32, tag = "3")]
    z: i32,
}

/// protobuf-net root `int[]`.
#[derive(Clone, PartialEq, Message)]
struct IntArrayProto {
    #[prost(int32, repeated, packed = "false", tag = "1")]
    items: Vec<i32>,
}

pub(crate) fn decode_vec3i_list(data: &[u8]) -> Vec<(i32, i32, i32)> {
    use prost::Message;
    Vec3iListProto::decode(data)
        .map(|list| list.items.into_iter().map(|v| (v.x, v.y, v.z)).collect())
        .unwrap_or_default()
}

pub(crate) fn encode_vec3i_list(items: &[(i32, i32, i32)]) -> Vec<u8> {
    use prost::Message;
    Vec3iListProto {
        items: items
            .iter()
            .map(|&(x, y, z)| Vec3iProto { x, y, z })
            .collect(),
    }
    .encode_to_vec()
}

pub(crate) fn decode_int_array(data: &[u8]) -> Vec<i32> {
    use prost::Message;
    IntArrayProto::decode(data)
        .map(|array| array.items)
        .unwrap_or_default()
}

/// Sample a region climate map at a world position. The map stores packed
/// RGB bytes: temperature in red, rainfall in green.
pub(crate) fn sample_climate_map(
    data: &[i32],
    size: i32,
    top_left_padding: i32,
    bottom_right_padding: i32,
    x: i32,
    y: i32,
    z: i32,
) -> Option<ClimateSample> {
    const REGION_SIZE: i32 = 512;
    const SEA_LEVEL: i32 = 110;
    let region_x = x.div_euclid(REGION_SIZE);
    let region_z = z.div_euclid(REGION_SIZE);
    let inner = size - top_left_padding - bottom_right_padding;
    if inner <= 1 || data.len() < size as usize * size as usize {
        return None;
    }
    // `IntDataMap2D.GetUnpaddedColorLerpedForNormalizedPos`: the normalized
    // in-region coordinate is multiplied by the unpadded size and the two
    // neighbouring cells (including the right/bottom padding) are used.
    let local_x = x - region_x * REGION_SIZE;
    let local_z = z - region_z * REGION_SIZE;
    let fx = (local_x as f32 / REGION_SIZE as f32) * inner as f32;
    let fz = (local_z as f32 / REGION_SIZE as f32) * inner as f32;
    let ix = fx as i32;
    let iz = fz as i32;
    let tx = fx - ix as f32;
    let tz = fz - iz as f32;
    let index = |px: i32, pz: i32| -> i32 {
        let offset = (pz + top_left_padding) * size + px + top_left_padding;
        data.get(offset as usize).copied().unwrap_or(0)
    };
    // `GameMath.BiLerpRgbColor` interpolates each byte and truncates the
    // final value to int.
    let sample_channel = |shift: i32| -> i32 {
        let channel = |color: i32| ((color >> shift) & 0xFF) as f32;
        let c00 = channel(index(ix, iz));
        let c10 = channel(index(ix + 1, iz));
        let c01 = channel(index(ix, iz + 1));
        let c11 = channel(index(ix + 1, iz + 1));
        let top = c00 + (c10 - c00) * tx;
        let bottom = c01 + (c11 - c01) * tx;
        (top + (bottom - top) * tz) as i32
    };
    let temp_byte = sample_channel(16);
    let rain_byte = sample_channel(8);
    let height = (y - SEA_LEVEL) as f32;
    let temperature = (temp_byte as f32 / 4.25 - 20.0 - height / (1.5 * 4.25)).clamp(-20.0, 40.0);
    let rain =
        (rain_byte + (y - SEA_LEVEL) / 2 + 5 * (8 + SEA_LEVEL - y).clamp(0, 8)).clamp(0, 255);
    Some(ClimateSample {
        worldgen_temperature: temperature,
        rainfall: rain as f32 / 255.0,
    })
}

/// Sample a forest/bush density map (0..1) at a world position.
pub(crate) fn sample_density_map(
    data: &[i32],
    size: i32,
    top_left_padding: i32,
    bottom_right_padding: i32,
    x: i32,
    z: i32,
) -> Option<f32> {
    const REGION_SIZE: i32 = 512;
    let region_x = x.div_euclid(REGION_SIZE);
    let region_z = z.div_euclid(REGION_SIZE);
    let inner = size - top_left_padding - bottom_right_padding;
    if size <= 0 || inner <= 0 || data.len() < size as usize * size as usize {
        return None;
    }
    let pad = top_left_padding.max(0);
    let local_x = (x - region_x * REGION_SIZE).clamp(0, REGION_SIZE - 1);
    let local_z = (z - region_z * REGION_SIZE).clamp(0, REGION_SIZE - 1);
    let px = (local_x * inner / REGION_SIZE).clamp(0, inner - 1);
    let pz = (local_z * inner / REGION_SIZE).clamp(0, inner - 1);
    let index = (pz + pad) * size + px + pad;
    let value = *data.get(index as usize)? as f32;
    Some(if value > 1.0 {
        (value / 255.0).clamp(0.0, 1.0)
    } else {
        value.clamp(0.0, 1.0)
    })
}

pub fn encode_region_generation(data: &SavedRegionGeneration) -> Vec<u8> {
    let structures = data
        .generated_structures
        .iter()
        .map(generated_structure_proto)
        .collect();
    let proto = SavedMapRegionProto {
        landform_map: data.landform.as_ref().map(saved_map_to_proto),
        forest_map: data.forest.as_ref().map(saved_map_to_proto),
        climate_map: data.climate.as_ref().map(saved_map_to_proto),
        geologic_province_map: data.geologic_province.as_ref().map(saved_map_to_proto),
        bush_map: data.bush.as_ref().map(saved_map_to_proto),
        biome_map: data.biome.as_ref().map(saved_map_to_proto),
        ore_maps: data
            .ore_maps
            .iter()
            .map(|(code, map)| (code.clone(), saved_map_to_proto(map)))
            .collect(),
        mod_data: Vec::new(),
        generated_structures: structures,
        rock_strata: data.rock_strata.iter().map(saved_map_to_proto).collect(),
        ore_map_vertical_distort_top: data
            .ore_map_vertical_distort_top
            .as_ref()
            .map(saved_map_to_proto),
        ore_map_vertical_distort_bottom: data
            .ore_map_vertical_distort_bottom
            .as_ref()
            .map(saved_map_to_proto),
        beach_map: data.beach.as_ref().map(saved_map_to_proto),
        block_patch_maps: data
            .block_patch_maps
            .iter()
            .map(|(code, map)| (code.clone(), saved_map_to_proto(map)))
            .collect(),
        upheaval_map: data.upheaval.as_ref().map(saved_map_to_proto),
        ocean_map: data.ocean.as_ref().map(saved_map_to_proto),
        worldgen_version: Some(3),
        // Marks regions written by this server. They still get normal
        // structure/village generation for missing chunks after a restart;
        // only official regions are treated as fully authoritative.
        created_game_version: Some("rust-1.22.7".to_string()),
    };
    use prost::Message;
    proto.encode_to_vec()
}

#[derive(Clone, PartialEq, Message)]
struct SavePlayerDataProto {
    #[prost(string, optional, tag = "1")]
    player_uid: Option<String>,
    #[prost(map = "string, bytes", tag = "2")]
    inventories: HashMap<String, Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "3")]
    entity_player: Option<Vec<u8>>,
    #[prost(int32, optional, tag = "4")]
    game_mode: Option<i32>,
    #[prost(float, optional, tag = "5")]
    move_speed: Option<f32>,
    #[prost(int32, optional, tag = "9")]
    selected_hotbar_slot: Option<i32>,
    #[prost(message, optional, tag = "14")]
    spawn: Option<PlayerSpawnProto>,
    #[prost(map = "string, bytes", tag = "15")]
    mod_data: HashMap<String, Vec<u8>>,
}

impl OfficialWorld {
    /// Open an official `.vcdbs` save in read-only mode.
    ///
    /// `assets` is used to translate the save's runtime block/item ids to the
    /// ids in the `ServerAssets` frame this server sends to clients. The save
    /// stores that mapping as `BlockIDs`/`ItemIDs` entries in its game data.
    pub fn open(path: &Path, assets: Option<&AssetRegistry>) -> Result<Self> {
        if !path.is_file() {
            bail!("official save file does not exist: {}", path.display());
        }
        let connection = open_read_only(path)?;
        if !table_exists(&connection, "chunk") {
            bail!(
                "official save {} has no chunk table (unsupported or old save format)",
                path.display()
            );
        }
        let has_map_chunks = table_exists(&connection, "mapchunk");
        let has_map_regions = table_exists(&connection, "mapregion");
        let has_player_data = table_exists(&connection, "playerdata");

        let save_data: Vec<u8> = connection
            .query_row("SELECT data FROM gamedata LIMIT 1", [], |row| row.get(0))
            .context("official save has no gamedata row")?;
        let save = SaveGameProto::decode(save_data.as_slice())
            .context("decode official SaveGame protobuf")?;

        let map_size_x = save
            .map_size_x
            .filter(|value| *value > 0)
            .unwrap_or(DEFAULT_MAP_SIZE_X);
        let map_size_y = save
            .map_size_y
            .filter(|value| *value > 0)
            .unwrap_or(DEFAULT_MAP_SIZE_Y);
        let map_size_z = save
            .map_size_z
            .filter(|value| *value > 0)
            .unwrap_or(DEFAULT_MAP_SIZE_Z);
        let default_spawn = save
            .default_spawn
            .map(|spawn| (spawn.x.unwrap_or(0), spawn.y, spawn.z.unwrap_or(0)));

        let info = OfficialSaveInfo {
            map_size_x,
            map_size_y,
            map_size_z,
            seed: save.seed,
            total_seconds: save.total_game_seconds,
            total_seconds_start: save.total_game_seconds_start,
            savegame_identifier: save.savegame_identifier,
            last_saved_game_version: save.last_saved_game_version,
            world_name: save.world_name,
            play_style: save.play_style,
            world_config: save.world_config.unwrap_or_default(),
            hours_per_day: save
                .hours_per_day
                .filter(|value| *value > 0.0)
                .unwrap_or(24.0),
            default_spawn,
            land_claims: save
                .land_claims
                .into_iter()
                .map(|claim| crate::claims::Claim {
                    owner_uid: claim.owner_uid.unwrap_or_default(),
                    owner_name: claim.owner_name.unwrap_or_default(),
                    description: claim.description.unwrap_or_default(),
                    protection_level: claim.protection_level.unwrap_or(1),
                    permitted_groups: Default::default(),
                    areas: claim
                        .areas
                        .into_iter()
                        .map(|area| crate::claims::Cuboid {
                            x1: area.x1.unwrap_or(0),
                            y1: area.y1.unwrap_or(0),
                            z1: area.z1.unwrap_or(0),
                            x2: area.x2.unwrap_or(0),
                            y2: area.y2.unwrap_or(0),
                            z2: area.z2.unwrap_or(0),
                        })
                        .collect(),
                    permitted: claim
                        .permitted
                        .into_iter()
                        .map(|(uid, flags)| (uid, flags.clamp(0, 255) as u8))
                        .collect(),
                    permitted_names: claim.permitted_names,
                    allow_use_everyone: claim.allow_use_everyone.unwrap_or(false),
                    allow_traverse_everyone: claim.allow_traverse_everyone.unwrap_or(false),
                })
                .collect(),
        };

        let (block_remap, item_remap) = match assets {
            Some(assets) => (
                build_id_remap(
                    &save.mod_data,
                    "BlockIDs",
                    |code| {
                        assets
                            .block_by_code(code)
                            .map(|block| block.block_id.unwrap_or(0))
                    },
                    assets
                        .block_by_code("rock-granite")
                        .map(|block| block.block_id.unwrap_or(0))
                        .unwrap_or(0),
                ),
                build_id_remap(
                    &save.mod_data,
                    "ItemIDs",
                    |code| {
                        assets
                            .item_by_code(code)
                            .map(|item| item.item_id.unwrap_or(0))
                    },
                    0,
                ),
            ),
            None => {
                warn!(
                    "no ServerAssets frame available; official save block/item ids cannot be remapped"
                );
                (IdRemap::identity(), IdRemap::identity())
            }
        };

        let mut chunk_keys = HashSet::new();
        let mut chunk_columns = HashSet::new();
        let mut statement = connection
            .prepare("SELECT position FROM chunk")
            .context("prepare official chunk key query")?;
        let rows = statement
            .query_map([], |row| row.get::<_, i64>(0))
            .context("query official chunk keys")?;
        for row in rows {
            let index = row.context("read official chunk key")? as u64;
            let (cx, cy, cz, dimension) = from_chunk_index(index);
            // Other dimensions (the timeswitch past, mini-dimensions) share
            // the chunk table and are keyed by internal chunk Y.
            chunk_keys.insert((cx, cy + dimension * 1024, cz));
            if dimension == 0 {
                chunk_columns.insert((cx, cz));
            }
        }
        drop(statement);

        let mut connections = Vec::with_capacity(READ_CONNECTIONS);
        connections.push(Mutex::new(connection));
        for index in 1..READ_CONNECTIONS {
            match open_read_only(path) {
                Ok(connection) => connections.push(Mutex::new(connection)),
                Err(err) => {
                    warn!("could not open official save read connection {index}: {err:#}");
                }
            }
        }

        info!(
            "official save: {} ({} chunks, {} columns, map {}x{}x{}, mapchunks={}, mapregions={}, playerdata={})",
            path.display(),
            chunk_keys.len(),
            chunk_columns.len(),
            info.map_size_x,
            info.map_size_y,
            info.map_size_z,
            has_map_chunks,
            has_map_regions,
            has_player_data
        );

        Ok(Self {
            path: path.to_path_buf(),
            info,
            connections,
            next_connection: AtomicUsize::new(0),
            chunks: RwLock::new(CacheState {
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
            chunk_keys: RwLock::new(chunk_keys),
            chunk_columns: RwLock::new(chunk_columns),
            has_map_chunks,
            has_map_regions,
            has_player_data,
            block_remap,
            item_remap,
            fluid_upgrades: assets.map(fluid_upgrades).unwrap_or_default(),
            fluid_ids: assets
                .map(|assets| {
                    assets
                        .blocks()
                        .enumerate()
                        .filter(|(_, block)| crate::blocks::is_fluid_layer_block(block))
                        .map(|(index, _)| index as i32)
                        .collect()
                })
                .unwrap_or_default(),
            full_solid_ids: assets
                .map(|assets| {
                    assets
                        .blocks()
                        .enumerate()
                        .filter(|(_, block)| {
                            let flags = &block.side_solid_flags;
                            // Block.DisplacesLiquids => SideSolid.SidesAndBase,
                            // i.e. all horizontal sides plus the down side.
                            flags.len() >= 6
                                && [0usize, 1, 2, 3, 5].iter().all(|index| flags[*index] != 0)
                        })
                        .map(|(index, _)| index as i32)
                        .collect()
                })
                .unwrap_or_default(),
            block_entity_ids: assets
                .map(|assets| {
                    assets
                        .blocks()
                        .enumerate()
                        .filter(|(_, block)| block.entity_class.is_some())
                        .map(|(index, _)| index as i32)
                        .collect()
                })
                .unwrap_or_default(),
            map_chunks: RwLock::new(HashMap::new()),
            map_regions: RwLock::new(HashMap::new()),
            region_generation: RwLock::new(HashMap::new()),
            climate_maps: RwLock::new(HashMap::new()),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn info(&self) -> &OfficialSaveInfo {
        &self.info
    }

    pub fn map_size(&self) -> (i32, i32, i32) {
        (
            self.info.map_size_x,
            self.info.map_size_y,
            self.info.map_size_z,
        )
    }

    /// Vanilla `CorruptionProtection`: enable SQLite cell-size checks on every
    /// read connection.
    pub fn set_corruption_protection(&self, enabled: bool) {
        for connection in &self.connections {
            if let Ok(connection) = connection.lock() {
                let _ = connection.pragma_update(None, "cell_size_check", enabled);
            }
        }
    }

    pub fn chunk_y_count(&self) -> i32 {
        ((self.info.map_size_y.max(1) + CHUNK_SIZE - 1) / CHUNK_SIZE).clamp(1, 512)
    }

    pub fn world_config(&self) -> &[u8] {
        &self.info.world_config
    }

    pub fn savegame_identifier(&self) -> Option<&str> {
        self.info.savegame_identifier.as_deref()
    }

    pub fn chunk_count(&self) -> usize {
        self.chunk_keys
            .read()
            .expect("official chunk keys lock")
            .len()
    }

    pub fn has_chunk(&self, key: ChunkKey) -> bool {
        self.chunk_keys
            .read()
            .expect("official chunk keys lock")
            .contains(&key)
    }

    pub fn has_column(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.chunk_columns
            .read()
            .expect("official chunk columns lock")
            .contains(&(chunk_x, chunk_z))
    }

    /// Make chunks written by the timeswitch generator visible to
    /// `has_chunk`/`chunk_fields`. Dimension-0 keys also mark their column.
    pub fn register_chunk_keys(&self, keys: impl IntoIterator<Item = ChunkKey>) {
        let mut chunk_keys = self.chunk_keys.write().expect("official chunk keys lock");
        let mut chunk_columns = self
            .chunk_columns
            .write()
            .expect("official chunk columns lock");
        let mut cache = self.chunks.write().expect("official chunk cache lock");
        for key in keys {
            chunk_keys.insert(key);
            cache.entries.remove(&key);
            if (0..crate::dimensions::DIMENSION_CHUNKS).contains(&key.1) {
                chunk_columns.insert((key.0, key.2));
            }
        }
    }

    /// Forget deleted columns after `/wgen del` removed their save rows.
    pub fn forget_columns(&self, columns: &[(i32, i32)]) {
        let deleted: HashSet<(i32, i32)> = columns.iter().copied().collect();
        let mut chunk_keys = self.chunk_keys.write().expect("official chunk keys lock");
        let mut chunk_columns = self
            .chunk_columns
            .write()
            .expect("official chunk columns lock");
        let mut cache = self.chunks.write().expect("official chunk cache lock");
        chunk_keys.retain(|(cx, _, cz)| !deleted.contains(&(*cx, *cz)));
        for column in columns {
            chunk_columns.remove(column);
        }
        cache
            .entries
            .retain(|(cx, _, cz), _| !deleted.contains(&(*cx, *cz)));
        cache
            .order
            .retain(|(cx, _, cz)| !deleted.contains(&(*cx, *cz)));
    }

    /// Forget a deleted map region.
    pub fn forget_map_region(&self, region_x: i32, region_z: i32) {
        self.invalidate_map_region(region_x, region_z);
    }

    /// Return the official spawn, deriving Y from the first solid block when
    /// the save only stored X/Z. If the saved spawn column has no terrain in
    /// the save, use the generated column closest to it.
    pub fn spawn_position(&self) -> Option<(i32, i32, i32)> {
        let (mut x, mut y, mut z) = match self.info.default_spawn {
            Some((x, y, z)) => (x, y.filter(|value| *value > 0), z),
            None => (
                self.info.map_size_x.div_euclid(2),
                None,
                self.info.map_size_z.div_euclid(2),
            ),
        };
        if !self.has_column(x.div_euclid(CHUNK_SIZE), z.div_euclid(CHUNK_SIZE)) {
            if let Some((column_x, column_z)) = self.nearest_column(x, z) {
                x = column_x * CHUNK_SIZE + CHUNK_SIZE / 2;
                z = column_z * CHUNK_SIZE + CHUNK_SIZE / 2;
                y = None;
            }
        }
        let y = y.unwrap_or_else(|| self.surface_y(x, z));
        Some((x, y.max(1), z))
    }

    fn nearest_column(&self, x: i32, z: i32) -> Option<(i32, i32)> {
        self.chunk_columns
            .read()
            .expect("official chunk columns lock")
            .iter()
            .min_by_key(|(chunk_x, chunk_z)| {
                let dx = (*chunk_x * CHUNK_SIZE + CHUNK_SIZE / 2 - x) as i64;
                let dz = (*chunk_z * CHUNK_SIZE + CHUNK_SIZE / 2 - z) as i64;
                dx * dx + dz * dz
            })
            .copied()
    }

    fn surface_y(&self, x: i32, z: i32) -> i32 {
        let max_y = self.info.map_size_y.max(1).min(16_384);
        for y in (0..max_y).rev() {
            if self.block_at((x, y, z)).is_some_and(|id| id > 0) {
                return y + 1;
            }
        }
        1
    }

    /// Read one block from the official terrain. `Some(0)` means the chunk
    /// exists and the cell is air; `None` means no official chunk covers it.
    /// Block entity saved at `pos`, if the official save has one.
    pub fn block_entity_at(&self, pos: (i32, i32, i32)) -> Option<proto::BlockEntity> {
        let key = (
            pos.0.div_euclid(CHUNK_SIZE),
            pos.1.div_euclid(CHUNK_SIZE),
            pos.2.div_euclid(CHUNK_SIZE),
        );
        let chunk = self.chunk(key)?;
        chunk
            .block_entities
            .iter()
            .find(|entity| {
                entity.pos_x == Some(pos.0)
                    && entity.pos_y == Some(pos.1)
                    && entity.pos_z == Some(pos.2)
            })
            .cloned()
    }

    /// Decode every non-player entity stored with the official save's
    /// chunks. Used once when the Rust world has no saved entity snapshot yet.
    pub fn saved_entities(&self) -> Vec<ImportedEntity> {
        self.with_connection(|connection| {
            let mut statement = connection.prepare("SELECT data FROM chunk")?;
            let mut rows = statement.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let data: Vec<u8> = row.get(0)?;
                let Ok(saved) = SaveChunkProto::decode(data.as_slice()) else {
                    continue;
                };
                for entity in &saved.entities {
                    if let Some(entity) = decode_imported_entity(self, entity) {
                        out.push(entity);
                    }
                }
            }
            Ok(out)
        })
        .unwrap_or_default()
    }

    /// Chunks containing any saved entity. Used to remove stale mob/item
    /// entries when the live entity set is written back.
    pub(crate) fn entity_chunk_keys(&self) -> HashSet<ChunkKey> {
        let mut keys = HashSet::new();
        self.with_connection(|connection| {
            let mut statement = connection.prepare("SELECT position, data FROM chunk")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let position: i64 = row.get(0)?;
                let data: Vec<u8> = row.get(1)?;
                if let Ok(saved) = SaveChunkProto::decode(data.as_slice()) {
                    if !saved.entities.is_empty() {
                        keys.insert(internal_chunk_key(position as u64));
                    }
                }
            }
            Ok(())
        });
        keys
    }

    /// Build a writable vanilla `ServerChunk` blob for this chunk.
    ///
    /// The original compressed light, liquid, entity, block-entity and mod
    /// data are preserved. The block layer and decors are rebuilt from the
    /// live Rust edits and translated back to the save's own block ids.
    pub(crate) fn chunk_save_bytes(
        &self,
        key: ChunkKey,
        edits: &HashMap<(i32, i32, i32), i32>,
        fluid_edits: &HashMap<(i32, i32, i32), i32>,
        decors: Option<&[(i32, i32)]>,
        extra_block_entities: &[((i32, i32, i32), Vec<u8>)],
        removed_block_entities: &[(i32, i32, i32)],
        extra_entities: Option<&[(i64, Vec<u8>)]>,
        managed_entity_classes: &HashSet<String>,
        managed_raw_entity_ids: &HashSet<i64>,
        light: Option<&crate::relight::SavedChunkLight>,
    ) -> Option<Vec<u8>> {
        let data = self.with_connection(|connection| {
            connection
                .prepare_cached("SELECT data FROM chunk WHERE position = ?1")?
                .query_row(params![to_chunk_index(key.0, key.1, key.2) as i64], |row| {
                    row.get::<_, Vec<u8>>(0)
                })
        })?;
        let mut saved = SaveChunkProto::decode(data.as_slice()).ok()?;
        // Old-style light arrays are rewritten in the version 2 layout.
        upgrade_old_style_chunk(&mut saved).ok()?;
        let chunk = self.chunk(key)?;
        let mut solid = chunk.solid_blocks.as_ref().to_vec();
        let mut fluids = chunk.fluid_blocks.as_ref().to_vec();
        for (&(x, y, z), &id) in edits {
            if (
                x.div_euclid(CHUNK_SIZE),
                y.div_euclid(CHUNK_SIZE),
                z.div_euclid(CHUNK_SIZE),
            ) != key
            {
                continue;
            }
            let index =
                ((x & 31) + (z & 31) * CHUNK_SIZE + (y & 31) * CHUNK_SIZE * CHUNK_SIZE) as usize;
            if index >= solid.len() || index >= fluids.len() {
                continue;
            }
            if self.fluid_ids.contains(&id) {
                solid[index] = 0;
                fluids[index] = id;
            } else {
                solid[index] = id;
                if id == 0 || self.full_solid_ids.contains(&id) {
                    fluids[index] = 0;
                }
            }
        }
        for (&(x, y, z), &id) in fluid_edits {
            if (
                x.div_euclid(CHUNK_SIZE),
                y.div_euclid(CHUNK_SIZE),
                z.div_euclid(CHUNK_SIZE),
            ) != key
            {
                continue;
            }
            let index =
                ((x & 31) + (z & 31) * CHUNK_SIZE + (y & 31) * CHUNK_SIZE * CHUNK_SIZE) as usize;
            if index < fluids.len() {
                fluids[index] = id;
            }
        }
        for id in &mut solid {
            *id = self.block_remap.inverse(*id);
        }
        for id in &mut fluids {
            *id = self.block_remap.inverse(*id);
        }
        saved.blocks = Some(encode_layer(&solid));
        saved.liquids = Some(encode_layer(&fluids));
        if let Some(entries) = decors {
            let mut bytes = Vec::with_capacity(entries.len() * 8);
            for (sub_index, block_id) in entries {
                bytes.extend_from_slice(&sub_index.to_le_bytes());
                bytes.extend_from_slice(&self.block_remap.inverse(*block_id).to_le_bytes());
            }
            saved.decors = Some(bytes);
        }
        // A block edit that replaces a block-entity block with air (or a
        // different non-entity block) must also drop the old block entity,
        // including entities that were never adopted into a live station.
        let mut block_entities_changed = false;
        if !edits.is_empty() {
            let before = saved.block_entities.len();
            saved.block_entities.retain(|entity| {
                let Some(pos) = save_block_entity_pos(entity) else {
                    return true;
                };
                match edits.get(&pos) {
                    Some(id) => self.block_entity_ids.contains(id),
                    None => true,
                }
            });
            block_entities_changed = saved.block_entities.len() != before;
        }
        if !removed_block_entities.is_empty() {
            let removed: HashSet<(i32, i32, i32)> =
                removed_block_entities.iter().copied().collect();
            saved.block_entities.retain(|entity| {
                save_block_entity_pos(entity)
                    .map(|pos| !removed.contains(&pos))
                    .unwrap_or(true)
            });
        }
        if !extra_block_entities.is_empty() {
            let replacements: HashSet<(i32, i32, i32)> =
                extra_block_entities.iter().map(|(pos, _)| *pos).collect();
            saved.block_entities.retain(|entity| {
                save_block_entity_pos(entity)
                    .map(|pos| !replacements.contains(&pos))
                    .unwrap_or(true)
            });
            saved
                .block_entities
                .extend(extra_block_entities.iter().map(|(_, data)| data.clone()));
        }
        if block_entities_changed
            || !removed_block_entities.is_empty()
            || !extra_block_entities.is_empty()
        {
            saved.block_entities_count = Some(saved.block_entities.len() as u32);
        }
        if let Some(entities) = extra_entities {
            saved.entities.retain(|entity| {
                if let Some(id) = save_entity_id(entity) {
                    if managed_raw_entity_ids.contains(&id) {
                        return false;
                    }
                }
                save_entity_class(entity)
                    .map(|class| !managed_entity_classes.contains(&class))
                    .unwrap_or(true)
            });
            saved
                .entities
                .extend(entities.iter().map(|(_, data)| data.clone()));
            saved.entities_count = Some(saved.entities.len() as u32);
        }
        if let Some(light) = light {
            // `ServerSystemRelight` updated this chunk's light layer.
            saved.light = Some(light.light.clone());
            saved.light_sat = Some(light.light_sat.clone());
            saved.light_positions = light.light_positions.clone();
        }
        saved.saved_compression_version = Some(2);
        Some(saved.encode_to_vec())
    }

    /// First saved player entity blob, used as a template for new players.
    pub(crate) fn player_entity_template(&self) -> Option<Vec<u8>> {
        self.with_connection(|connection| {
            connection
                .prepare_cached("SELECT data FROM playerdata LIMIT 1")?
                .query_row([], |row| row.get::<_, Vec<u8>>(0))
        })
        .and_then(|data| SavePlayerDataProto::decode(data.as_slice()).ok())
        .and_then(|saved| saved.entity_player)
    }

    pub(crate) fn player_entity_blob(&self, uid: &str) -> Option<Vec<u8>> {
        let data = self.with_connection(|connection| {
            connection
                .prepare_cached("SELECT data FROM playerdata WHERE playeruid = ?1")?
                .query_row(params![uid], |row| row.get::<_, Vec<u8>>(0))
        })?;
        SavePlayerDataProto::decode(data.as_slice())
            .ok()
            .and_then(|saved| saved.entity_player)
    }

    /// Translate a live item stack, including nested attribute stacks, back to
    /// the save's own block/item ids.
    pub(crate) fn itemstack_to_save(&self, stack: &mut treeattr::ItemStackAttr) {
        stack.id = if stack.class == 0 {
            self.block_remap.inverse(stack.id)
        } else {
            self.item_remap.inverse(stack.id)
        };
        self.remap_tree_to_save(&mut stack.attributes);
    }

    pub(crate) fn remap_tree_to_save(&self, tree: &mut treeattr::Tree) {
        remap_tree_to_save_with(&self.block_remap, &self.item_remap, tree);
    }

    pub fn block_at(&self, pos: (i32, i32, i32)) -> Option<i32> {
        self.block_layer_at(pos, Layer::Merged)
    }

    /// Saved sunlight level (0..31) at a block, from the chunk light layer.
    pub fn sunlight_at(&self, pos: (i32, i32, i32)) -> Option<u8> {
        let key = (
            pos.0.div_euclid(CHUNK_SIZE),
            pos.1.div_euclid(CHUNK_SIZE),
            pos.2.div_euclid(CHUNK_SIZE),
        );
        let chunk = self.chunk(key)?;
        let light = chunk.sunlight.as_ref()?;
        let index = ((pos.1.rem_euclid(CHUNK_SIZE) * CHUNK_SIZE + pos.2.rem_euclid(CHUNK_SIZE))
            * CHUNK_SIZE
            + pos.0.rem_euclid(CHUNK_SIZE)) as usize;
        light.get(index).copied()
    }

    /// Solid block layer, excluding the separate fluid layer.
    pub fn solid_block_at(&self, pos: (i32, i32, i32)) -> Option<i32> {
        self.block_layer_at(pos, Layer::Solid)
    }

    /// Fluid layer only.
    pub fn fluid_block_at(&self, pos: (i32, i32, i32)) -> Option<i32> {
        self.block_layer_at(pos, Layer::Fluid)
    }

    /// Build a vanilla save row for a chunk produced by the native worldgen
    /// worker. `wire` must be the encoded `ServerChunk` for `key`, with block
    /// ids in `ServerAssets` space; this method translates them back to the
    /// save's own runtime ids.
    pub(crate) fn generated_chunk_save_bytes(
        &self,
        _key: ChunkKey,
        wire: &proto::ServerChunk,
        entities: &[Vec<u8>],
    ) -> Option<Vec<u8>> {
        // The bit planes do not change when only the palette values are
        // translated, so remap the (small) palette and reuse the compressed
        // layer instead of decoding and re-encoding all 32k blocks.
        let blocks_wire = remap_layer(wire.blocks.as_deref(), &self.block_remap.inverse);
        let liquids_wire = remap_layer(wire.liquids.as_deref(), &self.block_remap.inverse);
        let mut decors = Vec::with_capacity(wire.decors_pos.len() * 8);
        for (position, id) in wire.decors_pos.iter().zip(&wire.decors_ids) {
            decors.extend_from_slice(&position.to_le_bytes());
            decors.extend_from_slice(&self.block_remap.inverse(*id).to_le_bytes());
        }
        let mut block_entities = Vec::with_capacity(wire.block_entities.len());
        let remap_entities = !self.block_remap.identity || !self.item_remap.identity;
        for entity in &wire.block_entities {
            let Some(classname) = entity.classname.as_deref() else {
                continue;
            };
            let mut entry = Vec::new();
            write_dotnet_string(&mut entry, classname);
            let mut data = entity.data.clone().unwrap_or_default();
            if remap_entities {
                if let Ok((mut tree, _)) = treeattr::decode(&data) {
                    // Worldgen builds block-entity trees with ServerAssets ids.
                    // A save row must use the id table stored in the save's mod
                    // data, exactly like `tracked_block_entities` does for live
                    // edits. Writing local ids here makes e.g. a polished-rock
                    // microblock load as a crop material and breaks the client
                    // microblock tesselator.
                    remap_tree_to_save_with(&self.block_remap, &self.item_remap, &mut tree);
                    data = treeattr::encode(&tree);
                }
            }
            entry.extend_from_slice(&data);
            block_entities.push(entry);
        }
        let saved = SaveChunkProto {
            blocks: Some(blocks_wire),
            light: wire.light.clone(),
            light_sat: wire.light_sat.clone(),
            entities_count: Some(entities.len() as u32),
            entities: entities.to_vec(),
            block_entities_count: Some(block_entities.len() as u32),
            block_entities,
            moddata: Vec::new(),
            light_positions: wire.light_positions.clone(),
            empty_before_save: Some(wire.empty.unwrap_or(0) != 0),
            decors: Some(decors),
            saved_compression_version: Some(wire.compver.unwrap_or(2)),
            liquids: Some(liquids_wire),
        };
        Some(saved.encode_to_vec())
    }

    fn block_layer_at(&self, pos: (i32, i32, i32), layer: Layer) -> Option<i32> {
        let key = (
            pos.0.div_euclid(CHUNK_SIZE),
            pos.1.div_euclid(CHUNK_SIZE),
            pos.2.div_euclid(CHUNK_SIZE),
        );
        if pos.1 < 0 || !self.has_chunk(key) {
            return None;
        }
        let chunk = self.chunk(key)?;
        let index = ((pos.0 & 31)
            + (pos.2 & 31) * CHUNK_SIZE
            + (pos.1 & 31) * CHUNK_SIZE * CHUNK_SIZE) as usize;
        let data = match layer {
            Layer::Merged => &chunk.blocks,
            Layer::Solid => &chunk.solid_blocks,
            Layer::Fluid => &chunk.fluid_blocks,
        };
        Some(data.get(index).copied().unwrap_or(0))
    }

    /// Rain heightmap value for a world column, if the save has a map chunk.
    pub fn rain_height_at(&self, x: i32, z: i32) -> Option<i32> {
        let map = self.map_chunk(x.div_euclid(CHUNK_SIZE), z.div_euclid(CHUNK_SIZE))?;
        let bytes = map.rain_height_map.as_deref()?;
        let index = ((x & 31) + (z & 31) * CHUNK_SIZE) as usize;
        let offset = index.checked_mul(2)?;
        let raw = bytes.get(offset..offset + 2)?;
        Some(u16::from_le_bytes([raw[0], raw[1]]) as i32)
    }

    /// `MapChunk.WorldGenTerrainHeightMap` value for a world column.
    pub fn terrain_height_at(&self, x: i32, z: i32) -> Option<i32> {
        let map = self.map_chunk(x.div_euclid(CHUNK_SIZE), z.div_euclid(CHUNK_SIZE))?;
        let bytes = map.terrain_height_map.as_deref()?;
        let index = ((x & 31) + (z & 31) * CHUNK_SIZE) as usize;
        let offset = index.checked_mul(2)?;
        let raw = bytes.get(offset..offset + 2)?;
        Some(u16::from_le_bytes([raw[0], raw[1]]) as i32)
    }

    /// Worldgen forest density (0..1) from the saved forest map.
    pub fn forest_at(&self, x: i32, z: i32) -> Option<f32> {
        const REGION_SIZE: i32 = 512;
        let generation =
            self.region_generation(x.div_euclid(REGION_SIZE), z.div_euclid(REGION_SIZE))?;
        let map = generation.forest.as_ref()?;
        sample_density_map(
            &map.data,
            map.size,
            map.top_left_padding,
            map.bottom_right_padding,
            x,
            z,
        )
    }

    /// Shrub density (0..1) from the saved bush map.
    pub fn shrub_at(&self, x: i32, z: i32) -> Option<f32> {
        const REGION_SIZE: i32 = 512;
        let generation =
            self.region_generation(x.div_euclid(REGION_SIZE), z.div_euclid(REGION_SIZE))?;
        let map = generation.bush.as_ref()?;
        sample_density_map(
            &map.data,
            map.size,
            map.top_left_padding,
            map.bottom_right_padding,
            x,
            z,
        )
    }

    /// Serialized tree data of a block entity at a world position, if the
    /// loaded official save contains one.
    pub fn block_entity_data_at(&self, pos: (i32, i32, i32)) -> Option<Vec<u8>> {
        let key = (
            pos.0.div_euclid(CHUNK_SIZE),
            pos.1.div_euclid(CHUNK_SIZE),
            pos.2.div_euclid(CHUNK_SIZE),
        );
        let chunk = self.chunk(key)?;
        chunk.block_entities.iter().find_map(|entity| {
            let matches = entity.pos_x == Some(pos.0)
                && entity.pos_y == Some(pos.1)
                && entity.pos_z == Some(pos.2);
            matches.then(|| entity.data.clone().unwrap_or_default())
        })
    }

    /// All block ids of a loaded chunk in local index order (x, z, y).
    pub(crate) fn chunk_block_ids(&self, key: ChunkKey) -> Option<Arc<[i32]>> {
        self.chunk(key).map(|chunk| Arc::clone(&chunk.blocks))
    }

    pub(crate) fn chunk_block_layers(&self, key: ChunkKey) -> Option<(Arc<[i32]>, Arc<[i32]>)> {
        self.chunk(key).map(|chunk| {
            (
                Arc::clone(&chunk.solid_blocks),
                Arc::clone(&chunk.fluid_blocks),
            )
        })
    }

    /// Wire-format chunk field bytes for the chunk stream, or `None` when the
    /// save has no chunk at this position.
    pub fn chunk_field(&self, key: ChunkKey) -> Option<Arc<[u8]>> {
        self.chunk(key).map(|chunk| Arc::clone(&chunk.field))
    }

    /// Load a batch for the connection task without blocking the async writer.
    pub async fn chunk_fields(self: &Arc<Self>, keys: &[ChunkKey]) -> Vec<Option<Arc<[u8]>>> {
        let this = Arc::clone(self);
        let keys = keys.to_vec();
        let count = keys.len();
        match tokio::task::spawn_blocking(move || {
            keys.into_iter()
                .map(|key| this.chunk_field(key))
                .collect::<Vec<_>>()
        })
        .await
        {
            Ok(fields) => fields,
            Err(err) => {
                warn!("official chunk load task failed: {err}");
                vec![None; count]
            }
        }
    }

    /// Official map chunk packet data, or `None` if the save has no row.
    pub fn map_chunk(&self, chunk_x: i32, chunk_z: i32) -> Option<proto::ServerMapChunk> {
        if !self.has_map_chunks {
            return None;
        }
        let key = (chunk_x, chunk_z);
        if let Some(cached) = self
            .map_chunks
            .read()
            .expect("official map chunk cache")
            .get(&key)
            .cloned()
        {
            return cached;
        }
        let value = self.load_map_chunk(chunk_x, chunk_z);
        let mut cache = self.map_chunks.write().expect("official map chunk cache");
        if cache.len() >= MAX_MAP_CACHE {
            cache.clear();
        }
        cache.insert(key, value.clone());
        value
    }

    fn load_map_chunk(&self, chunk_x: i32, chunk_z: i32) -> Option<proto::ServerMapChunk> {
        let data = self.with_connection(|connection| {
            connection
                .prepare_cached("SELECT data FROM mapchunk WHERE position = ?1")?
                .query_row(params![to_chunk_index(chunk_x, 0, chunk_z) as i64], |row| {
                    row.get::<_, Vec<u8>>(0)
                })
        })?;
        let saved = SavedMapChunkProto::decode(data.as_slice()).ok()?;
        let rain = if saved.rain_height_map.is_empty() {
            &saved.terrain_height_map
        } else {
            &saved.rain_height_map
        };
        let terrain = if saved.terrain_height_map.is_empty() {
            rain
        } else {
            &saved.terrain_height_map
        };
        let ymax = saved
            .ymax
            .map(|value| value as i32)
            .unwrap_or_else(|| terrain.iter().copied().max().unwrap_or(0) as i32);
        Some(proto::ServerMapChunk {
            chunk_x: Some(chunk_x),
            chunk_z: Some(chunk_z),
            ymax: Some(ymax),
            rain_height_map: Some(heightmap_bytes(rain)),
            terrain_height_map: Some(heightmap_bytes(terrain)),
            structures: None,
            moddata: None,
        })
    }

    /// Official map region packet data, or `None` if the save has no row.
    pub fn map_region(&self, region_x: i32, region_z: i32) -> Option<proto::MapRegion> {
        if !self.has_map_regions {
            return None;
        }
        let key = (region_x, region_z);
        if let Some(cached) = self
            .map_regions
            .read()
            .expect("official map region cache")
            .get(&key)
            .cloned()
        {
            return cached;
        }
        let value = self.load_map_region(region_x, region_z);
        let mut cache = self.map_regions.write().expect("official map region cache");
        if cache.len() >= MAX_MAP_CACHE {
            cache.clear();
        }
        cache.insert(key, value.clone());
        value
    }

    /// Drop cached map-region data after native worldgen persisted a new
    /// region (or after the region was generated in this process). Without
    /// this the first climate query caches `None` and the region keeps using
    /// the fallback climate sampler for the rest of the session.
    pub fn invalidate_map_region(&self, region_x: i32, region_z: i32) {
        let key = (region_x, region_z);
        self.map_regions
            .write()
            .expect("official map region cache")
            .remove(&key);
        self.region_generation
            .write()
            .expect("official region generation cache")
            .remove(&key);
        self.climate_maps
            .write()
            .expect("climate map cache")
            .remove(&key);
    }

    fn load_map_region(&self, region_x: i32, region_z: i32) -> Option<proto::MapRegion> {
        let data = self.with_connection(|connection| {
            connection
                .prepare_cached("SELECT data FROM mapregion WHERE position = ?1")?
                .query_row(
                    params![to_chunk_index(region_x, 0, region_z) as i64],
                    |row| row.get::<_, Vec<u8>>(0),
                )
        })?;
        let saved = SavedMapRegionProto::decode(data.as_slice()).ok()?;
        Some(proto::MapRegion {
            region_x: Some(region_x),
            region_z: Some(region_z),
            landform_map: Some(int_map(saved.landform_map)),
            forest_map: Some(int_map(saved.forest_map)),
            climate_map: Some(int_map(saved.climate_map)),
            geologic_province_map: Some(int_map(saved.geologic_province_map)),
            generated_structures: Vec::new(),
            // The client always deserializes this dictionary; empty bytes are
            // a valid empty map, null is not.
            moddata: Some(encode_moddata(&saved.mod_data)),
            ocean_map: Some(int_map(saved.ocean_map)),
        })
    }

    /// Full saved worldgen data for one map region, including rock strata,
    /// ore maps, generated structures and patch maps. This is the authoritative
    /// source for chunks generated later inside an existing region.
    pub fn region_generation(
        &self,
        region_x: i32,
        region_z: i32,
    ) -> Option<Arc<SavedRegionGeneration>> {
        if !self.has_map_regions {
            return None;
        }
        let key = (region_x, region_z);
        if let Some(cached) = self
            .region_generation
            .read()
            .expect("official region generation cache")
            .get(&key)
            .cloned()
        {
            return cached;
        }
        let value = self
            .load_region_generation(region_x, region_z)
            .map(Arc::new);
        let mut cache = self
            .region_generation
            .write()
            .expect("official region generation cache");
        if cache.len() >= MAX_MAP_CACHE {
            cache.clear();
        }
        cache.insert(key, value.clone());
        value
    }

    fn load_region_generation(
        &self,
        region_x: i32,
        region_z: i32,
    ) -> Option<SavedRegionGeneration> {
        let data = self.with_connection(|connection| {
            connection
                .prepare_cached("SELECT data FROM mapregion WHERE position = ?1")?
                .query_row(
                    params![to_chunk_index(region_x, 0, region_z) as i64],
                    |row| row.get::<_, Vec<u8>>(0),
                )
        })?;
        let saved = match SavedMapRegionProto::decode(data.as_slice()) {
            Ok(saved) => saved,
            Err(err) => {
                tracing::warn!("could not decode saved region {region_x}/{region_z}: {err}");
                return None;
            }
        };
        let map = |value: Option<SavedIntMapProto>| value.as_ref().map(SavedRegionMap::from_proto);
        let structures = saved
            .generated_structures
            .iter()
            .map(|structure| {
                let loc = structure.location.clone().unwrap_or_default();
                SavedGeneratedStructure {
                    code: structure.code.clone().unwrap_or_default(),
                    group: structure.group.clone().filter(|group| !group.is_empty()),
                    x1: loc.x1.unwrap_or(0),
                    y1: loc.y1.unwrap_or(0),
                    z1: loc.z1.unwrap_or(0),
                    x2: loc.x2.unwrap_or(0),
                    y2: loc.y2.unwrap_or(0),
                    z2: loc.z2.unwrap_or(0),
                    suppress_rivulets: structure.suppress_rivulets.unwrap_or(false),
                    suppress_trees_and_shrubs: structure.suppress_trees_and_shrubs.unwrap_or(false),
                }
            })
            .collect();
        Some(SavedRegionGeneration {
            landform: map(saved.landform_map),
            forest: map(saved.forest_map),
            climate: map(saved.climate_map),
            geologic_province: map(saved.geologic_province_map),
            bush: map(saved.bush_map),
            biome: map(saved.biome_map),
            beach: map(saved.beach_map),
            upheaval: map(saved.upheaval_map),
            ocean: map(saved.ocean_map),
            rock_strata: saved
                .rock_strata
                .iter()
                .map(SavedRegionMap::from_proto)
                .collect(),
            ore_maps: saved
                .ore_maps
                .iter()
                .map(|(code, map)| (code.clone(), SavedRegionMap::from_proto(map)))
                .collect(),
            ore_map_vertical_distort_top: map(saved.ore_map_vertical_distort_top),
            ore_map_vertical_distort_bottom: map(saved.ore_map_vertical_distort_bottom),
            generated_structures: structures,
            block_patch_maps: saved
                .block_patch_maps
                .iter()
                .map(|(code, map)| (code.clone(), SavedRegionMap::from_proto(map)))
                .collect(),
            worldgen_version: saved.worldgen_version,
            created_game_version: saved.created_game_version,
        })
    }

    /// Stored `MapRegion.BlockPatchMaps` for a region.
    ///
    /// Vanilla persists these density maps inside the map region record. They
    /// are seeded from `.NET` string hashes, which are randomized per process,
    /// so the stored maps (not a fresh process's regeneration) are the
    /// authoritative data for an existing save.
    pub fn block_patch_maps(&self, region_x: i32, region_z: i32) -> HashMap<String, proto::IntMap> {
        if !self.has_map_regions {
            return HashMap::new();
        }
        let saved = self.with_connection(|connection| {
            connection
                .prepare_cached("SELECT data FROM mapregion WHERE position = ?1")?
                .query_row(
                    params![to_chunk_index(region_x, 0, region_z) as i64],
                    |row| row.get::<_, Vec<u8>>(0),
                )
        });
        let Some(data) = saved else {
            return HashMap::new();
        };
        let Ok(saved) = SavedMapRegionProto::decode(data.as_slice()) else {
            return HashMap::new();
        };
        saved
            .block_patch_maps
            .into_iter()
            .map(|(code, map)| (code, int_map(Some(map))))
            .collect()
    }

    /// A `SaveGame.StoreData` moddata entry from the save's game data.
    pub fn mod_data(&self, key: &str) -> Option<Vec<u8>> {
        let save_data = self.with_connection(|connection| {
            connection.query_row("SELECT data FROM gamedata LIMIT 1", [], |row| {
                row.get::<_, Vec<u8>>(0)
            })
        })?;
        let save = SaveGameProto::decode(save_data.as_slice()).ok()?;
        save.mod_data
            .into_iter()
            .find(|entry| entry.key.as_deref() == Some(key))
            .and_then(|entry| entry.value)
    }

    /// One moddata entry of a saved map region (`IMapRegion.GetModdata`).
    pub fn region_moddata(&self, region_x: i32, region_z: i32, key: &str) -> Option<Vec<u8>> {
        if !self.has_map_regions {
            return None;
        }
        let data = self.with_connection(|connection| {
            connection
                .prepare_cached("SELECT data FROM mapregion WHERE position = ?1")?
                .query_row(
                    params![to_chunk_index(region_x, 0, region_z) as i64],
                    |row| row.get::<_, Vec<u8>>(0),
                )
        })?;
        let saved = SavedMapRegionProto::decode(data.as_slice()).ok()?;
        saved
            .mod_data
            .into_iter()
            .find(|entry| entry.key.as_deref() == Some(key))
            .and_then(|entry| entry.value)
    }

    /// `weatherState` moddata from every saved map region.
    pub fn weather_states(&self) -> Vec<(i32, i32, Vec<u8>)> {
        if !self.has_map_regions {
            return Vec::new();
        }
        self.with_connection(|connection| {
            let mut statement = connection.prepare("SELECT position, data FROM mapregion")?;
            let mut rows = statement.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let position: i64 = row.get(0)?;
                let data: Vec<u8> = row.get(1)?;
                let Ok(saved) = SavedMapRegionProto::decode(data.as_slice()) else {
                    continue;
                };
                let Some(value) = saved
                    .mod_data
                    .iter()
                    .find(|entry| entry.key.as_deref() == Some("weatherState"))
                    .and_then(|entry| entry.value.clone())
                else {
                    continue;
                };
                let (rx, _, rz, _) = from_chunk_index(position as u64);
                out.push((rx, rz, value));
            }
            Ok(out)
        })
        .unwrap_or_default()
    }

    /// Per-map-chunk snow accumulation and its last-update timestamp.
    pub fn snow_states(&self) -> Vec<(i32, i32, [f32; 1024], f64)> {
        if !self.has_map_chunks {
            return Vec::new();
        }
        self.with_connection(|connection| {
            let mut statement = connection.prepare("SELECT position, data FROM mapchunk")?;
            let mut rows = statement.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let position: i64 = row.get(0)?;
                let data: Vec<u8> = row.get(1)?;
                let Ok(saved) = SavedMapChunkProto::decode(data.as_slice()) else {
                    continue;
                };
                if saved.snow_accum.is_empty() {
                    continue;
                }
                let (cx, _, cz, _) = from_chunk_index(position as u64);
                let mut accum = [0.0f32; 1024];
                for (slot, value) in accum.iter_mut().zip(saved.snow_accum.iter().copied()) {
                    *slot = value;
                }
                let last_hours = saved
                    .moddata
                    .as_deref()
                    .and_then(decode_moddata_dictionary)
                    .and_then(|entries| {
                        entries
                            .into_iter()
                            .find(|entry| {
                                entry.key.as_deref() == Some("lastSnowAccumUpdateTotalHours")
                            })
                            .and_then(|entry| entry.value)
                    })
                    .and_then(|bytes| decode_proto_double(&bytes))
                    .unwrap_or(0.0);
                out.push((cx, cz, accum, last_hours));
            }
            Ok(out)
        })
        .unwrap_or_default()
    }

    /// Persisted story-structure locations from the save's game data.
    pub fn story_locations(&self) -> Vec<StoryLocationInfo> {
        let Some(save_data) = self.with_connection(|connection| {
            connection.query_row("SELECT data FROM gamedata LIMIT 1", [], |row| {
                row.get::<_, Vec<u8>>(0)
            })
        }) else {
            return Vec::new();
        };
        let Ok(save) = SaveGameProto::decode(save_data.as_slice()) else {
            return Vec::new();
        };
        let Some(entry) = save
            .mod_data
            .iter()
            .find(|entry| entry.key.as_deref() == Some("storystructurelocations"))
        else {
            return Vec::new();
        };
        let Some(value) = entry.value.as_ref() else {
            return Vec::new();
        };
        let Ok(saved) = SavedStoryLocationsProto::decode(value.as_slice()) else {
            return Vec::new();
        };
        saved
            .entries
            .into_iter()
            .filter_map(|entry| {
                let location = entry.value?;
                let center = location.center_pos?;
                let area = location.location?;
                Some(StoryLocationInfo {
                    code: entry.key.or(location.code).unwrap_or_default(),
                    center: (
                        center.x.unwrap_or(0),
                        center.y.unwrap_or(0),
                        center.z.unwrap_or(0),
                    ),
                    location: (
                        area.x1.unwrap_or(0),
                        area.y1.unwrap_or(0),
                        area.z1.unwrap_or(0),
                        area.x2.unwrap_or(0),
                        area.y2.unwrap_or(0),
                        area.z2.unwrap_or(0),
                    ),
                    landform_radius: location.landform_radius.unwrap_or(0),
                    generation_radius: location.generation_radius,
                    dir_x: location.dir_x.unwrap_or(1),
                    worldgen_height: location.worldgen_height.filter(|height| *height >= 0),
                    rock_block_code: location.rock_block_code.filter(|code| !code.is_empty()),
                    did_generate: location.did_generate.unwrap_or(false),
                    skip_generation_flags: location.skip_generation_flags,
                    did_generate_additional: location.did_generate_additional.unwrap_or(false),
                    schematics_spawned: location.schematics_spawned,
                })
            })
            .collect()
    }

    /// Sample worldgen climate at a world position. The climate map stores
    /// packed RGB bytes: temperature in red, rainfall in green.
    pub fn climate_at(&self, x: i32, y: i32, z: i32) -> Option<ClimateSample> {
        const REGION_SIZE: i32 = 512;
        let map = self.climate_map(x.div_euclid(REGION_SIZE), z.div_euclid(REGION_SIZE))?;
        sample_climate_map(
            &map.data,
            map.size,
            map.top_left_padding,
            map.bottom_right_padding,
            x,
            y,
            z,
        )
    }

    fn climate_map(&self, region_x: i32, region_z: i32) -> Option<Arc<ClimateMap>> {
        let key = (region_x, region_z);
        if let Some(map) = self
            .climate_maps
            .read()
            .expect("climate map cache")
            .get(&key)
            .cloned()
        {
            return map;
        }
        let map = self.load_climate_map(region_x, region_z);
        let mut cache = self.climate_maps.write().expect("climate map cache");
        if cache.len() >= MAX_MAP_CACHE {
            cache.clear();
        }
        cache.insert(key, map.clone());
        map
    }

    fn load_climate_map(&self, region_x: i32, region_z: i32) -> Option<Arc<ClimateMap>> {
        let region = self.map_region(region_x, region_z)?;
        let climate = region.climate_map?;
        let size = climate.size.unwrap_or(0);
        if size <= 1 || climate.data.len() < size as usize * size as usize {
            return None;
        }
        Some(Arc::new(ClimateMap {
            data: Arc::from(climate.data),
            size,
            top_left_padding: climate.top_left_padding.unwrap_or(0).max(0),
            bottom_right_padding: climate.bottom_right_padding.unwrap_or(0).max(0),
        }))
    }

    pub fn player_count(&self) -> usize {
        if !self.has_player_data {
            return 0;
        }
        self.with_connection(|connection| {
            connection.query_row("SELECT COUNT(*) FROM playerdata", [], |row| {
                row.get::<_, i64>(0)
            })
        })
        .unwrap_or(0) as usize
    }

    pub fn player_uids(&self) -> Vec<String> {
        if !self.has_player_data {
            return Vec::new();
        }
        let mut uids = Vec::new();
        let connection = self.connections[0].lock().expect("official save lock");
        let mut statement = match connection.prepare("SELECT playeruid FROM playerdata") {
            Ok(statement) => statement,
            Err(_) => return uids,
        };
        let rows = match statement.query_map([], |row| row.get::<_, String>(0)) {
            Ok(rows) => rows,
            Err(_) => return uids,
        };
        for row in rows.flatten() {
            if !row.is_empty() {
                uids.push(row);
            }
        }
        uids
    }

    pub fn player_data(&self, uid: &str) -> Option<OfficialPlayerData> {
        if !self.has_player_data || uid.is_empty() {
            return None;
        }
        let data = self.with_connection(|connection| {
            connection
                .prepare_cached("SELECT data FROM playerdata WHERE playeruid = ?1")?
                .query_row(params![uid], |row| row.get::<_, Vec<u8>>(0))
        })?;
        let saved = SavePlayerDataProto::decode(data.as_slice()).ok()?;
        let (character, join_position, survival) = saved
            .entity_player
            .as_deref()
            .map(decode_entity_player)
            .unwrap_or_default();
        Some(OfficialPlayerData {
            spawn: saved
                .spawn
                .map(|spawn| (spawn.x.unwrap_or(0), spawn.y, spawn.z.unwrap_or(0))),
            join_position,
            character,
            game_mode: saved.game_mode,
            move_speed: saved.move_speed,
            active_slot: saved.selected_hotbar_slot,
            inventories: saved.inventories,
            survival,
        })
    }

    /// Read one persisted player moddata value for every playerdata row.
    /// Used for vanilla `deathWaypointing` settings.
    pub fn player_moddata(&self, key: &str) -> HashMap<String, Vec<u8>> {
        let mut result = HashMap::new();
        if !self.has_player_data || key.is_empty() {
            return result;
        }
        let rows = self.with_connection(|connection| {
            let mut statement = connection.prepare("SELECT playeruid, data FROM playerdata")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?;
            let mut collected = Vec::new();
            for row in rows {
                if let Ok(value) = row {
                    collected.push(value);
                }
            }
            Ok::<_, rusqlite::Error>(collected)
        });
        if let Some(rows) = rows {
            for (uid, data) in rows {
                let Ok(parsed) = SavePlayerDataProto::decode(data.as_slice()) else {
                    continue;
                };
                if let Some(value) = parsed.mod_data.get(key) {
                    result.insert(uid, value.clone());
                }
            }
        }
        result
    }

    /// Last official-world position for a player, used when the player joins.
    /// The official server positions returning players at their logout point
    /// (`GetJoinPosition`); bed/default spawns are only used for deaths/new
    /// players.
    pub fn join_position(&self, uid: &str) -> Option<Position> {
        self.player_data(uid).and_then(|data| data.join_position)
    }

    /// Import player data for players that are not present in the Rust world
    /// yet. Existing runtime entries always win, so restarting the same
    /// Rust server never overwrites newer state with stale save data.
    pub fn import_player_data(&self, world: &World) -> ImportStats {
        let mut stats = ImportStats::default();
        for uid in self.player_uids() {
            let Some(data) = self.player_data(&uid) else {
                continue;
            };
            let mut changed = false;
            if world.player_inventory(&uid).is_none() {
                if let Some(mut inventory) = import_inventory(self, &data.inventories) {
                    if let Some(slot) = data.active_slot {
                        inventory.set_active_slot(slot);
                    }
                    world.set_player_inventory(&uid, inventory);
                    stats.inventories += 1;
                    changed = true;
                }
            }
            if world.player_spawn(&uid).is_none() {
                if let Some((x, y, z)) = data.spawn {
                    let y = y
                        .filter(|value| *value > 0)
                        .unwrap_or_else(|| self.surface_y(x, z));
                    world.set_player_spawn(
                        &uid,
                        Position {
                            x: x as f64 + 0.5,
                            y: y.max(1) as f64,
                            z: z as f64 + 0.5,
                            yaw: 0.0,
                            pitch: 0.0,
                        },
                    );
                    stats.spawns += 1;
                    changed = true;
                }
            }
            if world.last_position(&uid).is_none() {
                if let Some(position) = data.join_position {
                    world.set_last_position(&uid, position);
                    stats.positions += 1;
                    changed = true;
                }
            }
            if world.character(&uid).is_none() {
                if let Some(character) = data.character.clone() {
                    world.set_character(&uid, character);
                    stats.characters += 1;
                    changed = true;
                }
            }
            if world.survival_state(&uid).is_none() {
                if let Some(survival) = data.survival.clone() {
                    world.set_survival_state(&uid, survival);
                    stats.survivals += 1;
                    changed = true;
                }
            }
            if world.game_mode(&uid).is_none() {
                if let Some(mode) = data.game_mode {
                    world.set_game_mode(&uid, mode);
                    stats.game_modes += 1;
                    changed = true;
                }
            }
            if world.move_speed(&uid).is_none() {
                if let Some(speed) = data.move_speed.filter(|value| *value > 0.0) {
                    let serialized = (speed * 64.0).round() as i32;
                    if serialized > 0 {
                        world.set_move_speed(&uid, serialized);
                        stats.move_speeds += 1;
                        changed = true;
                    }
                }
            }
            if changed {
                stats.players += 1;
            }
        }
        stats
    }

    fn remap_tree(&self, tree: &mut treeattr::Tree) {
        for (key, value) in tree {
            // Chiseled/microblock data stores material and decor block ids as
            // packed IntArrays (both in block entities and item attributes).
            if matches!(key.as_str(), "materials" | "decorIds" | "blockIds") {
                if let treeattr::Attr::IntArray(ids) = value {
                    for id in ids {
                        *id = self.block_remap.map(*id);
                    }
                }
            }
            if key == "beams" {
                if let treeattr::Attr::ByteArray(bytes) = value {
                    if let Some(remapped) =
                        crate::support_beams::remap(bytes, |id| self.block_remap.map(id))
                    {
                        *bytes = remapped;
                    }
                }
            }
            match value {
                treeattr::Attr::Tree(child) => self.remap_tree(child),
                treeattr::Attr::TreeArray(children) => {
                    for child in children {
                        self.remap_tree(child);
                    }
                }
                treeattr::Attr::ItemStack(Some(stack)) => self.remap_item_stack(stack),
                _ => {}
            }
        }
    }

    /// Remap one item stack from save ids to the server's ServerAssets ids.
    pub fn remap_item_stack_to_server(&self, stack: &mut treeattr::ItemStackAttr) {
        self.remap_item_stack(stack);
    }

    /// Remap one item stack from ServerAssets ids back to the save's id table.
    pub fn remap_item_stack_to_save(&self, stack: &mut treeattr::ItemStackAttr) {
        stack.id = if stack.class == 0 {
            self.block_remap.inverse(stack.id)
        } else {
            self.item_remap.inverse(stack.id)
        };
        remap_tree_to_save_with(&self.block_remap, &self.item_remap, &mut stack.attributes);
    }

    fn remap_item_stack(&self, stack: &mut treeattr::ItemStackAttr) {
        stack.id = if stack.class == 0 {
            self.block_remap.map(stack.id)
        } else {
            self.item_remap.map(stack.id)
        };
        self.remap_tree(&mut stack.attributes);
    }

    fn with_connection<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Option<T> {
        if self.connections.is_empty() {
            return None;
        }
        let index = self.next_connection.fetch_add(1, Ordering::Relaxed) % self.connections.len();
        let connection = self.connections[index].lock().expect("official save lock");
        f(&connection).ok()
    }

    pub(crate) fn chunk(&self, key: ChunkKey) -> Option<Arc<OfficialChunk>> {
        if let Ok(cache) = self.chunks.read() {
            if let Some(chunk) = cache.entries.get(&key) {
                return Some(Arc::clone(chunk));
            }
        }
        if !self.has_chunk(key) {
            return None;
        }

        let data = self.with_connection(|connection| {
            connection
                .prepare_cached("SELECT data FROM chunk WHERE position = ?1")?
                .query_row(params![to_chunk_index(key.0, key.1, key.2) as i64], |row| {
                    row.get::<_, Vec<u8>>(0)
                })
        })?;

        let mut saved = match SaveChunkProto::decode(data.as_slice()) {
            Ok(saved) => saved,
            Err(err) => {
                warn!(
                    "could not decode official chunk {}/{}/{}: {err}",
                    key.0, key.1, key.2
                );
                return None;
            }
        };
        let version = saved.saved_compression_version.unwrap_or(0);
        if let Err(err) = upgrade_old_style_chunk(&mut saved) {
            warn!(
                "could not upgrade official chunk {}/{}/{} from chunk data version {version}: {err:#}",
                key.0, key.1, key.2
            );
            return None;
        }
        // `WorldChunk.unpackNoLock` -> `ServerChunk.UpdateForVersion`.
        let upgraded = version < 2;

        let mut solid = match decode_layer(saved.blocks.as_deref()) {
            Ok(layer) => layer,
            Err(err) => {
                warn!(
                    "could not decode official block layer {}/{}/{}: {err:#}",
                    key.0, key.1, key.2
                );
                return None;
            }
        };
        let mut fluids = match decode_layer(saved.liquids.as_deref()) {
            Ok(layer) => layer,
            Err(err) => {
                debug!(
                    "could not decode official fluid layer {}/{}/{}: {err:#}",
                    key.0, key.1, key.2
                );
                vec![0; BLOCKS_PER_CHUNK]
            }
        };
        if !self.block_remap.identity {
            for id in &mut solid {
                *id = self.block_remap.map(*id);
            }
            for id in &mut fluids {
                *id = self.block_remap.map(*id);
            }
        }
        if upgraded {
            update_to_fluids_layer(&self.fluid_upgrades, &mut solid, &mut fluids);
        }
        let blocks_wire = if self.block_remap.identity && !upgraded {
            saved
                .blocks
                .as_ref()
                .filter(|bytes| !bytes.is_empty())
                .cloned()
                .unwrap_or_else(|| vec![0, 0, 0, 0])
        } else {
            encode_layer(&solid)
        };
        let liquids_wire = if self.block_remap.identity && !upgraded {
            saved
                .liquids
                .as_ref()
                .filter(|bytes| !bytes.is_empty())
                .cloned()
                .unwrap_or_else(|| vec![0, 0, 0, 0])
        } else {
            encode_layer(&fluids)
        };
        let solid_blocks = solid.clone();
        let fluid_blocks = fluids.clone();
        let mut blocks = solid;
        for (index, fluid) in fluids.iter().enumerate() {
            if blocks[index] == 0 && *fluid != 0 {
                blocks[index] = *fluid;
            }
        }
        let empty = saved.empty_before_save.unwrap_or(false) || blocks.iter().all(|id| *id == 0);

        // Saved light layers are normally passed through unchanged. Some
        // official saves were written without per-section light layers for
        // chunks that were only generated, never re-saved after a relight.
        // Those would otherwise be sent as pitch-black chunks even when they
        // are above ground, so synthesize a sunlight mask from the map
        // chunk's rain heights.
        let (light, light_sat) = if saved.light.as_ref().is_none_or(|bytes| bytes.is_empty())
            || saved
                .light_sat
                .as_ref()
                .is_none_or(|bytes| bytes.is_empty())
        {
            self.fallback_light(key, &blocks)
        } else {
            repair_single_value_light(saved.light, saved.light_sat)
        };
        let (decors_pos, mut decors_ids) = saved
            .decors
            .as_deref()
            .map(decode_decors)
            .unwrap_or_default();
        if !self.block_remap.identity {
            for id in &mut decors_ids {
                *id = self.block_remap.map(*id);
            }
        }
        let block_entities = decode_block_entities(self, &saved.block_entities);
        let reinforcements = decode_chunk_reinforcements(key, &saved.moddata);
        if !saved.block_entities.is_empty() || !decors_pos.is_empty() {
            debug!(
                "official chunk {}/{}/{}: {} block entities ({} saved), {} decors",
                key.0,
                key.1,
                key.2,
                block_entities.len(),
                saved.block_entities.len(),
                decors_pos.len()
            );
        }

        let wire = proto::ServerChunk {
            blocks: Some(blocks_wire),
            light,
            light_sat,
            liquids: Some(liquids_wire),
            light_positions: saved.light_positions,
            x: Some(key.0),
            y: Some(key.1),
            z: Some(key.2),
            entities: Vec::new(),
            block_entities: block_entities.clone(),
            moddata: Some(encode_moddata(&saved.moddata)),
            empty: Some(i32::from(empty)),
            decors_pos,
            decors_ids,
            compver: Some(version),
        };
        let sunlight = decode_sunlight(wire.light.as_deref(), wire.light_sat.as_deref())
            .map(|light| crate::world::shared_light_layer(&light));
        let field: Arc<[u8]> = Arc::from(packets::chunk_field(&wire));
        // Uniform layers (air, empty fluid, solid rock) share one allocation,
        // and the merged layer is the solid layer itself when there is no
        // fluid in the chunk.
        let fluid_blocks = crate::world::shared_layer(&fluid_blocks);
        let solid_blocks = crate::world::shared_layer(&solid_blocks);
        let blocks = if fluid_blocks.iter().all(|id| *id == 0) && *blocks == *solid_blocks {
            Arc::clone(&solid_blocks)
        } else {
            crate::world::shared_layer(&blocks)
        };
        let chunk = Arc::new(OfficialChunk {
            field,
            blocks,
            solid_blocks,
            fluid_blocks,
            decor_pos: wire.decors_pos.clone(),
            decor_ids: wire.decors_ids.clone(),
            block_entities,
            reinforcements,
            sunlight,
        });

        if let Ok(mut cache) = self.chunks.write() {
            if cache.entries.len() >= MAX_CACHE_CHUNKS {
                if let Some(old) = cache.order.pop_front() {
                    cache.entries.remove(&old);
                }
            }
            cache.entries.insert(key, Arc::clone(&chunk));
            cache.order.push_back(key);
        }
        Some(chunk)
    }
}

/// Entity id stored after the class and version strings in a save entity blob.
fn save_entity_id(data: &[u8]) -> Option<i64> {
    let (_, offset) = read_dotnet_string(data)?;
    let (_, version_len) = read_dotnet_string(data.get(offset..)?)?;
    let start = offset + version_len;
    Some(i64::from_le_bytes(
        data.get(start..start + 8)?.try_into().ok()?,
    ))
}

fn save_entity_class(data: &[u8]) -> Option<String> {
    read_dotnet_string(data).map(|(value, _)| value)
}

fn save_block_entity_pos(data: &[u8]) -> Option<(i32, i32, i32)> {
    let (_, mut offset) = read_dotnet_string(data)?;
    let (tree, _) = treeattr::decode(data.get(offset..)?).ok()?;
    offset = 0;
    let _ = offset;
    let mut x = None;
    let mut y = None;
    let mut z = None;
    for (key, value) in &tree {
        if let treeattr::Attr::Int(value) = value {
            match key.as_str() {
                "posx" => x = Some(*value),
                "posy" => y = Some(*value),
                "posz" => z = Some(*value),
                _ => {}
            }
        }
    }
    Some((x?, y?, z?))
}

fn open_read_only(path: &Path) -> Result<Connection> {
    // The server now reads from the writable `world/world.vcdbs` copy. A
    // normal read-only connection is required so subsequent reads see pages
    // committed to the WAL by the save writer. SQLite never writes the main
    // database through a read-only connection.
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open official save {}", path.display()))
}

/// Build a save-id -> local-id table from the save's `BlockIDs`/`ItemIDs`
/// dictionary. A vanilla 1.22.7 save uses the same asset codes as this server
/// but can assign different runtime numeric ids depending on asset load order,
/// so chunks and inventories must be translated through this table.
fn remap_tree_to_save_with(block_remap: &IdRemap, item_remap: &IdRemap, tree: &mut treeattr::Tree) {
    for (key, value) in tree {
        if matches!(key.as_str(), "materials" | "decorIds" | "blockIds") {
            if let treeattr::Attr::IntArray(ids) = value {
                for id in ids {
                    *id = block_remap.inverse(*id);
                }
            }
        }
        if key == "beams" {
            if let treeattr::Attr::ByteArray(bytes) = value {
                if let Some(remapped) =
                    crate::support_beams::remap(bytes, |id| block_remap.inverse(id))
                {
                    *bytes = remapped;
                }
            }
        }
        match value {
            treeattr::Attr::Tree(child) => remap_tree_to_save_with(block_remap, item_remap, child),
            treeattr::Attr::TreeArray(children) => {
                for child in children {
                    remap_tree_to_save_with(block_remap, item_remap, child);
                }
            }
            treeattr::Attr::ItemStack(Some(stack)) => {
                stack.id = if stack.class == 0 {
                    block_remap.inverse(stack.id)
                } else {
                    item_remap.inverse(stack.id)
                };
                remap_tree_to_save_with(block_remap, item_remap, &mut stack.attributes);
            }
            _ => {}
        }
    }
}

fn build_id_remap(
    mod_data: &[ChunkModEntry],
    key: &str,
    lookup: impl Fn(&str) -> Option<i32>,
    fallback: i32,
) -> IdRemap {
    let Some(entry) = mod_data
        .iter()
        .find(|entry| entry.key.as_deref() == Some(key))
    else {
        warn!("official save has no {key} table; using the save's ids unchanged");
        return IdRemap::identity();
    };
    let Some(data) = &entry.value else {
        warn!("official save {key} table is empty; using the save's ids unchanged");
        return IdRemap::identity();
    };
    let saved = match SavedCodeMap::decode(data.as_slice()) {
        Ok(saved) => saved,
        Err(err) => {
            warn!("could not decode official save {key} table: {err}");
            return IdRemap::identity();
        }
    };
    let max_id = saved
        .entries
        .iter()
        .filter_map(|entry| entry.id)
        .filter(|id| *id >= 0)
        .max()
        .unwrap_or(0);
    if max_id > 2_000_000 {
        warn!("official save {key} table has an unreasonable max id {max_id}");
        return IdRemap::identity();
    }
    let mut ids = vec![fallback; max_id as usize + 1];
    let mut mapped = 0usize;
    let mut unknown = 0usize;
    let mut unknown_codes = Vec::new();
    for entry in &saved.entries {
        let (Some(save_id), Some(code)) = (entry.id, entry.code.as_deref()) else {
            continue;
        };
        if save_id < 0 {
            continue;
        }
        match lookup(code) {
            Some(local_id) => {
                ids[save_id as usize] = local_id;
                mapped += 1;
            }
            None => {
                unknown += 1;
                if unknown_codes.len() < 8 {
                    unknown_codes.push(code.to_string());
                }
            }
        }
    }
    let identity = ids
        .iter()
        .enumerate()
        .all(|(index, local_id)| *local_id == index as i32);
    let max_local = ids.iter().copied().max().unwrap_or(0).max(0) as usize;
    let mut inverse = vec![0; max_local + 1];
    for (save_id, local_id) in ids.iter().enumerate() {
        if *local_id > 0 && inverse[*local_id as usize] == 0 {
            inverse[*local_id as usize] = save_id as i32;
        }
    }
    info!(
        "official save {key}: {mapped} mapped, {unknown} unknown, max id {max_id}, {}",
        if identity {
            "ids already match"
        } else {
            "remapping to ServerAssets ids"
        }
    );
    if !unknown_codes.is_empty() {
        info!("official save {key}: unknown codes {unknown_codes:?}");
    }
    IdRemap {
        ids,
        fallback,
        identity,
        inverse,
    }
}

fn table_exists(connection: &Connection, name: &str) -> bool {
    connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![name],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count > 0)
        .unwrap_or(false)
}

/// Convert a saved 32x32 u16 heightmap into the raw little-endian bytes the
/// client consumes (`ArrayConvert.ByteToUshort` is a straight memory copy).
fn heightmap_bytes(values: &[u32]) -> Vec<u8> {
    const VALUES: usize = (CHUNK_SIZE * CHUNK_SIZE) as usize;
    let mut out = Vec::with_capacity(VALUES * 2);
    for index in 0..VALUES {
        let value = values.get(index).copied().unwrap_or(0) as u16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn int_map(map: Option<SavedIntMapProto>) -> proto::IntMap {
    match map {
        Some(map) => proto::IntMap {
            data: map.data,
            size: Some(map.size.unwrap_or(0)),
            top_left_padding: Some(map.top_left_padding.unwrap_or(0)),
            bottom_right_padding: Some(map.bottom_right_padding.unwrap_or(0)),
        },
        None => proto::IntMap {
            data: Vec::new(),
            size: Some(0),
            top_left_padding: Some(0),
            bottom_right_padding: Some(0),
        },
    }
}

pub(crate) fn decode_moddata_dictionary(data: &[u8]) -> Option<Vec<ChunkModEntry>> {
    let mut offset = 0usize;
    let mut out = Vec::new();
    while offset < data.len() {
        let key = read_varint(data, &mut offset)?;
        if key >> 3 != 1 || key & 7 != 2 {
            return None;
        }
        let len = read_varint(data, &mut offset)? as usize;
        let message = data.get(offset..offset + len)?;
        offset += len;
        out.push(ChunkModEntry::decode(message).ok()?);
    }
    Some(out)
}

pub(crate) fn decode_proto_double(data: &[u8]) -> Option<f64> {
    let mut offset = 0usize;
    let key = read_varint(data, &mut offset)?;
    if key != 0x09 {
        return None;
    }
    let bytes = data.get(offset..offset + 8)?;
    Some(f64::from_le_bytes(bytes.try_into().ok()?))
}

/// Return map-region moddata with the live `weatherState` entry. The client
/// creates a region's weather simulation from this value; without it a newly
/// generated region starts from a random pattern and can show different
/// weather than the neighbouring old regions.
pub(crate) fn moddata_with_weather_state(moddata: Option<&[u8]>, weather_state: &[u8]) -> Vec<u8> {
    let mut entries = moddata
        .and_then(decode_moddata_dictionary)
        .unwrap_or_default();
    entries.retain(|entry| entry.key.as_deref() != Some("weatherState"));
    entries.push(ChunkModEntry {
        key: Some("weatherState".to_string()),
        value: Some(weather_state.to_vec()),
    });
    encode_moddata(&entries)
}

/// Serialize a dictionary<string, byte[]> the way `SerializerUtil.Serialize`
/// (protobuf-net) does. Empty output is a valid empty dictionary.
fn encode_moddata(entries: &[ChunkModEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in entries {
        let message = entry.encode_to_vec();
        out.push(0x0a);
        write_varint(&mut out, message.len() as u64);
        out.extend_from_slice(&message);
    }
    out
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// Decode the official `EntityPlayerSerialized` blob:
/// class-name string, save version string, entity id, watched attributes tree,
/// then the entity position (x/y/z doubles, roll/yaw/pitch floats).
fn decode_entity_player(
    data: &[u8],
) -> (
    Option<SavedCharacter>,
    Option<Position>,
    Option<SurvivalState>,
) {
    let (_, class_end) = match read_dotnet_string(data) {
        Some(value) => value,
        None => return (None, None, None),
    };
    let (_, version_end) = match read_dotnet_string(&data[class_end..]) {
        Some(value) => value,
        None => return (None, None, None),
    };
    let tree_start = class_end + version_end + 8; // entity id (long)
    let (tree, consumed) = match treeattr::decode(data.get(tree_start..).unwrap_or_default()) {
        Ok(value) => value,
        Err(_) => return (None, None, None),
    };
    let mut character = SavedCharacter::default();
    for (key, value) in &tree {
        match (key.as_str(), value) {
            ("characterClass", treeattr::Attr::Str(text)) => {
                character.character_class = Some(text.clone())
            }
            ("voicetype", treeattr::Attr::Str(text)) => character.voice_type = Some(text.clone()),
            ("voicepitch", treeattr::Attr::Str(text)) => character.voice_pitch = Some(text.clone()),
            ("skinConfig", treeattr::Attr::Tree(config)) => {
                if let Some((_, treeattr::Attr::Tree(parts))) =
                    config.iter().find(|(key, _)| key == "appliedParts")
                {
                    for (part, variant) in parts {
                        if let treeattr::Attr::Str(variant) = variant {
                            character.skin_parts.push((part.clone(), variant.clone()));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let character = if character.skin_parts.is_empty()
        && character.character_class.is_none()
        && character.voice_type.is_none()
        && character.voice_pitch.is_none()
    {
        None
    } else {
        Some(character)
    };

    let pos_start = tree_start + consumed;
    let mut survival = SurvivalState::default();
    let mut survival_found = false;
    let read_float = |path: &str| treeattr::get_float_path(&tree, path);
    if let Some(value) = read_float("health/currenthealth") {
        survival.health = Some(value);
        survival_found = true;
    }
    if let Some(value) = read_float("health/basemaxhealth") {
        survival.base_max_health = value;
        survival_found = true;
    }
    if let Some(value) = read_float("hunger/currentsaturation") {
        survival.saturation = value;
        survival_found = true;
    }
    if let Some(value) = read_float("hunger/maxsaturation") {
        survival.max_saturation = value.max(1.0);
        survival_found = true;
    }
    for (field, target) in [
        (
            "saturationlossdelayfruit",
            &mut survival.saturation_loss_delay_fruit,
        ),
        (
            "saturationlossdelayvegetable",
            &mut survival.saturation_loss_delay_vegetable,
        ),
        (
            "saturationlossdelayprotein",
            &mut survival.saturation_loss_delay_protein,
        ),
        (
            "saturationlossdelaygrain",
            &mut survival.saturation_loss_delay_grain,
        ),
        (
            "saturationlossdelaydairy",
            &mut survival.saturation_loss_delay_dairy,
        ),
        ("fruitLevel", &mut survival.fruit_level),
        ("vegetableLevel", &mut survival.vegetable_level),
        ("grainLevel", &mut survival.grain_level),
        ("proteinLevel", &mut survival.protein_level),
        ("dairyLevel", &mut survival.dairy_level),
    ] {
        if let Some(value) = read_float(&format!("hunger/{field}")) {
            *target = value;
            survival_found = true;
        }
    }
    if let Some(value) = read_float("bodyTemp/bodytemp") {
        survival.body_temp = value;
        survival_found = true;
    }
    if let Some(value) = read_float("wetness") {
        survival.wetness = value;
        survival_found = true;
    }
    if let Some(value) = read_float("temporalStability") {
        survival.temporal_stability = value.clamp(0.0, 1.0);
        survival_found = true;
    }
    let survival = survival_found.then_some(survival);

    let position = data.get(pos_start..pos_start + 40).and_then(|bytes| {
        let x = f64::from_le_bytes(bytes[0..8].try_into().ok()?);
        let y = f64::from_le_bytes(bytes[8..16].try_into().ok()?);
        let z = f64::from_le_bytes(bytes[16..24].try_into().ok()?);
        // EntityPos.ToBytes writes roll, yaw, pitch.
        let yaw = f32::from_le_bytes(bytes[28..32].try_into().ok()?);
        let pitch = f32::from_le_bytes(bytes[32..36].try_into().ok()?);
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return None;
        }
        Some(Position {
            x,
            y,
            z,
            yaw,
            pitch,
        })
    });
    (character, position, survival)
}

/// Saved block entries are a .NET BinaryWriter string (class name) followed by
/// the block entity's TreeAttribute blob. The position lives in that tree.
fn read_le_f64(data: &[u8], offset: usize) -> Option<f64> {
    Some(f64::from_le_bytes(
        data.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

fn read_le_f32(data: &[u8], offset: usize) -> Option<f32> {
    Some(f32::from_le_bytes(
        data.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

/// Decode one `ServerChunk.EntitiesSerialized` entry.
///
/// The blob is a .NET class-name string followed by
/// `Entity.ToBytes(forClient: false)`: version string, entity id, watched
/// attributes tree, `EntityPos`, `PositionBeforeFalling`, entity code and the
/// server-side attributes tree. Unknown/corrupt entries are skipped.
fn decode_imported_entity(world: &OfficialWorld, data: &[u8]) -> Option<ImportedEntity> {
    let (class_name, offset) = read_dotnet_string(data)?;
    if !class_name.starts_with("Entity") {
        return None;
    }
    let (version, version_len) = read_dotnet_string(data.get(offset..)?)?;
    if !version.starts_with("1.22") {
        return None;
    }
    let mut offset = offset + version_len;
    let entity_id = i64::from_le_bytes(data.get(offset..offset + 8)?.try_into().ok()?);
    offset += 8;
    let tree_offset = offset;
    let (mut watched, consumed) = treeattr::decode(data.get(offset..)?).ok()?;
    let tree_len = consumed;
    offset += consumed;
    let x = read_le_f64(data, offset)?;
    offset += 8;
    let raw_y = read_le_f64(data, offset)?;
    offset += 8;
    let z = read_le_f64(data, offset)?;
    offset += 8;
    offset += 4; // roll
    let yaw = read_le_f32(data, offset)? as f64;
    offset += 4;
    let pitch = read_le_f32(data, offset)? as f64;
    offset += 4;
    offset += 4; // stance
    let mx = read_le_f64(data, offset)?;
    offset += 8;
    let my = read_le_f64(data, offset)?;
    offset += 8;
    let mz = read_le_f64(data, offset)?;
    offset += 8;
    offset += 24; // PositionBeforeFalling
    let (code, code_len) = read_dotnet_string(data.get(offset..)?)?;
    let after_code = offset + code_len;
    if code.is_empty() || !x.is_finite() || !raw_y.is_finite() || !z.is_finite() {
        return None;
    }
    let projectile_stack = if class_name == "EntityProjectile" || class_name == "EntityThrownItem" {
        decode_projectile_stack(world, data, after_code)
    } else {
        None
    };
    world.remap_tree(&mut watched);
    // The saved Y is `InternalY`; the server keeps entity positions in the
    // same internal coordinates. Mini-dimension entities (WorldEdit
    // previews, vehicle sub-worlds) have no host on this server.
    let dimension = crate::dimensions::dimension_of_y(raw_y);
    if dimension != crate::dimensions::NORMAL_WORLD && dimension != crate::dimensions::ALT_WORLD {
        return None;
    }
    let y = raw_y;
    let yaw = if yaw.is_finite() { yaw as f32 } else { 0.0 };
    let pitch = if pitch.is_finite() { pitch as f32 } else { 0.0 };
    let stack = watched.iter().find_map(|(key, value)| {
        if key == "itemstack" {
            if let treeattr::Attr::ItemStack(Some(stack)) = value {
                return Some(stack.to_proto());
            }
        }
        None
    });
    let alive = watched
        .iter()
        .find_map(|(key, value)| match (key.as_str(), value) {
            ("entityDead", treeattr::Attr::Int(dead)) => Some(*dead == 0),
            _ => None,
        })
        .unwrap_or(true);
    let health = treeattr::get_float_path(&watched, "health/currenthealth").unwrap_or(0.0);
    let attributes = (!watched.is_empty()).then(|| treeattr::encode(&watched));
    Some(ImportedEntity {
        entity_id,
        code,
        class_name,
        position: Position {
            x,
            y,
            z,
            yaw,
            pitch,
        },
        motion: (
            if mx.is_finite() {
                mx.clamp(-64.0, 64.0)
            } else {
                0.0
            },
            if my.is_finite() {
                my.clamp(-64.0, 64.0)
            } else {
                0.0
            },
            if mz.is_finite() {
                mz.clamp(-64.0, 64.0)
            } else {
                0.0
            },
        ),
        health,
        alive,
        stack,
        projectile_stack,
        attributes,
        age_seconds: 0.0,
        raw: data.to_vec(),
        tree_offset,
        tree_len,
    })
}

/// Decode the `ProjectileStack` stored after `EntityProjectileBase`'s body.
fn decode_projectile_stack(
    world: &OfficialWorld,
    data: &[u8],
    offset: usize,
) -> Option<proto::ItemStack> {
    let mut offset = offset;
    let (attributes, consumed) = treeattr::decode(data.get(offset..)?).ok()?;
    offset += consumed;
    let (animations, consumed) = treeattr::decode(data.get(offset..)?).ok()?;
    offset += consumed;
    let _ = (attributes, animations);
    let _before_collided = *data.get(offset)?;
    offset += 1;
    let class = i32::from_le_bytes(data.get(offset..offset + 4)?.try_into().ok()?);
    offset += 4;
    let id = i32::from_le_bytes(data.get(offset..offset + 4)?.try_into().ok()?);
    offset += 4;
    let size = i32::from_le_bytes(data.get(offset..offset + 4)?.try_into().ok()?);
    offset += 4;
    let (mut attributes, _) = treeattr::decode(data.get(offset..)?).ok()?;
    world.remap_tree(&mut attributes);
    let id = if class == 0 {
        world.block_remap.map(id)
    } else {
        world.item_remap.map(id)
    };
    Some(proto::ItemStack {
        item_class: Some(class),
        item_id: Some(id),
        stack_size: Some(size),
        attributes: if attributes.is_empty() {
            None
        } else {
            Some(treeattr::encode(&attributes))
        },
    })
}

impl OfficialWorld {
    fn fallback_light(
        &self,
        key: (i32, i32, i32),
        blocks: &[i32],
    ) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
        let base_y = key.1.div_euclid(32) * 32;
        let rain = self
            .map_chunk(key.0, key.2)
            .and_then(|map| map.rain_height_map)
            .filter(|bytes| bytes.len() >= 2048);
        let mut bits = vec![0u8; BLOCKS_PER_CHUNK / 8];
        let mut has_air = false;
        for z in 0..32usize {
            for x in 0..32usize {
                let rain_surface = rain.as_ref().map(|bytes| {
                    let index = (z * 32 + x) * 2;
                    u16::from_le_bytes([bytes[index], bytes[index + 1]]) as i32
                });
                let mut highest = None;
                for ly in (0..32i32).rev() {
                    let index = (ly as usize * 32 + z) * 32 + x;
                    if blocks.get(index).copied().unwrap_or(0) != 0 {
                        highest = Some(base_y + ly);
                        break;
                    }
                }
                let surface = rain_surface.or(highest);
                let Some(surface) = surface else {
                    // Entirely air column above the terrain.
                    for ly in 0..32usize {
                        let index = (ly * 32 + z) * 32 + x;
                        bits[index / 8] |= 1 << (index % 8);
                        has_air = true;
                    }
                    continue;
                };
                for ly in 0..32i32 {
                    let y = base_y + ly;
                    let index = (ly as usize * 32 + z) * 32 + x;
                    if y > surface || y >= surface.saturating_sub(8) {
                        bits[index / 8] |= 1 << (index % 8);
                        has_air = true;
                    }
                }
            }
        }
        if !has_air {
            return (Some(Vec::new()), Some(Vec::new()));
        }
        let light = zstd::bulk::compress(&bits, -3).unwrap_or_default();
        let mut palette = Vec::with_capacity(8);
        palette.extend_from_slice(&0i32.to_le_bytes());
        palette.extend_from_slice(&22i32.to_le_bytes());
        let light_sat = zstd::bulk::compress(&palette, -3).unwrap_or_default();
        (Some(light), Some(light_sat))
    }
}

fn decode_block_entities(world: &OfficialWorld, entries: &[Vec<u8>]) -> Vec<proto::BlockEntity> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some((classname, offset)) = read_dotnet_string(entry) else {
            continue;
        };
        // An empty class name makes the official client throw in
        // `ClassRegistry.CreateBlockEntity` while preloading a chunk packet.
        // Old saves can contain such entries (for example a Mold station
        // written before its entity class was recorded); drop them from the
        // outgoing chunk instead of crashing the client.
        if classname.is_empty() {
            continue;
        }
        if offset > entry.len() {
            continue;
        }
        let data = &entry[offset..];
        let Ok((mut tree, _)) = treeattr::decode(data) else {
            continue;
        };
        let Some((pos_x, pos_y, pos_z)) = tree_position(&tree) else {
            continue;
        };
        let remapped = !world.block_remap.identity || !world.item_remap.identity;
        if remapped {
            world.remap_tree(&mut tree);
        }
        // Generated ruin microblocks keep the schematic `meta-blocklayer`
        // entry even after all of its cuboids were removed. The client tries
        // to build a VoxelMaterial for every entry and can throw in
        // MeshData.AddColorMapIndex while tesselating the chunk (#5156).
        treeattr::compact_microblock_materials(&mut tree);
        out.push(proto::BlockEntity {
            classname: Some(classname),
            pos_x: Some(pos_x),
            pos_y: Some(pos_y),
            pos_z: Some(pos_z),
            data: Some(treeattr::encode(&tree)),
        });
    }
    out
}

fn write_dotnet_string(out: &mut Vec<u8>, value: &str) {
    let mut length = value.len();
    loop {
        let mut byte = (length & 0x7f) as u8;
        length >>= 7;
        if length != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if length == 0 {
            break;
        }
    }
    out.extend_from_slice(value.as_bytes());
}

fn read_dotnet_string(data: &[u8]) -> Option<(String, usize)> {
    let mut length = 0usize;
    let mut shift = 0usize;
    let mut offset = 0usize;
    loop {
        let byte = *data.get(offset)?;
        offset += 1;
        length |= ((byte & 0x7f) as usize) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 28 {
            return None;
        }
    }
    let bytes = data.get(offset..offset + length)?;
    offset += length;
    Some((String::from_utf8_lossy(bytes).to_string(), offset))
}

fn tree_position(tree: &treeattr::Tree) -> Option<(i32, i32, i32)> {
    let mut x = None;
    let mut y = None;
    let mut z = None;
    for (key, value) in tree {
        if let treeattr::Attr::Int(value) = value {
            match key.as_str() {
                "posx" => x = Some(*value),
                "posy" => y = Some(*value),
                "posz" => z = Some(*value),
                _ => {}
            }
        }
    }
    Some((x?, y?, z?))
}

/// Saved decor data is a packed array of (chunk-local index, block id) pairs.
fn decode_decors(data: &[u8]) -> (Vec<i32>, Vec<i32>) {
    let mut positions = Vec::with_capacity(data.len() / 8);
    let mut ids = Vec::with_capacity(data.len() / 8);
    for pair in data.chunks_exact(8) {
        positions.push(i32::from_le_bytes(pair[..4].try_into().unwrap()));
        ids.push(i32::from_le_bytes(pair[4..].try_into().unwrap()));
    }
    (positions, ids)
}

/// Convert the official playerdata inventory trees into the Rust inventory
/// representation. Unknown inventory classes are ignored.
fn import_inventory(
    world: &OfficialWorld,
    entries: &HashMap<String, Vec<u8>>,
) -> Option<PlayerInventory> {
    let mut inventory = PlayerInventory::new();
    let mut found = false;
    for (key, data) in entries {
        let class = key.split('-').next().unwrap_or_default();
        let Ok((tree, _)) = treeattr::decode(data) else {
            continue;
        };
        let slots = parse_slots(&tree);
        let target = match class {
            "hotbar" => &mut inventory.hotbar,
            "backpack" => &mut inventory.backpack,
            "character" => &mut inventory.character,
            "craftinggrid" => &mut inventory.crafting,
            "ground" => &mut inventory.ground,
            "mouse" => &mut inventory.mouse,
            _ => continue,
        };
        // A recognized (even empty) inventory class means the save knows this
        // player. Do not hand them the new-player starting kit on join.
        found = true;
        for (index, mut stack) in slots {
            world.remap_item_stack(&mut stack);
            if stack.id <= 0 {
                continue;
            }
            if let Some(slot) = target.get_mut(index) {
                *slot = Some(proto::ItemStack {
                    item_class: Some(stack.class),
                    item_id: Some(stack.id),
                    stack_size: Some(stack.size),
                    attributes: Some(treeattr::encode(&stack.attributes)),
                });
            }
        }
    }
    found.then_some(inventory)
}

fn parse_slots(tree: &treeattr::Tree) -> Vec<(usize, treeattr::ItemStackAttr)> {
    let mut slots = Vec::new();
    for (key, value) in tree {
        if key != "slots" {
            continue;
        }
        let treeattr::Attr::Tree(entries) = value else {
            continue;
        };
        for (slot_key, slot_value) in entries {
            let treeattr::Attr::ItemStack(Some(stack)) = slot_value else {
                continue;
            };
            if let Ok(index) = slot_key.parse::<usize>() {
                slots.push((index, stack.clone()));
            }
        }
    }
    slots
}

/// Repair light sections written by the older encoder whose palette was
/// `[value]` for a uniform non-zero section. The official client's
/// `ChunkDataLayer.DecompressSeparate` treats a one-entry palette as
/// `GetFromBits0` and returns zero for every cell, making the section black.
/// Vanilla palettes always reserve index 0 for zero, so rewrite the section as
/// `[0, value]` with every palette index set to 1.
fn repair_single_value_light(
    light: Option<Vec<u8>>,
    light_sat: Option<Vec<u8>>,
) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let Some(sat_bytes) = light_sat.as_deref() else {
        return (light, light_sat);
    };
    let Ok(palette) = zstd::stream::decode_all(Cursor::new(sat_bytes)) else {
        return (light, light_sat);
    };
    if palette.len() != 4 {
        return (light, light_sat);
    }
    let value = i32::from_le_bytes(palette[..4].try_into().unwrap());
    if value == 0 {
        return (light, light_sat);
    }
    let mut new_palette = Vec::with_capacity(8);
    new_palette.extend_from_slice(&0i32.to_le_bytes());
    new_palette.extend_from_slice(&value.to_le_bytes());
    let bits = vec![0xFFu8; 4096];
    let Ok(new_light) = zstd::bulk::compress(&bits, -3) else {
        return (light, light_sat);
    };
    let Ok(new_sat) = zstd::bulk::compress(&new_palette, -3) else {
        return (light, light_sat);
    };
    (Some(new_light), Some(new_sat))
}

/// `ChunkDataLayer.DecompressSeparate` for the light layer: zstd bit planes
/// in `light`, zstd i32 palette in `light_sat`. Returns sunlight (low 5 bits).
fn decode_sunlight(light: Option<&[u8]>, light_sat: Option<&[u8]>) -> Option<Vec<u8>> {
    let palette_bytes = zstd::stream::decode_all(Cursor::new(light_sat?)).ok()?;
    let palette: Vec<i32> = palette_bytes
        .chunks_exact(4)
        .map(|c| i32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    if palette.is_empty() {
        return None;
    }
    let bitsize = if palette.len() <= 1 {
        palette.len()
    } else {
        (usize::BITS - (palette.len() - 1).leading_zeros()) as usize
    };
    if bitsize == 0 || palette.len() == 1 {
        return Some(vec![(palette[0] & 0x1f) as u8; BLOCKS_PER_CHUNK]);
    }
    let planes = zstd::stream::decode_all(Cursor::new(light?)).ok()?;
    if planes.len() < bitsize * 4096 {
        return None;
    }
    let mut out = vec![0u8; BLOCKS_PER_CHUNK];
    for (index, value) in out.iter_mut().enumerate() {
        let word = index / 32;
        let bit = index % 32;
        let mut palette_index = 0usize;
        for plane in 0..bitsize {
            let offset = plane * 4096 + word * 4;
            let w = u32::from_le_bytes(planes[offset..offset + 4].try_into().unwrap());
            palette_index |= (((w >> bit) & 1) as usize) << plane;
        }
        *value = (palette.get(palette_index).copied().unwrap_or(0) & 0x1f) as u8;
    }
    Some(out)
}

/// What `BlockChunkDataLayer.UpdateToFluidsLayer` does with a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FluidUpgrade {
    /// `Block.ForFluidsLayer`: moved out of the solid layer.
    Move,
    /// `Block.RemapToLiquidsLayer`: the named fluid is added under it.
    Add(i32),
}

/// Blocks whose class is (a subclass of) `BlockForFluidsLayer`, and the
/// `RemapToLiquidsLayer` overrides of `BlockSeaweed` and `BlockReeds`.
fn fluid_upgrades(assets: &AssetRegistry) -> HashMap<i32, FluidUpgrade> {
    let id_of = |code: &str| {
        assets
            .block_by_code(code)
            .or_else(|| assets.block_by_code(&format!("game:{code}")))
            .and_then(|block| block.block_id)
    };
    let water = id_of("water-still-7");
    let ice = id_of("lakeice");
    let mut out = HashMap::new();
    for (index, block) in assets.blocks().enumerate() {
        let id = block.block_id.unwrap_or(index as i32);
        let class = block.blockclass.as_deref().unwrap_or("");
        let action = match class {
            "BlockForFluidsLayer"
            | "BlockWater"
            | "BlockWaterflowing"
            | "BlockWaterfall"
            | "BlockLava"
            | "BlockLakeIce" => Some(FluidUpgrade::Move),
            "BlockSeaweed" | "BlockCrowfoot" => water.map(FluidUpgrade::Add),
            "BlockReeds" => {
                let code = block.code.as_deref().unwrap_or("");
                let code = code.rsplit(':').next().unwrap_or(code);
                match code.split('-').nth(2) {
                    Some("water") => water.map(FluidUpgrade::Add),
                    Some("ice") => ice.map(FluidUpgrade::Add),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(action) = action {
            out.insert(id, action);
        }
    }
    out
}

/// `ChunkData.UpdateFluids` for a chunk loaded from data version 0 or 1.
fn update_to_fluids_layer(
    upgrades: &HashMap<i32, FluidUpgrade>,
    solid: &mut [i32],
    fluids: &mut [i32],
) {
    for (block, fluid) in solid.iter_mut().zip(fluids.iter_mut()) {
        if *block == 0 {
            continue;
        }
        match upgrades.get(block) {
            Some(FluidUpgrade::Move) => {
                *fluid = *block;
                *block = 0;
            }
            Some(FluidUpgrade::Add(id)) => *fluid = *id,
            None => {}
        }
    }
}

/// Raw deflate (`CompressionDeflate`, chunk data version 0).
fn inflate_raw(data: &[u8]) -> Result<Vec<u8>> {
    miniz_oxide::inflate::decompress_to_vec(data).map_err(|err| anyhow::anyhow!("inflate: {err:?}"))
}

/// `ChunkData.OldStyleUnpack` + `CreateNewDataFromOld` for chunk data
/// version 0, re-encoded in the version 2 layer format. Version 1 chunks
/// already use the current layer format and are left untouched (their fluid
/// layer is rebuilt by [`update_to_fluids_layer`]).
fn upgrade_old_style_chunk(saved: &mut SaveChunkProto) -> Result<()> {
    if saved.saved_compression_version.unwrap_or(0) != 0 {
        return Ok(());
    }
    let read_u16 = |bytes: Option<&[u8]>| -> Result<Vec<u16>> {
        let mut out = vec![0u16; BLOCKS_PER_CHUNK];
        if let Some(bytes) = bytes.filter(|b| !b.is_empty()) {
            let raw = inflate_raw(bytes)?;
            for (value, pair) in out.iter_mut().zip(raw.chunks_exact(2)) {
                *value = u16::from_le_bytes([pair[0], pair[1]]);
            }
        }
        Ok(out)
    };
    let old_blocks = read_u16(saved.blocks.as_deref()).context("old block array")?;
    let old_light = read_u16(saved.light.as_deref()).context("old light array")?;
    let mut old_light_sat = vec![0u8; BLOCKS_PER_CHUNK];
    if let Some(bytes) = saved.light_sat.as_deref().filter(|b| !b.is_empty()) {
        let raw = inflate_raw(bytes).context("old light saturation array")?;
        let n = raw.len().min(BLOCKS_PER_CHUNK);
        old_light_sat[..n].copy_from_slice(&raw[..n]);
    }
    // `BlockChunkDataLayer.PopulateFrom`.
    let blocks: Vec<i32> = old_blocks
        .iter()
        .zip(&old_light_sat)
        .map(|(&block, &sat)| block as i32 | (((sat as i32) & 0xFFF8) << 13))
        .collect();
    // `SetLight(i, oldLight | (oldLightSat & 7) << 16)`.
    let light: Vec<i32> = old_light
        .iter()
        .zip(&old_light_sat)
        .map(|(&light, &sat)| light as i32 | (((sat & 7) as i32) << 16))
        .collect();
    saved.blocks = Some(encode_layer(&blocks));
    let (light_bits, light_palette) = encode_layer_separate(&light);
    saved.light = Some(light_bits);
    saved.light_sat = Some(light_palette);
    saved.liquids = None;
    // Bit layers are now in the version 1 layout; `UpdateForVersion` still
    // has to run, which callers detect from the original version.
    Ok(())
}

/// `ChunkDataLayer.CompressSeparate`: zstd bit planes and zstd palette.
/// Palette (first-seen order, starting with 0) and per-value palette indices
/// for a 32x32x32 layer. Consecutive equal values are common, so the last
/// lookup is reused before touching the hash map.
fn build_palette(values: &[i32]) -> (Vec<i32>, Vec<u16>) {
    let mut palette = vec![0i32];
    let mut lookup: rustc_hash::FxHashMap<i32, u16> = rustc_hash::FxHashMap::default();
    lookup.insert(0, 0);
    let mut indices = Vec::with_capacity(values.len());
    let mut last_value = 0i32;
    let mut last_index = 0u16;
    for &value in values {
        if value != last_value {
            last_index = *lookup.entry(value).or_insert_with(|| {
                palette.push(value);
                // Callers reject palettes past 15 bits, so this saturating
                // cast is never observed in encoded output.
                (palette.len() - 1).min(u16::MAX as usize) as u16
            });
            last_value = value;
        }
        indices.push(last_index);
    }
    (palette, indices)
}

/// Pack palette indices into `bitsize` planes of 1024 little-endian words.
fn pack_bit_planes(indices: &[u16], bitsize: usize) -> Vec<u8> {
    let mut words = vec![0u32; bitsize * 1024];
    for (word_index, group) in indices.chunks(32).enumerate() {
        for bit in 0..bitsize {
            let mut word = 0u32;
            for (offset, palette_index) in group.iter().enumerate() {
                word |= (((*palette_index as u32) >> bit) & 1) << offset;
            }
            words[bit * 1024 + word_index] = word;
        }
    }
    let mut data = Vec::with_capacity(words.len() * 4);
    for word in words {
        data.extend_from_slice(&word.to_le_bytes());
    }
    data
}

fn encode_layer_separate(values: &[i32]) -> (Vec<u8>, Vec<u8>) {
    let (palette, indices) = build_palette(values);
    if palette.len() == 1 {
        // An all-dark layer (bitsize 0) is stored as empty arrays.
        return (Vec::new(), Vec::new());
    }
    let bitsize = palette.len().next_power_of_two().trailing_zeros() as usize;
    let bits = pack_bit_planes(&indices, bitsize);
    let palette_bytes: Vec<u8> = palette.iter().flat_map(|v| v.to_le_bytes()).collect();
    (
        zstd::bulk::compress(&bits, -3).expect("in-memory zstd compression cannot fail"),
        zstd::bulk::compress(&palette_bytes, -3).expect("in-memory zstd compression cannot fail"),
    )
}

pub(crate) fn decode_layer(data: Option<&[u8]>) -> Result<Vec<i32>> {
    let mut blocks = vec![0i32; BLOCKS_PER_CHUNK];
    let Some(data) = data else {
        return Ok(blocks);
    };
    if data.len() < 4 {
        if data.is_empty() {
            return Ok(blocks);
        }
        bail!("compressed layer is only {} bytes", data.len());
    }
    let header = i32::from_le_bytes(data[..4].try_into().unwrap());
    if header == 0 {
        return Ok(blocks);
    }

    let (palette, data_offset) = if header < 0 {
        let palette_bytes = (-header) as usize;
        if palette_bytes % 4 != 0 || data.len() < 4 + palette_bytes {
            bail!("invalid raw palette length {palette_bytes}");
        }
        let mut palette = Vec::with_capacity(palette_bytes / 4);
        for chunk in data[4..4 + palette_bytes].chunks_exact(4) {
            palette.push(i32::from_le_bytes(chunk.try_into().unwrap()));
        }
        (palette, 4 + palette_bytes)
    } else {
        let compressed_len = header as usize;
        if data.len() < 4 + compressed_len {
            bail!("invalid compressed palette length {compressed_len}");
        }
        let bytes = zstd::stream::decode_all(Cursor::new(&data[4..4 + compressed_len]))
            .context("decompress palette")?;
        if bytes.len() % 4 != 0 {
            bail!("decompressed palette length is not a multiple of four");
        }
        let mut palette = Vec::with_capacity(bytes.len() / 4);
        for chunk in bytes.chunks_exact(4) {
            palette.push(i32::from_le_bytes(chunk.try_into().unwrap()));
        }
        (palette, 4 + compressed_len)
    };

    if palette.len() <= 1 {
        return Ok(blocks);
    }
    let rounded = palette.len().next_power_of_two();
    let bitsize = rounded.trailing_zeros() as usize;
    if bitsize == 0 {
        return Ok(blocks);
    }
    let raw = zstd::stream::decode_all(Cursor::new(&data[data_offset..]))
        .context("decompress bit layer")?;
    let needed = bitsize * 1024 * 4;
    if raw.len() < needed {
        bail!("bit layer is {} bytes, expected {needed}", raw.len());
    }

    let mut indices = vec![0u32; BLOCKS_PER_CHUNK];
    for slice_index in 0..bitsize {
        let slice = &raw[slice_index * 4096..(slice_index + 1) * 4096];
        for word_index in 0..1024 {
            let word = u32::from_le_bytes(
                slice[word_index * 4..word_index * 4 + 4]
                    .try_into()
                    .unwrap(),
            );
            if word == 0 {
                continue;
            }
            let base = word_index * 32;
            let mut bits = word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                indices[base + bit] |= 1 << slice_index;
                bits &= bits - 1;
            }
        }
    }
    for (index, palette_index) in indices.into_iter().enumerate() {
        blocks[index] = palette.get(palette_index as usize).copied().unwrap_or(0);
    }
    Ok(blocks)
}

/// Encode a 32x32x32 block layer in the game's `ChunkDataLayer.Compress`
/// format. Used after official-save block ids have been remapped to this
/// server's ServerAssets ids.
pub(crate) fn encode_layer(blocks: &[i32]) -> Vec<u8> {
    if blocks.iter().all(|id| *id == 0) {
        return vec![0, 0, 0, 0];
    }
    let (palette, indices) = build_palette(blocks);
    let bitsize = palette.len().next_power_of_two().trailing_zeros() as usize;
    if bitsize == 0 || bitsize > 15 {
        // A chunk cannot legitimately contain 32k distinct blocks; fall back
        // to air rather than emitting data the client cannot decode.
        debug!("cannot encode official block layer with {bitsize} bits");
        return vec![0, 0, 0, 0];
    }
    let data = pack_bit_planes(&indices, bitsize);
    let compressed =
        zstd::bulk::compress(&data, -3).expect("in-memory zstd compression cannot fail");

    let mut palette_bytes = Vec::with_capacity(palette.len() * 4);
    for id in &palette {
        palette_bytes.extend_from_slice(&id.to_le_bytes());
    }
    let mut out = Vec::new();
    if palette_bytes.len() > 18 * 4 {
        let compressed_palette = zstd::bulk::compress(&palette_bytes, -3)
            .expect("in-memory zstd compression cannot fail");
        out.extend_from_slice(&(compressed_palette.len() as i32).to_le_bytes());
        out.extend_from_slice(&compressed_palette);
    } else {
        out.extend_from_slice(&(-(palette_bytes.len() as i32)).to_le_bytes());
        out.extend_from_slice(&palette_bytes);
    }
    out.extend_from_slice(&compressed);
    out
}

/// Translate a compressed block layer's palette to save ids while reusing the
/// original bit planes. Returns the original bytes when no id changes.
fn remap_layer(layer: Option<&[u8]>, inverse: &[i32]) -> Vec<u8> {
    let Some(data) = layer else {
        return vec![0, 0, 0, 0];
    };
    if data.len() < 4 {
        return data.to_vec();
    }
    let header = i32::from_le_bytes(data[..4].try_into().unwrap());
    if header == 0 {
        return data.to_vec();
    }
    let (palette, data_offset) = if header < 0 {
        let palette_bytes = (-header) as usize;
        if palette_bytes % 4 != 0 || data.len() < 4 + palette_bytes {
            return data.to_vec();
        }
        let mut palette = Vec::with_capacity(palette_bytes / 4);
        for chunk in data[4..4 + palette_bytes].chunks_exact(4) {
            palette.push(i32::from_le_bytes(chunk.try_into().unwrap()));
        }
        (palette, 4 + palette_bytes)
    } else {
        let compressed_len = header as usize;
        if data.len() < 4 + compressed_len {
            return data.to_vec();
        }
        let Ok(bytes) = zstd::stream::decode_all(Cursor::new(&data[4..4 + compressed_len])) else {
            return data.to_vec();
        };
        if bytes.len() % 4 != 0 {
            return data.to_vec();
        }
        let mut palette = Vec::with_capacity(bytes.len() / 4);
        for chunk in bytes.chunks_exact(4) {
            palette.push(i32::from_le_bytes(chunk.try_into().unwrap()));
        }
        (palette, 4 + compressed_len)
    };
    let mut changed = false;
    let mapped: Vec<i32> = palette
        .into_iter()
        .map(|id| {
            let mapped = if id < 0 {
                0
            } else {
                inverse.get(id as usize).copied().unwrap_or(0)
            };
            changed |= mapped != id;
            mapped
        })
        .collect();
    if !changed {
        return data.to_vec();
    }
    let mut palette_bytes = Vec::with_capacity(mapped.len() * 4);
    for id in &mapped {
        palette_bytes.extend_from_slice(&id.to_le_bytes());
    }
    let mut out = Vec::with_capacity(data.len());
    if palette_bytes.len() > 18 * 4 {
        let compressed = zstd::bulk::compress(&palette_bytes, -3).unwrap_or_default();
        out.extend_from_slice(&(compressed.len() as i32).to_le_bytes());
        out.extend_from_slice(&compressed);
    } else {
        out.extend_from_slice(&(-(palette_bytes.len() as i32)).to_le_bytes());
        out.extend_from_slice(&palette_bytes);
    }
    out.extend_from_slice(&data[data_offset..]);
    out
}

/// Vanilla `ChunkPos.ToChunkIndex(x, y, z, dim)` for an internal chunk Y
/// (`cy + dimension * 1024`, the layout the server keys chunks by).
pub fn to_chunk_index(x: i32, y: i32, z: i32) -> u64 {
    let dimension = y.div_euclid(1024);
    let local_y = y.rem_euclid(1024);
    let mut index = ((x as i64 as u64) & 0x3f_ffff)
        | (((z as i64 as u64) & 0x3f_ffff) << 27)
        | (((local_y as u64) & 0x3ff) << 54);
    if dimension != 0 {
        index |= ((dimension as u64) & 31) << 22;
        index |= ((dimension as u64) & 992) << 44;
    }
    index
}

/// The internal chunk key (`cy + dimension * 1024`) a saved chunk row is
/// stored under.
pub fn internal_chunk_key(index: u64) -> (i32, i32, i32) {
    let (x, y, z, dimension) = from_chunk_index(index);
    (x, y + dimension * 1024, z)
}

pub fn from_chunk_index(index: u64) -> (i32, i32, i32, i32) {
    (
        (index & 0x3f_ffff) as i32,
        ((index >> 54) & 0x1ff) as i32,
        ((index >> 27) & 0x3f_ffff) as i32,
        (((index >> 22) & 31) + ((index >> 44) & 992)) as i32,
    )
}

/// Validate a saved chunk row exactly like `OfficialWorld::chunk` does, so
/// repair/analyze mode can detect rows that would fail on load.
pub(crate) fn validate_saved_chunk(data: &[u8]) -> Result<(), String> {
    let mut saved = SaveChunkProto::decode(data).map_err(|err| err.to_string())?;
    upgrade_old_style_chunk(&mut saved).map_err(|err| format!("{err:#}"))?;
    decode_layer(saved.blocks.as_deref()).map_err(|err| format!("{err:#}"))?;
    decode_layer(saved.liquids.as_deref()).map_err(|err| format!("{err:#}"))?;
    Ok(())
}

pub(crate) fn validate_saved_map_chunk(data: &[u8]) -> Result<(), String> {
    SavedMapChunkProto::decode(data)
        .map(|_| ())
        .map_err(|err| err.to_string())
}

pub(crate) fn validate_saved_map_region(data: &[u8]) -> Result<(), String> {
    SavedMapRegionProto::decode(data)
        .map(|_| ())
        .map_err(|err| err.to_string())
}

/// Decode `BlockReinforcement` entries from a chunk's `reinforcements`
/// moddata. The value is a protobuf-net `Dictionary<int, BlockReinforcement>`:
/// repeated field 1 entries, each with an int key and a message value.
fn decode_chunk_reinforcements(
    chunk: ChunkKey,
    entries: &[ChunkModEntry],
) -> Vec<((i32, i32, i32), ReinforcementState)> {
    let Some(data) = entries
        .iter()
        .find(|entry| entry.key.as_deref() == Some("reinforcements"))
        .and_then(|entry| entry.value.as_deref())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset < data.len() {
        let Some(tag) = read_varint(data, &mut offset) else {
            break;
        };
        let field = tag >> 3;
        let wire = tag & 7;
        if field != 1 || wire != 2 {
            if skip_protobuf_field(data, &mut offset, wire).is_none() {
                break;
            }
            continue;
        }
        let Some(entry) = read_length_delimited(data, &mut offset) else {
            break;
        };
        if let Some((index, state)) = decode_reinforcement_entry(entry) {
            let x = (index & 0xff) as i32;
            let z = ((index >> 8) & 0xff) as i32;
            let y = ((index >> 16) & 0xff) as i32;
            out.push((
                (
                    chunk.0 * CHUNK_SIZE + x,
                    chunk.1 * CHUNK_SIZE + y,
                    chunk.2 * CHUNK_SIZE + z,
                ),
                state,
            ));
        }
    }
    out
}

fn decode_reinforcement_entry(data: &[u8]) -> Option<(i32, ReinforcementState)> {
    let mut key = None;
    let mut message = None;
    let mut offset = 0usize;
    while offset < data.len() {
        let tag = read_varint(data, &mut offset)?;
        let field = tag >> 3;
        let wire = tag & 7;
        match (field, wire) {
            (1, 0) => key = Some(read_varint(data, &mut offset)? as i32),
            (2, 2) => message = Some(read_length_delimited(data, &mut offset)?),
            _ => skip_protobuf_field(data, &mut offset, wire)?,
        }
    }
    let message = message?;
    let mut state = ReinforcementState {
        strength: 0,
        player_uid: String::new(),
        player_name: String::new(),
        locked: false,
        locked_code: None,
        group_uid: 0,
        group_name: None,
    };
    let mut offset = 0usize;
    let mut old_format = false;
    while offset < message.len() {
        let tag = read_varint(message, &mut offset)?;
        let field = tag >> 3;
        let wire = tag & 7;
        match (field, wire) {
            // v1.9.6 `BlockReinforcementOld`: LastPlayername, PlayerUID,
            // Strength in alphabetical implicit-field order.
            (1, 2) => {
                old_format = true;
                state.player_name = read_string(message, &mut offset)?;
            }
            (2, 2) if old_format => {
                state.player_uid = read_string(message, &mut offset)?;
            }
            (3, 0) if old_format => {
                state.strength = read_varint(message, &mut offset)? as i32;
            }
            // Current `BlockReinforcement` implicit fields:
            // GroupUid=1, LastGroupname=2, LastPlayername=3, Locked=4,
            // LockedByItemCode=5, PlayerUID=6, Strength=7.
            (1, 0) => state.group_uid = read_varint(message, &mut offset)? as i32,
            (2, 2) => {
                let value = read_string(message, &mut offset)?;
                state.group_name = (!value.is_empty()).then_some(value);
            }
            (3, 2) => state.player_name = read_string(message, &mut offset)?,
            (4, 0) => state.locked = read_varint(message, &mut offset)? != 0,
            (5, 2) => {
                let value = read_string(message, &mut offset)?;
                state.locked_code = (!value.is_empty()).then_some(value);
            }
            (6, 2) => state.player_uid = read_string(message, &mut offset)?,
            (7, 0) => state.strength = read_varint(message, &mut offset)? as i32,
            _ => skip_protobuf_field(message, &mut offset, wire)?,
        }
    }
    let key = key?;
    if state.strength <= 0 && !state.locked {
        return None;
    }
    Some((key, state))
}

fn read_varint(data: &[u8], offset: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    while *offset < data.len() && shift < 64 {
        let byte = data[*offset];
        *offset += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

fn read_length_delimited<'a>(data: &'a [u8], offset: &mut usize) -> Option<&'a [u8]> {
    let length = read_varint(data, offset)? as usize;
    let end = offset.checked_add(length)?;
    let value = data.get(*offset..end)?;
    *offset = end;
    Some(value)
}

fn read_string(data: &[u8], offset: &mut usize) -> Option<String> {
    String::from_utf8(read_length_delimited(data, offset)?.to_vec()).ok()
}

fn skip_protobuf_field(data: &[u8], offset: &mut usize, wire: u64) -> Option<()> {
    match wire {
        0 => {
            read_varint(data, offset)?;
        }
        1 => *offset = offset.checked_add(8)?,
        2 => {
            read_length_delimited(data, offset)?;
        }
        5 => *offset = offset.checked_add(4)?,
        _ => return None,
    }
    Some(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn saved_sunlight_decodes_the_separate_palette_light_layer() {
        let mut light = vec![0u8; BLOCKS_PER_CHUNK];
        for (index, value) in light.iter_mut().enumerate() {
            *value = (index % 25) as u8;
        }
        let (data, palette) = crate::worldgen::encode_light_section(&light);
        let decoded = super::decode_sunlight(Some(&data), Some(&palette)).expect("decoded");
        assert_eq!(decoded, light);
    }

    use super::*;
    use std::fs;

    #[test]
    fn repair_single_value_light_preserves_the_value() {
        let old_bits = vec![0u8; 4096];
        let old_palette = 22i32.to_le_bytes();
        let light = zstd::bulk::compress(&old_bits, -3).unwrap();
        let sat = zstd::bulk::compress(&old_palette, -3).unwrap();
        let (light, sat) = repair_single_value_light(Some(light), Some(sat));
        let palette = zstd::stream::decode_all(Cursor::new(sat.unwrap())).unwrap();
        let palette: Vec<i32> = palette
            .chunks_exact(4)
            .map(|chunk| i32::from_le_bytes(chunk.try_into().unwrap()))
            .collect();
        assert_eq!(palette, vec![0, 22]);
        let bits = zstd::stream::decode_all(Cursor::new(light.unwrap())).unwrap();
        assert_eq!(bits.len(), 4096);
        assert!(bits.iter().all(|byte| *byte == 0xFF));
    }

    #[derive(Clone, PartialEq, Message)]
    struct ModDataMessage {
        #[prost(message, repeated, tag = "1")]
        entries: Vec<ChunkModEntry>,
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vs-official-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn decode_chunk_field(field: &[u8]) -> proto::ServerChunk {
        assert_eq!(field[0], 0x0a);
        let mut offset = 1;
        let mut length = 0usize;
        let mut shift = 0;
        loop {
            let byte = field[offset];
            offset += 1;
            length |= ((byte & 0x7f) as usize) << shift;
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
        proto::ServerChunk::decode(&field[offset..offset + length]).unwrap()
    }

    fn build_mob_entity() -> Vec<u8> {
        let tree = treeattr::encode(&vec![
            (
                "health".to_string(),
                treeattr::Attr::Tree(vec![
                    ("currenthealth".to_string(), treeattr::Attr::Float(2.5)),
                    ("maxhealth".to_string(), treeattr::Attr::Float(2.5)),
                ]),
            ),
            (
                "itemstack".to_string(),
                treeattr::Attr::ItemStack(Some(treeattr::ItemStackAttr {
                    class: 1,
                    id: 42,
                    size: 3,
                    attributes: Vec::new(),
                })),
            ),
        ]);
        let mut out = Vec::new();
        write_dotnet_string(&mut out, "EntityAgent");
        write_dotnet_string(&mut out, "1.22.7");
        out.extend_from_slice(&77i64.to_le_bytes());
        out.extend_from_slice(&tree);
        out.extend_from_slice(&64.5f64.to_le_bytes());
        out.extend_from_slice(&101.0f64.to_le_bytes());
        out.extend_from_slice(&(-8.25f64).to_le_bytes());
        out.extend_from_slice(&0.0f32.to_le_bytes());
        out.extend_from_slice(&1.5f32.to_le_bytes());
        out.extend_from_slice(&0.25f32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0.5f64.to_le_bytes());
        out.extend_from_slice(&(-0.1f64).to_le_bytes());
        out.extend_from_slice(&0.0f64.to_le_bytes());
        out.extend_from_slice(&64.5f64.to_le_bytes());
        out.extend_from_slice(&101.0f64.to_le_bytes());
        out.extend_from_slice(&(-8.25f64).to_le_bytes());
        write_dotnet_string(&mut out, "chicken-hen");
        out.extend_from_slice(&treeattr::encode(&vec![(
            "origin".to_string(),
            treeattr::Attr::Str("worldgen".to_string()),
        )]));
        out
    }

    fn build_save(path: &Path, block_id: i32) {
        let connection = Connection::open(path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE chunk (position integer PRIMARY KEY, data BLOB);\
                 CREATE TABLE mapchunk (position integer PRIMARY KEY, data BLOB);\
                 CREATE TABLE mapregion (position integer PRIMARY KEY, data BLOB);\
                 CREATE TABLE playerdata (playerid integer PRIMARY KEY AUTOINCREMENT, playeruid TEXT, data BLOB);\
                 CREATE TABLE gamedata (savegameid integer PRIMARY KEY, data BLOB);",
            )
            .unwrap();

        let chunk = flatworld::build_flat_chunk(0, 3, 0, 100, block_id);
        let block_entity_tree = treeattr::encode(&vec![
            ("posx".to_string(), treeattr::Attr::Int(1)),
            ("posy".to_string(), treeattr::Attr::Int(99)),
            ("posz".to_string(), treeattr::Attr::Int(2)),
            (
                "blockCode".to_string(),
                treeattr::Attr::Str("chest".to_string()),
            ),
        ]);
        let mut entity = Vec::new();
        entity.push(5);
        entity.extend_from_slice(b"chest");
        entity.extend_from_slice(&block_entity_tree);
        let decor = {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&123i32.to_le_bytes());
            bytes.extend_from_slice(&456i32.to_le_bytes());
            bytes
        };
        let saved_chunk = SaveChunkProto {
            blocks: chunk.blocks,
            light: chunk.light,
            light_sat: chunk.light_sat,
            liquids: chunk.liquids,
            entities_count: Some(1),
            entities: vec![build_mob_entity()],
            block_entities_count: Some(1),
            block_entities: vec![entity],
            moddata: vec![ChunkModEntry {
                key: Some("test".to_string()),
                value: Some(vec![1, 2, 3]),
            }],
            light_positions: Vec::new(),
            empty_before_save: Some(false),
            decors: Some(decor),
            saved_compression_version: Some(2),
        };
        connection
            .execute(
                "INSERT INTO chunk (position, data) VALUES (?1, ?2)",
                params![to_chunk_index(0, 3, 0) as i64, saved_chunk.encode_to_vec()],
            )
            .unwrap();

        let map_chunk = SavedMapChunkProto {
            moddata: None,
            rain_height_map: vec![100; 1024],
            terrain_height_map: vec![101; 1024],
            ymax: Some(128),
            snow_accum: Vec::new(),
        };
        connection
            .execute(
                "INSERT INTO mapchunk (position, data) VALUES (?1, ?2)",
                params![to_chunk_index(0, 0, 0) as i64, map_chunk.encode_to_vec()],
            )
            .unwrap();

        let int_map = SavedIntMapProto {
            data: vec![1, 2, 3, 4],
            size: Some(2),
            top_left_padding: Some(0),
            bottom_right_padding: Some(0),
        };
        let map_region = SavedMapRegionProto {
            landform_map: Some(int_map.clone()),
            forest_map: Some(int_map.clone()),
            climate_map: Some(int_map.clone()),
            geologic_province_map: Some(int_map.clone()),
            mod_data: Vec::new(),
            block_patch_maps: HashMap::from([(
                "testpatch".to_string(),
                SavedIntMapProto {
                    data: vec![7, 8, 9, 10],
                    size: Some(2),
                    top_left_padding: Some(0),
                    bottom_right_padding: Some(0),
                },
            )]),
            ocean_map: None,
            ..Default::default()
        };
        connection
            .execute(
                "INSERT INTO mapregion (position, data) VALUES (?1, ?2)",
                params![to_chunk_index(0, 0, 0) as i64, map_region.encode_to_vec()],
            )
            .unwrap();

        let inventory_tree = build_inventory_tree();
        let mut inventories = HashMap::new();
        inventories.insert("hotbar-test-uid".to_string(), inventory_tree);
        let entity = build_player_entity();
        let player = SavePlayerDataProto {
            player_uid: Some("test-uid".to_string()),
            inventories,
            entity_player: Some(entity),
            game_mode: Some(1),
            move_speed: Some(1.5),
            selected_hotbar_slot: Some(3),
            spawn: Some(PlayerSpawnProto {
                x: Some(4),
                y: Some(101),
                z: Some(6),
            }),
            mod_data: HashMap::new(),
        };
        connection
            .execute(
                "INSERT INTO playerdata (playeruid, data) VALUES (?1, ?2)",
                params!["test-uid", player.encode_to_vec()],
            )
            .unwrap();

        let save = SaveGameProto {
            hours_per_day: None,
            map_size_x: Some(1_024_000),
            map_size_y: Some(256),
            map_size_z: Some(1_024_000),
            seed: Some(1234),
            total_game_seconds: Some(42_000),
            total_game_seconds_start: Some(40_000),
            world_config: None,
            world_name: Some("Official Test".to_string()),
            last_saved_game_version: Some("1.22.7".to_string()),
            play_style: Some("surviveandbuild".to_string()),
            savegame_identifier: Some("official-save-id".to_string()),
            land_claims: Vec::new(),
            mod_data: Vec::new(),
            default_spawn: Some(PlayerSpawnProto {
                x: Some(0),
                y: Some(101),
                z: Some(0),
            }),
        };
        connection
            .execute(
                "INSERT INTO gamedata (savegameid, data) VALUES (1, ?1)",
                params![save.encode_to_vec()],
            )
            .unwrap();
    }

    fn test_assets() -> AssetRegistry {
        let mut server_assets = proto::ServerAssets::default();
        server_assets.blocks = vec![
            proto::BlockType {
                // The game omits scalar zero values, so air arrives with no
                // block_id field; it must still map to local id 0.
                block_id: None,
                code: Some("air".to_string()),
                ..Default::default()
            },
            proto::BlockType {
                block_id: Some(100),
                code: Some("rock-granite".to_string()),
                ..Default::default()
            },
            proto::BlockType {
                block_id: Some(200),
                code: Some("soil-medium-normal".to_string()),
                ..Default::default()
            },
        ];
        server_assets.items = vec![
            proto::ItemType {
                item_id: None,
                code: Some("air".to_string()),
                ..Default::default()
            },
            proto::ItemType {
                item_id: Some(300),
                code: Some("stick".to_string()),
                ..Default::default()
            },
        ];
        AssetRegistry::from_assets(server_assets)
    }

    fn build_remap_save(path: &Path) {
        let connection = Connection::open(path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE chunk (position integer PRIMARY KEY, data BLOB);\
                 CREATE TABLE playerdata (playerid integer PRIMARY KEY AUTOINCREMENT, playeruid TEXT, data BLOB);\
                 CREATE TABLE gamedata (savegameid integer PRIMARY KEY, data BLOB);",
            )
            .unwrap();
        let mut blocks = vec![7i32; 32 * 32 * 32];
        blocks[0] = 0;
        blocks[123] = 9;
        let decor = {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&0i32.to_le_bytes());
            bytes.extend_from_slice(&7i32.to_le_bytes());
            bytes
        };
        let old_light = zstd::bulk::compress(&vec![0u8; 4096], -3).unwrap();
        let old_light_sat = zstd::bulk::compress(&22i32.to_le_bytes(), -3).unwrap();
        let saved_chunk = SaveChunkProto {
            blocks: Some(encode_layer(&blocks)),
            light: Some(old_light),
            light_sat: Some(old_light_sat),
            liquids: Some(vec![0, 0, 0, 0]),
            entities_count: None,
            entities: Vec::new(),
            block_entities_count: None,
            block_entities: Vec::new(),
            moddata: Vec::new(),
            light_positions: Vec::new(),
            empty_before_save: Some(false),
            decors: Some(decor),
            saved_compression_version: Some(2),
        };
        connection
            .execute(
                "INSERT INTO chunk (position, data) VALUES (?1, ?2)",
                params![to_chunk_index(0, 3, 0) as i64, saved_chunk.encode_to_vec()],
            )
            .unwrap();

        let block_ids = SavedCodeMap {
            entries: vec![
                SavedCodeEntry {
                    id: Some(0),
                    code: Some("air".to_string()),
                },
                SavedCodeEntry {
                    id: Some(7),
                    code: Some("rock-granite".to_string()),
                },
                SavedCodeEntry {
                    id: Some(9),
                    code: Some("soil-medium-normal".to_string()),
                },
            ],
        };
        let item_ids = SavedCodeMap {
            entries: vec![
                SavedCodeEntry {
                    id: Some(0),
                    code: Some("air".to_string()),
                },
                SavedCodeEntry {
                    id: Some(50),
                    code: Some("stick".to_string()),
                },
            ],
        };
        let inventory = treeattr::encode(&vec![
            ("qslots".to_string(), treeattr::Attr::Int(12)),
            (
                "slots".to_string(),
                treeattr::Attr::Tree(vec![
                    (
                        "0".to_string(),
                        treeattr::Attr::ItemStack(Some(treeattr::ItemStackAttr {
                            class: 0,
                            id: 7,
                            size: 5,
                            attributes: Vec::new(),
                        })),
                    ),
                    (
                        "1".to_string(),
                        treeattr::Attr::ItemStack(Some(treeattr::ItemStackAttr {
                            class: 1,
                            id: 50,
                            size: 3,
                            attributes: Vec::new(),
                        })),
                    ),
                ]),
            ),
        ]);
        let player = SavePlayerDataProto {
            player_uid: Some("test-uid".to_string()),
            inventories: HashMap::from([("hotbar-test-uid".to_string(), inventory)]),
            entity_player: None,
            game_mode: None,
            move_speed: None,
            selected_hotbar_slot: None,
            spawn: None,
            mod_data: HashMap::new(),
        };
        connection
            .execute(
                "INSERT INTO playerdata (playeruid, data) VALUES (?1, ?2)",
                params!["test-uid", player.encode_to_vec()],
            )
            .unwrap();
        let save = SaveGameProto {
            hours_per_day: None,
            map_size_x: Some(1_024_000),
            map_size_y: Some(256),
            map_size_z: Some(1_024_000),
            seed: Some(1234),
            total_game_seconds: Some(42_000),
            total_game_seconds_start: Some(40_000),
            world_config: None,
            world_name: Some("Remap Test".to_string()),
            last_saved_game_version: Some("1.22.7".to_string()),
            play_style: Some("surviveandbuild".to_string()),
            savegame_identifier: Some("remap-save-id".to_string()),
            land_claims: Vec::new(),
            mod_data: vec![
                ChunkModEntry {
                    key: Some("BlockIDs".to_string()),
                    value: Some(block_ids.encode_to_vec()),
                },
                ChunkModEntry {
                    key: Some("ItemIDs".to_string()),
                    value: Some(item_ids.encode_to_vec()),
                },
            ],
            default_spawn: Some(PlayerSpawnProto {
                x: Some(0),
                y: Some(101),
                z: Some(0),
            }),
        };
        connection
            .execute(
                "INSERT INTO gamedata (savegameid, data) VALUES (1, ?1)",
                params![save.encode_to_vec()],
            )
            .unwrap();
    }

    #[test]
    fn remaps_official_block_ids_to_server_assets_ids() {
        let dir = temp_dir("remap");
        let path = dir.join("world.vcdbs");
        build_remap_save(&path);
        let assets = test_assets();
        let official = OfficialWorld::open(&path, Some(&assets)).unwrap();
        assert_eq!(official.block_at((0, 99, 0)), Some(100));
        assert_eq!(official.block_at((0, 98, 0)), Some(100));
        assert_eq!(official.block_at((0, 96, 0)), Some(0));
        assert_eq!(official.block_at((27, 96, 3)), Some(200));

        let field = official.chunk_field((0, 3, 0)).unwrap();
        let wire = decode_chunk_field(field.as_ref());
        let blocks = decode_layer(wire.blocks.as_deref()).unwrap();
        assert_eq!(blocks[0], 0);
        assert_eq!(blocks[1], 100);
        assert_eq!(blocks[123], 200);
        assert_eq!(wire.decors_ids, vec![100]);
        let light_palette = zstd::stream::decode_all(Cursor::new(wire.light_sat.unwrap())).unwrap();
        let light_palette: Vec<i32> = light_palette
            .chunks_exact(4)
            .map(|chunk| i32::from_le_bytes(chunk.try_into().unwrap()))
            .collect();
        assert_eq!(light_palette, vec![0, 22]);
        let light_bits = zstd::stream::decode_all(Cursor::new(wire.light.unwrap())).unwrap();
        assert!(light_bits.iter().all(|byte| *byte == 0xFF));

        let world = World::load(&dir.join("rust-world"), false);
        official.import_player_data(&world);
        let inventory = world.player_inventory("test-uid").unwrap();
        assert_eq!(inventory.hotbar[0].as_ref().unwrap().item_id, Some(100));
        assert_eq!(inventory.hotbar[0].as_ref().unwrap().stack_size, Some(5));
        assert_eq!(inventory.hotbar[1].as_ref().unwrap().item_id, Some(300));
        assert_eq!(inventory.hotbar[1].as_ref().unwrap().stack_size, Some(3));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn layer_encoder_round_trips_arbitrary_palettes() {
        let mut blocks = vec![0i32; 32 * 32 * 32];
        let values = [0, 1, 7, 9, 100, 200, 11045, 14089];
        for (index, block) in blocks.iter_mut().enumerate() {
            *block = values[index % values.len()];
        }
        let encoded = encode_layer(&blocks);
        let decoded = decode_layer(Some(&encoded)).unwrap();
        assert_eq!(blocks, decoded);

        // Exercise the compressed-palette path and a larger bit size.
        for count in [100, 1000] {
            let mut palette_blocks = vec![0i32; 32 * 32 * 32];
            for (index, block) in palette_blocks.iter_mut().enumerate() {
                *block = (index % count) as i32 + 1;
            }
            let encoded = encode_layer(&palette_blocks);
            let decoded = decode_layer(Some(&encoded)).unwrap();
            assert_eq!(palette_blocks, decoded);
        }

        let all_air = vec![0i32; 32 * 32 * 32];
        assert_eq!(encode_layer(&all_air), vec![0, 0, 0, 0]);
    }

    fn build_inventory_tree() -> Vec<u8> {
        let stack = treeattr::ItemStackAttr {
            class: 0,
            id: 11045,
            size: 7,
            attributes: vec![("durability".to_string(), treeattr::Attr::Int(12))],
        };
        treeattr::encode(&vec![
            ("qslots".to_string(), treeattr::Attr::Int(12)),
            (
                "slots".to_string(),
                treeattr::Attr::Tree(vec![(
                    "0".to_string(),
                    treeattr::Attr::ItemStack(Some(stack)),
                )]),
            ),
        ])
    }

    fn write_dotnet_string(out: &mut Vec<u8>, value: &str) {
        let bytes = value.as_bytes();
        let mut length = bytes.len();
        loop {
            let mut byte = (length & 0x7f) as u8;
            length >>= 7;
            if length != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if length == 0 {
                break;
            }
        }
        out.extend_from_slice(bytes);
    }

    fn build_player_entity() -> Vec<u8> {
        let tree = treeattr::encode(&vec![
            (
                "characterClass".to_string(),
                treeattr::Attr::Str("hunter".to_string()),
            ),
            (
                "voicetype".to_string(),
                treeattr::Attr::Str("altoflute".to_string()),
            ),
            (
                "voicepitch".to_string(),
                treeattr::Attr::Str("medium".to_string()),
            ),
            (
                "skinConfig".to_string(),
                treeattr::Attr::Tree(vec![(
                    "appliedParts".to_string(),
                    treeattr::Attr::Tree(vec![(
                        "baseskin".to_string(),
                        treeattr::Attr::Str("skin3".to_string()),
                    )]),
                )]),
            ),
            (
                "health".to_string(),
                treeattr::Attr::Tree(vec![
                    ("currenthealth".to_string(), treeattr::Attr::Float(12.5)),
                    ("basemaxhealth".to_string(), treeattr::Attr::Float(15.0)),
                ]),
            ),
            (
                "hunger".to_string(),
                treeattr::Attr::Tree(vec![
                    (
                        "currentsaturation".to_string(),
                        treeattr::Attr::Float(1200.0),
                    ),
                    ("maxsaturation".to_string(), treeattr::Attr::Float(1500.0)),
                    ("fruitLevel".to_string(), treeattr::Attr::Float(0.25)),
                ]),
            ),
            (
                "bodyTemp".to_string(),
                treeattr::Attr::Tree(vec![("bodytemp".to_string(), treeattr::Attr::Float(38.0))]),
            ),
            ("wetness".to_string(), treeattr::Attr::Float(0.5)),
            (
                "temporalStability".to_string(),
                treeattr::Attr::Double(0.75),
            ),
        ]);
        let mut out = Vec::new();
        write_dotnet_string(&mut out, "EntityPlayer");
        write_dotnet_string(&mut out, "1.22.7");
        out.extend_from_slice(&11i64.to_le_bytes());
        out.extend_from_slice(&tree);
        out.extend_from_slice(&512_000.5f64.to_le_bytes());
        out.extend_from_slice(&160.0f64.to_le_bytes());
        out.extend_from_slice(&512_000.25f64.to_le_bytes());
        out.extend_from_slice(&0.0f32.to_le_bytes());
        out.extend_from_slice(&1.25f32.to_le_bytes());
        out.extend_from_slice(&(-0.5f32).to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out
    }

    #[test]
    fn reads_reference_story_locations_when_available() {
        let Ok(path) = std::env::var("VS_REFERENCE_SAVE") else {
            return;
        };
        let official = OfficialWorld::open(std::path::Path::new(&path), None).unwrap();
        let locations = official.story_locations();
        assert_eq!(locations.len(), 6);
        let resonance = locations
            .iter()
            .find(|location| location.code == "resonancearchive")
            .unwrap();
        assert_eq!(resonance.center, (511793, 1, 506866));
        assert_eq!(resonance.location, (511691, 1, 506781, 511895, 102, 506952));
        assert_eq!(resonance.landform_radius, 200);
        assert_eq!(resonance.skip_generation_flags.get(&1856265688), Some(&200));
        let lazaret = locations
            .iter()
            .find(|location| location.code == "lazaret")
            .unwrap();
        assert_eq!(lazaret.center, (504592, 117, 510842));
        assert_eq!(lazaret.dir_x, -1);
    }

    #[test]
    fn dumps_story_state_for_fixtures() {
        let Ok(path) = std::env::var("VS_STORY_INFO_SAVE") else {
            return;
        };
        let official = OfficialWorld::open(std::path::Path::new(&path), None).unwrap();
        for location in official.story_locations() {
            println!(
                "storyinfo {}\t{:?}\t{:?}\t{:?}\t{:?}\t{}\t{:?}",
                location.code,
                location.center,
                location.location,
                location.worldgen_height,
                location.rock_block_code,
                location.did_generate,
                location.skip_generation_flags
            );
        }
    }

    #[test]
    fn saved_entities_decodes_chunk_entity_lists() {
        let dir = temp_dir("saved-entities");
        let path = dir.join("world.vcdbs");
        build_save(&path, 11045);
        let official = OfficialWorld::open(&path, None).unwrap();
        let entities = official.saved_entities();
        assert_eq!(entities.len(), 1);
        let entity = &entities[0];
        assert_eq!(entity.code, "chicken-hen");
        assert_eq!(entity.position.x, 64.5);
        assert_eq!(entity.position.y, 101.0);
        assert_eq!(entity.position.z, -8.25);
        assert!((entity.position.yaw - 1.5).abs() < 1e-6);
        assert_eq!(entity.motion, (0.5, -0.1, 0.0));
        assert!((entity.health - 2.5).abs() < 1e-6);
        assert!(entity.alive);
        assert_eq!(
            entity.stack.as_ref().and_then(|stack| stack.item_id),
            Some(42)
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn loads_official_save_metadata_blocks_and_map_data() {
        let dir = temp_dir("load");
        let path = dir.join("world.vcdbs");
        build_save(&path, 11045);
        let official = OfficialWorld::open(&path, None).unwrap();
        let info = official.info();
        assert_eq!(info.map_size_y, 256);
        assert_eq!(info.seed, Some(1234));
        let patch_maps = official.block_patch_maps(0, 0);
        let patch = patch_maps.get("testpatch").expect("stored patch map");
        assert_eq!(patch.data, vec![7, 8, 9, 10]);
        assert_eq!(patch.size, Some(2));
        assert_eq!(info.total_seconds, Some(42_000));
        assert_eq!(official.chunk_y_count(), 8);
        assert_eq!(official.spawn_position(), Some((0, 101, 0)));
        assert_eq!(official.block_at((0, 99, 0)), Some(11045));
        assert_eq!(official.block_at((0, 100, 0)), Some(0));
        assert!(official.chunk_field((0, 3, 0)).is_some());
        assert!(official.chunk_field((1, 3, 0)).is_none());

        let field = official.chunk_field((0, 3, 0)).unwrap();
        let wire = decode_chunk_field(field.as_ref());
        assert_eq!(wire.x, Some(0));
        assert_eq!(wire.y, Some(3));
        assert_eq!(wire.z, Some(0));
        assert_eq!(wire.empty, Some(0));
        assert_eq!(wire.block_entities.len(), 1);
        let block_entity = &wire.block_entities[0];
        assert_eq!(block_entity.classname.as_deref(), Some("chest"));
        assert_eq!(
            (block_entity.pos_x, block_entity.pos_y, block_entity.pos_z),
            (Some(1), Some(99), Some(2))
        );
        let lookup = official
            .block_entity_at((1, 99, 2))
            .expect("saved block entity lookup");
        assert_eq!(lookup.classname.as_deref(), Some("chest"));
        assert!(official.block_entity_at((0, 99, 0)).is_none());
        assert_eq!(wire.decors_pos, vec![123]);
        assert_eq!(wire.decors_ids, vec![456]);
        let moddata = wire.moddata.as_deref().unwrap();
        assert_eq!(&moddata[..4], &[0x0a, 0x0b, 0x0a, 0x04]);

        let map_chunk = official.map_chunk(0, 0).unwrap();
        assert_eq!(map_chunk.ymax, Some(128));
        assert_eq!(map_chunk.terrain_height_map.as_ref().unwrap().len(), 2048);
        assert_eq!(
            u16::from_le_bytes(
                map_chunk.terrain_height_map.as_ref().unwrap()[0..2]
                    .try_into()
                    .unwrap()
            ),
            101
        );
        assert!(official.map_chunk(1, 0).is_none());

        let map_region = official.map_region(0, 0).unwrap();
        assert_eq!(map_region.landform_map.as_ref().unwrap().size, Some(2));
        assert_eq!(
            map_region.landform_map.as_ref().unwrap().data,
            vec![1, 2, 3, 4]
        );
        assert_eq!(map_region.ocean_map.as_ref().unwrap().size, Some(0));
        assert_eq!(map_region.moddata.as_deref(), Some(&[][..]));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn imports_official_player_data() {
        let dir = temp_dir("player");
        let path = dir.join("world.vcdbs");
        build_save(&path, 11045);
        let official = OfficialWorld::open(&path, None).unwrap();
        let world = World::load(&dir.join("rust-world"), false);
        let stats = official.import_player_data(&world);
        assert_eq!(stats.players, 1);
        assert_eq!(stats.inventories, 1);
        assert_eq!(stats.spawns, 1);
        assert_eq!(stats.game_modes, 1);
        assert_eq!(stats.move_speeds, 1);
        assert_eq!(stats.characters, 1);
        assert_eq!(stats.survivals, 1);
        assert_eq!(stats.positions, 1);

        let inventory = world.player_inventory("test-uid").unwrap();
        assert_eq!(inventory.active_slot, 3);
        let stack = inventory.hotbar[0].as_ref().unwrap();
        assert_eq!(stack.item_class, Some(0));
        assert_eq!(stack.item_id, Some(11045));
        assert_eq!(stack.stack_size, Some(7));
        assert!(!stack.attributes.as_ref().unwrap().is_empty());

        let spawn = world.player_spawn("test-uid").unwrap();
        assert_eq!((spawn.x, spawn.y, spawn.z), (4.5, 101.0, 6.5));
        assert_eq!(world.game_mode("test-uid"), Some(1));
        assert_eq!(world.move_speed("test-uid"), Some(96));
        let character = world.character("test-uid").unwrap();
        assert_eq!(character.character_class.as_deref(), Some("hunter"));
        assert_eq!(character.voice_type.as_deref(), Some("altoflute"));
        assert_eq!(character.voice_pitch.as_deref(), Some("medium"));
        assert_eq!(
            character.skin_parts,
            vec![("baseskin".to_string(), "skin3".to_string())]
        );
        let survival = world.survival_state("test-uid").unwrap();
        assert_eq!(survival.health, Some(12.5));
        assert_eq!(survival.saturation, 1200.0);
        assert_eq!(survival.max_saturation, 1500.0);
        assert_eq!(survival.fruit_level, 0.25);
        assert_eq!(survival.body_temp, 38.0);
        assert_eq!(survival.wetness, 0.5);
        assert_eq!(survival.temporal_stability, 0.75);
        let join = official
            .player_data("test-uid")
            .unwrap()
            .join_position
            .unwrap();
        assert_eq!(
            (join.x, join.y, join.z, join.yaw, join.pitch),
            (512_000.5, 160.0, 512_000.25, 1.25, -0.5)
        );
        assert_eq!(world.last_position("test-uid"), Some(join));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn spawn_falls_back_to_nearest_generated_column() {
        let dir = temp_dir("spawn");
        let path = dir.join("world.vcdbs");
        build_save(&path, 11045);
        let mut official = OfficialWorld::open(&path, None).unwrap();
        official.info.default_spawn = None;
        assert_eq!(official.spawn_position(), Some((16, 100, 16)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn official_terrain_blocks_player_movement() {
        use clap::Parser;

        let dir = temp_dir("collision");
        let path = dir.join("world.vcdbs");
        build_save(&path, 11045);
        let official = Arc::new(OfficialWorld::open(&path, None).unwrap());
        let spawn_y = official.spawn_position().unwrap().1;
        let world = World::load(&dir.join("rust-world"), false);
        world.set_official(official);
        let mut config = crate::config::Config::parse_from(["vs-server"]);
        config.spawn_y = spawn_y;
        let old = Position {
            x: 0.5,
            y: 101.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let desired = Position { y: 98.5, ..old };
        let (resolved, corrected) =
            crate::collision::resolve_player_position(&world, None, &config, old, desired);
        assert!(corrected);
        assert!(resolved.y >= 100.0);

        let spawn = crate::collision::spawn_position(&world, None, &config, 0.5, 0.5);
        assert_eq!(spawn.y, spawn_y as f64);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn decodes_saved_chunk_reinforcements() {
        let bytes: Vec<u8> = vec![
            0x0a, 0x2c, 0x08, 0xb9, 0x60, 0x12, 0x27, 0x08, 0x07, 0x12, 0x03, 0x67, 0x72, 0x70,
            0x1a, 0x05, 0x53, 0x6d, 0x69, 0x74, 0x68, 0x20, 0x01, 0x2a, 0x0e, 0x70, 0x61, 0x64,
            0x6c, 0x6f, 0x63, 0x6b, 0x2d, 0x63, 0x6f, 0x70, 0x70, 0x65, 0x72, 0x32, 0x03, 0x61,
            0x62, 0x63, 0x38, 0x14,
        ];
        let entries = vec![ChunkModEntry {
            key: Some("reinforcements".to_string()),
            value: Some(bytes),
        }];
        let decoded = decode_chunk_reinforcements((0, 0, 0), &entries);
        assert_eq!(decoded.len(), 1);
        let (pos, state) = &decoded[0];
        assert_eq!(*pos, (57, 0, 48));
        assert_eq!(state.group_uid, 7);
        assert_eq!(state.group_name.as_deref(), Some("grp"));
        assert_eq!(state.player_name, "Smith");
        assert!(state.locked);
        assert_eq!(state.locked_code.as_deref(), Some("padlock-copper"));
        assert_eq!(state.player_uid, "abc");
        assert_eq!(state.strength, 20);
    }

    #[test]
    fn moddata_reencodes_as_a_protobuf_dictionary() {
        let entries = vec![
            ChunkModEntry {
                key: Some("one".to_string()),
                value: Some(vec![1, 2, 3]),
            },
            ChunkModEntry {
                key: Some("two".to_string()),
                value: Some(Vec::new()),
            },
        ];
        let bytes = encode_moddata(&entries);
        let decoded = ModDataMessage::decode(bytes.as_slice()).unwrap();
        assert_eq!(decoded.entries, entries);
        assert!(encode_moddata(&[]).is_empty());
    }

    #[test]
    fn map_region_moddata_replaces_the_live_weather_state() {
        let existing = encode_moddata(&[ChunkModEntry {
            key: Some("keep".to_string()),
            value: Some(vec![9]),
        }]);
        let bytes = moddata_with_weather_state(Some(&existing), &[1, 2, 3]);
        let entries = decode_moddata_dictionary(&bytes).unwrap();
        assert!(entries
            .iter()
            .any(|entry| entry.key.as_deref() == Some("keep")));
        let weather = entries
            .iter()
            .find(|entry| entry.key.as_deref() == Some("weatherState"))
            .expect("weather state entry");
        assert_eq!(weather.value.as_deref(), Some(&[1, 2, 3][..]));
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.key.as_deref() == Some("weatherState"))
                .count(),
            1
        );
    }

    #[test]
    fn chunk_index_round_trips() {
        let index = to_chunk_index(512_000 / 32, 3, 512_000 / 32);
        let (x, y, z, dimension) = from_chunk_index(index);
        assert_eq!((x, y, z, dimension), (16_000, 3, 16_000, 0));
        // Dimension 2 (the timeswitch past) at internal chunk Y 2048 + 5.
        let index = to_chunk_index(16_000, 2048 + 5, 16_001);
        assert_eq!(from_chunk_index(index), (16_000, 5, 16_001, 2));
        assert_eq!(index & (31 << 22), 2 << 22);
        assert_eq!(internal_chunk_key(index), (16_000, 2053, 16_001));
        let index = to_chunk_index(1, 33 * 1024 + 7, 1);
        assert_eq!(from_chunk_index(index), (1, 7, 1, 33));
    }

    #[test]
    fn version_zero_chunks_are_unpacked_from_deflate_arrays() {
        let deflate = |bytes: &[u8]| miniz_oxide::deflate::compress_to_vec(bytes, 6);
        let mut blocks = vec![0u8; BLOCKS_PER_CHUNK * 2];
        let mut light = vec![0u8; BLOCKS_PER_CHUNK * 2];
        let mut light_sat = vec![0u8; BLOCKS_PER_CHUNK];
        blocks[0..2].copy_from_slice(&1234u16.to_le_bytes());
        blocks[10..12].copy_from_slice(&7u16.to_le_bytes());
        // High block-id bits live in lightSat & 0xF8, low 3 bits are light.
        light_sat[5] = 0x08 | 0x03;
        light_sat[0] = 0x02;
        light[0..2].copy_from_slice(&18u16.to_le_bytes());
        let mut saved = SaveChunkProto {
            blocks: Some(deflate(&blocks)),
            light: Some(deflate(&light)),
            light_sat: Some(deflate(&light_sat)),
            saved_compression_version: None,
            ..Default::default()
        };
        upgrade_old_style_chunk(&mut saved).unwrap();
        let decoded = decode_layer(saved.blocks.as_deref()).unwrap();
        assert_eq!(decoded[0], 1234);
        assert_eq!(decoded[5], 7 | (1 << 16));
        assert_eq!(decoded[1], 0);
        let sunlight = decode_sunlight(saved.light.as_deref(), saved.light_sat.as_deref()).unwrap();
        assert_eq!(sunlight[0], 18);
        assert_eq!(sunlight[1], 0);
    }

    #[test]
    fn old_chunk_fluids_move_into_the_liquid_layer() {
        let upgrades = HashMap::from([(10, FluidUpgrade::Move), (20, FluidUpgrade::Add(11))]);
        let mut solid = vec![10, 20, 30, 0];
        let mut fluids = vec![0, 0, 0, 0];
        update_to_fluids_layer(&upgrades, &mut solid, &mut fluids);
        assert_eq!(solid, vec![0, 20, 30, 0]);
        assert_eq!(fluids, vec![10, 11, 0, 0]);
    }

    #[test]
    fn layer_decoder_reads_flat_chunk_blocks() {
        let chunk = flatworld::build_flat_chunk(0, 3, 0, 100, 11045);
        let blocks = decode_layer(chunk.blocks.as_deref()).unwrap();
        assert_eq!(blocks[0], 11045);
        assert_eq!(blocks[(31 + 31 * 32 + 3 * 1024) as usize], 11045);
        assert_eq!(blocks[(31 + 31 * 32 + 4 * 1024) as usize], 0);
    }

    #[test]
    fn generated_map_regions_invalidate_the_cached_miss() {
        let dir = temp_dir("map-region-invalidate");
        let path = dir.join("world.vcdbs");
        build_save(&path, 11045);
        let official = OfficialWorld::open(&path, None).unwrap();
        // Cache the miss first.
        assert!(official.map_region(9, 9).is_none());
        {
            let connection = rusqlite::Connection::open(&path).unwrap();
            let data: Vec<u8> = connection
                .query_row(
                    "SELECT data FROM mapregion WHERE position = ?1",
                    rusqlite::params![to_chunk_index(0, 0, 0) as i64],
                    |row| row.get(0),
                )
                .unwrap();
            connection
                .execute(
                    "INSERT OR REPLACE INTO mapregion (position, data) VALUES (?1, ?2)",
                    rusqlite::params![to_chunk_index(9, 0, 9) as i64, data],
                )
                .unwrap();
        }
        // The cached miss survives until worldgen tells the reader to drop it.
        assert!(official.map_region(9, 9).is_none());
        official.invalidate_map_region(9, 9);
        assert!(official.map_region(9, 9).is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn generated_block_entity_materials_are_written_in_save_ids() {
        let block_remap = IdRemap {
            ids: Vec::new(),
            fallback: 0,
            identity: false,
            inverse: vec![0, 42],
        };
        let item_remap = IdRemap::identity();
        let mut tree = vec![
            ("materials".to_string(), treeattr::Attr::IntArray(vec![1])),
            ("decorIds".to_string(), treeattr::Attr::IntArray(vec![1])),
        ];
        remap_tree_to_save_with(&block_remap, &item_remap, &mut tree);
        for key in ["materials", "decorIds"] {
            let (_, value) = tree.iter().find(|(name, _)| name == key).unwrap();
            assert_eq!(value, &treeattr::Attr::IntArray(vec![42]));
        }
    }
}
