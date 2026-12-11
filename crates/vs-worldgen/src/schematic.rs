//! Parser for vanilla `.json` block schematics.
//!
//! `BlockSchematic` stores a sparse list of block positions packed into a
//! `uint` (`x` in the low 10 bits, `z` in the next 10, `y` in the next 10)
//! and an index into `BlockCodes`. This module decodes that format without
//! applying structure-specific placement rules yet.

use crate::fastmath::FloorI32;
use std::collections::HashMap;
use std::sync::Arc;

use serde::Deserialize;
use vs_treeattr::{Attr, Tree};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BlockSchematicJson {
    #[serde(default)]
    pub game_version: String,
    pub size_x: i32,
    pub size_y: i32,
    pub size_z: i32,
    #[serde(default)]
    pub block_codes: HashMap<String, String>,
    #[serde(default)]
    pub item_codes: HashMap<String, String>,
    #[serde(default)]
    pub indices: Vec<u32>,
    #[serde(default)]
    pub block_ids: Vec<i32>,
    #[serde(default)]
    pub decor_indices: Vec<u32>,
    #[serde(default)]
    pub decor_ids: Vec<i64>,
    #[serde(default)]
    pub block_entities: HashMap<String, String>,
    #[serde(default)]
    pub entities: Vec<String>,
    #[serde(default)]
    pub replace_mode: i32,
    #[serde(default)]
    pub entrance_rotation: i32,
}

/// A schematic block's raw asset code (e.g. `game:rock-granite`) and whether
/// it lives on the fluid layer (`ForFluidsLayer`). Shared between every block
/// with the same code, and one pointer wide: schematics are kept in four
/// rotations and hold millions of blocks, so this keeps `SchematicBlock` at
/// 24 bytes.
#[derive(Debug, Clone)]
pub struct SchematicCode(std::sync::Arc<SchematicCodeInner>);

#[derive(Debug)]
struct SchematicCodeInner {
    code: Box<str>,
    fluid: bool,
}

impl SchematicCode {
    pub fn new(code: &str, fluid: bool) -> Self {
        Self(std::sync::Arc::new(SchematicCodeInner {
            code: code.into(),
            fluid,
        }))
    }

    /// Whether blocks with this code are placed on the fluid layer.
    #[inline]
    pub fn fluid(&self) -> bool {
        self.0.fluid
    }
}

impl std::ops::Deref for SchematicCode {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        &self.0.code
    }
}

impl std::fmt::Display for SchematicCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self)
    }
}

#[derive(Debug, Clone)]
pub struct SchematicBlock {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    /// Raw asset code and fluid-layer flag, shared per distinct code.
    pub code: SchematicCode,
    /// Index into the schematic-local block-id table.
    pub stored_id: i32,
}

impl SchematicBlock {
    /// Whether the resolved block lives on the fluid layer (`ForFluidsLayer`).
    #[inline]
    pub fn fluid(&self) -> bool {
        self.code.fluid()
    }
}

const _: () = assert!(std::mem::size_of::<SchematicBlock>() == 24);

/// The meta block ids used by vanilla schematics. These are resolved from the
/// block registry once and passed to the placement core.
#[derive(Debug, Clone, Copy, Default)]
pub struct SchematicMetaBlocks {
    pub filler: i32,
    pub pathway: i32,
    pub underground: i32,
    pub aboveground: i32,
    pub connector: i32,
}

pub const MATERIAL_SOIL: i32 = 1;
pub const MATERIAL_PLANT: i32 = 13;
/// `BlockFacing.DOWN.Index`.
pub const FACE_DOWN: usize = 5;

/// Options for `BlockSchematic::place_partial`.
pub struct PartialPlacement<'a> {
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub start: (i32, i32, i32),
    pub surface_ruin: bool,
    pub surface: bool,
    pub replace_meta: bool,
    pub remaps: Option<&'a HashMap<i32, HashMap<i32, i32>>>,
    pub replace_with_blocklayers: &'a [i32],
    pub rock_block_id: i32,
    pub disable_surface_blending: bool,
    pub climate: [i32; 4],
    pub layers: &'a dyn crate::blocklayers::LayerBlockProvider,
}

/// Replace-mode ids from `EnumReplaceMode`.
pub const REPLACE_ALL: i32 = 0;
pub const REPLACE_REPLACEABLE: i32 = 1;
pub const REPLACE_ALL_NO_AIR: i32 = 2;
pub const REPLACE_ONLY_AIR: i32 = 3;

/// Vanilla `EnumOrigin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Origin {
    #[default]
    StartPos,
    BottomCenter,
    TopCenter,
    MiddleCenter,
}

impl Origin {
    pub fn parse(value: Option<&str>) -> Self {
        match value.unwrap_or("").to_ascii_lowercase().as_str() {
            "bottomcenter" => Self::BottomCenter,
            "topcenter" => Self::TopCenter,
            "middlecenter" => Self::MiddleCenter,
            _ => Self::StartPos,
        }
    }
}

fn pack_index(x: i32, y: i32, z: i32) -> u32 {
    ((y as u32) << 20) | ((z as u32) << 10) | ((x as u32) & 0x3FF)
}

fn rotate_pos(angle: i32, size_x: i32, size_z: i32, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
    let dx = x - size_x / 2;
    let dz = z - size_z / 2;
    let (rx, rz) = match angle {
        90 => (-dz, dx),
        180 => (-dx, -dz),
        270 => (dz, -dx),
        _ => (dx, dz),
    };
    (rx + size_x / 2, y, rz + size_z / 2)
}

/// Public wrapper for dungeon-tile connector rotation.
pub fn rotate_local_pos(
    angle: i32,
    size_x: i32,
    size_z: i32,
    x: i32,
    y: i32,
    z: i32,
) -> (i32, i32, i32) {
    rotate_pos(angle, size_x, size_z, x, y, z)
}

/// Public wrapper for dungeon-tile connector facing rotation.
pub fn rotate_local_face(face: i32, angle: i32) -> i32 {
    rotate_face(face, angle)
}

/// Rotate a block face index for a horizontal schematic rotation.
fn rotate_face(face: i32, angle: i32) -> i32 {
    if face < 4 {
        (face + angle.rem_euclid(360) / 90).rem_euclid(4)
    } else {
        face
    }
}

/// Rotate a block code the way the vanilla orientation classes do. The
/// official implementation delegates to `GetRotatedBlockCode` overrides; for
/// asset codes the result is a direction variant swap (`north` -> `east`,
/// `n` -> `e`, `ns` -> `ew`, ...). Vertical directions are unchanged.
fn rotate_block_code(code: &str, angle: i32) -> String {
    let angle = angle.rem_euclid(360);
    if angle == 0 {
        return code.to_string();
    }
    let (domain, path) = match code.split_once(':') {
        Some((domain, path)) => (Some(domain), path),
        None => (None, code),
    };
    let is_logsection = path.starts_with("logsection-");
    let mut parts: Vec<String> = path.split('-').map(str::to_string).collect();
    let part_count = parts.len();
    let direction = |token: &str| -> Option<&'static str> {
        match token {
            "north" | "n" => Some("north"),
            "east" | "e" => Some("east"),
            "south" | "s" => Some("south"),
            "west" | "w" => Some("west"),
            _ => None,
        }
    };
    let rotate = |current: &str| -> String {
        // HORIZONTALS order is north, east, south, west.
        let index = match current {
            "north" => 0,
            "east" => 1,
            "south" => 2,
            _ => 3,
        };
        ["north", "east", "south", "west"][(index + angle / 90) as usize % 4].to_string()
    };
    for (part_index, part) in parts.iter_mut().enumerate() {
        // Pillar/log rotations use the axis token `ud`/`ns`/`we`; only the two
        // horizontal axes swap under a quarter turn.
        if matches!(part.as_str(), "ud" | "ns" | "we") {
            if part != "ud" && angle % 180 != 0 {
                *part = if part == "ns" { "we" } else { "ns" }.to_string();
            }
            continue;
        }
        if let Some(current) = direction(part) {
            let short = part.len() == 1;
            let next = rotate(current);
            *part = if short { next[..1].to_string() } else { next };
            continue;
        }
        // Two-letter quadrant/connection variants: `ns`, `ew`, `ne`, `nw`,
        // `se`, `sw`. Quadrant names put the vertical direction first, so the
        // canonical order is north, south, east, west.
        if part.len() == 2
            && part.chars().all(|c| matches!(c, 'n' | 'e' | 's' | 'w'))
            && !part.chars().all(|c| c == part.chars().next().unwrap())
        {
            // BlockLogSection deliberately keeps its bark segment unchanged
            // when the log is rotated; only the rotation token changes.
            if is_logsection && part_index + 2 == part_count {
                continue;
            }
            let mut set: Vec<char> = part.chars().collect();
            for ch in &mut set {
                *ch = match *ch {
                    'n' => 'e',
                    'e' => 's',
                    's' => 'w',
                    _ => 'n',
                };
            }
            set.sort_by_key(|ch| match ch {
                'n' => 0,
                's' => 1,
                'e' => 2,
                _ => 3,
            });
            *part = set.into_iter().collect();
        }
    }
    let path = parts.join("-");
    match domain {
        Some(domain) => format!("{domain}:{path}"),
        None => path,
    }
}

/// Prefix-based fluid detection used by standalone parsers and tests. The
/// real structure loader supplies registry-driven detection instead.
pub fn is_fluid_code(code: &str) -> bool {
    let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
    path.starts_with("water-")
        || path.starts_with("saltwater-")
        || path.starts_with("boilingwater-")
        || path.starts_with("rapidwater-")
        || path.starts_with("lava-")
        || path.starts_with("rivulet-")
}

/// The world view needed to paste a schematic.
pub trait SchematicWorld {
    fn is_valid_pos(&self, x: i32, y: i32, z: i32) -> bool;
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32;
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32;
    fn get_most_solid(&self, x: i32, y: i32, z: i32) -> i32;
    fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32);
    fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32);
    /// Place a decor block on `face_and_subposition` at a world position.
    fn set_decor(&mut self, _x: i32, _y: i32, _z: i32, _face_and_subposition: i32, _id: i32) {}
    /// Store raw schematic block-entity data at a world position.
    fn spawn_block_entity(&mut self, _x: i32, _y: i32, _z: i32, _data: &str) {}
    /// Store raw schematic entity data for the server-side import step.
    fn add_schematic_entity(&mut self, _start: (i32, i32, i32), _data: &str) {}
    fn block_id(&self, raw_code: &str) -> Option<i32>;
    /// Resolve an item code during schematic block-entity import.
    fn item_id(&self, _raw_code: &str) -> Option<i32> {
        None
    }
    fn world_seed(&self) -> i64 {
        0
    }
    fn replaceable(&self, id: i32) -> i32;
    fn is_fluid_layer(&self, id: i32) -> bool;
    /// `MapChunk.TopRockIdMap` at a world position. The default is only used
    /// by tests that do not exercise rock remapping.
    fn top_rock_id(&self, _x: i32, _z: i32) -> i32 {
        0
    }
    fn material(&self, _id: i32) -> i32 {
        0
    }
    fn side_solid(&self, _id: i32, _face: usize) -> bool {
        false
    }
    fn side_solid_all(&self, id: i32) -> bool {
        (0..6).all(|face| self.side_solid(id, face))
    }
    fn rain_permeable(&self, _id: i32) -> bool {
        false
    }
    fn rain_height(&self, _x: i32, _z: i32) -> i32 {
        0
    }
    fn set_rain_height(&mut self, _x: i32, _z: i32, _y: i32) {}
    fn terrain_height_at(&self, _x: i32, _z: i32) -> i32 {
        0
    }
    fn registry(&self) -> Option<&dyn crate::blocklayers::BlockRegistry> {
        None
    }
    fn map_size_y(&self) -> i32 {
        256
    }
    fn sea_level(&self) -> i32 {
        110
    }
}

/// A block-entity tree kept in its compact TreeAttribute byte encoding.
///
/// Schematics are loaded once and pre-rotated four ways, so holding every
/// block entity as a parsed `Tree` (one heap `String` per key plus boxed
/// values) cost several hundred MiB. The binary encoding round-trips exactly
/// (`decode(encode(tree)) == tree`) and is ~5x smaller; it is shared through
/// an `Arc` so schematic clones do not copy it. Consumers decode on use.
#[derive(Clone)]
pub struct EncodedTree(Arc<[u8]>);

impl EncodedTree {
    pub fn new(tree: &Tree) -> Self {
        Self(vs_treeattr::encode(tree).into())
    }

    pub fn decode(&self) -> Tree {
        vs_treeattr::decode(&self.0)
            .map(|(tree, _)| tree)
            .unwrap_or_default()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for EncodedTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.decode().fmt(f)
    }
}

#[derive(Debug, Clone)]
pub enum SchematicBlockEntityData {
    Tree(EncodedTree),
    Raw(Vec<u8>),
}

impl SchematicBlockEntityData {
    pub fn contains_code(&self, needle: &str) -> bool {
        match self {
            Self::Tree(tree) => tree.decode().iter().any(|(key, value)| {
                key == "blockCode" && matches!(value, Attr::Str(code) if code.contains(needle))
            }),
            Self::Raw(raw) => raw
                .windows(needle.len())
                .any(|window| window == needle.as_bytes()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BlockSchematic {
    pub size_x: i32,
    pub size_y: i32,
    pub size_z: i32,
    pub replace_mode: i32,
    pub entrance_rotation: i32,
    pub blocks: Vec<SchematicBlock>,
    /// Schematic-local numeric ids to asset codes.
    pub block_codes: HashMap<i32, String>,
    pub item_codes: HashMap<i32, String>,
    pub decor_indices: Vec<u32>,
    pub decor_ids: Vec<i64>,
    /// Resolved raw block code for each `decor_ids` entry.
    pub decor_codes: Vec<String>,
    pub block_entities: HashMap<u32, SchematicBlockEntityData>,
    pub entities: Vec<String>,
    pub from_file: Option<String>,
    pub offset_y: i32,
    pub max_y_diff: i32,
    pub max_below_sealevel: i32,
    pub underground_check_positions: Vec<(i32, i32, i32)>,
    pub aboveground_check_positions: Vec<(i32, i32, i32)>,
    pub pathway_starts: Vec<(i32, i32, i32)>,
    pub pathway_offsets: Vec<Vec<(i32, i32, i32)>>,
    pub pathway_sides: Vec<(i32, i32, i32)>,
}

impl BlockSchematic {
    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        Self::from_json_with(text, |code| is_fluid_code(code))
    }

    /// Parse a schematic while letting the caller decide which block codes
    /// live on the fluid layer. `BlockSchematicStructure` consults the block
    /// registry for `ForFluidsLayer`; the prefix fallback above is only used
    /// by tests and standalone tools.
    pub fn from_json_with(
        text: &str,
        is_fluid: impl Fn(&str) -> bool,
    ) -> Result<Self, serde_json::Error> {
        let json: BlockSchematicJson = serde_json::from_str(text)?;
        let mut codes: HashMap<i32, String> = HashMap::new();
        for (key, value) in json.block_codes {
            if let Ok(id) = key.parse::<i32>() {
                codes.insert(id, value);
            }
        }
        let mut item_codes: HashMap<i32, String> = HashMap::new();
        for (key, value) in json.item_codes {
            if let Ok(id) = key.parse::<i32>() {
                item_codes.insert(id, value);
            }
        }
        let shared_codes: HashMap<i32, SchematicCode> = codes
            .iter()
            .map(|(id, code)| (*id, SchematicCode::new(code, is_fluid(code))))
            .collect();
        let mut blocks = Vec::with_capacity(json.indices.len());
        for (index, packed) in json.indices.iter().copied().enumerate() {
            let Some(stored_id) = json.block_ids.get(index).copied() else {
                continue;
            };
            let Some(code) = shared_codes.get(&stored_id) else {
                continue;
            };
            blocks.push(SchematicBlock {
                x: (packed & 0x3FF) as i32,
                y: ((packed >> 20) & 0x3FF) as i32,
                z: ((packed >> 10) & 0x3FF) as i32,
                code: code.clone(),
                stored_id,
            });
        }
        let block_entities = json
            .block_entities
            .into_iter()
            .filter_map(|(key, value)| {
                let key = key.parse::<u32>().ok()?;
                let bytes = crate::dungeonmeta::decode_ascii85(&value)
                    .unwrap_or_else(|_| value.as_bytes().to_vec());
                let data = match vs_treeattr::decode(&bytes) {
                    Ok((tree, _)) => SchematicBlockEntityData::Tree(EncodedTree::new(&tree)),
                    Err(_) => SchematicBlockEntityData::Raw(bytes),
                };
                Some((key, data))
            })
            .collect();
        let decor_codes = json
            .decor_ids
            .iter()
            .map(|id| {
                let stored = (*id & 0xFFFFFF) as i32;
                codes.get(&stored).cloned().unwrap_or_default()
            })
            .collect();
        let mut schematic = Self {
            size_x: json.size_x,
            size_y: json.size_y,
            size_z: json.size_z,
            replace_mode: json.replace_mode,
            entrance_rotation: json.entrance_rotation,
            blocks,
            block_codes: codes.clone(),
            item_codes,
            decor_indices: json.decor_indices,
            decor_ids: json.decor_ids,
            decor_codes,
            block_entities,
            entities: json.entities,
            from_file: None,
            offset_y: 0,
            max_y_diff: 3,
            max_below_sealevel: 20,
            underground_check_positions: Vec::new(),
            aboveground_check_positions: Vec::new(),
            pathway_starts: Vec::new(),
            pathway_offsets: Vec::new(),
            pathway_sides: Vec::new(),
        };
        schematic.recompute_meta_positions();
        Ok(schematic)
    }

    /// Recompute the meta-block check positions from the current sparse block
    /// list. This mirrors `LoadMetaInformationAndValidate`, which runs after
    /// the packed schematic has been rotated and repacked.
    pub fn recompute_meta_positions(&mut self) {
        self.underground_check_positions.clear();
        self.aboveground_check_positions.clear();
        let mut pathways = Vec::new();
        for block in &self.blocks {
            let path = block
                .code
                .split_once(':')
                .map(|(_, p)| p)
                .unwrap_or(&block.code);
            match path {
                "meta-underground" => self
                    .underground_check_positions
                    .push((block.x, block.y, block.z)),
                "meta-aboveground" => self
                    .aboveground_check_positions
                    .push((block.x, block.y, block.z)),
                "meta-pathway" => pathways.push((block.x, block.y, block.z)),
                _ => {}
            }
        }
        self.compute_pathways(pathways);
    }

    /// Vanilla `BlockSchematic.LoadMetaInformationAndValidate` pathway
    /// grouping. Connected `meta-pathway` blocks are collected into separate
    /// pathways; the first block of each pathway is its attachment point and
    /// the average direction to the schematic centre is the outward facing.
    fn compute_pathways(&mut self, positions: Vec<(i32, i32, i32)>) {
        self.pathway_starts.clear();
        self.pathway_offsets.clear();
        self.pathway_sides.clear();
        let mut queue = std::collections::VecDeque::from(positions);
        let mut pathways: Vec<Vec<(i32, i32, i32)>> = Vec::new();
        while let Some(first) = queue.pop_front() {
            let mut pathway = vec![first];
            let mut remaining = queue.len();
            while remaining > 0 {
                remaining -= 1;
                let Some(pos) = queue.pop_front() else {
                    break;
                };
                let mut found = false;
                for p in &pathway {
                    if (pos.0 - p.0).abs() + (pos.1 - p.1).abs() + (pos.2 - p.2).abs() == 1 {
                        found = true;
                        pathway.push(pos);
                        break;
                    }
                }
                if !found {
                    queue.push_back(pos);
                } else {
                    remaining = queue.len();
                }
            }
            pathways.push(pathway);
        }
        for pathway in &pathways {
            let mut dir_x = 0.0f32;
            let mut dir_y = 0.0f32;
            let mut dir_z = 0.0f32;
            for pos in pathway {
                dir_x += pos.0 as f32 - self.size_x as f32 / 2.0;
                dir_y += pos.1 as f32 - self.size_y as f32 / 2.0;
                dir_z += pos.2 as f32 - self.size_z as f32 / 2.0;
            }
            let length = (dir_x * dir_x + dir_y * dir_y + dir_z * dir_z).sqrt();
            if length > 0.0 {
                dir_x /= length;
                dir_y /= length;
                dir_z /= length;
            }
            let side = facing_from_normal(dir_x, dir_y, dir_z);
            let start = pathway[0];
            self.pathway_starts.push(start);
            self.pathway_offsets.push(
                pathway
                    .iter()
                    .map(|pos| (pos.0 - start.0, pos.1 - start.1, pos.2 - start.2))
                    .collect(),
            );
            self.pathway_sides.push(side);
        }
    }

    /// Apply `BlockSchematic.TransformWhilePacked` for a 90-degree rotation
    /// around `BottomCenter`, including the repack/normalization step. Vanilla
    /// only repacks rotated schematics; the unrotated copy keeps its declared
    /// size and original index order.
    pub fn rotated(
        &self,
        angle: i32,
        is_fluid: impl Fn(&str) -> bool + Copy,
        block_id: impl Fn(&str) -> Option<i32> + Copy,
    ) -> Self {
        let angle = angle.rem_euclid(360);
        if angle == 0 {
            let mut rotated = self.clone();
            let mut code_by_pos: HashMap<(i32, i32, i32), &str> = HashMap::new();
            for block in &self.blocks {
                if block.fluid() {
                    code_by_pos
                        .entry((block.x, block.y, block.z))
                        .or_insert(&block.code);
                } else {
                    code_by_pos.insert((block.x, block.y, block.z), &block.code);
                }
            }
            for (index, data) in &self.block_entities {
                if let SchematicBlockEntityData::Tree(tree) = data {
                    let mut tree = tree.decode();
                    let (x, y, z) = Self::unpack_index(*index);
                    if let Some(code) = code_by_pos.get(&(x, y, z)) {
                        set_string(&mut tree, "blockCode", code);
                    }
                    rotate_block_entity_tree(&mut tree, 0, &self.block_codes, block_id);
                    rotated.block_entities.insert(
                        *index,
                        SchematicBlockEntityData::Tree(EncodedTree::new(&tree)),
                    );
                }
            }
            return rotated;
        }
        let mut solids = Vec::new();
        let mut fluids = Vec::new();
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut min_z = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        let mut max_z = i32::MIN;
        // Rotated code and fluid flag per distinct source code, so rotated
        // blocks keep sharing one string per code.
        let mut rotated_codes: HashMap<String, SchematicCode> = HashMap::new();
        for block in &self.blocks {
            let (x, y, z) = rotate_pos(angle, self.size_x, self.size_z, block.x, block.y, block.z);
            let mut rotated = block.clone();
            rotated.x = x;
            rotated.y = y;
            rotated.z = z;
            rotated.code = match rotated_codes.get(&*block.code) {
                Some(code) => code.clone(),
                None => {
                    let rotated_code = rotate_block_code(&block.code, angle);
                    let code: &str = if block_id(&rotated_code).is_some() {
                        &rotated_code
                    } else {
                        &block.code
                    };
                    let code = SchematicCode::new(code, is_fluid(code));
                    rotated_codes.insert(block.code.to_string(), code.clone());
                    code
                }
            };
            if rotated.fluid() {
                fluids.push(rotated);
            } else {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                min_z = min_z.min(z);
                solids.push(rotated);
            }
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            max_z = max_z.max(z);
        }
        if solids.is_empty() {
            min_x = self.blocks.iter().map(|b| b.x).min().unwrap_or(0);
            min_y = self.blocks.iter().map(|b| b.y).min().unwrap_or(0);
            min_z = self.blocks.iter().map(|b| b.z).min().unwrap_or(0);
        }
        let normalize = |x: i32, y: i32, z: i32| (x - min_x, y - min_y, z - min_z);
        for block in &mut solids {
            let (x, y, z) = normalize(block.x, block.y, block.z);
            block.x = x;
            block.y = y;
            block.z = z;
        }
        for block in &mut fluids {
            let (x, y, z) = normalize(block.x, block.y, block.z);
            block.x = x;
            block.y = y;
            block.z = z;
        }
        // `Pack` places all solid positions first and then fluid-only positions.
        // Sized exactly: rotated copies of every schematic stay loaded for the
        // server's lifetime, and push-grown vectors carry up to 2x spare room.
        let mut blocks = Vec::with_capacity(solids.len() + fluids.len());
        blocks.append(&mut solids);
        blocks.append(&mut fluids);
        let mut decor_indices = Vec::with_capacity(self.decor_indices.len());
        let mut decor_ids = Vec::with_capacity(self.decor_ids.len());
        for (index, id) in self
            .decor_indices
            .iter()
            .copied()
            .zip(self.decor_ids.iter().copied())
        {
            let (x, y, z) = Self::unpack_index(index);
            let (x, y, z) = rotate_pos(angle, self.size_x, self.size_z, x, y, z);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            max_z = max_z.max(z);
            let (x, y, z) = normalize(x, y, z);
            decor_indices.push(pack_index(x, y, z));
            decor_ids.push(id);
        }
        let mut code_by_pos: HashMap<(i32, i32, i32), &str> = HashMap::new();
        for block in &self.blocks {
            if block.fluid() {
                code_by_pos
                    .entry((block.x, block.y, block.z))
                    .or_insert(&block.code);
            } else {
                code_by_pos.insert((block.x, block.y, block.z), &block.code);
            }
        }
        let mut block_entities = HashMap::new();
        for (index, data) in &self.block_entities {
            let (ox, oy, oz) = Self::unpack_index(*index);
            let (x, y, z) = rotate_pos(angle, self.size_x, self.size_z, ox, oy, oz);
            let (x, y, z) = normalize(x, y, z);
            let data = match data {
                SchematicBlockEntityData::Raw(raw) => SchematicBlockEntityData::Raw(raw.clone()),
                SchematicBlockEntityData::Tree(tree) => {
                    let mut tree = tree.decode();
                    if let Some(code) = code_by_pos.get(&(ox, oy, oz)) {
                        let rotated_code = rotate_block_code(code, angle);
                        let rotated_code = if block_id(&rotated_code).is_some() {
                            rotated_code
                        } else {
                            code.to_string()
                        };
                        set_string(&mut tree, "blockCode", &rotated_code);
                    }
                    rotate_block_entity_tree(&mut tree, angle, &self.block_codes, block_id);
                    SchematicBlockEntityData::Tree(EncodedTree::new(&tree))
                }
            };
            block_entities.insert(pack_index(x, y, z), data);
        }
        let mut decor_indices = Vec::with_capacity(self.decor_indices.len());
        let mut decor_ids = Vec::with_capacity(self.decor_ids.len());
        let mut decor_codes = Vec::with_capacity(self.decor_codes.len());
        for (i, (index, stored)) in self.decor_indices.iter().zip(&self.decor_ids).enumerate() {
            let dx = (*index & 0x3FF) as i32;
            let dy = ((*index >> 20) & 0x3FF) as i32;
            let dz = ((*index >> 10) & 0x3FF) as i32;
            let (rx, ry, rz) = rotate_pos(angle, self.size_x, self.size_z, dx, dy, dz);
            let (rx, ry, rz) = normalize(rx, ry, rz);
            let face_and_sub = (*stored >> 24) as i32;
            let face = face_and_sub % 6;
            let sub_group = face_and_sub / 6;
            let new_face = rotate_face(face, angle);
            let new_face_and_sub = sub_group * 6 + new_face;
            decor_indices.push(((ry as u32) << 20) | ((rz as u32) << 10) | (rx as u32));
            decor_ids.push(((new_face_and_sub as i64) << 24) | (*stored & 0xFFFFFF));
            let code = self.decor_codes.get(i).cloned().unwrap_or_default();
            let rotated_code = rotate_block_code(&code, angle);
            decor_codes.push(if block_id(&rotated_code).is_some() {
                rotated_code
            } else {
                code
            });
        }
        let mut rotated = Self {
            size_x: max_x - min_x + 1,
            size_y: max_y - min_y + 1,
            size_z: max_z - min_z + 1,
            replace_mode: self.replace_mode,
            entrance_rotation: if self.entrance_rotation != -1 {
                (self.entrance_rotation + angle).rem_euclid(360)
            } else {
                -1
            },
            blocks,
            block_codes: self.block_codes.clone(),
            item_codes: self.item_codes.clone(),
            decor_indices,
            decor_ids,
            decor_codes,
            block_entities,
            entities: self.entities.clone(),
            from_file: self.from_file.clone(),
            offset_y: self.offset_y,
            max_y_diff: self.max_y_diff,
            max_below_sealevel: self.max_below_sealevel,
            underground_check_positions: Vec::new(),
            aboveground_check_positions: Vec::new(),
            pathway_starts: Vec::new(),
            pathway_offsets: Vec::new(),
            pathway_sides: Vec::new(),
        };
        rotated.recompute_meta_positions();
        rotated
    }

    /// Vanilla `BlockSchematic.AdjustStartPos`.
    pub fn adjust_start_pos(&self, start: (i32, i32, i32), origin: Origin) -> (i32, i32, i32) {
        let (mut x, mut y, mut z) = start;
        match origin {
            Origin::TopCenter => {
                x -= self.size_x / 2;
                y -= self.size_y;
                z -= self.size_z / 2;
            }
            Origin::BottomCenter => {
                x -= self.size_x / 2;
                z -= self.size_z / 2;
            }
            Origin::MiddleCenter => {
                x -= self.size_x / 2;
                y -= self.size_y / 2;
                z -= self.size_z / 2;
            }
            Origin::StartPos => {}
        }
        (x, y, z)
    }

    /// Decode the position packed into a schematic index.
    pub fn unpack_index(packed: u32) -> (i32, i32, i32) {
        (
            (packed & 0x3FF) as i32,
            ((packed >> 20) & 0x3FF) as i32,
            ((packed >> 10) & 0x3FF) as i32,
        )
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Resolve a schematic block code through the registry after stripping the
    /// asset domain. Returns `None` for unknown blocks or placeholders such as
    /// `{rocktype}` (structure configs apply those remaps before placement).
    pub fn resolve_block(
        code: &str,
        registry: &dyn crate::blocklayers::BlockRegistry,
    ) -> Option<i32> {
        let path = code.split_once(':').map(|(_, path)| path).unwrap_or(code);
        registry.id(path)
    }

    /// Paste this schematic at `start`, using vanilla's replace modes.
    ///
    /// Rotation and block-layer remapping are applied by the structure layer;
    /// this method handles the un-rotated placement core.
    /// Apply vanilla `BlockSchematic.Remap` for codes that no longer exist in
    /// the current asset registry. The remap file is version-aware in vanilla;
    /// applying it only to missing codes keeps existing valid variants intact.
    pub fn remap_legacy_codes(
        &mut self,
        remaps: &crate::structures::SchematicRemaps,
        registry: &dyn crate::blocklayers::BlockRegistry,
    ) {
        for code in self.block_codes.values_mut() {
            let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
            if registry.id(path).is_some() {
                continue;
            }
            if let Some(replacement) = remaps.blocks.get(path) {
                *code = if replacement.contains(':') {
                    replacement.clone()
                } else {
                    format!("game:{replacement}")
                };
            }
        }
        for code in self.item_codes.values_mut() {
            let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
            if let Some(replacement) = remaps.items.get(path) {
                *code = if replacement.contains(':') {
                    replacement.clone()
                } else {
                    format!("game:{replacement}")
                };
            }
        }
        // The fluid flag is kept from parsing, as before: only the code is
        // replaced. Blocks sharing a stored id and flag share the new code.
        let mut shared: HashMap<(i32, bool), SchematicCode> = HashMap::new();
        for block in &mut self.blocks {
            let key = (block.stored_id, block.fluid());
            if let Some(code) = shared.get(&key) {
                block.code = code.clone();
            } else if let Some(code) = self.block_codes.get(&block.stored_id) {
                let code = SchematicCode::new(code, key.1);
                shared.insert(key, code.clone());
                block.code = code;
            }
        }
        for (index, code) in self.decor_codes.iter_mut().enumerate() {
            let Some(stored) = self.decor_ids.get(index) else {
                continue;
            };
            let local = (*stored & 0xFFFFFF) as i32;
            if let Some(code_new) = self.block_codes.get(&local) {
                *code = code_new.clone();
            }
        }
        for data in self.block_entities.values_mut() {
            if let SchematicBlockEntityData::Tree(encoded) = data {
                let mut tree = encoded.decode();
                if let Some((_, Attr::Str(code))) = tree.iter_mut().find(|(k, _)| k == "blockCode")
                {
                    let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
                    if let Some(replacement) = remaps.blocks.get(path) {
                        *code = if replacement.contains(':') {
                            replacement.clone()
                        } else {
                            format!("game:{replacement}")
                        };
                        *encoded = EncodedTree::new(&tree);
                    }
                }
            }
        }
    }

    /// Store every block entity carried by the schematic. Vanilla decodes and
    /// spawns the live block entity here; worldgen keeps the raw tree data for
    /// the server-side chunk conversion.
    pub fn place_block_entities<W: SchematicWorld>(
        &self,
        world: &mut W,
        start: (i32, i32, i32),
        layer_blocks: Option<&HashMap<(i32, i32, i32), i32>>,
        rock_remap: Option<(&HashMap<i32, HashMap<i32, i32>>, i32)>,
    ) {
        let layer_meta = world.block_id("meta-blocklayer").unwrap_or(0);
        for (index, data) in &self.block_entities {
            let x = start.0 + (*index & 0x3FF) as i32;
            let y = start.1 + ((*index >> 20) & 0x3FF) as i32;
            let z = start.2 + ((*index >> 10) & 0x3FF) as i32;
            if !world.is_valid_pos(x, y, z) {
                continue;
            }
            let bytes = match data {
                SchematicBlockEntityData::Raw(raw) => raw.clone(),
                SchematicBlockEntityData::Tree(tree) => {
                    let mut tree = tree.decode();
                    set_int(&mut tree, "posx", x);
                    set_int(&mut tree, "posy", y);
                    set_int(&mut tree, "posz", z);
                    // `BlockSchematicStructure.resolveReplaceRemapsForBlockEntities`
                    // + `OnPlacementBySchematic(replaceBlocks, centerrockblockid)`:
                    // chiseled materials and decors follow the structure's
                    // rock-type remap for the rock under its center.
                    if let Some((remaps, center_rock)) = rock_remap {
                        remap_microblock_rock(&mut tree, remaps, center_rock);
                    }
                    // `BlockEntitySpawner.OnLoadCollectibleMappings` with
                    // `resolveImports`: worldgen-placed spawners count as
                    // imported, so `spawnOnlyAfterImport` spawners (trader
                    // camps, ...) start spawning.
                    mark_spawner_imported(&mut tree);
                    // `BlockEntityMicroBlock.OnPlacementBySchematic`: replace
                    // the meta-blocklayer material with the generated block
                    // layer at this position, or drop those voxels if the
                    // position has no layer block.
                    if layer_meta != 0 {
                        let layer = layer_blocks
                            .and_then(|map| map.get(&(x, y, z)))
                            .copied()
                            .filter(|id| *id != 0);
                        replace_layer_material(&mut tree, layer_meta, layer);
                    }
                    if resolve_randomizer_block(
                        &tree,
                        &self.block_codes,
                        &self.item_codes,
                        world,
                        (x, y, z),
                        layer_blocks,
                    )
                    .is_some()
                    {
                        // Vanilla replaces the randomizer block with the
                        // chosen item's block; the randomizer entity is gone.
                        continue;
                    }
                    remap_tree_item_stacks(&mut tree, &self.block_codes, &self.item_codes, world);
                    // Drop the schematic-only `meta-blocklayer` material once
                    // its cuboids have been replaced/removed. Keeping it makes
                    // the client's microblock tesselator throw (#5156).
                    vs_treeattr::compact_microblock_materials(&mut tree);
                    vs_treeattr::encode(&tree)
                }
            };
            let encoded = crate::dungeonmeta::encode_ascii85(&bytes);
            world.spawn_block_entity(x, y, z, &encoded);
        }
    }

    /// Store every entity carried by the schematic with its structure start.
    pub fn place_entities<W: SchematicWorld>(&self, world: &mut W, start: (i32, i32, i32)) {
        for data in &self.entities {
            world.add_schematic_entity(start, data);
        }
    }

    /// `BlockSchematicPartial.PlacePartial`: only entities whose world X/Z
    /// lies inside the target chunk are added for this partial placement.
    pub fn place_entities_in_chunk<W: SchematicWorld>(
        &self,
        world: &mut W,
        start: (i32, i32, i32),
        chunk_x: i32,
        chunk_z: i32,
    ) {
        for data in &self.entities {
            if let Some((x, _, z)) = crate::generator::schematic_entity_position(data) {
                let wx = start.0 + x.floor_i32();
                let wz = start.2 + z.floor_i32();
                if wx.div_euclid(32) != chunk_x || wz.div_euclid(32) != chunk_z {
                    continue;
                }
            }
            world.add_schematic_entity(start, data);
        }
    }

    /// Place every decor stored in the schematic. This mirrors
    /// `BlockSchematic.PlaceDecors`.
    pub fn place_decors<W: SchematicWorld>(&self, world: &mut W, start: (i32, i32, i32)) {
        for (i, index) in self.decor_indices.iter().enumerate() {
            let x = start.0 + (*index & 0x3FF) as i32;
            let y = start.1 + ((*index >> 20) & 0x3FF) as i32;
            let z = start.2 + ((*index >> 10) & 0x3FF) as i32;
            let Some(stored) = self.decor_ids.get(i) else {
                continue;
            };
            let Some(code) = self.decor_codes.get(i) else {
                continue;
            };
            if code.is_empty() {
                continue;
            }
            let Some(id) = world.block_id(code) else {
                continue;
            };
            if !world.is_valid_pos(x, y, z) {
                continue;
            }
            world.set_decor(x, y, z, (*stored >> 24) as i32, id);
        }
    }

    pub fn place<W: SchematicWorld>(
        &self,
        world: &mut W,
        start: (i32, i32, i32),
        replace_mode: i32,
    ) -> usize {
        let (sx, sy, sz) = start;
        if replace_mode == REPLACE_ALL {
            for dx in 0..self.size_x {
                for dy in 0..self.size_y {
                    for dz in 0..self.size_z {
                        let (x, y, z) = (sx + dx, sy + dy, sz + dz);
                        if world.is_valid_pos(x, y, z) {
                            world.set_solid(x, y, z, 0);
                            world.set_fluid(x, y, z, 0);
                        }
                    }
                }
            }
        }
        let meta = SchematicMetaBlocks {
            filler: world.block_id("meta-filler").unwrap_or(0),
            pathway: world.block_id("meta-pathway").unwrap_or(0),
            underground: world.block_id("meta-underground").unwrap_or(0),
            aboveground: world.block_id("meta-aboveground").unwrap_or(0),
            connector: world.block_id("meta-connector").unwrap_or(0),
        };
        let mut placed = 0;
        for block in &self.blocks {
            let Some(id) = world.block_id(&block.code) else {
                continue;
            };
            let (x, y, z) = (sx + block.x, sy + block.y, sz + block.z);
            if !world.is_valid_pos(x, y, z) {
                continue;
            }
            placed += place_schematic_block(world, (x, y, z), id, replace_mode, &meta);
        }
        self.place_decors(world, start);
        self.place_block_entities(world, start, None, None);
        self.place_entities(world, start);
        placed
    }

    /// Vanilla `BlockSchematicStructure.PlaceRespectingBlockLayers`, used by
    /// surface structures and shallow-water ruins. The caller supplies the
    /// already-resolved block-layer generator and climate corners.
    #[allow(clippy::too_many_arguments)]
    pub fn place_respecting_block_layers<W: SchematicWorld>(
        &self,
        world: &mut W,
        start: (i32, i32, i32),
        remaps: Option<&HashMap<i32, HashMap<i32, i32>>>,
        replace_with_blocklayers: &[i32],
        meta: &SchematicMetaBlocks,
        climate: [i32; 4],
        layers: &dyn crate::blocklayers::LayerBlockProvider,
        displace_water: bool,
        replace_mode: i32,
        surface_blending: bool,
    ) -> usize {
        let center_rock = world.top_rock_id(start.0 + self.size_x / 2, start.2 + self.size_z / 2);
        let chunk_base_x = start.0.div_euclid(32) * 32;
        let chunk_base_z = start.2.div_euclid(32) * 32;
        let mut layer_blocks: HashMap<(i32, i32, i32), i32> = HashMap::new();
        let mut cells: HashMap<(i32, i32, i32), (i32, i32)> = HashMap::new();
        for block in &self.blocks {
            let Some(id) = world.block_id(&block.code) else {
                continue;
            };
            let entry = cells.entry((block.x, block.y, block.z)).or_insert((0, 0));
            if block.fluid() {
                entry.1 = id;
            } else {
                entry.0 = id;
            }
        }
        let mut placed = 0;
        for x in 0..self.size_x {
            for z in 0..self.size_z {
                let wx = start.0 + x;
                let wz = start.2 + z;
                let depth_start = world.terrain_height_at(wx, wz) - (self.size_y + start.1);
                let mut depth = depth_start;
                let mut max_y = -1;
                let mut under_water_depth = -1;
                if world.get_fluid(wx, start.1 + self.size_y, wz) != 0 {
                    under_water_depth += 1;
                }
                let mut highest_block_in_col = true;
                for y in (0..self.size_y).rev() {
                    depth += 1;
                    let pos = (wx, start.1 + y, wz);
                    if !world.is_valid_pos(pos.0, pos.1, pos.2) {
                        continue;
                    }
                    let Some(&(solid_id, fluid_id)) = cells.get(&(x, y, z)) else {
                        continue;
                    };
                    let mut id = if solid_id != 0 { solid_id } else { fluid_id };
                    if id == 0 {
                        continue;
                    }
                    if world.get_fluid(pos.0, pos.1, pos.2) != 0 {
                        under_water_depth += 1;
                    }
                    if id == meta.underground || id == meta.aboveground {
                        continue;
                    }
                    let custom_layer_handler = world
                        .registry()
                        .and_then(|registry| registry.code(id))
                        .map(|code| {
                            let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
                            // `BlockRandomizer.OnLoaded` and `BlockMicroBlock`
                            // both set `CustomBlockLayerHandler`.
                            path.starts_with("randomizer-")
                                || path.starts_with("microblock")
                                || path.starts_with("chiseledblock")
                        })
                        .unwrap_or(false);
                    if world.replaceable(id) < 1000
                        && (depth >= 0 || under_water_depth >= 0)
                        && (replace_with_blocklayers.contains(&id) || custom_layer_handler)
                    {
                        let color = crate::climate::bi_lerp_rgb_color(
                            ((pos.0 - chunk_base_x) as f32 / 32.0).clamp(0.0, 1.0),
                            ((pos.2 - chunk_base_z) as f32 / 32.0).clamp(0.0, 1.0),
                            climate[0],
                            climate[1],
                            climate[2],
                            climate[3],
                        );
                        let layer_id = layers.block_layer_block(
                            (color >> 8) & 0xFF,
                            (color >> 16) & 0xFF,
                            pos.1 - 1,
                            world.top_rock_id(pos.0, pos.2),
                            depth,
                            id,
                            pos,
                            under_water_depth,
                            -1,
                            world.map_size_y(),
                            world
                                .registry()
                                .expect("block-layer placement requires a registry"),
                        );
                        if custom_layer_handler && layer_id != id {
                            // Vanilla keeps the microblock/randomizer block and
                            // passes the generated layer to its block entity.
                            if !(depth < 0 && under_water_depth >= 0) {
                                layer_blocks.insert(pos, layer_id);
                            }
                        } else {
                            id = layer_id;
                        }
                    }
                    if let Some(by_rock) = remaps.and_then(|m| m.get(&id)) {
                        if let Some(target) = by_rock.get(&center_rock) {
                            id = *target;
                        }
                    }
                    if world.is_fluid_layer(id) {
                        world.set_solid(pos.0, pos.1, pos.2, 0);
                    }
                    if surface_blending {
                        let old = world.get_solid(pos.0, pos.1, pos.2);
                        if (world.replaceable(id) >= 5500 || world.material(id) == 13)
                            && world.replaceable(old) < world.replaceable(id)
                            && !world.is_fluid_layer(id)
                        {
                            continue;
                        }
                    }
                    let p = place_schematic_block(world, pos, id, replace_mode, meta);
                    if fluid_id != 0 && fluid_id != id {
                        place_schematic_block(world, pos, fluid_id, replace_mode, meta);
                    }
                    if p > 0 {
                        if displace_water && !world.is_fluid_layer(id) {
                            world.set_fluid(pos.0, pos.1, pos.2, 0);
                        } else if id != 0 && !world.side_solid_all(id) {
                            let above = world.get_fluid(pos.0, pos.1 + 1, pos.2);
                            if above != 0 {
                                world.set_fluid(pos.0, pos.1, pos.2, above);
                            }
                        }
                        if highest_block_in_col {
                            // Vanilla calls `OnNeighbourBlockChange` on the
                            // block above the highest placed block. Fertile-
                            // ground plants break when the new support has no
                            // fertility.
                            let ground = world.get_most_solid(pos.0, pos.1, pos.2);
                            let above = world.get_most_solid(pos.0, pos.1 + 1, pos.2);
                            if let Some(registry) = world.registry() {
                                if registry.fertility(ground) <= 0 {
                                    if let Some(code) = registry.code(above) {
                                        if is_fertile_ground_plant(code) {
                                            world.set_solid(pos.0, pos.1 + 1, pos.2, 0);
                                        }
                                    }
                                }
                            }
                            highest_block_in_col = false;
                        }
                        placed += p;
                        if !world.rain_permeable(id) {
                            if id == meta.filler || id == meta.pathway {
                                if world.rain_height(pos.0, pos.2) == pos.1 {
                                    world.set_rain_height(pos.0, pos.2, pos.1 - 1);
                                }
                            } else {
                                max_y = max_y.max(pos.1);
                            }
                        }
                    }
                }
                if max_y >= 0 && world.rain_height(wx, wz) < max_y {
                    world.set_rain_height(wx, wz, max_y);
                }
            }
        }
        self.place_decors(world, start);
        self.place_block_entities(
            world,
            start,
            Some(&layer_blocks),
            remaps.map(|remaps| (remaps, center_rock)),
        );
        self.place_entities(world, start);
        placed
    }

    /// Vanilla `BlockSchematicPartial.PlacePartial`, used by story
    /// structures. Only the blocks, decors and block entities inside the
    /// requested chunk column are touched.
    pub fn place_partial<W: SchematicWorld>(
        &self,
        world: &mut W,
        meta: &SchematicMetaBlocks,
        opts: &PartialPlacement<'_>,
    ) -> usize {
        let chunk_min_x = opts.chunk_x * 32;
        let chunk_min_z = opts.chunk_z * 32;
        let chunk_max_x = chunk_min_x + 32;
        let chunk_max_z = chunk_min_z + 32;
        if opts.start.0 + self.size_x < chunk_min_x
            || opts.start.0 >= chunk_max_x
            || opts.start.2 + self.size_z < chunk_min_z
            || opts.start.2 >= chunk_max_z
        {
            return 0;
        }
        let index_set: Option<std::collections::HashSet<u32>> = if opts.surface_ruin {
            Some(
                self.blocks
                    .iter()
                    .map(|block| pack_index(block.x, block.y, block.z))
                    .collect(),
            )
        } else {
            None
        };
        let solid_by_pos: HashMap<u32, i32> = if opts.replace_with_blocklayers.is_empty() {
            HashMap::new()
        } else {
            self.blocks
                .iter()
                .filter(|block| !block.fluid())
                .filter_map(|block| {
                    world
                        .block_id(&block.code)
                        .map(|id| (pack_index(block.x, block.y, block.z), id))
                })
                .collect()
        };
        let mut placed = 0;
        let mut previous_index: Option<u32> = None;
        for block in &self.blocks {
            let index = pack_index(block.x, block.y, block.z);
            let previous = previous_index.replace(index);
            let pos_x = opts.start.0 + block.x;
            let pos_z = opts.start.2 + block.z;
            if pos_x < chunk_min_x
                || pos_x >= chunk_max_x
                || pos_z < chunk_min_z
                || pos_z >= chunk_max_z
            {
                continue;
            }
            let pos_y = opts.start.1 + block.y;
            if !(0..world.map_size_y()).contains(&pos_y) {
                continue;
            }
            let Some(mut id) = world.block_id(&block.code) else {
                continue;
            };
            if opts.replace_meta && (id == meta.underground || id == meta.aboveground) {
                continue;
            }
            if opts.replace_meta && (id == meta.filler || id == meta.pathway) {
                id = 0;
            }
            if opts.surface_ruin && id == meta.filler {
                let below_index = pack_index(block.x, block.y - 1, block.z);
                if !index_set
                    .as_ref()
                    .is_some_and(|set| set.contains(&below_index))
                {
                    let below = world.get_solid(pos_x, pos_y - 1, pos_z);
                    if world.material(below) == MATERIAL_SOIL {
                        let layer = replace_layer_block_id(
                            self,
                            world,
                            opts,
                            below,
                            pos_x,
                            pos_y,
                            pos_z,
                            block.y,
                            block.x,
                            block.z,
                            true,
                            &solid_by_pos,
                        );
                        world.set_solid(pos_x, pos_y - 1, pos_z, layer);
                    }
                }
            }
            if !opts.replace_with_blocklayers.is_empty()
                && opts.replace_with_blocklayers.contains(&id)
            {
                id = replace_layer_block_id(
                    self,
                    world,
                    opts,
                    id,
                    pos_x,
                    pos_y,
                    pos_z,
                    block.y,
                    block.x,
                    block.z,
                    false,
                    &solid_by_pos,
                );
            }
            if let Some(remaps) = opts.remaps {
                if let Some(by_rock) = remaps.get(&id) {
                    if let Some(target) = by_rock.get(&opts.rock_block_id) {
                        id = *target;
                    }
                }
            }
            if opts.surface && !opts.disable_surface_blending {
                let old = world.get_solid(pos_x, pos_y, pos_z);
                if (world.replaceable(id) >= 5500 || world.material(id) == MATERIAL_PLANT)
                    && world.replaceable(old) < world.replaceable(id)
                    && !world.is_fluid_layer(id)
                {
                    continue;
                }
            }
            if crate::env_flag!("VS_STORY_PLACE_DEBUG")
                && pos_x >= 504620
                && (510800..510880).contains(&pos_z)
            {
                eprintln!(
                    "place-debug start={:?} pos={pos_x},{pos_y},{pos_z} local={},{},{} code={} id={id} fluid={}",
                    opts.start,
                    block.x,
                    block.y,
                    block.z,
                    block.code,
                    world.is_fluid_layer(id)
                );
            }
            let fluid = world.is_fluid_layer(id);
            if fluid && previous != Some(index) {
                world.set_solid(pos_x, pos_y, pos_z, 0);
            }
            if fluid {
                world.set_fluid(pos_x, pos_y, pos_z, id);
            } else {
                world.set_fluid(pos_x, pos_y, pos_z, 0);
                world.set_solid(pos_x, pos_y, pos_z, id);
            }
            placed += 1;
        }
        self.place_decors(world, opts.start);
        self.place_block_entities(world, opts.start, None, None);
        self.place_entities_in_chunk(world, opts.start, opts.chunk_x, opts.chunk_z);
        placed
    }

    /// Vanilla `BlockSchematicStructure.PlaceReplacingBlocks`, used by
    /// underground structures. `rock_id` is the sampled stone block id; when
    /// absent the map chunk's top rock id is used (via `SchematicWorld`).
    pub fn place_replacing<W: SchematicWorld>(
        &self,
        world: &mut W,
        start: (i32, i32, i32),
        remaps: Option<&HashMap<i32, HashMap<i32, i32>>>,
        rock_id: Option<i32>,
        meta: &SchematicMetaBlocks,
    ) -> usize {
        let center_rock = rock_id.unwrap_or_else(|| {
            world.top_rock_id(start.0 + self.size_x / 2, start.2 + self.size_z / 2)
        });
        let solid_positions: std::collections::HashSet<(i32, i32, i32)> = self
            .blocks
            .iter()
            .filter(|block| !block.fluid())
            .map(|block| (block.x, block.y, block.z))
            .collect();
        let mut placed = 0;
        // `Pack` emits solid blocks first, then fluid-only positions.
        let ordered = self
            .blocks
            .iter()
            .filter(|block| !block.fluid())
            .chain(self.blocks.iter().filter(|block| block.fluid()));
        for block in ordered {
            let Some(mut id) = world.block_id(&block.code) else {
                continue;
            };
            if id == meta.underground || id == meta.aboveground {
                continue;
            }
            if let Some(remaps) = remaps {
                if let Some(by_rock) = remaps.get(&id) {
                    if let Some(target) = by_rock.get(&center_rock) {
                        id = *target;
                    }
                }
            }
            let (x, y, z) = (start.0 + block.x, start.1 + block.y, start.2 + block.z);
            if !world.is_valid_pos(x, y, z) {
                continue;
            }
            let fluid = world.is_fluid_layer(id);
            if fluid && !solid_positions.contains(&(block.x, block.y, block.z)) {
                world.set_solid(x, y, z, 0);
            }
            let filler_or_path = id == meta.filler || id == meta.pathway;
            let place_id = if filler_or_path { 0 } else { id };
            let should_place = match self.replace_mode {
                REPLACE_ALL => true,
                REPLACE_REPLACEABLE => {
                    fluid
                        || world.replaceable(world.get_most_solid(x, y, z)) > world.replaceable(id)
                }
                REPLACE_ALL_NO_AIR => id != 0,
                REPLACE_ONLY_AIR => world.get_most_solid(x, y, z) == 0,
                _ => false,
            };
            if !should_place {
                continue;
            }
            if fluid {
                world.set_fluid(x, y, z, place_id);
            } else {
                world.set_solid(x, y, z, place_id);
            }
            placed += 1;
        }
        self.place_decors(world, start);
        self.place_block_entities(
            world,
            start,
            None,
            remaps.map(|remaps| (remaps, center_rock)),
        );
        self.place_entities(world, start);
        placed
    }
}

fn set_int(tree: &mut Tree, key: &str, value: i32) {
    if let Some((_, Attr::Int(existing))) = tree.iter_mut().find(|(k, _)| k == key) {
        *existing = value;
    } else {
        tree.push((key.to_string(), Attr::Int(value)));
    }
}

fn set_string(tree: &mut Tree, key: &str, value: &str) {
    if let Some((_, Attr::Str(existing))) = tree.iter_mut().find(|(k, _)| k == key) {
        *existing = value.to_string();
    } else {
        tree.push((key.to_string(), Attr::Str(value.to_string())));
    }
}

fn set_float(tree: &mut Tree, key: &str, value: f32) {
    if let Some((_, Attr::Float(existing))) = tree.iter_mut().find(|(k, _)| k == key) {
        *existing = value;
    } else {
        tree.push((key.to_string(), Attr::Float(value)));
    }
}

fn get_int_array(tree: &Tree, key: &str) -> Option<Vec<i32>> {
    tree.iter().find_map(|(k, value)| {
        if k != key {
            return None;
        }
        match value {
            Attr::IntArray(items) => Some(items.clone()),
            _ => None,
        }
    })
}

fn set_int_array(tree: &mut Tree, key: &str, value: Vec<i32>) {
    if let Some((_, Attr::IntArray(existing))) = tree.iter_mut().find(|(k, _)| k == key) {
        *existing = value;
    } else {
        tree.push((key.to_string(), Attr::IntArray(value)));
    }
}

/// `Cuboidi.RotatedCopy(0, -angle, 0, new Vec3d(8, 8, 8))` for axis-aligned
/// 90-degree steps. Points are in 0..16 block-local voxel space.
fn rotate_voxel_xz(angle: i32, x: i32, z: i32) -> (i32, i32) {
    match angle.rem_euclid(360) {
        90 => (16 - z, x),
        180 => (16 - x, 16 - z),
        270 => (z, 16 - x),
        _ => (x, z),
    }
}

fn rotate_microblock_cuboids(tree: &mut Tree, angle: i32) {
    let Some(cuboids) = get_int_array(tree, "cuboids") else {
        return;
    };
    let mut rotated = Vec::with_capacity(cuboids.len());
    for raw in cuboids {
        let value = raw as u32;
        let x1 = (value & 0xF) as i32;
        let y1 = ((value >> 4) & 0xF) as i32;
        let z1 = ((value >> 8) & 0xF) as i32;
        let x2 = (((value >> 12) & 0xF) + 1) as i32;
        let y2 = (((value >> 16) & 0xF) + 1) as i32;
        let z2 = (((value >> 20) & 0xF) + 1) as i32;
        let material = ((value >> 24) & 0xFF) as i32;
        let (ax, az) = rotate_voxel_xz(angle, x1, z1);
        let (bx, bz) = rotate_voxel_xz(angle, x2, z2);
        let (min_x, max_x) = (ax.min(bx), ax.max(bx));
        let (min_z, max_z) = (az.min(bz), az.max(bz));
        let cuboid = (min_x as u32)
            | ((y1 as u32) << 4)
            | ((min_z as u32) << 8)
            | (((max_x - 1) as u32) << 12)
            | (((y2 - 1) as u32) << 16)
            | (((max_z - 1) as u32) << 20)
            | ((material as u32) << 24);
        rotated.push(cuboid as i32);
    }
    set_int_array(tree, "cuboids", rotated);
}

fn rotate_block_entity_tree(
    tree: &mut Tree,
    angle: i32,
    block_codes: &HashMap<i32, String>,
    block_id: impl Fn(&str) -> Option<i32>,
) {
    let code = tree
        .iter()
        .find_map(|(key, value)| match (key.as_str(), value) {
            ("blockCode", Attr::Str(code)) => Some(code.clone()),
            _ => None,
        });
    let is_microblock = code
        .as_deref()
        .map(|code| {
            let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
            path.starts_with("microblock") || path.starts_with("chiseledblock")
        })
        .unwrap_or(false);
    if is_microblock {
        rotate_microblock_cuboids(tree, angle);
        if let Some(mut materials) = get_int_array(tree, "materials") {
            for material in &mut materials {
                let Some(local_code) = block_codes.get(material) else {
                    continue;
                };
                let rotated_code = rotate_block_code(local_code, angle);
                if let Some(id) = block_id(&rotated_code).or_else(|| block_id(local_code)) {
                    *material = id;
                }
            }
            set_int_array(tree, "materials", materials);
        }
        // `BlockEntityMicroBlock.OnLoadCollectibleMappings`: per-face decor
        // ids are schematic-local too. They are not rotated by
        // `OnTransformed`; ids without a mapping stay unchanged.
        if let Some(mut decors) = get_int_array(tree, "decorIds") {
            for decor in &mut decors {
                if *decor == 0 {
                    continue;
                }
                if let Some(id) = block_codes.get(decor).and_then(|code| block_id(code)) {
                    *decor = id;
                }
            }
            set_int_array(tree, "decorIds", decors);
        }
        tree.retain(|(key, _)| key != "sideAlmostSolid");
        // `BlockEntityMicroBlock.ToTreeAttributes` stores rotationY in the
        // upper 10 bits, offset by 360 to keep it non-negative.
        let current = tree
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("rotation", Attr::Int(value)) => Some(*value),
                _ => None,
            })
            .unwrap_or(0);
        let rotation_y = ((current >> 10) & 0x3FF) - 360;
        let next = (rotation_y + angle).rem_euclid(360);
        set_int(tree, "rotation", (next + 360) << 10);
    }
    remap_support_beams(tree, angle, block_codes, &block_id);
    // Most IRotatable block entities in vanilla adjust only `meshAngle`.
    if let Some((_, Attr::Float(mesh_angle))) = tree.iter_mut().find(|(k, _)| k == "meshAngle") {
        *mesh_angle -= angle as f32 * std::f32::consts::PI / 180.0;
    }
}

/// `BEBehaviorSupportBeam.OnLoadCollectibleMappings` + `OnTransformed`:
/// beam block ids are schematic-local and must be resolved through the
/// schematic's code table (ids without a mapping stay unchanged, as in
/// vanilla), and beam endpoints rotate around the block centre with
/// `RotateYDeg(-degreeRotation)`. `FacingIndex` is left as is.
fn remap_support_beams(
    tree: &mut Tree,
    angle: i32,
    block_codes: &HashMap<i32, String>,
    block_id: &impl Fn(&str) -> Option<i32>,
) {
    let Some((_, Attr::ByteArray(bytes))) = tree.iter_mut().find(|(k, _)| k == "beams") else {
        return;
    };
    let Some(mut beams) = crate::support_beams::decode(bytes) else {
        return;
    };
    let rotate = |[x, y, z]: [f32; 3]| match angle.rem_euclid(360) {
        90 => [1.0 - z, y, x],
        180 => [1.0 - x, y, 1.0 - z],
        270 => [z, y, 1.0 - x],
        _ => [x, y, z],
    };
    for beam in &mut beams {
        if let Some(id) = block_codes
            .get(&beam.block_id)
            .and_then(|code| block_id(code))
        {
            beam.block_id = id;
        }
        beam.start = rotate(beam.start);
        beam.end = rotate(beam.end);
    }
    *bytes = crate::support_beams::encode(&beams);
}

fn remap_microblock_rock(tree: &mut Tree, remaps: &HashMap<i32, HashMap<i32, i32>>, rock: i32) {
    for key in ["materials", "decorIds"] {
        let Some(mut ids) = get_int_array(tree, key) else {
            continue;
        };
        let mut changed = false;
        for id in &mut ids {
            if let Some(target) = remaps.get(id).and_then(|by_rock| by_rock.get(&rock)) {
                *id = *target;
                changed = true;
            }
        }
        if changed {
            set_int_array(tree, key, ids);
        }
    }
}

fn mark_spawner_imported(tree: &mut Tree) {
    let is_spawner = tree.iter().any(|(key, _)| key == "spawnOnlyAfterImport")
        && tree.iter().any(|(key, _)| key == "entityCodes");
    if !is_spawner {
        return;
    }
    match tree.iter_mut().find(|(key, _)| key == "wasImported") {
        Some((_, value)) => *value = Attr::Bool(true),
        None => tree.push(("wasImported".to_string(), Attr::Bool(true))),
    }
    match tree
        .iter_mut()
        .find(|(key, _)| key == "lastSpawnTotalHours")
    {
        Some((_, value)) => *value = Attr::Double(0.0),
        None => tree.push(("lastSpawnTotalHours".to_string(), Attr::Double(0.0))),
    }
}

/// `BlockEntityMicroBlock.OnPlacementBySchematic`: remap the
/// `meta-blocklayer` material to the generated block layer at this position.
fn replace_layer_material(tree: &mut Tree, layer_meta: i32, layer: Option<i32>) {
    let Some(mut materials) = get_int_array(tree, "materials") else {
        return;
    };
    let meta_indices: Vec<usize> = materials
        .iter()
        .enumerate()
        .filter_map(|(index, material)| (*material == layer_meta).then_some(index))
        .collect();
    if meta_indices.is_empty() {
        return;
    }
    let new_index = layer.map(|layer| {
        materials
            .iter()
            .position(|material| *material == layer)
            .unwrap_or_else(|| {
                materials.push(layer);
                materials.len() - 1
            })
    });
    if let Some(mut cuboids) = get_int_array(tree, "cuboids") {
        cuboids.retain_mut(|raw| {
            let value = *raw as u32;
            let material = ((value >> 24) & 0xFF) as usize;
            if !meta_indices.contains(&material) {
                return true;
            }
            let Some(new_index) = new_index else {
                return false;
            };
            *raw = ((value & 0xFFFFFF) | ((new_index as u32) << 24)) as i32;
            true
        });
        set_int_array(tree, "cuboids", cuboids);
    }
    set_int_array(tree, "materials", materials);
}

fn float_array(tree: &Tree, key: &str) -> Option<Vec<f32>> {
    tree.iter().find_map(|(name, value)| {
        if name != key {
            return None;
        }
        match value {
            Attr::FloatArray(items) => Some(items.clone()),
            _ => None,
        }
    })
}

fn tree_child<'a>(tree: &'a Tree, key: &str) -> Option<&'a Tree> {
    tree.iter().find_map(|(name, value)| {
        if name != key {
            return None;
        }
        match value {
            Attr::Tree(child) => Some(child),
            _ => None,
        }
    })
}

fn stack_from_tree(tree: &Tree, key: &str) -> Option<vs_treeattr::ItemStackAttr> {
    tree.iter().find_map(|(name, value)| {
        if name != key {
            return None;
        }
        match value {
            Attr::ItemStack(Some(stack)) => Some(stack.clone()),
            _ => None,
        }
    })
}

/// `BlockEntityBlockRandomizer.OnPlacementBySchematic`: choose a block from
/// the configured chances, place it, and remove the randomizer entity.
fn resolve_randomizer_block<W: SchematicWorld>(
    tree: &Tree,
    block_codes: &HashMap<i32, String>,
    item_codes: &HashMap<i32, String>,
    world: &mut W,
    pos: (i32, i32, i32),
    layer_blocks: Option<&HashMap<(i32, i32, i32), i32>>,
) -> Option<i32> {
    let is_randomizer = tree.iter().any(|(key, value)| {
        key == "blockCode"
            && matches!(value, Attr::Str(code) if code.ends_with("randomizer-normal"))
    });
    if !is_randomizer {
        return None;
    }
    let chances = float_array(tree, "chances").unwrap_or_default();
    let inventory = tree_child(tree, "inventory")?;
    let slots = tree_child(inventory, "slots")?;
    let sum: f32 = chances.iter().take(10).sum();
    let mut rng = crate::noise::LcgRandom::new(world.world_seed());
    rng.init_position_seed(pos.0, pos.2);
    let mut remaining = rng.next_float() * sum.max(100.0);
    let layer_meta = world.block_id("meta-blocklayer").unwrap_or(0);
    for (slot, chance) in chances.iter().enumerate().take(10) {
        remaining -= *chance;
        if remaining > 0.0 {
            continue;
        }
        let Some(stack) = stack_from_tree(slots, &slot.to_string()) else {
            continue;
        };
        let code = if stack.class == 0 {
            block_codes.get(&stack.id).cloned()
        } else {
            item_codes.get(&stack.id).cloned()
        };
        let Some(code) = code else {
            continue;
        };
        let chosen = if code.ends_with("meta-filler") {
            0
        } else if code.ends_with("meta-blocklayer") && layer_meta != 0 {
            layer_blocks
                .and_then(|map| map.get(&pos))
                .copied()
                .unwrap_or(0)
        } else {
            world.block_id(&code).unwrap_or(0)
        };
        world.set_solid(pos.0, pos.1, pos.2, chosen);
        return Some(chosen);
    }
    world.set_solid(pos.0, pos.1, pos.2, 0);
    Some(0)
}

fn remap_tree_item_stacks<W: SchematicWorld>(
    tree: &mut Tree,
    block_codes: &HashMap<i32, String>,
    item_codes: &HashMap<i32, String>,
    world: &W,
) {
    for (_, value) in tree.iter_mut() {
        match value {
            Attr::Tree(child) => {
                remap_tree_item_stacks(child, block_codes, item_codes, world);
            }
            Attr::ItemStack(Some(stack)) => {
                let codes = if stack.class == 0 {
                    block_codes
                } else {
                    item_codes
                };
                if let Some(code) = codes.get(&stack.id) {
                    let next = if stack.class == 0 {
                        world.block_id(code)
                    } else {
                        world.item_id(code)
                    };
                    if let Some(next) = next {
                        stack.id = next;
                    }
                }
                remap_tree_item_stacks(&mut stack.attributes, block_codes, item_codes, world);
            }
            _ => {}
        }
    }
}

fn is_fertile_ground_plant(code: &str) -> bool {
    let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
    path.starts_with("tallgrass-")
        || path.starts_with("flower-")
        || path.starts_with("fern-")
        || path.starts_with("tallfern")
        || path.starts_with("herb-")
        || path.starts_with("crop-")
        || path.starts_with("mushroom-")
        || path.starts_with("fruitingbush-")
        || path.starts_with("flowerlupine-")
}

/// Vanilla `BlockSchematicPartial.GetReplaceLayerBlockId`.
#[allow(clippy::too_many_arguments)]
fn replace_layer_block_id<W: SchematicWorld>(
    schematic: &BlockSchematic,
    world: &W,
    opts: &PartialPlacement<'_>,
    block_id: i32,
    pos_x: i32,
    pos_y: i32,
    pos_z: i32,
    dy: i32,
    dx: i32,
    dz: i32,
    top_block_only: bool,
    solid_by_pos: &HashMap<u32, i32>,
) -> i32 {
    let mut depth = 0;
    if dy + 1 < schematic.size_y && !top_block_only {
        if let Some(above) = solid_by_pos.get(&pack_index(dx, dy + 1, dz)) {
            if world.side_solid(*above, FACE_DOWN)
                && world.material(*above) != 4
                && world.material(*above) != 9
                && world.material(*above) != 10
            {
                depth = 1;
            }
        }
    }
    let climate = crate::climate::bi_lerp_rgb_color(
        ((pos_x.rem_euclid(32)) as f32 / 32.0).clamp(0.0, 1.0),
        ((pos_z.rem_euclid(32)) as f32 / 32.0).clamp(0.0, 1.0),
        opts.climate[0],
        opts.climate[1],
        opts.climate[2],
        opts.climate[3],
    );
    let Some(registry) = world.registry() else {
        return block_id;
    };
    let id = opts.layers.block_layer_block(
        (climate >> 8) & 0xFF,
        (climate >> 16) & 0xFF,
        pos_y - 1,
        opts.rock_block_id,
        depth,
        0,
        (pos_x, pos_y, pos_z),
        -1,
        -1,
        world.map_size_y(),
        registry,
    );
    if id == 0 {
        opts.rock_block_id
    } else {
        id
    }
}

fn place_schematic_block<W: SchematicWorld>(
    world: &mut W,
    pos: (i32, i32, i32),
    id: i32,
    replace_mode: i32,
    meta: &SchematicMetaBlocks,
) -> usize {
    if id == meta.underground || id == meta.aboveground {
        return 0;
    }
    let fluid = world.is_fluid_layer(id);
    let filler_or_path = id == meta.filler || id == meta.pathway;
    let place_id = if filler_or_path { 0 } else { id };
    let should_place = match replace_mode {
        REPLACE_ALL => true,
        REPLACE_REPLACEABLE => {
            fluid
                || world.replaceable(world.get_most_solid(pos.0, pos.1, pos.2))
                    > world.replaceable(id)
        }
        REPLACE_ALL_NO_AIR => id != 0,
        REPLACE_ONLY_AIR => world.get_most_solid(pos.0, pos.1, pos.2) == 0,
        _ => false,
    };
    if !should_place {
        return 0;
    }
    if fluid {
        world.set_fluid(pos.0, pos.1, pos.2, place_id);
    } else {
        world.set_solid(pos.0, pos.1, pos.2, place_id);
    }
    1
}

/// Vanilla `BlockFacing.FromNormal(Vec3f)` for the six axis faces.
fn facing_from_normal(x: f32, y: f32, z: f32) -> (i32, i32, i32) {
    const NORMALS: [(i32, i32, i32); 6] = [
        (0, 0, -1),
        (1, 0, 0),
        (0, 0, 1),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
    ];
    const NORMAF: [(f32, f32, f32); 6] = [
        (0.5, 0.5, 0.0),
        (1.0, 0.5, 0.5),
        (0.5, 0.5, 1.0),
        (0.0, 0.5, 0.5),
        (0.5, 1.0, 0.5),
        (0.5, 0.0, 0.5),
    ];
    let mut smallest = std::f32::consts::PI;
    let mut result = NORMALS[0];
    for (index, normal) in NORMAF.iter().enumerate() {
        let dot = normal.0 * x + normal.1 * y + normal.2 * z;
        let angle = dot.clamp(-1.0, 1.0).acos();
        if angle < smallest {
            smallest = angle;
            result = NORMALS[index];
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipped_text(relative: &str) -> Option<String> {
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../extracted/assets")
                .join(relative),
        )
        .ok()
    }

    #[test]
    fn support_beam_ids_map_from_schematic_codes_and_rotate() {
        use crate::support_beams::{decode, encode, PlacedBeam};
        let beams = [
            PlacedBeam {
                start: [0.25, 0.5, 0.0],
                end: [0.75, 0.5, 1.0],
                block_id: 14328,
                facing: 4,
            },
            PlacedBeam {
                start: [0.0, 0.0, 0.0],
                end: [1.0, 1.0, 1.0],
                block_id: 999,
                facing: 2,
            },
        ];
        let mut tree: Tree = vec![
            ("blockCode".into(), Attr::Str("chiseledblock".into())),
            ("beams".into(), Attr::ByteArray(encode(&beams))),
        ];
        let codes = HashMap::from([(
            14328,
            "game:slantedroofing-agedthatch-north-free".to_string(),
        )]);
        let ids = |code: &str| (code == "game:slantedroofing-agedthatch-north-free").then_some(321);
        rotate_block_entity_tree(&mut tree, 90, &codes, ids);
        let Some((_, Attr::ByteArray(bytes))) = tree.iter().find(|(k, _)| k == "beams") else {
            panic!("beams kept");
        };
        let out = decode(bytes).expect("decodes");
        assert_eq!(out[0].block_id, 321);
        assert_eq!(out[0].start, [1.0, 0.5, 0.25]);
        assert_eq!(out[0].end, [0.0, 0.5, 0.75]);
        assert_eq!(out[0].facing, 4);
        // Unmapped ids stay unchanged, as in vanilla.
        assert_eq!(out[1].block_id, 999);
    }

    #[test]
    fn microblock_decor_ids_map_from_schematic_codes() {
        let mut tree: Tree = vec![
            ("blockCode".into(), Attr::Str("chiseledblock".into())),
            ("materials".into(), Attr::IntArray(vec![1])),
            ("decorIds".into(), Attr::IntArray(vec![0, 2, 0, 0, 0, 9])),
        ];
        let codes = HashMap::from([
            (1, "game:planks-oak".to_string()),
            (2, "game:caveart-a".to_string()),
        ]);
        let ids = |code: &str| match code {
            "game:planks-oak" => Some(100),
            "game:caveart-a" => Some(200),
            _ => None,
        };
        rotate_block_entity_tree(&mut tree, 0, &codes, ids);
        assert_eq!(get_int_array(&tree, "materials"), Some(vec![100]));
        // Unmapped ids stay unchanged, as in vanilla.
        assert_eq!(
            get_int_array(&tree, "decorIds"),
            Some(vec![0, 200, 0, 0, 0, 9])
        );
    }

    #[test]
    fn microblock_materials_follow_rock_remap() {
        let mut tree: Tree = vec![
            ("materials".into(), Attr::IntArray(vec![10, 11])),
            ("decorIds".into(), Attr::IntArray(vec![10, 0, 0, 0, 0, 0])),
        ];
        let remaps = HashMap::from([(10, HashMap::from([(50, 20)]))]);
        remap_microblock_rock(&mut tree, &remaps, 50);
        assert_eq!(get_int_array(&tree, "materials"), Some(vec![20, 11]));
        assert_eq!(
            get_int_array(&tree, "decorIds"),
            Some(vec![20, 0, 0, 0, 0, 0])
        );
        let mut other: Tree = vec![("materials".into(), Attr::IntArray(vec![10]))];
        remap_microblock_rock(&mut other, &remaps, 51);
        assert_eq!(get_int_array(&other, "materials"), Some(vec![10]));
    }

    #[test]
    fn placed_spawners_are_marked_imported() {
        let mut tree: Tree = vec![
            (
                "entityCodes".into(),
                Attr::StringArray(vec!["game:trader".into()]),
            ),
            ("spawnOnlyAfterImport".into(), Attr::Bool(true)),
            ("wasImported".into(), Attr::Bool(false)),
            ("lastSpawnTotalHours".into(), Attr::Double(19739.0)),
        ];
        mark_spawner_imported(&mut tree);
        assert!(tree.contains(&("wasImported".into(), Attr::Bool(true))));
        assert!(tree.contains(&("lastSpawnTotalHours".into(), Attr::Double(0.0))));
        let mut chest: Tree = vec![("inventory".into(), Attr::Int(0))];
        mark_spawner_imported(&mut chest);
        assert_eq!(chest.len(), 1);
    }

    #[test]
    fn unpacks_position_bits() {
        let packed = 5u32 | (7u32 << 10) | (11u32 << 20);
        assert_eq!(BlockSchematic::unpack_index(packed), (5, 11, 7));
    }

    struct FakeWorld {
        solid: std::collections::HashMap<(i32, i32, i32), i32>,
        fluid: std::collections::HashMap<(i32, i32, i32), i32>,
        decor: std::collections::HashMap<(i32, i32, i32, i32), i32>,
        block_entities: std::collections::HashMap<(i32, i32, i32), String>,
        entities: Vec<((i32, i32, i32), String)>,
    }

    impl SchematicWorld for FakeWorld {
        fn is_valid_pos(&self, _x: i32, _y: i32, _z: i32) -> bool {
            true
        }
        fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
            self.solid.get(&(x, y, z)).copied().unwrap_or(0)
        }
        fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
            self.fluid.get(&(x, y, z)).copied().unwrap_or(0)
        }
        fn get_most_solid(&self, x: i32, y: i32, z: i32) -> i32 {
            self.get_solid(x, y, z)
        }
        fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32) {
            if id == 0 {
                self.solid.remove(&(x, y, z));
            } else {
                self.solid.insert((x, y, z), id);
            }
        }
        fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32) {
            if id == 0 {
                self.fluid.remove(&(x, y, z));
            } else {
                self.fluid.insert((x, y, z), id);
            }
        }
        fn set_decor(&mut self, x: i32, y: i32, z: i32, face_and_subposition: i32, id: i32) {
            self.decor.insert((x, y, z, face_and_subposition), id);
        }
        fn spawn_block_entity(&mut self, x: i32, y: i32, z: i32, data: &str) {
            self.block_entities.insert((x, y, z), data.to_string());
        }
        fn add_schematic_entity(&mut self, start: (i32, i32, i32), data: &str) {
            self.entities.push((start, data.to_string()));
        }
        fn item_id(&self, raw_code: &str) -> Option<i32> {
            match raw_code.split(':').last().unwrap_or(raw_code) {
                "stick" => Some(99),
                _ => None,
            }
        }
        fn block_id(&self, raw_code: &str) -> Option<i32> {
            Some(match raw_code.split(':').last().unwrap_or(raw_code) {
                "stone" => 42,
                "cobblestone-granite" => 1,
                "test-stone" => 4,
                "meta-filler" => 2,
                "rock-granite" => 2,
                "soil-low-none" => 3,
                "meta-blocklayer" | "meta-underground" | "microblock" => 0,
                _ => 4,
            })
        }
        fn replaceable(&self, id: i32) -> i32 {
            if id == 0 {
                9999
            } else {
                0
            }
        }
        fn is_fluid_layer(&self, _id: i32) -> bool {
            false
        }
    }

    #[test]
    fn places_schematic_and_replace_modes() {
        let Some(text) =
            shipped_text("survival/worldgen/schematics/surface/standalone/monument-s1.json")
        else {
            return;
        };
        let schematic = BlockSchematic::from_json(&text).unwrap();
        let mut world = FakeWorld {
            solid: std::collections::HashMap::new(),
            fluid: std::collections::HashMap::new(),
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
        };
        let placed = schematic.place(&mut world, (100, 50, 200), REPLACE_ALL);
        assert!(placed > 0);
        assert!(!world.solid.is_empty());

        let mut only_air = FakeWorld {
            solid: std::collections::HashMap::new(),
            fluid: std::collections::HashMap::new(),
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
        };
        for dx in 0..schematic.size_x {
            for dy in 0..schematic.size_y {
                for dz in 0..schematic.size_z {
                    only_air.solid.insert((100 + dx, 50 + dy, 200 + dz), 9);
                }
            }
        }
        let placed_only_air = schematic.place(&mut only_air, (100, 50, 200), REPLACE_ONLY_AIR);
        assert_eq!(placed_only_air, 0);
        assert_eq!(only_air.get_solid(100, 50, 200), 9);
    }

    #[test]
    fn remaps_item_stacks_in_block_entity_trees() {
        let mut tree = vec![(
            "inventory".to_string(),
            Attr::Tree(vec![(
                "slots".to_string(),
                Attr::Tree(vec![(
                    "0".to_string(),
                    Attr::ItemStack(Some(vs_treeattr::ItemStackAttr {
                        class: 0,
                        id: 2,
                        size: 1,
                        attributes: vec![(
                            "child".to_string(),
                            Attr::ItemStack(Some(vs_treeattr::ItemStackAttr {
                                class: 1,
                                id: 5,
                                size: 2,
                                attributes: Vec::new(),
                            })),
                        )],
                    })),
                )]),
            )]),
        )];
        let block_codes = HashMap::from([(2, "game:stone".to_string())]);
        let item_codes = HashMap::from([(5, "game:stick".to_string())]);
        let world = FakeWorld {
            solid: std::collections::HashMap::new(),
            fluid: std::collections::HashMap::new(),
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
        };
        remap_tree_item_stacks(&mut tree, &block_codes, &item_codes, &world);
        let Attr::Tree(inventory) = &tree[0].1 else {
            panic!()
        };
        let Attr::Tree(slots) = &inventory[0].1 else {
            panic!()
        };
        let Attr::ItemStack(Some(stack)) = &slots[0].1 else {
            panic!()
        };
        assert_eq!(stack.id, 42, "block stack id must use world block ids");
        let Attr::ItemStack(Some(child)) = &stack.attributes[0].1 else {
            panic!()
        };
        assert_eq!(child.id, 99, "item stack id must use world item ids");
    }

    #[test]
    fn places_schematic_decors_and_rotates_them() {
        let text = r#"{
            "SizeX": 2,
            "SizeY": 2,
            "SizeZ": 2,
            "BlockCodes": {"1": "game:test-stone", "2": "game:decor-flower"},
            "Indices": [1048577],
            "BlockIds": [1],
            "DecorIndices": [1048577],
            "DecorIds": [2],
            "ReplaceMode": 2
        }"#;
        let schematic = BlockSchematic::from_json(&text).unwrap();
        let mut world = FakeWorld {
            solid: std::collections::HashMap::new(),
            fluid: std::collections::HashMap::new(),
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
        };
        schematic.place(&mut world, (10, 20, 30), REPLACE_ALL_NO_AIR);
        assert_eq!(world.decor.get(&(11, 21, 30, 0)), Some(&4));

        let rotated = schematic.rotated(90, |_| false, |_| None);
        let mut rotated_world = FakeWorld {
            solid: std::collections::HashMap::new(),
            fluid: std::collections::HashMap::new(),
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
        };
        rotated.place(&mut rotated_world, (10, 20, 30), REPLACE_ALL_NO_AIR);
        let face_zero: Vec<_> = rotated_world
            .decor
            .iter()
            .filter(|(_, v)| **v == 4)
            .collect();
        assert_eq!(face_zero.len(), 1);
        let ((x, y, z, face), _) = face_zero[0];
        assert_eq!((*y, *face), (20, 1));
        assert!(*x < 13 && *z < 33);
    }

    #[test]
    fn places_real_schematic_decors_at_packed_positions() {
        let Some(text) =
            shipped_text("survival/worldgen/schematics/surface/standalone/witch-hut1.json")
        else {
            return;
        };
        let schematic = BlockSchematic::from_json(&text).unwrap();
        assert_eq!(schematic.decor_indices.len(), schematic.decor_codes.len());
        assert!(schematic.decor_indices.len() > 10);
        let mut world = FakeWorld {
            solid: std::collections::HashMap::new(),
            fluid: std::collections::HashMap::new(),
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
        };
        schematic.place(&mut world, (100, 50, 200), REPLACE_ALL);
        assert_eq!(world.decor.len(), schematic.decor_indices.len());
        for (i, index) in schematic.decor_indices.iter().enumerate() {
            let x = (*index & 0x3FF) as i32;
            let z = ((*index >> 10) & 0x3FF) as i32;
            let y = ((*index >> 20) & 0x3FF) as i32;
            let face = (schematic.decor_ids[i] >> 24) as i32;
            assert_eq!(world.decor.get(&(100 + x, 50 + y, 200 + z, face)), Some(&4));
        }

        let rotated = schematic.rotated(90, |_| false, |_| None);
        let mut rotated_world = FakeWorld {
            solid: std::collections::HashMap::new(),
            fluid: std::collections::HashMap::new(),
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
        };
        rotated.place(&mut rotated_world, (100, 50, 200), REPLACE_ALL);
        assert_eq!(rotated_world.decor.len(), schematic.decor_indices.len());
    }

    #[test]
    fn places_real_schematic_block_entities() {
        let Some(text) =
            shipped_text("survival/worldgen/schematics/surface/standalone/monument-s1.json")
        else {
            return;
        };
        let schematic = BlockSchematic::from_json(&text).unwrap();
        assert_eq!(schematic.block_entities.len(), 8);
        let mut world = FakeWorld {
            solid: std::collections::HashMap::new(),
            fluid: std::collections::HashMap::new(),
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
        };
        schematic.place(&mut world, (100, 50, 200), REPLACE_ALL);
        assert_eq!(world.block_entities.len(), 8);
        for index in schematic.block_entities.keys() {
            let x = (*index & 0x3FF) as i32;
            let z = ((*index >> 10) & 0x3FF) as i32;
            let y = ((*index >> 20) & 0x3FF) as i32;
            let pos = (100 + x, 50 + y, 200 + z);
            let data = world.block_entities.get(&pos).expect("block entity data");
            let bytes = crate::dungeonmeta::decode_ascii85(data).unwrap();
            let (tree, _) = vs_treeattr::decode(&bytes).unwrap();
            for (key, expected) in [("posx", pos.0), ("posy", pos.1), ("posz", pos.2)] {
                let actual = tree.iter().find_map(|(name, value)| {
                    (name == key).then(|| match value {
                        Attr::Int(value) => *value,
                        _ => i32::MIN,
                    })
                });
                assert_eq!(actual, Some(expected), "{key} must be the world position");
            }
        }
        let rotated = schematic.rotated(90, |_| false, |_| None);
        let mut rotated_world = FakeWorld {
            solid: std::collections::HashMap::new(),
            fluid: std::collections::HashMap::new(),
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
        };
        rotated.place(&mut rotated_world, (100, 50, 200), REPLACE_ALL);
        assert_eq!(rotated_world.block_entities.len(), 8);
    }

    #[test]
    fn places_real_schematic_entities() {
        let Some(text) = shipped_text("survival/worldgen/schematics/trader/forest/hut1-fux.json")
        else {
            return;
        };
        let schematic = BlockSchematic::from_json(&text).unwrap();
        assert_eq!(schematic.entities.len(), 1);
        let mut world = FakeWorld {
            solid: std::collections::HashMap::new(),
            fluid: std::collections::HashMap::new(),
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
        };
        schematic.place(&mut world, (100, 50, 200), REPLACE_ALL);
        assert_eq!(world.entities.len(), 1);
        assert_eq!(world.entities[0].0, (100, 50, 200));
        assert_eq!(world.entities[0].1, schematic.entities[0]);
    }

    struct DummyLayers;

    impl crate::blocklayers::LayerBlockProvider for DummyLayers {
        fn block_layer_block(
            &self,
            _unscaled_rain: i32,
            _unscaled_temp: i32,
            _pos_y: i32,
            _rock_block_id: i32,
            _for_depth: i32,
            default_block: i32,
            _pos: (i32, i32, i32),
            _under_water_depth: i32,
            _biome: i32,
            _map_height: i32,
            _registry: &dyn crate::blocklayers::BlockRegistry,
        ) -> i32 {
            default_block
        }
    }

    #[test]
    fn places_surface_blocks_respecting_layers() {
        let text = r#"{
            "SizeX": 2,
            "SizeY": 2,
            "SizeZ": 2,
            "BlockCodes": {"1": "game:test-stone", "2": "game:meta-filler"},
            "Indices": [0, 1049601],
            "BlockIds": [1, 2],
            "ReplaceMode": 2
        }"#;
        let schematic = BlockSchematic::from_json(&text).unwrap();
        let mut world = FakeWorld {
            solid: std::collections::HashMap::new(),
            fluid: std::collections::HashMap::new(),
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
        };
        let meta = SchematicMetaBlocks {
            filler: 2,
            ..Default::default()
        };
        let placed = schematic.place_respecting_block_layers(
            &mut world,
            (10, 20, 30),
            None,
            &[],
            &meta,
            [0; 4],
            &DummyLayers,
            false,
            schematic.replace_mode,
            false,
        );
        assert_eq!(placed, 2);
        assert_eq!(world.get_solid(10, 20, 30), 4);
        assert_eq!(world.get_solid(11, 21, 31), 0);
    }

    #[test]
    fn rotates_log_and_roof_variants_like_vanilla_classes() {
        assert_eq!(
            rotate_block_code("game:log-placed-oak-ns", 90),
            "game:log-placed-oak-we"
        );
        assert_eq!(
            rotate_block_code("game:log-placed-oak-we", 180),
            "game:log-placed-oak-we"
        );
        assert_eq!(
            rotate_block_code("game:logsection-placed-redwood-ne-we", 90),
            "game:logsection-placed-redwood-ne-ns"
        );
        assert_eq!(
            rotate_block_code("game:slantedroofingcornerouter-copper-north-free", 90),
            "game:slantedroofingcornerouter-copper-east-free"
        );
    }

    #[test]
    fn rotates_lake_schematic_like_vanilla() {
        let Some(text) =
            shipped_text("survival/worldgen/schematics/underground/lakes/small10.json")
        else {
            return;
        };
        let schematic = BlockSchematic::from_json(&text).unwrap();
        assert_eq!(
            (schematic.size_x, schematic.size_y, schematic.size_z),
            (16, 12, 16)
        );
        assert_eq!(schematic.underground_check_positions.len(), 29);
        for angle in [90, 180, 270] {
            let rotated = schematic.rotated(angle, is_fluid_code, |_| None);
            assert_eq!(
                (rotated.size_x, rotated.size_y, rotated.size_z),
                (16, 12, 16)
            );
            assert_eq!(rotated.underground_check_positions.len(), 29);
            assert!(rotated
                .blocks
                .iter()
                .any(|block| block.code.ends_with("water-still-7")));
        }
        // The unrotated copy keeps vanilla's declared size and order.
        assert_eq!(&*schematic.blocks[0].code, "game:meta-underground");
    }

    #[test]
    fn adjusts_start_pos_for_origins() {
        let Some(text) =
            shipped_text("survival/worldgen/schematics/underground/lakes/small10.json")
        else {
            return;
        };
        let schematic = BlockSchematic::from_json(&text).unwrap();
        assert_eq!(
            schematic.adjust_start_pos((100, 50, 200), Origin::StartPos),
            (100, 50, 200)
        );
        assert_eq!(
            schematic.adjust_start_pos((100, 50, 200), Origin::BottomCenter),
            (92, 50, 192)
        );
        assert_eq!(
            schematic.adjust_start_pos((100, 50, 200), Origin::TopCenter),
            (92, 38, 192)
        );
        assert_eq!(
            schematic.adjust_start_pos((100, 50, 200), Origin::MiddleCenter),
            (92, 44, 192)
        );
    }

    #[test]
    fn parses_monument_schematic() {
        let Some(text) =
            shipped_text("survival/worldgen/schematics/surface/standalone/monument-s1.json")
        else {
            return;
        };
        let schematic = BlockSchematic::from_json(&text).unwrap();
        assert_eq!(
            (schematic.size_x, schematic.size_y, schematic.size_z),
            (6, 15, 6)
        );
        assert!(!schematic.is_empty());
        assert!(schematic
            .blocks
            .iter()
            .any(|block| block.code.contains("cobblestone-granite")));
        for block in &schematic.blocks {
            assert!(block.x >= 0 && block.x < schematic.size_x);
            assert!(block.y >= 0 && block.y < schematic.size_y);
            assert!(block.z >= 0 && block.z < schematic.size_z);
        }
    }
}
