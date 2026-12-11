//! Port of vanilla `GenStructures` / `WorldGenStructure`.
//!
//! The pass runs after `GenDeposits` and before `GenPonds`. It selects
//! positions from the chunk's `WorldGenTerrainHeightMap`, resolves the
//! schematic rotations and rock-type remaps at load time, and pastes the
//! selected schematic with vanilla's replace-mode rules.

use crate::fastmath::FloorI32;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::blocklayers::{BlockLayerConfigJson, BlockLayerGenerator, BlockRegistry, Map2D};
use crate::climate::{
    bi_lerp_rgb_color, descale_temperature, get_rain_fall, get_scaled_adjusted_temperature,
};
use crate::generator::ColumnWorld;
use crate::noise::LcgRandom;
use crate::schematic::{BlockSchematic, Origin, SchematicMetaBlocks, SchematicWorld};
use crate::structures::{
    load_structure_schematics_with, StructurePlacement, WorldGenStructureJson,
    WorldGenStructuresConfigJson,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GeneratedStructure {
    pub code: String,
    pub group: Option<String>,
    pub x1: i32,
    pub y1: i32,
    pub z1: i32,
    pub x2: i32,
    pub y2: i32,
    pub z2: i32,
    pub suppress_trees: bool,
    pub suppress_rivulet: bool,
}

impl GeneratedStructure {
    pub(crate) fn intersects(&self, x1: i32, y1: i32, z1: i32, x2: i32, y2: i32, z2: i32) -> bool {
        !(x2 <= self.x1
            || x1 >= self.x2
            || y2 <= self.y1
            || y1 >= self.y2
            || z2 <= self.z1
            || z1 >= self.z2)
    }
}

/// A structure row persisted in a saved `MapRegion`. Unlike a live
/// `GeneratedStructure`, this carries the exact bounding box recorded by the
/// original worldgen run.
#[derive(Debug, Clone)]
pub struct SavedStructurePlacement {
    pub code: String,
    pub group: Option<String>,
    pub x1: i32,
    pub y1: i32,
    pub z1: i32,
    pub x2: i32,
    pub y2: i32,
    pub z2: i32,
    pub suppress_trees: bool,
    pub suppress_rivulet: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Distribution {
    Uniform,
    Gaussian,
    NarrowGaussian,
    InverseExp,
    StrongInverseExp,
    StrongerInverseExp,
    InverseGaussian,
    NarrowInverseGaussian,
    Dirac,
    Triangle,
}

#[derive(Debug, Clone)]
struct NatFloat {
    offset: f32,
    avg: f32,
    var: f32,
    dist: Distribution,
}

impl NatFloat {
    fn from_json(value: &serde_json::Value) -> Option<Self> {
        let dist = match value.get("dist").and_then(|v| v.as_str()) {
            Some("uniform") | None => Distribution::Uniform,
            Some("gaussian") => Distribution::Gaussian,
            Some("narrowgaussian") => Distribution::NarrowGaussian,
            Some("invexp") => Distribution::InverseExp,
            Some("stronginvexp") => Distribution::StrongInverseExp,
            Some("strongerinvexp") => Distribution::StrongerInverseExp,
            Some("inversegaussian") => Distribution::InverseGaussian,
            Some("narrowinversegaussian") => Distribution::NarrowInverseGaussian,
            Some("dirac") => Distribution::Dirac,
            Some("triangle") => Distribution::Triangle,
            _ => Distribution::Uniform,
        };
        Some(Self {
            offset: value.get("offset").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
            avg: value.get("avg").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
            var: value.get("var").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
            dist,
        })
    }

    fn next_float(&self, multiplier: f32, rng: &mut LcgRandom) -> f32 {
        match self.dist {
            Distribution::Uniform => {
                let rnd = rng.next_float() - 0.5;
                self.offset + multiplier * (self.avg + rnd * 2.0 * self.var)
            }
            Distribution::Gaussian => {
                let rnd = (rng.next_float() + rng.next_float() + rng.next_float()) / 3.0 - 0.5;
                self.offset + multiplier * (self.avg + rnd * 2.0 * self.var)
            }
            Distribution::NarrowGaussian => {
                let mut rnd = 0.0;
                for _ in 0..6 {
                    rnd += rng.next_float();
                }
                let rnd = rnd / 6.0 - 0.5;
                self.offset + multiplier * (self.avg + rnd * 2.0 * self.var)
            }
            Distribution::InverseExp => {
                let rnd = rng.next_float() * rng.next_float();
                self.offset + multiplier * (self.avg + rnd * self.var)
            }
            Distribution::StrongInverseExp => {
                let rnd = rng.next_float() * rng.next_float() * rng.next_float();
                self.offset + multiplier * (self.avg + rnd * self.var)
            }
            Distribution::StrongerInverseExp => {
                let rnd = rng.next_float() * rng.next_float() * rng.next_float() * rng.next_float();
                self.offset + multiplier * (self.avg + rnd * self.var)
            }
            Distribution::InverseGaussian => {
                let mut rnd = 0.0;
                for _ in 0..3 {
                    rnd += rng.next_float();
                }
                let mut rnd = rnd / 3.0;
                rnd = if !(rnd > 0.5) { rnd + 0.5 } else { rnd - 0.5 };
                rnd -= 0.5;
                self.offset + multiplier * (self.avg + 2.0 * rnd * self.var)
            }
            Distribution::NarrowInverseGaussian => {
                let mut rnd = 0.0;
                for _ in 0..6 {
                    rnd += rng.next_float();
                }
                let mut rnd = rnd / 6.0;
                rnd = if !(rnd > 0.5) { rnd + 0.5 } else { rnd - 0.5 };
                rnd -= 0.5;
                self.offset + multiplier * (self.avg + 2.0 * rnd * self.var)
            }
            Distribution::Dirac => {
                let rnd = rng.next_float() - 0.5;
                self.offset + multiplier * (self.avg + rnd * 2.0 * self.var)
            }
            Distribution::Triangle => {
                let rnd = (rng.next_float() + rng.next_float()) / 2.0 - 0.5;
                self.offset + multiplier * (self.avg + rnd * 2.0 * self.var)
            }
        }
    }
}

struct PreparedStructure {
    config: WorldGenStructureJson,
    schematics: Vec<Vec<BlockSchematic>>,
    inside_block_ids: HashSet<i32>,
    replace_with_blocklayers: Vec<i32>,
    remaps: Option<HashMap<i32, HashMap<i32, i32>>>,
    rng: LcgRandom,
    unscaled_min_rain: i32,
    unscaled_max_rain: i32,
    unscaled_min_temp: i32,
    unscaled_max_temp: i32,
    unscaled_min_forest: i32,
    unscaled_max_forest: i32,
    origin: Origin,
    depth: Option<NatFloat>,
    meta: SchematicMetaBlocks,
    /// Devastated-soil ids when a `WouldSchematicOverlapAt` handler applies.
    required_soil: Option<std::sync::Arc<[i32]>>,
}

impl PreparedStructure {
    fn new(
        config: WorldGenStructureJson,
        index: usize,
        seed: i64,
        assets_root: &Path,
        registry: &dyn BlockRegistry,
        rock_types: &[(String, i32)],
        config_base: &WorldGenStructuresConfigJson,
        meta: SchematicMetaBlocks,
        remaps: &crate::structures::SchematicRemaps,
    ) -> Self {
        let is_fluid = |code: &str| {
            let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
            registry
                .id(path)
                .map(|id| registry.for_fluid_layer(id))
                .unwrap_or_else(|| crate::schematic::is_fluid_code(code))
        };
        let mut schematics = Vec::new();
        for pattern in &config.schematics {
            let loaded = load_structure_schematics_with(assets_root, pattern, is_fluid)
                .unwrap_or_else(|_| Vec::new());
            for (path, mut schematic) in loaded {
                schematic.remap_legacy_codes(remaps, registry);
                schematic.from_file = Some(path.clone());
                schematic.offset_y = config.offset_y.unwrap_or(0);
                let key = path
                    .strip_prefix("worldgen/schematics/")
                    .unwrap_or(&path)
                    .strip_suffix(".json")
                    .unwrap_or(&path);
                if let Some(value) = config_base.schematic_y_offsets.get(key) {
                    schematic.offset_y = *value;
                }
                schematic.max_y_diff = config.max_y_diff;
                schematic.max_below_sealevel = config.max_below_sealevel;
                let block_id = |code: &str| {
                    let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
                    registry.id(path)
                };
                let rotations = vec![
                    schematic.rotated(0, is_fluid, block_id),
                    schematic.rotated(90, is_fluid, block_id),
                    schematic.rotated(180, is_fluid, block_id),
                    schematic.rotated(270, is_fluid, block_id),
                ];
                schematics.push(rotations);
            }
        }
        let inside_block_ids = config
            .inside_block_codes
            .iter()
            .filter_map(|code| {
                let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
                registry.id(path)
            })
            .collect();
        let replace_with_blocklayers = config
            .replace_with_blocklayers
            .iter()
            .filter_map(|code| {
                let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
                registry.id(path)
            })
            .collect();
        let remaps = resolve_structure_remaps(&config, config_base, registry, rock_types);
        let depth = config.depth.as_ref().and_then(NatFloat::from_json);
        Self {
            unscaled_min_rain: (config.min_rain * 255.0) as i32,
            unscaled_max_rain: (config.max_rain * 255.0) as i32,
            unscaled_min_temp: descale_temperature(config.min_temp),
            unscaled_max_temp: descale_temperature(config.max_temp),
            unscaled_min_forest: (config.min_forest * 255.0) as i32,
            unscaled_max_forest: (config.max_forest * 255.0) as i32,
            origin: Origin::parse(config.origin.as_deref()),
            config,
            schematics,
            inside_block_ids,
            replace_with_blocklayers,
            remaps,
            rng: LcgRandom::new(seed + index as i64 + 512),
            depth,
            meta,
            required_soil: None,
        }
    }
}

fn resolve_structure_remaps(
    config: &WorldGenStructureJson,
    config_base: &WorldGenStructuresConfigJson,
    registry: &dyn BlockRegistry,
    rock_types: &[(String, i32)],
) -> Option<HashMap<i32, HashMap<i32, i32>>> {
    resolve_remap_patterns(
        config.rock_type_remap_group.as_deref(),
        &config.replace_with_rock_type,
        config_base,
        registry,
        rock_types,
    )
}

pub(crate) fn resolve_remap_patterns(
    group: Option<&str>,
    replace_with_rock_type: &HashMap<String, String>,
    config_base: &WorldGenStructuresConfigJson,
    registry: &dyn BlockRegistry,
    rock_types: &[(String, i32)],
) -> Option<HashMap<i32, HashMap<i32, i32>>> {
    let mut patterns: Vec<(String, String)> = Vec::new();
    if let Some(group) = group {
        if let Some(group_map) = config_base.rocktype_remap_groups.get(group) {
            patterns.extend(group_map.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
    }
    patterns.extend(
        replace_with_rock_type
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    if patterns.is_empty() {
        return None;
    }
    let mut resolved: HashMap<i32, HashMap<i32, i32>> = HashMap::new();
    for (source, target) in patterns {
        for source_id in registry.blocks_matching(&source) {
            let mut by_rock = HashMap::new();
            let source_code = registry.code(source_id).unwrap_or("").to_string();
            for (rock_name, rock_id) in rock_types {
                let target_code = if source.contains('*') {
                    code_with_rock_variant(&source_code, rock_name, rock_types)
                } else {
                    target.replace("{rock}", rock_name)
                };
                let Some(target_id) = registry.id(&target_code) else {
                    continue;
                };
                by_rock.insert(*rock_id, target_id);
                if let Some(quartz) = registry.id(&format!("ore-quartz-{rock_name}")) {
                    by_rock.insert(quartz, target_id);
                }
            }
            if !by_rock.is_empty() {
                resolved.insert(source_id, by_rock);
            }
        }
    }
    if resolved.is_empty() {
        None
    } else {
        Some(resolved)
    }
}

/// Replace the `rock` variant of a block code. The wildcard remap groups in
/// vanilla only use `ore-*-<rock>` patterns, where the rock is the final code
/// segment. Other shapes fall back to the unchanged code.
fn code_with_rock_variant(code: &str, rock: &str, rock_types: &[(String, i32)]) -> String {
    for (name, _) in rock_types {
        let suffix = format!("-{name}");
        if let Some(prefix) = code.strip_suffix(&suffix) {
            return format!("{prefix}-{rock}");
        }
    }
    code.to_string()
}

struct PlacementResult {
    location: ((i32, i32, i32), (i32, i32, i32)),
    code: String,
}

/// `/wgen structures list` row.
#[derive(Clone, Debug)]
pub struct StructureInfo {
    pub name: String,
    pub code: String,
    pub group: String,
    pub offset_y: i32,
    pub min_group_distance: i32,
    /// One entry per configured schematic pattern; inner entries are rotations.
    pub schematics: Vec<Vec<String>>,
}

/// `LandClaim` that `DoGenStructures` adds for a `BuildProtected` structure.
#[derive(Debug, Clone)]
pub struct StructureClaim {
    pub area: (i32, i32, i32, i32, i32, i32),
    pub description: Option<String>,
    pub owner: Option<String>,
    pub protection_level: i32,
    pub allow_use_everyone: bool,
    pub allow_traverse_everyone: bool,
}

pub struct StructureGen {
    structures: Vec<PreparedStructure>,
    /// `GenStructures.StoryStructures`: `worldgen/story/<code>/structures.json`
    /// per story location code.
    story_structures: HashMap<String, Vec<PreparedStructure>>,
    /// Claims of build-protected structures generated since the last drain.
    claims: Vec<StructureClaim>,
    chance_multiplier: f32,
    shuffle_rng: LcgRandom,
    spawn: (i32, i32),
    block_layers: BlockLayerGenerator,
}

impl StructureGen {
    pub fn new(
        config: WorldGenStructuresConfigJson,
        assets_root: &Path,
        registry: &dyn BlockRegistry,
        rock_types: &[(String, i32)],
        seed: i64,
        spawn: (i32, i32),
        block_layer_config: &BlockLayerConfigJson,
    ) -> Self {
        let meta = SchematicMetaBlocks {
            filler: registry.id("meta-filler").unwrap_or(0),
            pathway: registry.id("meta-pathway").unwrap_or(0),
            underground: registry.id("meta-underground").unwrap_or(0),
            aboveground: registry.id("meta-aboveground").unwrap_or(0),
            connector: registry.id("meta-connector").unwrap_or(0),
        };
        let remaps = crate::structures::load_schematic_remaps(assets_root);
        let structures = config
            .structures
            .iter()
            .enumerate()
            .map(|(index, structure)| {
                PreparedStructure::new(
                    structure.clone(),
                    index,
                    seed,
                    assets_root,
                    registry,
                    rock_types,
                    &config,
                    meta,
                    &remaps,
                )
            })
            .collect();
        Self {
            chance_multiplier: config.chance_multiplier,
            structures,
            story_structures: HashMap::new(),
            claims: Vec::new(),
            shuffle_rng: LcgRandom::new(seed + 1090),
            spawn,
            block_layers: BlockLayerGenerator::new(block_layer_config, seed, registry),
        }
    }

    /// `GenStructures.initWorldGen` (with `loreContent`): the structures of
    /// `worldgen/story/<code>/structures.json`, seeded by their index in that
    /// file like `WorldGenStructuresConfig.Init`.
    pub fn add_story_structures(
        &mut self,
        code: &str,
        config: WorldGenStructuresConfigJson,
        assets_root: &Path,
        registry: &dyn BlockRegistry,
        rock_types: &[(String, i32)],
        seed: i64,
    ) {
        let meta = SchematicMetaBlocks {
            filler: registry.id("meta-filler").unwrap_or(0),
            pathway: registry.id("meta-pathway").unwrap_or(0),
            underground: registry.id("meta-underground").unwrap_or(0),
            aboveground: registry.id("meta-aboveground").unwrap_or(0),
            connector: registry.id("meta-connector").unwrap_or(0),
        };
        let remaps = crate::structures::load_schematic_remaps(assets_root);
        let prepared: Vec<PreparedStructure> = config
            .structures
            .iter()
            .enumerate()
            .map(|(index, structure)| {
                PreparedStructure::new(
                    structure.clone(),
                    index,
                    seed,
                    assets_root,
                    registry,
                    rock_types,
                    &config,
                    meta,
                    &remaps,
                )
            })
            .collect();
        if !prepared.is_empty() {
            self.story_structures
                .entry(code.to_string())
                .or_default()
                .extend(prepared);
        }
    }

    /// `GenDevastationLayer.OnPreventSchematicPlaceAt`: structures placed for
    /// the `devastationarea` location need devastated soil under their
    /// corners and centre.
    pub fn set_devastation_soil(&mut self, soil: &[i32]) {
        let soil: std::sync::Arc<[i32]> = soil.into();
        if let Some(structures) = self.story_structures.get_mut("devastationarea") {
            for struc in structures {
                struc.required_soil = Some(std::sync::Arc::clone(&soil));
            }
        }
    }

    /// Land claims of build-protected structures generated since the last
    /// call.
    pub fn take_claims(&mut self) -> Vec<StructureClaim> {
        std::mem::take(&mut self.claims)
    }

    /// Concrete schematic file paths for one configuration entry, in the
    /// order used by the `rand.NextInt(schematicDatas.Length)` selection.
    pub fn schematic_paths(&self, index: usize) -> Vec<String> {
        self.structures
            .get(index)
            .map(|struc| {
                struc
                    .schematics
                    .iter()
                    .map(|rotations| {
                        rotations[0]
                            .from_file
                            .clone()
                            .unwrap_or_else(|| "<unknown>".to_string())
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The block-layer generator used when pasting structures and villages.
    pub fn block_layers(&self) -> &BlockLayerGenerator {
        &self.block_layers
    }

    /// `/wgen structures list` metadata for one configuration entry.
    pub fn structure_info(&self, index: usize) -> Option<StructureInfo> {
        let struc = self.structures.get(index)?;
        Some(StructureInfo {
            name: struc.config.name.clone().unwrap_or_default(),
            code: struc.config.code.clone(),
            group: struc.config.group.clone().unwrap_or_default(),
            offset_y: struc.config.offset_y.unwrap_or(0),
            min_group_distance: struc.config.min_group_distance,
            schematics: struc
                .schematics
                .iter()
                .map(|rotations| {
                    rotations
                        .iter()
                        .map(|schematic| {
                            schematic
                                .from_file
                                .clone()
                                .unwrap_or_else(|| "<unknown>".to_string())
                        })
                        .collect()
                })
                .collect(),
        })
    }

    /// Structure codes in configuration order. Used by reference harnesses.
    pub fn structure_codes(&self) -> Vec<&str> {
        self.structures
            .iter()
            .map(|struc| struc.config.code.as_str())
            .collect()
    }

    /// Number of resolved concrete schematics per configuration entry. Used by
    /// the comparison harness to confirm vanilla's asset enumeration order.
    pub fn schematic_counts(&self) -> Vec<usize> {
        self.structures
            .iter()
            .map(|struc| struc.schematics.len())
            .collect()
    }

    /// Place a specific prepared structure at a known start position. This is
    /// used by reference harnesses that call vanilla's `TryGenerate` directly.
    pub fn place_structure_at(
        &mut self,
        world: &mut ColumnWorld<'_>,
        index: usize,
        start: (i32, i32, i32),
        climate: [i32; 4],
        forest: i32,
        generated: &mut Vec<GeneratedStructure>,
    ) -> Option<String> {
        if index >= self.structures.len() {
            return None;
        }
        try_generate(
            world,
            &mut self.structures[index],
            start,
            climate,
            forest,
            generated,
            &self.block_layers,
        )
        .map(|result| result.code)
    }

    /// `WgenCommandsExt.OnStructuresSpawn`: place one schematic rotation of a
    /// configured structure at `pos` (already the selected block or caller
    /// position). The structure's `offsetY` is added here. `climate_at`
    /// returns the four climate-map corners for a chunk column.
    pub fn spawn_structure<W: SchematicWorld>(
        &self,
        world: &mut W,
        index: usize,
        schematic_index: usize,
        rotation: usize,
        pos: (i32, i32, i32),
        climate_at: impl Fn(i32, i32) -> [i32; 4],
    ) -> Result<String, String> {
        let Some(struc) = self.structures.get(index) else {
            return Err(format!(
                "structureNum is out of range: 0-{}",
                self.structures.len() as i32 - 1
            ));
        };
        let Some(rotations) = struc.schematics.get(schematic_index) else {
            return Err(format!(
                "schematicNum is out of range: 0-{}",
                struc.schematics.len() as i32 - 1
            ));
        };
        let Some(schematic) = rotations.get(rotation) else {
            return Err(format!(
                "rotation_index is out of range: 0-{}",
                rotations.len() as i32 - 1
            ));
        };
        let pos = (pos.0, pos.1 + struc.config.offset_y.unwrap_or(0), pos.2);
        let placement = struc.config.placement();
        let placement_name = match placement {
            StructurePlacement::SurfaceRuin => "SurfaceRuin",
            StructurePlacement::Surface => "Surface",
            StructurePlacement::Underground => "Underground",
            StructurePlacement::Underwater => "Underwater",
            // Vanilla's switch throws `ArgumentOutOfRangeException`.
            StructurePlacement::ShallowWater | StructurePlacement::Unknown => {
                return Err("Specified argument was out of the range of valid values.".to_string())
            }
        };
        match placement {
            StructurePlacement::SurfaceRuin | StructurePlacement::Surface => {
                // Vanilla truncates `pos / chunksize` toward zero.
                let climate = climate_at(pos.0 / 32, pos.2 / 32);
                schematic.place_respecting_block_layers(
                    world,
                    pos,
                    struc.remaps.as_ref(),
                    &struc.replace_with_blocklayers,
                    &struc.meta,
                    climate,
                    &self.block_layers,
                    false,
                    schematic.replace_mode,
                    false,
                );
            }
            StructurePlacement::Underground => {
                if let Some(remaps) = struc.remaps.as_ref() {
                    schematic.place_replacing(world, pos, Some(remaps), None, &struc.meta);
                } else {
                    schematic.place(world, pos, schematic.replace_mode);
                }
            }
            _ => {}
        }
        Ok(format!(
            "placing structure: {} :: {} placement: {placement_name}",
            struc.config.name.clone().unwrap_or_default(),
            schematic.from_file.clone().unwrap_or_default()
        ))
    }

    /// Whether the recorded structure can be replayed by this generator.
    pub fn can_replay(&self, code: &str) -> bool {
        let Some((file_name, config_code)) = code.rsplit_once('/') else {
            return false;
        };
        self.structures.iter().any(|struc| {
            struc.config.code == config_code
                && struc.config.placement() == StructurePlacement::Underground
                && struc.schematics.iter().any(|rotations| {
                    rotations.iter().any(|rotation| {
                        rotation
                            .from_file
                            .as_deref()
                            .and_then(|path| path.rsplit('/').next())
                            == Some(file_name)
                    })
                })
        })
    }

    /// Replay a structure recorded in an existing map region. The save's
    /// bounding box identifies the schematic rotation; the saved region maps
    /// and strata provide the surrounding world data. Used for chunks that are
    /// generated later inside a region vanilla already populated.
    pub fn place_recorded(
        &mut self,
        world: &mut ColumnWorld<'_>,
        saved: &SavedStructurePlacement,
        post_pass: bool,
    ) -> bool {
        let Some((file_name, config_code)) = saved.code.rsplit_once('/') else {
            return false;
        };
        let Some(index) = self.structures.iter().position(|struc| {
            struc.config.code == config_code
                && struc.schematics.iter().any(|rotations| {
                    rotations.iter().any(|rotation| {
                        rotation
                            .from_file
                            .as_deref()
                            .and_then(|path| path.rsplit('/').next())
                            == Some(file_name)
                    })
                })
        }) else {
            return false;
        };
        let struc = &mut self.structures[index];
        if struc.schematics.is_empty() || struc.config.post_pass != post_pass {
            return false;
        }
        let wanted = (
            saved.x2 - saved.x1,
            saved.y2 - saved.y1,
            saved.z2 - saved.z1,
        );
        let mut chosen = None;
        for (num, rotations) in struc.schematics.iter().enumerate() {
            let matches_file = rotations.iter().any(|rotation| {
                rotation
                    .from_file
                    .as_deref()
                    .and_then(|path| path.rsplit('/').next())
                    == Some(file_name)
            });
            if !matches_file {
                continue;
            }
            for (orient, rotation) in rotations.iter().enumerate().take(4) {
                if (rotation.size_x, rotation.size_y, rotation.size_z) == wanted {
                    chosen = Some((num, orient));
                    break;
                }
            }
            if chosen.is_some() {
                break;
            }
        }
        let Some((num, orient)) = chosen else {
            return false;
        };
        let PreparedStructure {
            schematics,
            rng,
            remaps,
            meta,
            origin,
            config,
            ..
        } = struc;
        let schematic = &schematics[num][orient];
        let place = (saved.x1, saved.y1, saved.z1);
        // Reconstruct the original start position from the recorded placement
        // and the configured origin. StartPos is by far the common case.
        let start = match origin {
            Origin::StartPos => place,
            Origin::BottomCenter => (
                place.0 + schematic.size_x / 2,
                place.1,
                place.2 + schematic.size_z / 2,
            ),
            Origin::TopCenter => (
                place.0 + schematic.size_x / 2,
                place.1 + schematic.size_y,
                place.2 + schematic.size_z / 2,
            ),
            Origin::MiddleCenter => (
                place.0 + schematic.size_x / 2,
                place.1 + schematic.size_y / 2,
                place.2 + schematic.size_z / 2,
            ),
        };
        rng.init_position_seed(start.0, start.2);
        let _ = rng.next_int(schematics.len().max(1) as i32);
        let _ = rng.next_int(4);
        match config.placement() {
            StructurePlacement::Underground => {}
            StructurePlacement::Surface
            | StructurePlacement::SurfaceRuin
            | StructurePlacement::ShallowWater => {
                let chunk_x = place.0.div_euclid(32);
                let chunk_z = place.2.div_euclid(32);
                let climate = world.climate_corners(chunk_x, chunk_z);
                schematic.place_respecting_block_layers(
                    world,
                    place,
                    remaps.as_ref(),
                    &struc.replace_with_blocklayers,
                    meta,
                    climate,
                    &self.block_layers,
                    true,
                    schematic.replace_mode,
                    false,
                );
                return true;
            }
            _ => return false,
        }
        if let Some(remaps) = remaps.as_ref() {
            let mut rock_id = None;
            for _ in 0..10 {
                let x = place.0 + rng.next_int(schematic.size_x);
                let y = place.1 + rng.next_int(schematic.size_y);
                let z = place.2 + rng.next_int(schematic.size_z);
                let block = world.get_solid(x, y, z);
                if world.registry.material(block) == 6 {
                    rock_id = Some(block);
                    break;
                }
            }
            schematic.place_replacing(world, place, Some(remaps), rock_id, meta);
        } else {
            schematic.place(world, start, schematic.replace_mode);
        }
        true
    }

    /// Run `GenStructures.DoGenStructures` for one chunk column.
    pub fn generate_chunk(
        &mut self,
        world: &mut ColumnWorld<'_>,
        chunk_x: i32,
        chunk_z: i32,
        post_pass: bool,
        generated: &mut Vec<GeneratedStructure>,
    ) {
        // `GetIntersectingStructure(x, z, StructuresHashCode)`: inside a story
        // location only that location's own structures may generate.
        let location_code = crate::story::get_blocking_structure_at(
            &world.story_locations,
            chunk_x * 32 + 16,
            chunk_z * 32 + 16,
            crate::storygen::category_hash("structures").unwrap(),
        )
        .map(|location| location.code.clone());
        let mut story_list = match &location_code {
            Some(code) => match self.story_structures.remove(code) {
                Some(list) => Some(list),
                None => return,
            },
            None => None,
        };
        self.generate_chunk_with(
            world,
            chunk_x,
            chunk_z,
            post_pass,
            generated,
            location_code.as_deref(),
            story_list.as_mut(),
        );
        if let (Some(code), Some(list)) = (location_code, story_list) {
            self.story_structures.insert(code, list);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn generate_chunk_with(
        &mut self,
        world: &mut ColumnWorld<'_>,
        chunk_x: i32,
        chunk_z: i32,
        post_pass: bool,
        generated: &mut Vec<GeneratedStructure>,
        location_code: Option<&str>,
        mut story_list: Option<&mut Vec<PreparedStructure>>,
    ) {
        let count = match story_list.as_deref() {
            Some(list) => list.len(),
            None => self.structures.len(),
        };
        let mut order: Vec<usize> = (0..count).collect();
        self.shuffle_rng.init_position_seed(chunk_x, chunk_z);
        let mut n = order.len();
        while n > 1 {
            let k = self.shuffle_rng.next_int(n as i32) as usize;
            n -= 1;
            order.swap(n, k);
        }
        let climate = world.climate_corners(chunk_x, chunk_z);
        let forest = forest_corners(world, chunk_x, chunk_z);
        if crate::env_flag!("VS_STRUC_DEBUG") && chunk_x == 16005 && chunk_z == 16000 {
            for (position, index) in order.iter().enumerate() {
                eprintln!(
                    "shuffle {position} {} {}",
                    self.structures[*index].config.code,
                    self.structures[*index].config.name.as_deref().unwrap_or("")
                );
            }
        }
        for index in order {
            let struc = match story_list.as_deref_mut() {
                Some(list) => &mut list[index],
                None => &mut self.structures[index],
            };
            if struc.config.post_pass != post_pass {
                continue;
            }
            let mut chance = struc.config.chance * self.chance_multiplier;
            let mut to_generate = 9999;
            loop {
                let previous = chance;
                chance -= 1.0;
                if !(previous > self.shuffle_rng.next_float()) {
                    break;
                }
                if to_generate <= 0 {
                    break;
                }
                let dx = self.shuffle_rng.next_int(32);
                let dz = self.shuffle_rng.next_int(32);
                if crate::env_flag!("VS_STRUC_DEBUG") && chunk_x == 16005 && chunk_z == 16000 {
                    eprintln!("rawdraw {index} {} {dx} {dz}", struc.config.code);
                }
                let y_surface = world.terrain_height(chunk_x * 32 + dx, chunk_z * 32 + dz);
                if y_surface <= 0 || y_surface >= world.map_size_y - 15 {
                    continue;
                }
                let y = if struc.config.placement() == StructurePlacement::Underground {
                    if let Some(depth) = &struc.depth {
                        y_surface - depth.next_float(1.0, &mut self.shuffle_rng) as i32
                    } else {
                        8 + self.shuffle_rng.next_int((y_surface - 8 - 5).max(1))
                    }
                } else {
                    y_surface
                };
                let start = (chunk_x * 32 + dx, y, chunk_z * 32 + dz);
                if crate::env_flag!("VS_STRUC_DEBUG") {
                    eprintln!("chunkattempt {} {start:?}", struc.config.code);
                }
                if start.1 <= 0 || !satisfies_min_spawn_distance(self.spawn, struc, start) {
                    continue;
                }
                let mut location_index = None;
                if location_code.is_some() {
                    let Some(index) = world.story_locations.iter().position(|location| {
                        crate::story::get_blocking_structure_at(
                            std::slice::from_ref(location),
                            chunk_x * 32 + 16,
                            chunk_z * 32 + 16,
                            -1,
                        )
                        .is_some()
                    }) else {
                        continue;
                    };
                    let location = &world.story_locations[index];
                    let group = struc.config.group.as_deref().unwrap_or("");
                    let spawned = location.schematics_spawned.get(group).copied();
                    let over_max = matches!(
                        (spawned, struc.config.story_location_max_amount),
                        (Some(spawned), Some(max)) if spawned >= max
                    );
                    let range = struc.config.story_max_from_center;
                    let out_of_range = range != 0
                        && !((start.0 - location.center.0).abs() <= range
                            && (start.2 - location.center.2).abs() <= range);
                    if over_max || out_of_range {
                        continue;
                    }
                    location_index = Some(index);
                }
                let forest_value = bi_lerp_rgb_color(
                    (start.0.rem_euclid(32)) as f32 / 32.0,
                    (start.2.rem_euclid(32)) as f32 / 32.0,
                    forest[0],
                    forest[1],
                    forest[2],
                    forest[3],
                );
                let Some(result) = try_generate(
                    world,
                    struc,
                    start,
                    climate,
                    forest_value,
                    generated,
                    &self.block_layers,
                ) else {
                    continue;
                };
                generated.push(GeneratedStructure {
                    code: result.code,
                    group: struc.config.group.clone(),
                    x1: result.location.0 .0,
                    y1: result.location.0 .1,
                    z1: result.location.0 .2,
                    x2: result.location.1 .0,
                    y2: result.location.1 .1,
                    z2: result.location.1 .2,
                    suppress_trees: struc.config.suppress_trees,
                    suppress_rivulet: struc.config.suppress_waterfalls,
                });
                if let Some(index) = location_index {
                    let group = struc.config.group.clone().unwrap_or_default();
                    *world.story_locations[index]
                        .schematics_spawned
                        .entry(group)
                        .or_insert(0) += 1;
                }
                if struc.config.build_protected {
                    self.claims.push(StructureClaim {
                        area: (
                            result.location.0 .0,
                            result.location.0 .1,
                            result.location.0 .2,
                            result.location.1 .0,
                            result.location.1 .1,
                            result.location.1 .2,
                        ),
                        description: struc.config.build_protection_desc.clone(),
                        owner: struc.config.build_protection_name.clone(),
                        protection_level: struc.config.protection_level,
                        allow_use_everyone: struc.config.allow_use_everyone,
                        allow_traverse_everyone: struc.config.allow_traverse_everyone,
                    });
                }
                to_generate -= 1;
            }
        }
    }
}

/// `GenStructures.WouldSchematicOverlapAt` with the one vanilla handler,
/// `GenDevastationLayer.OnPreventSchematicPlaceAt` (`HasDevastationSoil`).
fn prevented_at(
    world: &ColumnWorld<'_>,
    struc: &PreparedStructure,
    location: ((i32, i32, i32), (i32, i32, i32)),
) -> bool {
    let Some(soil) = struc.required_soil.as_deref() else {
        return false;
    };
    let (x, z) = (location.0 .0, location.0 .2);
    let wdt = location.1 .0 - location.0 .0;
    let len = location.1 .2 - location.0 .2;
    [
        (x, z),
        (x + wdt, z),
        (x, z + len),
        (x + wdt, z + len),
        (x + wdt / 2, z + len / 2),
    ]
    .into_iter()
    .any(|(px, pz)| {
        let y = world.terrain_height(px, pz);
        !soil.contains(&world.get_solid(px, y, pz))
    })
}

fn satisfies_min_group_distance(
    start: (i32, i32, i32),
    struc: &PreparedStructure,
    generated: &[GeneratedStructure],
) -> bool {
    let distance = struc.config.min_group_distance;
    if distance < 1 {
        return true;
    }
    let group = struc.config.group.as_deref().unwrap_or("");
    let min_dist_sq = (distance as i64) * (distance as i64);
    for other in generated {
        if other.group.as_deref().unwrap_or("") != group {
            continue;
        }
        let center_x = (other.x1 + other.x2) / 2;
        let center_y = (other.y1 + other.y2) / 2;
        let center_z = (other.z1 + other.z2) / 2;
        let dx = (center_x - start.0) as i64;
        let dy = (center_y - start.1) as i64;
        let dz = (center_z - start.2) as i64;
        if dx * dx + dy * dy + dz * dz < min_dist_sq {
            return false;
        }
    }
    true
}

fn satisfies_min_spawn_distance(
    spawn: (i32, i32),
    struc: &PreparedStructure,
    pos: (i32, i32, i32),
) -> bool {
    let distance = struc.config.min_spawn_distance;
    if distance <= 0 {
        return true;
    }
    let dx = (spawn.0 - pos.0) as f32;
    let dz = (spawn.1 - pos.2) as f32;
    dx * dx + dz * dz > (distance * distance) as f32
}

fn forest_corners(world: &ColumnWorld<'_>, chunk_x: i32, chunk_z: i32) -> [i32; 4] {
    let x = chunk_x * 32;
    let z = chunk_z * 32;
    let Some(region) = world.region_maps(x, z) else {
        return [0; 4];
    };
    // `GenStructures` mistakenly uses the climate map's `facC` for the forest
    // map as well. Climate's inner size is 16, so `facC` is exactly 1.
    let map = Map2D::new(&region.forest, 17, 0, 16);
    let rx = chunk_x.rem_euclid(16);
    let rz = chunk_z.rem_euclid(16);
    [
        map.get_unpadded_int(rx, rz),
        map.get_unpadded_int(rx + 1, rz),
        map.get_unpadded_int(rx, rz + 1),
        map.get_unpadded_int(rx + 1, rz + 1),
    ]
}

fn try_generate(
    world: &mut ColumnWorld<'_>,
    struc: &mut PreparedStructure,
    start: (i32, i32, i32),
    climate: [i32; 4],
    forest: i32,
    generated: &[GeneratedStructure],
    layers: &BlockLayerGenerator,
) -> Option<PlacementResult> {
    let color = bi_lerp_rgb_color(
        (start.0.rem_euclid(32)) as f32 / 32.0,
        (start.2.rem_euclid(32)) as f32 / 32.0,
        climate[0],
        climate[1],
        climate[2],
        climate[3],
    );
    let rain = get_rain_fall((color >> 8) & 0xFF, start.1);
    let scaled_temp = get_scaled_adjusted_temperature((color >> 16) & 0xFF, start.1 - 110);
    let unscaled_temp = descale_temperature(scaled_temp as f32);
    let debug = crate::env_flag!("VS_STRUC_DEBUG");
    if rain < struc.unscaled_min_rain
        || rain > struc.unscaled_max_rain
        || unscaled_temp < struc.unscaled_min_temp
        || unscaled_temp > struc.unscaled_max_temp
        || forest < struc.unscaled_min_forest
        || forest > struc.unscaled_max_forest
    {
        if debug {
            eprintln!("{} @ {:?} reject climate", struc.config.code, start);
        }
        return None;
    }
    if unscaled_temp < 20 && start.1 > 110 + 15 {
        if debug {
            eprintln!("{} @ {:?} reject temp/height", struc.config.code, start);
        }
        return None;
    }
    struc.rng.init_position_seed(start.0, start.2);
    let result = match struc.config.placement() {
        StructurePlacement::Underground => try_generate_underground(world, struc, start, generated),
        StructurePlacement::Surface => {
            try_generate_at_surface(world, struc, start, climate, layers, generated)
        }
        StructurePlacement::SurfaceRuin => {
            try_generate_ruin_at_surface(world, struc, start, climate, layers, generated)
        }
        StructurePlacement::ShallowWater => {
            try_generate_in_shallow_water(world, struc, start, climate, layers, generated)
        }
        _ => None,
    };
    if let Some(placed) = result.as_ref() {
        if struc.config.placement() == StructurePlacement::SurfaceRuin {
            apply_ruin_moss(world, struc, start, placed, rain, unscaled_temp);
        }
    }
    result
}

/// `WorldGenStructure.TryGenerate` moss pass for surface ruins.
fn apply_ruin_moss(
    world: &mut ColumnWorld<'_>,
    struc: &mut PreparedStructure,
    start: (i32, i32, i32),
    placed: &PlacementResult,
    rain: i32,
    unscaled_temp: i32,
) {
    let rain_val_moss = ((rain - 50) as f32 / 255.0).max(0.0);
    let temp_val_moss = ((unscaled_temp - 50) as f32 / 255.0).max(0.0);
    let moss_growth_chance = 1.5 * rain_val_moss * temp_val_moss
        + rain_val_moss * ((temp_val_moss + 0.33) / 1.33).clamp(0.0, 1.0);
    let size_x = placed.location.1 .0 - placed.location.0 .0;
    let size_y = placed.location.1 .1 - placed.location.0 .1;
    let size_z = placed.location.1 .2 - placed.location.0 .2;
    if size_x <= 0 || size_y <= 0 || size_z <= 0 {
        return;
    }
    let size_xyz = (size_x as f32) * (size_y as f32) * (size_z as f32);
    let mut moss_tries = (10.0 * moss_growth_chance * size_xyz.sqrt()) as i32;
    let Some(moss_id) = world.registry.id("attachingplant-spottymoss") else {
        return;
    };
    while moss_tries > 0 {
        moss_tries -= 1;
        let dx = struc.rng.next_int(size_x);
        let dy = struc.rng.next_int(size_y);
        let dz = struc.rng.next_int(size_z);
        let pos = (start.0 + dx, start.1 + dy, start.2 + dz);
        let id = world.get_solid(pos.0, pos.1, pos.2);
        if world.registry.material(id) != 6 {
            continue;
        }
        for face in 0..6 {
            if !world.registry.side_solid(id, face) {
                continue;
            }
            let (nx, ny, nz) = neighbor(pos, face);
            let neighbor_id = world.get_solid(nx, ny, nz);
            if world.registry.side_solid(neighbor_id, opposite_face(face)) {
                continue;
            }
            world.set_decor(pos.0, pos.1, pos.2, face as i32, moss_id);
            break;
        }
    }
}

fn neighbor(pos: (i32, i32, i32), face: usize) -> (i32, i32, i32) {
    match face {
        0 => (pos.0, pos.1, pos.2 - 1),
        1 => (pos.0 + 1, pos.1, pos.2),
        2 => (pos.0, pos.1, pos.2 + 1),
        3 => (pos.0 - 1, pos.1, pos.2),
        4 => (pos.0, pos.1 + 1, pos.2),
        _ => (pos.0, pos.1 - 1, pos.2),
    }
}

fn opposite_face(face: usize) -> usize {
    match face {
        0 => 2,
        1 => 3,
        2 => 0,
        3 => 1,
        4 => 5,
        _ => 4,
    }
}

fn try_generate_underground(
    world: &mut ColumnWorld<'_>,
    struc: &mut PreparedStructure,
    start: (i32, i32, i32),
    generated: &[GeneratedStructure],
) -> Option<PlacementResult> {
    let debug = crate::env_flag!("VS_STRUC_DEBUG");
    if struc.schematics.is_empty() {
        return None;
    }
    let num = struc.rng.next_int(struc.schematics.len() as i32) as usize;
    if debug {
        eprintln!("{} attempt @ {:?} num={num}", struc.config.code, start);
    }
    let rotations = &struc.schematics[num];
    if !rotations[0].pathway_starts.is_empty() {
        return try_generate_attached_to_cave(world, struc, num, start, generated);
    }
    let orient = struc.rng.next_int(4) as usize;
    let schematic = &rotations[orient];
    let place = schematic.adjust_start_pos(start, struc.origin);
    let location = (
        place,
        (
            place.0 + schematic.size_x,
            place.1 + schematic.size_y,
            place.2 + schematic.size_z,
        ),
    );
    // Vanilla `WouldOverlapAt(pos, ...)` tests the random target position,
    // not the origin-adjusted placement start. For MiddleCenter/TopCenter
    // schematics this shifts the overlap cuboid by half/full size.
    let overlap_location = (
        start,
        (
            start.0 + schematic.size_x,
            start.1 + schematic.size_y,
            start.2 + schematic.size_z,
        ),
    );
    if !struc.inside_block_ids.is_empty()
        && !struc
            .inside_block_ids
            .contains(&world.get_most_solid(start.0, start.1, start.2))
    {
        if debug {
            eprintln!(
                "{} @ {:?} reject inside block {:?}",
                struc.config.code,
                start,
                world
                    .registry
                    .code(world.get_most_solid(start.0, start.1, start.2))
            );
        }
        return None;
    }
    for (x, y, z) in &schematic.underground_check_positions {
        let id = world.get_most_solid(place.0 + x, place.1 + y, place.2 + z);
        if !matches!(world.registry.material(id), 1 | 2 | 3 | 6) {
            if debug {
                eprintln!(
                    "{} @ {:?} reject underground pos {x}/{y}/{z} block {:?}",
                    struc.config.code,
                    start,
                    world.registry.code(id)
                );
            }
            return None;
        }
    }
    if !satisfies_min_group_distance(start, struc, generated) {
        if debug {
            eprintln!(
                "{} @ {:?} reject min group distance",
                struc.config.code, start
            );
        }
        return None;
    }
    if prevented_at(world, struc, overlap_location) {
        return None;
    }
    if generated.iter().any(|other| {
        other.intersects(
            overlap_location.0 .0,
            overlap_location.0 .1,
            overlap_location.0 .2,
            overlap_location.1 .0,
            overlap_location.1 .1,
            overlap_location.1 .2,
        )
    }) {
        if debug {
            eprintln!("{} @ {:?} reject overlap", struc.config.code, start);
        }
        return None;
    }
    let code = format!(
        "{}/{}",
        schematic.from_file.as_deref().unwrap_or(""),
        struc.config.code
    );
    let remaps = struc.remaps.as_ref();
    if let Some(remaps) = remaps {
        let mut rock_id = None;
        let size = (schematic.size_x, schematic.size_y, schematic.size_z);
        for _ in 0..10 {
            let x = place.0 + struc.rng.next_int(size.0);
            let y = place.1 + struc.rng.next_int(size.1);
            let z = place.2 + struc.rng.next_int(size.2);
            let block = world.get_solid(x, y, z);
            if world.registry.material(block) == 6 {
                rock_id = Some(block);
                break;
            }
        }
        let meta = struc.meta;
        schematic.place_replacing(world, place, Some(remaps), rock_id, &meta);
    } else {
        schematic.place(world, start, schematic.replace_mode);
    }
    Some(PlacementResult { location, code })
}

fn try_generate_attached_to_cave(
    world: &mut ColumnWorld<'_>,
    struc: &mut PreparedStructure,
    num: usize,
    target: (i32, i32, i32),
    generated: &[GeneratedStructure],
) -> Option<PlacementResult> {
    if world.get_solid(target.0, target.1, target.2) != 0 {
        return None;
    }
    let mut target = target;
    let mut rock_id = None;
    let mut found = false;
    for _ in 0..=4 {
        target.1 -= 1;
        let block = world.get_solid(target.0, target.1, target.2);
        if world.registry.material(block) == 6 {
            rock_id = Some(block);
            target.1 += 1;
            found = true;
            break;
        }
    }
    if !found {
        return None;
    }
    let rotations = &struc.schematics[num];
    let pathway_count = rotations[0].pathway_starts.len();
    if pathway_count == 0 {
        return None;
    }
    let pathway_num = struc.rng.next_int(pathway_count as i32) as usize;
    let mut chosen = None;
    let mut target_distance = -1;
    let mut pathway_offsets = Vec::new();
    let mut facing = (0, 0, 0);
    for (orient, schematic) in rotations.iter().enumerate().take(4) {
        let pathway = &schematic.pathway_offsets[pathway_num];
        let side = schematic.pathway_sides[pathway_num];
        let distance = can_place_pathway_at(world, pathway, side, target, &mut struc.rng);
        if distance != -1 {
            chosen = Some(orient);
            target_distance = distance;
            pathway_offsets = pathway.clone();
            facing = side;
            break;
        }
    }
    let orient = chosen?;
    let schematic = &rotations[orient];
    if crate::env_flag!("VS_STRUC_DEBUG") {
        eprintln!(
            "attached {} @ {:?} orient={orient} place={:?} file={:?}",
            struc.config.code,
            target,
            (
                target.0 - schematic.pathway_starts[pathway_num].0 - facing.0 * target_distance,
                target.1 - schematic.pathway_starts[pathway_num].1 - facing.1 * target_distance
                    + schematic.offset_y,
                target.2 - schematic.pathway_starts[pathway_num].2 - facing.2 * target_distance
            ),
            schematic.from_file.as_deref().unwrap_or("")
        );
    }
    let pathway_start = schematic.pathway_starts[pathway_num];
    let place = (
        target.0 - pathway_start.0 - facing.0 * target_distance,
        target.1 - pathway_start.1 - facing.1 * target_distance + schematic.offset_y,
        target.2 - pathway_start.2 - facing.2 * target_distance,
    );
    if place.1 <= 0 {
        return None;
    }
    for (dx, dy, dz) in &schematic.underground_check_positions {
        let id = world.get_most_solid(place.0 + dx, place.1 + dy, place.2 + dz);
        if !matches!(world.registry.material(id), 1 | 2 | 3 | 6) {
            return None;
        }
    }
    let location = (
        place,
        (
            place.0 + schematic.size_x,
            place.1 + schematic.size_y,
            place.2 + schematic.size_z,
        ),
    );
    if prevented_at(world, struc, location) {
        return None;
    }
    if generated.iter().any(|other| {
        other.intersects(
            location.0 .0,
            location.0 .1,
            location.0 .2,
            location.1 .0,
            location.1 .1,
            location.1 .2,
        )
    }) {
        return None;
    }
    if let Some(remaps) = struc.remaps.as_ref() {
        schematic.place_replacing(world, place, Some(remaps), rock_id, &struc.meta);
    } else {
        schematic.place(world, place, schematic.replace_mode);
    }
    // Vanilla `SetBlock(0, ...)` on the pathway tiles.
    for offset in &pathway_offsets {
        for d in 0..=target_distance {
            world.set_solid_id(
                place.0 + pathway_start.0 + offset.0 + (d + 1) * facing.0,
                place.1 + pathway_start.1 + offset.1 + (d + 1) * facing.1,
                place.2 + pathway_start.2 + offset.2 + (d + 1) * facing.2,
                0,
            );
        }
    }
    let code = format!(
        "{}/{}",
        schematic.from_file.as_deref().unwrap_or(""),
        struc.config.code
    );
    Some(PlacementResult { location, code })
}

fn can_place_pathway_at(
    world: &ColumnWorld<'_>,
    pathway: &[(i32, i32, i32)],
    facing: (i32, i32, i32),
    target: (i32, i32, i32),
    rng: &mut LcgRandom,
) -> i32 {
    let opposite_dir = rng.next_int(2) > 0;
    for i in (1..=3).rev() {
        let dist = if opposite_dir { 3 - i } else { i };
        let dx = dist * facing.0;
        let dz = dist * facing.2;
        let mut quantity_air = 0;
        for offset in pathway {
            let block = world.get_solid(
                target.0 + offset.0 + dx,
                target.1 + offset.1,
                target.2 + offset.2 + dz,
            );
            if block == 0 {
                quantity_air += 1;
            } else if world.registry.material(block) != 6 {
                return -1;
            }
        }
        if quantity_air > 0 && quantity_air < pathway.len() {
            return dist;
        }
    }
    -1
}

fn add_y(pos: (i32, i32, i32), dy: i32) -> (i32, i32, i32) {
    (pos.0, pos.1 + dy, pos.2)
}

fn liquid_at(world: &ColumnWorld<'_>, pos: (i32, i32, i32)) -> bool {
    world.get_fluid(pos.0, pos.1, pos.2) != 0
}

fn check_underground<W: crate::schematic::SchematicWorld>(
    world: &W,
    start: (i32, i32, i32),
    deltas: &[(i32, i32, i32)],
) -> bool {
    for (x, y, z) in deltas {
        let id = world.get_most_solid(start.0 + x, start.1 + y, start.2 + z);
        if !matches!(world.material(id), 1 | 2 | 3 | 6) {
            return false;
        }
    }
    true
}

fn check_above_ground(
    world: &ColumnWorld<'_>,
    start: (i32, i32, i32),
    deltas: &[(i32, i32, i32)],
) -> bool {
    for (x, y, z) in deltas {
        let px = start.0 + x;
        let py = start.1 + y;
        let pz = start.2 + z;
        if py <= world.terrain_height(px, pz) {
            return false;
        }
    }
    true
}

fn surface_liquid_checks(
    world: &ColumnWorld<'_>,
    start: (i32, i32, i32),
    schematic: &BlockSchematic,
    shallow: bool,
) -> bool {
    let wdthalf = (schematic.size_x as f32 / 2.0).ceil() as i32;
    let lenhalf = (schematic.size_z as f32 / 2.0).ceil() as i32;
    let wdt = schematic.size_x;
    let len = schematic.size_z;
    let mut points = vec![
        (start.0 + wdthalf, start.1 - 1, start.2 + lenhalf),
        (start.0, start.1 - 1, start.2),
        (start.0 + wdt, start.1 - 1, start.2),
        (start.0, start.1 - 1, start.2 + len),
        (start.0 + wdt, start.1 - 1, start.2 + len),
    ];
    if !shallow {
        // TryGenerateAtSurface checks the base and the layer above it.
        points.extend([
            (start.0, start.1, start.2),
            (start.0 + wdt, start.1, start.2 + len),
            (start.0 + wdt, start.1, start.2),
            (start.0, start.1, start.2 + len),
            (start.0 + wdt, start.1, start.2 + len),
            (start.0, start.1 + 1, start.2),
            (start.0 + wdt, start.1 + 1, start.2),
            (start.0, start.1 + 1, start.2 + len),
            (start.0 + wdt, start.1 + 1, start.2 + len),
        ]);
    }
    !points.iter().any(|&p| liquid_at(world, p))
}

fn surface_common_checks(
    world: &mut ColumnWorld<'_>,
    struc: &PreparedStructure,
    start: (i32, i32, i32),
    schematic: &BlockSchematic,
    climate: [i32; 4],
    layers: &BlockLayerGenerator,
    generated: &[GeneratedStructure],
    displace_water: bool,
) -> Option<PlacementResult> {
    if !check_above_ground(&*world, start, &schematic.aboveground_check_positions) {
        return None;
    }
    if !check_underground(&*world, start, &schematic.underground_check_positions) {
        return None;
    }
    if !satisfies_min_group_distance(start, struc, generated) {
        return None;
    }
    let location = (
        start,
        (
            start.0 + schematic.size_x,
            start.1 + schematic.size_y,
            start.2 + schematic.size_z,
        ),
    );
    if prevented_at(world, struc, location) {
        return None;
    }
    if generated.iter().any(|other| {
        other.intersects(
            location.0 .0,
            location.0 .1,
            location.0 .2,
            location.1 .0,
            location.1 .1,
            location.1 .2,
        )
    }) {
        return None;
    }
    schematic.place_respecting_block_layers(
        world,
        start,
        struc.remaps.as_ref(),
        &struc.replace_with_blocklayers,
        &struc.meta,
        climate,
        layers,
        displace_water,
        schematic.replace_mode,
        false,
    );
    let code = format!(
        "{}/{}",
        schematic.from_file.as_deref().unwrap_or(""),
        struc.config.code
    );
    Some(PlacementResult { location, code })
}

/// Vanilla `WorldGenStructure.FindClearEntranceRotation`: rotate the chosen
/// schematic so its entrance faces the lowest surrounding terrain.
fn find_clear_entrance_rotation(
    world: &ColumnWorld<'_>,
    schematics: &[BlockSchematic],
    pos: (i32, i32, i32),
) -> usize {
    if schematics.len() < 2 {
        return 0;
    }
    let clamp_rot = |value: i32| (value / 90).clamp(0, 3);
    let first = &schematics[0];
    let entrance_rot = clamp_rot(first.entrance_rotation);
    let min_x = pos.0 - 2;
    let max_x = pos.0 + first.size_x + 2;
    let min_z = pos.2 - 2;
    let max_z = pos.2 + first.size_z + 2;
    let mut weighted_height_w = 1i32;
    let mut weighted_height_e = 1i32;
    let mut weighted_height_n = 1i32;
    let mut weighted_height_s = 1i32;
    match entrance_rot {
        1 | 3 => {
            for z in min_z..=max_z {
                weighted_height_w += i32::from(world.terrain_height(min_x, z));
            }
            for z in min_z..=max_z {
                weighted_height_e += i32::from(world.terrain_height(max_x, z));
            }
        }
        _ => {
            for x in min_x..=max_x {
                weighted_height_n += i32::from(world.terrain_height(x, min_z));
            }
            for x in min_x..=max_x {
                weighted_height_s += i32::from(world.terrain_height(x, max_z));
            }
        }
    }

    let second = &schematics[1];
    let entrance_rot2 = clamp_rot(second.entrance_rotation);
    let min_x = pos.0 - 2;
    let max_x = pos.0 + second.size_x + 2;
    let min_z = pos.2 - 2;
    let max_z = pos.2 + second.size_z + 2;
    let mut weighted_height_w2 = 1i32;
    let mut weighted_height_e2 = 1i32;
    let mut weighted_height_n2 = 1i32;
    let mut weighted_height_s2 = 1i32;
    match entrance_rot2 {
        1 | 3 => {
            for z in min_z..=max_z {
                weighted_height_w2 += i32::from(world.terrain_height(min_x, z));
            }
            for z in min_z..=max_z {
                weighted_height_e2 += i32::from(world.terrain_height(max_x, z));
            }
        }
        _ => {
            for x in min_x..=max_x {
                weighted_height_n2 += i32::from(world.terrain_height(x, min_z));
            }
            for x in min_x..=max_x {
                weighted_height_s2 += i32::from(world.terrain_height(x, max_z));
            }
        }
    }

    let low_side = if entrance_rot == 1 || entrance_rot == 3 {
        if weighted_height_e < weighted_height_w {
            if weighted_height_n2 >= weighted_height_s2 {
                if weighted_height_e < weighted_height_s2 {
                    1
                } else {
                    2
                }
            } else if weighted_height_e < weighted_height_n2 {
                1
            } else {
                0
            }
        } else if weighted_height_n2 >= weighted_height_s2 {
            if weighted_height_w < weighted_height_s2 {
                3
            } else {
                2
            }
        } else if weighted_height_w < weighted_height_n2 {
            3
        } else {
            0
        }
    } else if weighted_height_n < weighted_height_s {
        if weighted_height_e2 >= weighted_height_w2 {
            if weighted_height_n >= weighted_height_w2 {
                3
            } else {
                0
            }
        } else if weighted_height_n >= weighted_height_e2 {
            1
        } else {
            0
        }
    } else if weighted_height_e2 >= weighted_height_w2 {
        if weighted_height_s >= weighted_height_w2 {
            3
        } else {
            0
        }
    } else if weighted_height_s >= weighted_height_e2 {
        1
    } else {
        2
    };
    ((4 + low_side - entrance_rot).rem_euclid(4)) as usize
}

fn try_generate_at_surface(
    world: &mut ColumnWorld<'_>,
    struc: &mut PreparedStructure,
    start: (i32, i32, i32),
    climate: [i32; 4],
    layers: &BlockLayerGenerator,
    generated: &[GeneratedStructure],
) -> Option<PlacementResult> {
    let num = struc.rng.next_int(struc.schematics.len() as i32) as usize;
    let orient = struc.rng.next_int(4) as usize;
    let chosen = &struc.schematics[num][orient];
    let mut start = add_y(start, chosen.offset_y);
    let schematic = if chosen.entrance_rotation != -1 {
        let orient = find_clear_entrance_rotation(world, &struc.schematics[num], start);
        &struc.schematics[num][orient]
    } else {
        chosen
    };
    let wdthalf = (schematic.size_x as f32 / 2.0).ceil() as i32;
    let lenhalf = (schematic.size_z as f32 / 2.0).ceil() as i32;
    let wdt = schematic.size_x;
    let len = schematic.size_z;
    let center_y = world.terrain_height(start.0 + wdthalf, start.2 + lenhalf);
    if center_y < 110 - schematic.max_below_sealevel {
        return None;
    }
    let heights = [
        world.terrain_height(start.0, start.2),
        world.terrain_height(start.0 + wdt, start.2),
        world.terrain_height(start.0, start.2 + len),
        world.terrain_height(start.0 + wdt, start.2 + len),
    ];
    let max_y = heights
        .iter()
        .copied()
        .max()
        .unwrap_or(center_y)
        .max(center_y);
    let min_y = heights
        .iter()
        .copied()
        .min()
        .unwrap_or(center_y)
        .min(center_y);
    if max_y - min_y != 0 {
        return None;
    }
    start.1 = center_y + 1;
    if !surface_liquid_checks(world, start, schematic, false) {
        return None;
    }
    start.1 += schematic.offset_y;
    surface_common_checks(
        world, struc, start, schematic, climate, layers, generated, true,
    )
}

fn try_generate_ruin_at_surface(
    world: &mut ColumnWorld<'_>,
    struc: &mut PreparedStructure,
    start: (i32, i32, i32),
    climate: [i32; 4],
    layers: &BlockLayerGenerator,
    generated: &[GeneratedStructure],
) -> Option<PlacementResult> {
    let num = struc.rng.next_int(struc.schematics.len() as i32) as usize;
    let orient = struc.rng.next_int(4) as usize;
    let chosen = &struc.schematics[num][orient];
    let mut start = add_y(start, chosen.offset_y);
    let schematic = if chosen.entrance_rotation != -1 {
        let orient = find_clear_entrance_rotation(world, &struc.schematics[num], start);
        &struc.schematics[num][orient]
    } else {
        chosen
    };
    let wdthalf = (schematic.size_x as f32 / 2.0).ceil() as i32;
    let lenhalf = (schematic.size_z as f32 / 2.0).ceil() as i32;
    let wdt = schematic.size_x;
    let len = schematic.size_z;
    let center_y = world.terrain_height(start.0 + wdthalf, start.2 + lenhalf);
    if center_y < 110 - schematic.max_below_sealevel {
        return None;
    }
    let mut max_y = center_y;
    let mut min_y = center_y;
    for (x, z) in [
        (start.0, start.2),
        (start.0 + wdt, start.2),
        (start.0, start.2 + len),
        (start.0 + wdt, start.2 + len),
    ] {
        let h = world.terrain_height(x, z);
        max_y = max_y.max(h);
        min_y = min_y.min(h);
    }
    if (max_y - min_y).abs() > schematic.max_y_diff {
        return None;
    }
    start.1 = min_y + schematic.offset_y;
    // `TryGenerateRuinAtSurface` only checks the four corners one block above
    // the placed origin.
    for (x, z) in [
        (start.0, start.2),
        (start.0 + wdt, start.2),
        (start.0, start.2 + len),
        (start.0 + wdt, start.2 + len),
    ] {
        if liquid_at(world, (x, start.1 + 1, z)) {
            return None;
        }
    }
    start.1 += 1;
    surface_common_checks(
        world, struc, start, schematic, climate, layers, generated, false,
    )
}

fn try_generate_in_shallow_water(
    world: &mut ColumnWorld<'_>,
    struc: &mut PreparedStructure,
    start: (i32, i32, i32),
    climate: [i32; 4],
    layers: &BlockLayerGenerator,
    generated: &[GeneratedStructure],
) -> Option<PlacementResult> {
    let num = struc.rng.next_int(struc.schematics.len() as i32) as usize;
    let orient = struc.rng.next_int(4) as usize;
    let chosen = &struc.schematics[num][orient];
    let mut start = add_y(start, chosen.offset_y);
    let schematic = if chosen.entrance_rotation != -1 {
        let orient = find_clear_entrance_rotation(world, &struc.schematics[num], start);
        &struc.schematics[num][orient]
    } else {
        chosen
    };
    let wdthalf = (schematic.size_x as f32 / 2.0).ceil() as i32;
    let lenhalf = (schematic.size_z as f32 / 2.0).ceil() as i32;
    let wdt = schematic.size_x;
    let len = schematic.size_z;
    let center_y = world.terrain_height(start.0 + wdthalf, start.2 + lenhalf);
    if center_y < 110 - schematic.max_below_sealevel {
        return None;
    }
    let mut max_y = center_y;
    let mut min_y = center_y;
    for (x, z) in [
        (start.0, start.2),
        (start.0 + wdt, start.2),
        (start.0, start.2 + len),
        (start.0 + wdt, start.2 + len),
    ] {
        let h = world.terrain_height(x, z);
        max_y = max_y.max(h);
        min_y = min_y.min(h);
    }
    if max_y - min_y != 1 {
        return None;
    }
    start.1 = center_y + 1;
    if !surface_liquid_checks(world, start, schematic, true) {
        return None;
    }
    for (x, z) in [
        (start.0, start.2),
        (start.0 + wdt, start.2),
        (start.0, start.2 + len),
        (start.0 + wdt, start.2 + len),
    ] {
        let rain = world.rain_height(x, z);
        let terrain = world.terrain_height(x, z);
        if !(1..=2).contains(&(rain - terrain)) {
            return None;
        }
    }
    start.1 = max_y + 1 + schematic.offset_y;
    surface_common_checks(
        world, struc, start, schematic, climate, layers, generated, false,
    )
}

impl SchematicWorld for ColumnWorld<'_> {
    fn is_valid_pos(&self, x: i32, y: i32, z: i32) -> bool {
        (0..self.map_size_y).contains(&y)
            && (0..self.map_size_x).contains(&x)
            && (0..self.map_size_z).contains(&z)
    }

    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        ColumnWorld::get_solid(self, x, y, z)
    }

    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        ColumnWorld::get_fluid(self, x, y, z)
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
        if let Some(column) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            column.set_block(x.rem_euclid(32), y, z.rem_euclid(32), id);
        }
    }

    fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if let Some(column) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            column.set_fluid(x.rem_euclid(32), y, z.rem_euclid(32), id);
        }
    }

    fn set_decor(&mut self, x: i32, y: i32, z: i32, face_and_subposition: i32, id: i32) {
        ColumnWorld::set_decor(self, x, y, z, face_and_subposition, id);
    }

    fn spawn_block_entity(&mut self, x: i32, y: i32, z: i32, data: &str) {
        if let Some(column) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            column.spawn_block_entity(x.rem_euclid(32), y, z.rem_euclid(32), data);
        }
    }

    fn add_schematic_entity(&mut self, start: (i32, i32, i32), data: &str) {
        let position = crate::generator::schematic_entity_position(data);
        let (x, z) = position
            .map(|(x, _, z)| (start.0 + x.floor_i32(), start.2 + z.floor_i32()))
            .unwrap_or((start.0, start.2));
        if let Some(column) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            column.add_entity(start, data);
        }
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
        ColumnWorld::top_rock_id(self, x, z)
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
        ColumnWorld::rain_height(self, x, z)
    }

    fn set_rain_height(&mut self, x: i32, z: i32, y: i32) {
        if let Some(column) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            column.rain_height[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] = y as u16;
        }
    }

    fn registry(&self) -> Option<&dyn crate::blocklayers::BlockRegistry> {
        Some(self.registry)
    }

    fn map_size_y(&self) -> i32 {
        self.map_size_y
    }

    fn sea_level(&self) -> i32 {
        self.sea_level
    }

    fn terrain_height_at(&self, x: i32, z: i32) -> i32 {
        ColumnWorld::terrain_height(self, x, z)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_structure_intersection_is_strict() {
        let s = GeneratedStructure {
            code: "x".into(),
            group: None,
            x1: 0,
            y1: 0,
            z1: 0,
            x2: 10,
            y2: 10,
            z2: 10,
            suppress_trees: false,
            suppress_rivulet: false,
        };
        assert!(s.intersects(9, 9, 9, 11, 11, 11));
        assert!(!s.intersects(10, 0, 0, 20, 10, 10));
        assert!(!s.intersects(0, 10, 0, 10, 20, 10));
    }
}
