//! Tiled-dungeon configuration and tile resolution.
//!
//! Vanilla stores everything in `worldgen/tileddungeons.json` and
//! `worldgen/dungeontiles/**`. This module resolves that data into typed
//! tiles ready for the `DungeonGenerator` pregeneration pass.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};

use crate::blocklayers::BlockRegistry;
use crate::dungeonmeta::{load_dungeon_tile_schematic, DungeonTileSchematic};

#[derive(Debug, Default, Clone)]
pub struct DungeonTile {
    pub code: String,
    pub chance: f32,
    pub min: i32,
    pub max: i32,
    pub group_max_name: Option<String>,
    pub schematics: Vec<DungeonTileSchematic>,
    pub cached_names: Vec<String>,
    pub tile_generator: Option<TileGenerator>,
}

#[derive(Debug, Clone, Default)]
pub struct TileGenerator {
    pub code: String,
    pub min_tiles: i32,
    pub max_tiles: i32,
    pub require_opened: Vec<String>,
    pub require_closed: Vec<String>,
    pub require_unblocked: Vec<String>,
    /// Shared with the parent dungeon's `tiles_by_code` lookup and the
    /// temporary sub-dungeon built during generation.
    pub tiles: Vec<Arc<DungeonTile>>,
}

#[derive(Debug, Clone, Default)]
pub struct TiledDungeon {
    pub code: String,
    pub worldgen: bool,
    pub chance: f32,
    pub min_spawn_distance: i32,
    pub surface_y_offset: i32,
    pub min_depth: i32,
    pub max_depth: i32,
    pub min_tiles: i32,
    pub max_tiles: i32,
    pub start: Option<DungeonTileSchematic>,
    pub surface: Option<DungeonTileSchematic>,
    pub surface_connector_name: String,
    pub ends: Vec<DungeonTileSchematic>,
    pub end_codes: Vec<String>,
    pub staircase: Option<Box<TiledDungeon>>,
    pub tiles: Vec<Arc<DungeonTile>>,
    pub tiles_by_code: HashMap<String, Arc<DungeonTile>>,
    pub total_chance: f32,
    pub require_opened: Vec<String>,
    pub require_closed: Vec<String>,
    pub require_unblocked: Vec<String>,
    pub group_max: HashMap<String, i32>,
    pub required_landform: Vec<(String, f32, String)>,
    pub replace_with_blocklayers: Vec<String>,
    pub rock_type_remap_group: Option<String>,
    pub remaps: Option<HashMap<i32, HashMap<i32, i32>>>,
    pub build_protected: bool,
    pub build_protection_name: String,
    pub build_protection_desc: String,
    pub allow_use_everyone: bool,
    pub allow_traverse_everyone: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TiledDungeonConfig {
    pub min_distance: i32,
    pub story_struct_min_distance: i32,
    pub dungeons: Vec<TiledDungeon>,
    pub dungeons_by_code: HashMap<String, usize>,
    pub rocktype_remap_groups: HashMap<String, HashMap<String, String>>,
}

fn field<'a>(value: &'a serde_json::Value, names: &[&str]) -> Option<&'a serde_json::Value> {
    let object = value.as_object()?;
    names.iter().find_map(|name| object.get(*name))
}

fn string_field(value: &serde_json::Value, names: &[&str]) -> Option<String> {
    field(value, names).and_then(|value| value.as_str().map(str::to_string))
}

fn int_field(value: &serde_json::Value, names: &[&str]) -> Option<i32> {
    field(value, names).and_then(|value| {
        value
            .as_i64()
            .or_else(|| value.as_f64().map(|v| v as i64))
            .map(|v| v as i32)
    })
}

fn float_field(value: &serde_json::Value, names: &[&str]) -> Option<f32> {
    field(value, names).and_then(|value| {
        value
            .as_f64()
            .or_else(|| value.as_i64().map(|v| v as f64))
            .map(|v| v as f32)
    })
}

fn bool_field(value: &serde_json::Value, names: &[&str]) -> bool {
    field(value, names)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

fn string_array(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn load_tile_pattern(
    assets_root: &Path,
    pattern: &str,
    registry: &dyn BlockRegistry,
) -> Result<Vec<(String, DungeonTileSchematic)>> {
    let is_fluid = |code: &str| {
        let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
        registry
            .id(path)
            .map(|id| registry.for_fluid_layer(id))
            .unwrap_or(false)
    };
    let mut out = Vec::new();
    for domain in ["game", "survival"] {
        let base = assets_root
            .join(domain)
            .join("worldgen")
            .join("dungeontiles");
        if !base.is_dir() {
            continue;
        }
        if let Some(prefix) = pattern.strip_suffix('*') {
            let dir = base.join(prefix);
            let mut files = Vec::new();
            collect_json_files(&dir, &mut files);
            for path in files {
                let rel = path
                    .strip_prefix(&base)?
                    .to_string_lossy()
                    .replace('\\', "/");
                let text = std::fs::read_to_string(&path)?;
                let mut tile = load_dungeon_tile_schematic(&text, is_fluid)?;
                for rotation in &mut tile.rotations {
                    rotation.from_file = Some(rel.clone());
                }
                out.push((rel, tile));
            }
        } else {
            let path = base.join(format!("{pattern}.json"));
            if let Ok(text) = std::fs::read_to_string(&path) {
                let mut tile = load_dungeon_tile_schematic(&text, is_fluid)?;
                for rotation in &mut tile.rotations {
                    rotation.from_file = Some(pattern.to_string());
                }
                out.push((pattern.to_string(), tile));
            }
        }
    }
    Ok(out)
}

fn collect_json_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_json_files(&path, out);
        } else if path.extension().and_then(|value| value.to_str()) == Some("json") {
            out.push(path);
        }
    }
}

fn resolve_tile(
    assets_root: &Path,
    json: &serde_json::Value,
    registry: &dyn BlockRegistry,
) -> Result<DungeonTile> {
    let code = string_field(json, &["code"]).unwrap_or_default();
    let mut schematics = Vec::new();
    for pattern in string_array(field(json, &["schematics"])) {
        for (_, tile) in load_tile_pattern(assets_root, &pattern, registry)? {
            schematics.push(tile);
        }
    }
    let mut cached_names = Vec::new();
    for schematic in &schematics {
        for connector in &schematic.connectors[0] {
            if !cached_names.contains(&connector.name) {
                cached_names.push(connector.name.clone());
            }
        }
    }
    let tile_generator = if let Some(generator) = field(json, &["TileGenerator", "tileGenerator"]) {
        let mut tiles = Vec::new();
        for tile in field(generator, &["tiles"])
            .and_then(|value| value.as_array())
            .into_iter()
            .flatten()
        {
            tiles.push(Arc::new(resolve_tile(assets_root, tile, registry)?));
        }
        let gen_code = string_field(generator, &["code"]).unwrap_or_default();
        Some(TileGenerator {
            code: gen_code.clone(),
            min_tiles: int_field(generator, &["minTiles"]).unwrap_or(0),
            max_tiles: int_field(generator, &["maxTiles"]).unwrap_or(0),
            require_opened: string_array(field(generator, &["requireOpened"])),
            require_closed: string_array(field(generator, &["requireClosed"])),
            require_unblocked: string_array(field(generator, &["requireUnblocked"])),
            tiles,
        })
    } else {
        None
    };
    if let Some(generator) = &tile_generator {
        // A generator tile is placed by expanding its inner tiles, so the
        // parent only needs their connector names. Copying every inner
        // schematic into the parent duplicated the dungeon tile data.
        schematics.clear();
        cached_names.clear();
        for inner in &generator.tiles {
            for schematic in &inner.schematics {
                for connector in &schematic.connectors[0] {
                    if !cached_names.contains(&connector.name) {
                        cached_names.push(connector.name.clone());
                    }
                }
            }
        }
    }
    Ok(DungeonTile {
        code,
        chance: float_field(json, &["chance"]).unwrap_or(1.0),
        min: int_field(json, &["min"]).unwrap_or(0),
        max: int_field(json, &["max"]).unwrap_or(9999),
        group_max_name: string_field(json, &["GroupMaxName", "groupMaxName"]),
        schematics,
        cached_names,
        tile_generator,
    })
}

fn resolve_dungeon(
    assets_root: &Path,
    json: &serde_json::Value,
    registry: &dyn BlockRegistry,
) -> Result<TiledDungeon> {
    let code = string_field(json, &["code"]).unwrap_or_default();
    let load_one = |pattern: &str| -> Result<Option<DungeonTileSchematic>> {
        Ok(load_tile_pattern(assets_root, pattern, registry)?
            .into_iter()
            .next()
            .map(|(_, tile)| tile))
    };
    let start = string_field(json, &["start"])
        .map(|pattern| load_one(&pattern))
        .transpose()?
        .flatten();
    let surface = string_field(json, &["surface"])
        .map(|pattern| load_one(&pattern))
        .transpose()?
        .flatten();
    let ends_patterns = string_array(field(json, &["ends"]));
    let mut ends = Vec::new();
    for pattern in &ends_patterns {
        if let Some(tile) = load_one(pattern)? {
            ends.push(tile);
        }
    }
    let staircase = if let Some(value) = field(json, &["staircase", "StairCase"]) {
        Some(Box::new(resolve_dungeon(assets_root, value, registry)?))
    } else {
        None
    };
    let mut tiles = Vec::new();
    for value in field(json, &["tiles"])
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
    {
        let mut tile = resolve_tile(assets_root, value, registry)?;
        if let Some(generator) = &mut tile.tile_generator {
            // TileGenerator tiles are also addressable by their full tile
            // code; vanilla stores them in the dungeon's `TilesByCode`.
            generator.code = format!("TileGenerator-{}", tile.code);
        }
        tiles.push(Arc::new(tile));
    }
    let mut group_max = HashMap::new();
    if let Some(groups) = field(json, &["GroupMax", "groupMax"]).and_then(|v| v.as_object()) {
        for (key, value) in groups {
            if let Some(value) = value.as_i64() {
                group_max.insert(key.clone(), value as i32);
            }
        }
    }
    let required_landform = field(json, &["RequiredLandform", "requiredLandform"])
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| {
                    Some((
                        string_field(value, &["Code", "code"])?,
                        float_field(value, &["value"]).unwrap_or(0.0),
                        string_field(value, &["Type", "type"])?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(TiledDungeon {
        code,
        worldgen: bool_field(json, &["worldgen"]),
        chance: float_field(json, &["chance"]).unwrap_or(0.0),
        min_spawn_distance: int_field(json, &["minSpawnDistance"]).unwrap_or(0),
        surface_y_offset: int_field(json, &["surfaceYOffset"]).unwrap_or(0),
        min_depth: int_field(json, &["MinDepth", "minDepth"]).unwrap_or(0),
        max_depth: int_field(json, &["MaxDepth", "maxDepth"]).unwrap_or(0),
        min_tiles: int_field(json, &["minTiles"]).unwrap_or(0),
        max_tiles: int_field(json, &["maxTiles"]).unwrap_or(0),
        start,
        surface,
        surface_connector_name: string_field(json, &["surfaceConnectorName"]).unwrap_or_default(),
        ends,
        end_codes: ends_patterns,
        staircase,
        tiles,
        tiles_by_code: HashMap::new(),
        total_chance: 0.0,
        require_opened: string_array(field(json, &["RequireOpened", "requireOpened"])),
        require_closed: string_array(field(json, &["RequireClosed", "requireClosed"])),
        require_unblocked: string_array(field(json, &["RequireUnblocked", "requireUnblocked"])),
        group_max,
        required_landform,
        replace_with_blocklayers: string_array(field(
            json,
            &["replacewithblocklayers", "replaceWithBlocklayers"],
        )),
        rock_type_remap_group: string_field(json, &["rockTypeRemapGroup"]),
        remaps: None,
        build_protected: bool_field(json, &["BuildProtected", "buildProtected"]),
        build_protection_name: string_field(json, &["BuildProtectionName", "buildProtectionName"])
            .unwrap_or_default(),
        build_protection_desc: string_field(json, &["BuildProtectionDesc", "buildProtectionDesc"])
            .unwrap_or_default(),
        allow_use_everyone: bool_field(json, &["AllowUseEveryone", "allowUseEveryone"]),
        allow_traverse_everyone: bool_field(
            json,
            &["AllowTraverseEveryone", "allowTraverseEveryone"],
        ),
    })
}

pub fn load_tiled_dungeon_config(
    assets_root: &Path,
    registry: &dyn BlockRegistry,
) -> Result<TiledDungeonConfig> {
    let path = assets_root.join("survival/worldgen/tileddungeons.json");
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let value: serde_json::Value = json5::from_str(&text)?;
    let mut group_map = HashMap::new();
    if let Some(groups) =
        field(&value, &["rocktypeRemapGroups"]).and_then(|value| value.as_object())
    {
        for (group, entries) in groups {
            if let Some(entries) = entries.as_object() {
                group_map.insert(
                    group.clone(),
                    entries
                        .iter()
                        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
                        .collect(),
                );
            }
        }
    }
    let mut config = TiledDungeonConfig {
        min_distance: int_field(&value, &["minDistance"]).unwrap_or(1500),
        story_struct_min_distance: int_field(&value, &["storyStructMinDistance"]).unwrap_or(1000),
        rocktype_remap_groups: group_map,
        ..Default::default()
    };
    for dungeon in field(&value, &["dungeons"])
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
    {
        let dungeon = resolve_dungeon(assets_root, dungeon, registry)?;
        let index = config.dungeons.len();
        config.dungeons_by_code.insert(dungeon.code.clone(), index);
        config.dungeons.push(dungeon);
    }
    let rock_types: Vec<(String, i32)> = registry
        .blocks_matching("rock-*")
        .into_iter()
        .filter_map(|id| {
            let code = registry.code(id)?;
            let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
            Some((path.strip_prefix("rock-")?.to_string(), id))
        })
        .collect();
    let remap_base = crate::structures::WorldGenStructuresConfigJson {
        chance_multiplier: 1.0,
        structures: Vec::new(),
        schematic_y_offsets: HashMap::new(),
        rocktype_remap_groups: config.rocktype_remap_groups.clone(),
    };
    for dungeon in &mut config.dungeons {
        dungeon.remaps = crate::structuregen::resolve_remap_patterns(
            dungeon.rock_type_remap_group.as_deref(),
            &HashMap::new(),
            &remap_base,
            registry,
            &rock_types,
        );
        dungeon.total_chance = dungeon.tiles.iter().map(|tile| tile.chance).sum();
        for tile in &dungeon.tiles {
            dungeon
                .tiles_by_code
                .insert(tile.code.clone(), Arc::clone(tile));
            if let Some(generator) = &tile.tile_generator {
                for gen_tile in &generator.tiles {
                    dungeon
                        .tiles_by_code
                        .insert(gen_tile.code.clone(), Arc::clone(gen_tile));
                }
            }
        }
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_refinerynew_dungeon_config() {
        let root = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../extracted/assets"
        ));
        if !root.exists() {
            return;
        }
        struct Reg;
        impl BlockRegistry for Reg {
            fn id(&self, _code: &str) -> Option<i32> {
                Some(1)
            }
            fn code(&self, _id: i32) -> Option<&str> {
                Some("game:rock-granite")
            }
            fn material(&self, _id: i32) -> i32 {
                6
            }
            fn fertility(&self, _id: i32) -> i32 {
                0
            }
        }
        let config = load_tiled_dungeon_config(root, &Reg).unwrap();
        assert!(config.dungeons.len() >= 1);
        let refinery = config
            .dungeons
            .iter()
            .find(|dungeon| dungeon.code == "refinerynew")
            .unwrap();
        assert!(refinery.start.is_some());
        assert!(refinery.surface.is_some());
        assert!(!refinery.tiles.is_empty());
        assert!(refinery.total_chance > 0.0);
        if crate::env_flag!("DUNGEON_DEBUG") {
            eprintln!(
                "OUR tiles={} codes={:?}",
                refinery.tiles.len(),
                refinery
                    .tiles
                    .iter()
                    .map(|t| t.code.as_str())
                    .collect::<Vec<_>>()
            );
            if let Some(entrance) = refinery.tiles.iter().find(|t| t.code == "entrance") {
                eprintln!(
                    "OUR entrance names={:?} schematics={}",
                    entrance.cached_names,
                    entrance.schematics.len()
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Dungeon pregeneration (core; nested tile generators are flattened)

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TilePlaceTask {
    pub tile_code: String,
    pub schematic_index: usize,
    pub rotation: i32,
    pub pos: (i32, i32, i32),
    pub file_name: String,
    pub size: (i32, i32, i32),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DungeonPlaceTask {
    pub code: String,
    pub tiles: Vec<TilePlaceTask>,
    pub generated_structures: Vec<crate::structuregen::GeneratedStructure>,
    pub open_set: Vec<crate::dungeonmeta::DungeonConnector>,
    pub stairs_connector: Option<crate::dungeonmeta::DungeonConnector>,
    pub boundaries: (i32, i32, i32, i32, i32, i32),
    pub rock_block_code: Option<String>,
    pub surface_tasks: Option<Vec<TilePlaceTask>>,
}

use crate::dungeonmeta::DungeonConnector;

fn opposite_facing(face: usize) -> usize {
    match face {
        0 => 2,
        1 => 3,
        2 => 0,
        3 => 1,
        _ => face,
    }
}

fn facing_normal(face: usize) -> (i32, i32, i32) {
    [
        (0, 0, -1),
        (1, 0, 0),
        (0, 0, 1),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
    ][face.min(5)]
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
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

impl DungeonConnector {
    pub fn connects_to(&self, other: &DungeonConnector) -> bool {
        if other.facing != opposite_facing(self.facing) {
            return false;
        }
        let matches = |targets: &[String], name: &str| {
            targets.iter().any(|target| wildcard_match(target, name))
        };
        if !self.name.is_empty() && matches(&other.targets, &self.name) {
            return true;
        }
        if !other.name.is_empty() && matches(&self.targets, &other.name) {
            return true;
        }
        false
    }

    fn connects_to_at(&self, other: &DungeonConnector, offset: (i32, i32, i32)) -> bool {
        if !self.connects_to(other) {
            return false;
        }
        let normal = facing_normal(self.facing);
        (
            self.position.0 + offset.0 + normal.0,
            self.position.1 + offset.1 + normal.1,
            self.position.2 + offset.2 + normal.2,
        ) == other.position
    }

    fn offset(mut self, offset: (i32, i32, i32)) -> Self {
        self.position.0 += offset.0;
        self.position.1 += offset.1;
        self.position.2 += offset.2;
        self
    }
}

fn shuffle_indices(indices: &mut [usize], rnd: &mut crate::noise::LcgRandom) {
    let mut n = indices.len();
    while n > 1 {
        let k = rnd.next_int(n as i32) as usize;
        n -= 1;
        indices.swap(n, k);
    }
}

struct Workspace<'a> {
    dungeon: &'a TiledDungeon,
    min_tiles: i32,
    max_tiles: i32,
    placed: i32,
    open: Vec<DungeonConnector>,
    tasks: Vec<TilePlaceTask>,
    existing: &'a [crate::structuregen::GeneratedStructure],
    generated: Vec<crate::structuregen::GeneratedStructure>,
    quantities: HashMap<String, i32>,
    group_counts: HashMap<String, i32>,
}

struct Match {
    tile: usize,
    schematic: usize,
    rotation: usize,
    start: (i32, i32, i32),
    bounds: (i32, i32, i32, i32, i32, i32),
}

fn intersects(
    structures: &[crate::structuregen::GeneratedStructure],
    bounds: &(i32, i32, i32, i32, i32, i32),
) -> bool {
    structures.iter().any(|structure| {
        !(bounds.3 <= structure.x1
            || bounds.0 >= structure.x2
            || bounds.4 <= structure.y1
            || bounds.1 >= structure.y2
            || bounds.5 <= structure.z1
            || bounds.2 >= structure.z2)
    })
}

impl TiledDungeon {
    pub fn pregenerate(
        &self,
        rnd: &mut crate::noise::LcgRandom,
        existing: &[crate::structuregen::GeneratedStructure],
        start_pos: (i32, i32, i32),
        min_tiles: i32,
        max_tiles: i32,
        map_size: (i32, i32, i32),
    ) -> Option<DungeonPlaceTask> {
        let start = self.start.as_ref()?;
        let rot = rnd.next_int(4) as usize;
        let schematic = start.rotations.get(rot)?;
        let mut workspace = Workspace {
            dungeon: self,
            min_tiles,
            max_tiles,
            placed: 0,
            open: start.connectors[rot]
                .iter()
                .map(|connector| connector.clone().offset(start_pos))
                .collect(),
            tasks: vec![TilePlaceTask {
                tile_code: self.code.clone(),
                schematic_index: 0,
                rotation: rot as i32,
                pos: start_pos,
                file_name: start.rotations[rot].from_file.clone().unwrap_or_default(),
                size: (schematic.size_x, schematic.size_y, schematic.size_z),
            }],
            existing,
            generated: vec![crate::structuregen::GeneratedStructure {
                code: format!("dungeon-{}", self.code),
                group: None,
                x1: start_pos.0,
                y1: start_pos.1,
                z1: start_pos.2,
                x2: start_pos.0 + schematic.size_x,
                y2: start_pos.1 + schematic.size_y,
                z2: start_pos.2 + schematic.size_z,
                suppress_trees: false,
                suppress_rivulet: true,
            }],
            quantities: HashMap::new(),
            group_counts: self
                .group_max
                .keys()
                .map(|code| (code.clone(), 0))
                .collect(),
        };
        if !self.generate_tiles(rnd, &mut workspace, map_size) {
            return None;
        }
        self.add_end_caps(rnd, &mut workspace, map_size);
        let stairs = workspace
            .open
            .iter()
            .find(|connector| connector.name == self.surface_connector_name)
            .cloned();
        let mut boundaries = (i32::MAX, i32::MAX, i32::MAX, i32::MIN, i32::MIN, i32::MIN);
        for task in &workspace.tasks {
            boundaries.0 = boundaries.0.min(task.pos.0);
            boundaries.1 = boundaries.1.min(task.pos.1);
            boundaries.2 = boundaries.2.min(task.pos.2);
            boundaries.3 = boundaries.3.max(task.pos.0 + task.size.0);
            boundaries.4 = boundaries.4.max(task.pos.1 + task.size.1);
            boundaries.5 = boundaries.5.max(task.pos.2 + task.size.2);
        }
        Some(DungeonPlaceTask {
            code: self.code.clone(),
            tiles: workspace.tasks,
            generated_structures: workspace.generated,
            open_set: workspace.open,
            stairs_connector: stairs,
            boundaries,
            rock_block_code: None,
            surface_tasks: None,
        })
    }

    fn generate_tiles(
        &self,
        rnd: &mut crate::noise::LcgRandom,
        workspace: &mut Workspace<'_>,
        map_size: (i32, i32, i32),
    ) -> bool {
        let mut tries = (workspace.min_tiles * 10).max(1);
        while tries > 0 && !workspace.open.is_empty() && workspace.placed < workspace.max_tiles {
            tries -= 1;
            let mut open = workspace.open.remove(0);
            if open.name == self.surface_connector_name {
                if workspace.open.is_empty() {
                    break;
                }
                open = workspace.open.remove(0);
            }
            if open.targets.is_empty() {
                workspace.open.push(open);
                continue;
            }
            let mut picked = None;
            let mut handled = false;
            for _ in 0..self.tiles.len() {
                let Some(tile_index) = self.pick_tile(rnd, workspace, &open) else {
                    break;
                };
                let tile = &self.tiles[tile_index];
                if let Some(generator) = &tile.tile_generator {
                    let temp = TiledDungeon {
                        code: generator.code.clone(),
                        tiles: generator.tiles.clone(),
                        total_chance: generator.tiles.iter().map(|tile| tile.chance).sum(),
                        require_opened: generator.require_opened.clone(),
                        require_closed: generator.require_closed.clone(),
                        ..Default::default()
                    };
                    let mut child = Workspace {
                        dungeon: &temp,
                        min_tiles: generator.min_tiles,
                        max_tiles: generator.max_tiles,
                        placed: 0,
                        open: vec![open.clone()],
                        tasks: Vec::new(),
                        existing: workspace.existing,
                        generated: workspace.generated.clone(),
                        quantities: HashMap::new(),
                        group_counts: HashMap::new(),
                    };
                    let generated = temp.generate_tiles(rnd, &mut child, map_size);
                    let require_closed = generator.require_closed.clone();
                    let unclosed = child.open.iter().any(|connector| {
                        require_closed.iter().any(|name| {
                            (!connector.name.is_empty() && connector.name == *name)
                                || connector.targets.iter().any(|target| target == name)
                        })
                    });
                    if generated && !unclosed {
                        workspace.tasks.extend(child.tasks);
                        workspace.generated = child.generated;
                        workspace.open.retain(|connector| {
                            !(connector.position == open.position
                                && connector.facing == open.facing
                                && connector.name == open.name)
                        });
                        for connector in child.open {
                            if self.require_opened.iter().any(|name| {
                                (!connector.name.is_empty() && connector.name == *name)
                                    || connector.targets.iter().any(|target| target == name)
                            }) {
                                workspace.open.push(connector);
                            }
                        }
                        *workspace.quantities.entry(tile.code.clone()).or_insert(0) += 1;
                        workspace.placed += 1;
                        handled = true;
                        break;
                    }
                    continue;
                }
                let mut order: Vec<usize> = (0..tile.schematics.len()).collect();
                shuffle_indices(&mut order, rnd);
                let mut found = None;
                for schematic_index in order {
                    let schematic = &tile.schematics[schematic_index];
                    let start_rot = if open.facing < 4 {
                        rnd.next_int(4) as usize
                    } else {
                        (open.rotation.max(0) as usize) % 4
                    };
                    for step in 0..4 {
                        let rotation = (start_rot + step) % 4;
                        for connector in &schematic.connectors[rotation] {
                            if connector.connects_to(&open) {
                                found = Some((schematic_index, rotation, connector.position));
                                break;
                            }
                        }
                        if found.is_some() {
                            break;
                        }
                    }
                    if found.is_some() {
                        break;
                    }
                }
                let Some((schematic_index, rotation, offset)) = found else {
                    continue;
                };
                let schematic = &tile.schematics[schematic_index].rotations[rotation];
                let normal = facing_normal(open.facing);
                let start = (
                    open.position.0 + normal.0 - offset.0,
                    open.position.1 + normal.1 - offset.1,
                    open.position.2 + normal.2 - offset.2,
                );
                let bounds = (
                    start.0,
                    start.1,
                    start.2,
                    start.0 + schematic.size_x,
                    start.1 + schematic.size_y,
                    start.2 + schematic.size_z,
                );
                if intersects(&workspace.generated, &bounds)
                    || intersects(workspace.existing, &bounds)
                {
                    continue;
                }
                if start.0 < 0
                    || start.1 < 0
                    || start.2 < 0
                    || start.0 >= map_size.0
                    || start.1 >= map_size.1
                    || start.2 >= map_size.2
                {
                    continue;
                }
                picked = Some(Match {
                    tile: tile_index,
                    schematic: schematic_index,
                    rotation,
                    start,
                    bounds,
                });
                break;
            }
            if handled {
                continue;
            }
            let Some(matched) = picked else {
                workspace.open.push(open);
                continue;
            };
            let tile = &self.tiles[matched.tile];
            let schematic = &tile.schematics[matched.schematic].rotations[matched.rotation];
            workspace
                .generated
                .push(crate::structuregen::GeneratedStructure {
                    code: format!("dungeon-{}", tile.code),
                    group: None,
                    x1: matched.bounds.0,
                    y1: matched.bounds.1,
                    z1: matched.bounds.2,
                    x2: matched.bounds.3,
                    y2: matched.bounds.4,
                    z2: matched.bounds.5,
                    suppress_trees: false,
                    suppress_rivulet: true,
                });
            workspace.tasks.push(TilePlaceTask {
                tile_code: tile.code.clone(),
                schematic_index: matched.schematic,
                rotation: matched.rotation as i32,
                pos: matched.start,
                file_name: schematic.from_file.clone().unwrap_or_default(),
                size: (schematic.size_x, schematic.size_y, schematic.size_z),
            });
            let mut added = Vec::new();
            for connector in &tile.schematics[matched.schematic].connectors[matched.rotation] {
                if connector.connects_to(&open) {
                    continue;
                }
                let mut closed = false;
                for index in 0..workspace.open.len() {
                    if connector.connects_to_at(&workspace.open[index], matched.start) {
                        workspace.open.remove(index);
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    added.push(connector.clone().offset(matched.start));
                }
            }
            workspace.open.extend(added);
            *workspace.quantities.entry(tile.code.clone()).or_insert(0) += 1;
            if let Some(group) = &tile.group_max_name {
                *workspace.group_counts.entry(group.clone()).or_insert(0) += 1;
            }
            workspace.placed += 1;
        }
        workspace.placed >= workspace.min_tiles
    }

    fn pick_tile(
        &self,
        rnd: &mut crate::noise::LcgRandom,
        workspace: &mut Workspace<'_>,
        open: &DungeonConnector,
    ) -> Option<usize> {
        if open.targets.is_empty() {
            return None;
        }
        let mut indices: Vec<usize> = (0..self.tiles.len()).collect();
        shuffle_indices(&mut indices, rnd);
        let mut value = rnd.next_float() * self.total_chance;
        let mut best = None;
        for index in indices {
            let tile = &self.tiles[index];
            let quantity = workspace.quantities.get(&tile.code).copied().unwrap_or(0);
            if quantity >= tile.max {
                continue;
            }
            if let Some(group) = &tile.group_max_name {
                if let Some(max) = self.group_max.get(group) {
                    let current = workspace.group_counts.get(group).copied().unwrap_or(0);
                    if current + 1 > *max {
                        continue;
                    }
                }
            }
            let connects = tile.cached_names.iter().any(|name| {
                wildcard_match(name, &open.name)
                    || open
                        .targets
                        .iter()
                        .any(|target| wildcard_match(target, name))
            });
            if !connects {
                continue;
            }
            best = Some(index);
            value -= tile.chance;
            if value <= 0.0 {
                return Some(index);
            }
        }
        best
    }
}

// ---------------------------------------------------------------------------
// Region-map dungeon selection (`GenDungeons.onMapRegionGen`)

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DungeonLocation {
    pub position: (i32, i32, i32),
    pub code: String,
    pub boundaries: (i32, i32, i32, i32, i32, i32),
}

impl TiledDungeonConfig {
    /// Run the deterministic part of `GenDungeons.onMapRegionGen`.
    #[allow(clippy::too_many_arguments)]
    pub fn generate_region(
        &self,
        seed: i64,
        region_x: i32,
        region_z: i32,
        sea_level: i32,
        spawn: (i32, i32, i32),
        story_locations: &[crate::story::StoryLocation],
        maps: &crate::generator::RegionMaps,
        existing: &[DungeonLocation],
        map_size: (i32, i32, i32),
    ) -> Option<(DungeonPlaceTask, DungeonLocation)> {
        use crate::blocklayers::Map2D;
        use crate::noise::LcgRandom;
        use crate::weighted_map::LerpedWeightedIndex2DMap;

        let region_size = 512i32;
        let mut rnd = LcgRandom::new(seed ^ 0x217f_464f);
        rnd.init_position_seed(region_x * region_size, region_z * region_size);
        let worldgen: Vec<usize> = self
            .dungeons
            .iter()
            .enumerate()
            .filter(|(_, dungeon)| dungeon.worldgen)
            .map(|(index, _)| index)
            .collect();
        if worldgen.is_empty() {
            return None;
        }
        let story_dist_sq = self.story_struct_min_distance * self.story_struct_min_distance;
        let min_dist_sq = self.min_distance * self.min_distance;
        let ocean = Map2D::new(&maps.ocean, 26, 5, 16);
        let landforms = crate::terrain::landforms_for(256);
        let land_lerp = LerpedWeightedIndex2DMap::new(&maps.landform, 40, 3, 4, 4);
        for _ in 0..12 {
            let posx = region_x * region_size + rnd.next_int(region_size);
            let posz = region_z * region_size + rnd.next_int(region_size);
            let blocked = existing.iter().any(|location| {
                let dx = location.position.0 - posx;
                let dy = location.position.1 - sea_level;
                let dz = location.position.2 - posz;
                dx * dx + dy * dy + dz * dz < min_dist_sq
            });
            if blocked
                || story_locations.iter().any(|location| {
                    let dx = location.center.0 - posx;
                    let dz = location.center.2 - posz;
                    dx * dx + dz * dz < story_dist_sq
                })
            {
                continue;
            }
            let mut order = worldgen.clone();
            shuffle_indices(&mut order, &mut rnd);
            let total: f32 = order.iter().map(|index| self.dungeons[*index].chance).sum();
            let mut value = rnd.next_float() * total;
            let mut selected = order[0];
            for index in order {
                selected = index;
                value -= self.dungeons[index].chance;
                if value <= 0.0 {
                    break;
                }
            }
            let dungeon = &self.dungeons[selected];
            let spawn_dx = spawn.0 - posx;
            let spawn_dz = spawn.2 - posz;
            if spawn_dx * spawn_dx + spawn_dz * spawn_dz
                < dungeon.min_spawn_distance * dungeon.min_spawn_distance
            {
                continue;
            }
            let rl_x = posx.rem_euclid(region_size) / 32;
            let rl_z = posz.rem_euclid(region_size) / 32;
            let ocean_value = ocean.get_unpadded_int(rl_x, rl_z);
            if ocean_value > 0 {
                continue;
            }
            if !dungeon.required_landform.is_empty() {
                let size = dungeon
                    .surface
                    .as_ref()
                    .map(|surface| (surface.rotations[0].size_x, surface.rotations[0].size_z))
                    .unwrap_or((16, 16));
                let mut valid = true;
                for x in -1..2 {
                    for z in 0..2 {
                        let tmp_x = posx + x * (size.0 / 2);
                        let tmp_z = posz + z * (size.1 / 2);
                        let px = ((tmp_x as f32 / region_size as f32)
                            - (tmp_x / region_size) as f32)
                            * 32.0;
                        let pz = ((tmp_z as f32 / region_size as f32)
                            - (tmp_z / region_size) as f32)
                            * 32.0;
                        let mut weights = vec![0.0f32; landforms.variant_count()];
                        land_lerp.weights_at(px, pz, &mut weights);
                        for (code, value, kind) in &dungeon.required_landform {
                            let index = landforms.index_of_code(code);
                            let weight = index
                                .and_then(|index| weights.get(index as usize).copied())
                                .unwrap_or(0.0);
                            if kind == "greater" && !(weight > *value) {
                                valid = false;
                            } else if kind == "less" && weight > *value {
                                valid = false;
                            }
                        }
                    }
                }
                if !valid {
                    continue;
                }
            }
            let depth_range = (dungeon.max_depth - dungeon.min_depth).max(1);
            let posy = sea_level - dungeon.max_depth + rnd.next_int(depth_range);
            let start_pos = (posx, posy, posz);
            for _ in 0..5 {
                if let Some(task) = dungeon.pregenerate(
                    &mut rnd,
                    &[],
                    start_pos,
                    dungeon.min_tiles,
                    dungeon.max_tiles,
                    map_size,
                ) {
                    let location = DungeonLocation {
                        position: start_pos,
                        code: task.code.clone(),
                        boundaries: task.boundaries,
                    };
                    return Some((task, location));
                }
            }
        }
        None
    }
}

impl TiledDungeon {
    /// Paste the parts of a pregenerated dungeon that intersect one chunk.
    #[allow(clippy::too_many_arguments)]
    pub fn place_chunk(
        &self,
        world: &mut crate::generator::ColumnWorld<'_>,
        task: &mut DungeonPlaceTask,
        chunk_x: i32,
        chunk_z: i32,
        meta: &crate::schematic::SchematicMetaBlocks,
        layers: &dyn crate::blocklayers::LayerBlockProvider,
        rock_block_id: i32,
        registry: &dyn BlockRegistry,
    ) -> usize {
        self.ensure_surface_tasks(world, task);
        let climate = world.climate_corners(chunk_x, chunk_z);
        let replace_with_blocklayers: Vec<i32> = self
            .replace_with_blocklayers
            .iter()
            .filter_map(|code| {
                let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
                registry.id(path)
            })
            .collect();
        let mut placed = 0;
        let surface_tiles = task.surface_tasks.clone().unwrap_or_default();
        for tile in task.tiles.iter().chain(surface_tiles.iter()) {
            let schematic = if tile.tile_code == self.code {
                self.start
                    .as_ref()
                    .and_then(|start| start.rotations.get(tile.rotation as usize))
            } else if let Some(end) = self.ends.get(tile.schematic_index) {
                end.rotations.get(tile.rotation as usize)
            } else {
                let Some(tile_def) = self
                    .tiles
                    .iter()
                    .find(|candidate| candidate.code == tile.tile_code)
                    .or_else(|| self.tiles_by_code.get(&tile.tile_code))
                else {
                    continue;
                };
                tile_def
                    .schematics
                    .get(tile.schematic_index)
                    .and_then(|schematic| schematic.rotations.get(tile.rotation as usize))
            };
            let Some(schematic) = schematic else {
                continue;
            };
            let options = crate::schematic::PartialPlacement {
                chunk_x,
                chunk_z,
                start: tile.pos,
                surface_ruin: false,
                surface: false,
                replace_meta: true,
                remaps: self.remaps.as_ref(),
                replace_with_blocklayers: &replace_with_blocklayers,
                rock_block_id,
                disable_surface_blending: false,
                climate,
                layers,
            };
            placed += schematic.place_partial(world, meta, &options);
        }
        placed
    }
}

impl TiledDungeon {
    /// Vanilla `DungeonGenerator.AddEndCaps`.
    fn add_end_caps(
        &self,
        rnd: &mut crate::noise::LcgRandom,
        workspace: &mut Workspace<'_>,
        map_size: (i32, i32, i32),
    ) {
        if self.ends.is_empty() {
            return;
        }
        let open = workspace.open.clone();
        for open_side in open {
            let start_index = rnd.next_int(self.ends.len() as i32) as usize;
            for step in 0..self.ends.len() {
                let end_index = (start_index + step) % self.ends.len();
                let end = &self.ends[end_index];
                let start_rot = if open_side.facing < 4 {
                    rnd.next_int(4) as usize
                } else {
                    (open_side.rotation.max(0) as usize) % 4
                };
                let mut found = None;
                for step_rot in 0..4 {
                    let rotation = (start_rot + step_rot) % 4;
                    for connector in &end.connectors[rotation] {
                        if connector.connects_to(&open_side) {
                            found = Some((rotation, connector.position));
                            break;
                        }
                    }
                    if found.is_some() {
                        break;
                    }
                }
                let Some((rotation, offset)) = found else {
                    continue;
                };
                let schematic = &end.rotations[rotation];
                let normal = facing_normal(open_side.facing);
                let start = (
                    open_side.position.0 + normal.0 - offset.0,
                    open_side.position.1 + normal.1 - offset.1,
                    open_side.position.2 + normal.2 - offset.2,
                );
                let bounds = (
                    start.0,
                    start.1,
                    start.2,
                    start.0 + schematic.size_x,
                    start.1 + schematic.size_y,
                    start.2 + schematic.size_z,
                );
                if start.0 < 0
                    || start.1 < 0
                    || start.2 < 0
                    || start.0 >= map_size.0
                    || start.1 >= map_size.1
                    || start.2 >= map_size.2
                {
                    continue;
                }
                workspace
                    .generated
                    .push(crate::structuregen::GeneratedStructure {
                        code: format!(
                            "dungeon-{}",
                            self.end_codes.get(end_index).cloned().unwrap_or_default()
                        ),
                        group: None,
                        x1: bounds.0,
                        y1: bounds.1,
                        z1: bounds.2,
                        x2: bounds.3,
                        y2: bounds.4,
                        z2: bounds.5,
                        suppress_trees: false,
                        suppress_rivulet: true,
                    });
                workspace.tasks.push(TilePlaceTask {
                    tile_code: self.end_codes.get(end_index).cloned().unwrap_or_default(),
                    schematic_index: end_index,
                    rotation: rotation as i32,
                    pos: start,
                    file_name: schematic.from_file.clone().unwrap_or_default(),
                    size: (schematic.size_x, schematic.size_y, schematic.size_z),
                });
                workspace.open.retain(|connector| {
                    !(connector.position == open_side.position
                        && connector.facing == open_side.facing
                        && connector.name == open_side.name)
                });
                break;
            }
        }
    }

    /// Generated structures intersecting one chunk, for region registration.
    pub fn chunk_generated_structures(
        task: &DungeonPlaceTask,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Vec<crate::structuregen::GeneratedStructure> {
        task.generated_structures
            .iter()
            .filter(|structure| {
                structure.x2 > chunk_x * 32
                    && structure.x1 < chunk_x * 32 + 32
                    && structure.z2 > chunk_z * 32
                    && structure.z1 < chunk_z * 32 + 32
            })
            .cloned()
            .collect()
    }
}

impl TiledDungeon {
    /// Vanilla `GenDungeons.onChunkColumnGen` staircase/surface task building.
    fn ensure_surface_tasks(
        &self,
        world: &crate::generator::ColumnWorld<'_>,
        task: &mut DungeonPlaceTask,
    ) {
        if task.surface_tasks.is_some() {
            return;
        }
        let Some(connector) = task.stairs_connector.clone() else {
            return;
        };
        let Some(staircase) = &self.staircase else {
            return;
        };
        let Some(surface) = &self.surface else {
            return;
        };
        let surface_height = world.terrain_height(connector.position.0, connector.position.2)
            + self.surface_y_offset;
        let mut rnd = crate::noise::LcgRandom::new(world.world_seed ^ 0x217f_464f);
        rnd.init_position_seed(connector.position.0, connector.position.2);
        let mut tasks = Vec::new();
        let mut current_height = connector.position.1;
        let mut current = connector.clone();
        let mut tries = 40;
        while tries > 0 && current_height < surface_height {
            tries -= 1;
            let mut order: Vec<usize> = (0..staircase.tiles.len()).collect();
            shuffle_indices(&mut order, &mut rnd);
            let total: f32 = staircase.tiles.iter().map(|tile| tile.chance).sum();
            let mut value = rnd.next_float() * total;
            let mut selected = None;
            for index in order {
                value -= staircase.tiles[index].chance;
                if value <= 0.0 {
                    selected = Some(index);
                    break;
                }
            }
            let Some(tile_index) = selected else {
                break;
            };
            let tile = &staircase.tiles[tile_index];
            let mut schematics: Vec<usize> = (0..tile.schematics.len()).collect();
            shuffle_indices(&mut schematics, &mut rnd);
            let mut found = None;
            for schematic_index in schematics {
                let tile_schematic = &tile.schematics[schematic_index];
                let start_rot = if current.facing < 4 {
                    rnd.next_int(4) as usize
                } else {
                    (current.rotation.max(0) as usize) % 4
                };
                for step in 0..4 {
                    let rotation = (start_rot + step) % 4;
                    for candidate in &tile_schematic.connectors[rotation] {
                        if candidate.connects_to(&current) {
                            found = Some((schematic_index, rotation, candidate.position));
                            break;
                        }
                    }
                    if found.is_some() {
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            let Some((schematic_index, _rotation, offset)) = found else {
                continue;
            };
            let schematic =
                &tile.schematics[schematic_index].rotations[connector.rotation.max(0) as usize % 4];
            if current_height + schematic.size_y >= surface_height {
                break;
            }
            current_height += schematic.size_y;
            let normal = facing_normal(current.facing);
            let start = (
                current.position.0 + normal.0 - offset.0,
                current.position.1 + normal.1 - offset.1,
                current.position.2 + normal.2 - offset.2,
            );
            tasks.push(TilePlaceTask {
                tile_code: tile.code.clone(),
                schematic_index,
                rotation: connector.rotation.max(0) % 4,
                pos: start,
                file_name: schematic.from_file.clone().unwrap_or_default(),
                size: (schematic.size_x, schematic.size_y, schematic.size_z),
            });
            let tile_schematic = &tile.schematics[schematic_index];
            if let Some(next) = tile_schematic.connectors[connector.rotation.max(0) as usize % 4]
                .iter()
                .find(|candidate| !candidate.connects_to(&current))
            {
                current = next.clone().offset(start);
            } else {
                break;
            }
        }
        if current.facing < 6 {
            if let Some(surface_connector) = surface.connectors
                [connector.rotation.max(0) as usize % 4]
                .iter()
                .find(|candidate| candidate.connects_to(&current))
            {
                let normal = facing_normal(current.facing);
                let start = (
                    current.position.0 + normal.0 - surface_connector.position.0,
                    current.position.1 + normal.1 - surface_connector.position.1,
                    current.position.2 + normal.2 - surface_connector.position.2,
                );
                let schematic = &surface.rotations[connector.rotation.max(0) as usize % 4];
                tasks.push(TilePlaceTask {
                    tile_code: "surface".to_string(),
                    schematic_index: 0,
                    rotation: connector.rotation.max(0) % 4,
                    pos: start,
                    file_name: schematic.from_file.clone().unwrap_or_default(),
                    size: (schematic.size_x, schematic.size_y, schematic.size_z),
                });
            }
        }
        task.surface_tasks = Some(tasks);
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DungeonClaim {
    pub areas: Vec<(i32, i32, i32, i32, i32, i32)>,
    pub description: String,
    pub protection_level: i32,
    pub owner: String,
    pub allow_use_everyone: bool,
    pub allow_traverse_everyone: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DungeonRegionState {
    pub tasks: Vec<DungeonPlaceTask>,
    pub locations: Vec<DungeonLocation>,
}

impl TiledDungeon {
    /// Claims vanilla would add while pasting this chunk.
    pub fn chunk_claims(
        &self,
        task: &DungeonPlaceTask,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Vec<DungeonClaim> {
        if !self.build_protected {
            return Vec::new();
        }
        let mut claims = Vec::new();
        for tile in &task.tiles {
            if tile.pos.0.div_euclid(32) != chunk_x || tile.pos.2.div_euclid(32) != chunk_z {
                continue;
            }
            claims.push(DungeonClaim {
                areas: vec![(
                    tile.pos.0,
                    tile.pos.1,
                    tile.pos.2,
                    tile.pos.0 + tile.size.0,
                    tile.pos.1 + tile.size.1,
                    tile.pos.2 + tile.size.2,
                )],
                description: self.build_protection_desc.clone(),
                protection_level: 10,
                owner: self.build_protection_name.clone(),
                allow_use_everyone: self.allow_use_everyone,
                allow_traverse_everyone: self.allow_traverse_everyone,
            });
        }
        claims
    }
}

impl DungeonRegionState {
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        Ok(serde_json::from_str(text)?)
    }
}
