//! Deterministic chunk-column generation for the vanilla 1.22.7 pipeline.
//!
//! This module assembles the already validated ports (terrain, rock strata,
//! caves, block layers, post-process and deposits). It deliberately leaves
//! out the systems that are not ported yet (hot springs, dungeons, structures,
//! story structures, decors) so callers cannot accidentally treat a partially
//! generated column as final.

use std::collections::HashMap;

use crate::blocklayers::{
    BlockLayerConfigJson, BlockLayerGenerator, BlockRegistry, ChunkColumn, LayerMaps, Map2D,
};
use crate::caves::{CaveBlockIds, CaveGenerator};
use crate::climate::{generate_climate_map, ClimateCondition, ClimateConfig};
use crate::deposits::{DepositGenerator, DepositsFile};
use crate::forest::{generate_biome_map, generate_forest_map, generate_shrub_map};
use crate::forestfloor::ForestFloorSystem;
use crate::generate_beach_map;
use crate::geology::{generate_geo_province_map, Provinces};
use crate::landforms::generate_landform_map;
use crate::noise::{DotNetRandom, LcgRandom};
use crate::ocean::generate_ocean_map;
use crate::patches::{BlockPatchConfig, PatchWorld, TreeType};
use crate::ponds::PondSystem;
use crate::postprocess::{FloatingBlockCleaner, PostProcessWorld};
use crate::rivulets::RivuletSystem;
use crate::rockstrata::{RockStrataFile, RockStrataGenerator};
use crate::terrain::{fill_chunk_blocks, generate_chunk_heights, TerrainBlockIds, TerrainMaps};
use crate::tree_properties::TreeSupplier;
use crate::treegen::TreeWorld;
use crate::upheaval::generate_upheaval_map;
use crate::vegetation::{generate_patches, generate_shrubs, generate_trees};

const REGION_CHUNKS: i32 = 16;
const CHUNK_SIZE: i32 = 32;

/// Block ids the base terrain pipeline needs.
#[derive(Debug, Clone, Copy)]
pub struct GeneratorBlockIds {
    pub mantle: i32,
    pub rock: i32,
    pub water: i32,
    pub salt_water: i32,
    pub lake_ice: i32,
    pub basalt: i32,
    pub lava: i32,
    pub sludgy_gravel: i32,
    pub boiling_water: i32,
}

/// Maps for one 512x512 map region.
#[derive(Clone)]
pub struct RegionMaps {
    pub climate: Vec<i32>,
    pub landform: Vec<i32>,
    pub ocean: Vec<i32>,
    pub upheaval: Vec<i32>,
    pub forest: Vec<i32>,
    pub shrub: Vec<i32>,
    pub beach: Vec<i32>,
    pub biome: Vec<i32>,
    pub geo: Vec<i32>,
}

impl RegionMaps {
    pub fn generate_with_forces(
        config: &GeneratorConfig,
        landform_forces: &[crate::storyforce::LandformForce],
        climate_forces: &[crate::storyforce::ClimateForce],
    ) -> Self {
        Self::generate_for_with_forces(
            config,
            config.region_x,
            config.region_z,
            landform_forces,
            climate_forces,
        )
    }

    /// Generate one specific region with story force windows applied.
    ///
    /// `generate_with_forces` uses `config.region_x/region_z`; story
    /// generation needs the same forces for every region a location can
    /// influence.
    pub fn generate_for_with_forces(
        config: &GeneratorConfig,
        region_x: i32,
        region_z: i32,
        landform_forces: &[crate::storyforce::LandformForce],
        climate_forces: &[crate::storyforce::ClimateForce],
    ) -> Self {
        let mut maps = Self::generate_for(config, region_x, region_z);
        crate::storyforce::apply_forces(
            config.seed,
            region_x,
            region_z,
            &mut maps.landform,
            &mut maps.climate,
            &mut maps.upheaval,
            landform_forces,
            climate_forces,
        );
        maps
    }

    pub fn generate_for(config: &GeneratorConfig, rx: i32, rz: i32) -> Self {
        let seed = config.seed;
        let climate = generate_climate_map(&config.climate, rx, rz);
        Self {
            landform: generate_landform_map(seed, config.map_size_y, config.landform_scale, rx, rz),
            ocean: generate_ocean_map(
                seed,
                config.map_size_x,
                config.map_size_z,
                config.landcover,
                config.oceanscale,
                rx,
                rz,
            ),
            upheaval: generate_upheaval_map(seed, config.upheavel_commonness, rx, rz),
            forest: generate_forest_map(seed, rx, rz, &climate),
            shrub: generate_shrub_map(seed, rx, rz, &climate),
            beach: generate_beach_map(seed, rx, rz),
            biome: generate_biome_map(seed, rx, rz, &climate),
            geo: generate_geo_province_map(seed, rx, rz),
            climate,
        }
    }

    pub fn generate(config: &GeneratorConfig) -> Self {
        Self::generate_for(config, config.region_x, config.region_z)
    }
}

/// One block-patch density map (`blockpatchmaps.bin` entry).
#[derive(Clone)]
pub struct PatchMap {
    pub size: usize,
    pub pad: usize,
    pub data: Vec<i32>,
}

/// World-level configuration. The caller resolves block ids from the asset
/// registry and supplies the vanilla JSON generator configs.
#[derive(Clone)]
pub struct GeneratorConfig {
    pub seed: i64,
    pub map_size_x: i32,
    pub map_size_y: i32,
    pub map_size_z: i32,
    pub sea_level: i32,
    pub climate: ClimateConfig,
    pub landform_scale: f32,
    pub landcover: f32,
    pub oceanscale: f32,
    pub upheavel_commonness: f32,
    pub region_x: i32,
    pub region_z: i32,
    pub block_ids: GeneratorBlockIds,
}

/// A generated column plus the vanilla map-chunk values that are not part of
/// `ChunkColumn` itself.
#[derive(Clone)]
pub struct GeneratedColumn {
    pub column: ChunkColumn,
    /// `MapChunk.YMax` after `GenTerra` (max rain height before caves).
    pub y_max: i32,
    /// `MapChunk` moddata `hotspringlocations` recorded by `GenCaves`.
    pub hot_springs: Vec<crate::caves::HotSpring>,
    /// Shared `GenBlockLayers.rnd` state after this chunk's Terrain pass.
    /// Vanilla reuses the continuation for story-structure grass.
    pub grass_rnd: LcgRandom,
}

impl VegetationWorld for ColumnWorld<'_> {
    fn vegetation_region_maps(&self, x: i32, z: i32) -> Option<&RegionMaps> {
        self.region_maps(x, z)
    }
    fn vegetation_column(&self, chunk_x: i32, chunk_z: i32) -> Option<&ChunkColumn> {
        self.column(chunk_x, chunk_z)
    }
}

/// World surface needed by `GenVegetationAndPatches`. `ColumnWorld` uses the
/// real chunk data; the parallel vegetation pass uses an overlay that reads
/// the same data and records writes locally.
pub trait VegetationWorld: crate::patches::PatchWorld + crate::treegen::TreeWorld {
    fn vegetation_region_maps(&self, x: i32, z: i32) -> Option<&RegionMaps>;
    fn vegetation_column(&self, chunk_x: i32, chunk_z: i32) -> Option<&ChunkColumn>;
}

pub struct ColumnGenerator<'a> {
    config: GeneratorConfig,
    registry: &'a (dyn BlockRegistry + Sync),
    rock_strata: RockStrataGenerator,
    provinces: Provinces,
    caves: CaveGenerator,
    block_layers: BlockLayerGenerator,
    deposits: DepositGenerator,
    cleaner: FloatingBlockCleaner,
    region_maps: HashMap<(i32, i32), RegionMaps>,
    strata_maps: HashMap<(i32, i32), crate::rockstrata::RockStrataMaps>,
    patch_config: BlockPatchConfig,
    forest_mod: f32,
    forest_floor: ForestFloorSystem,
    tree_supplier: TreeSupplier,
    rock_types: Vec<(String, i32)>,
    hot_spring_rng: DotNetRandom,
    story_locations: Vec<crate::story::StoryLocation>,
    devastation: Option<std::sync::Arc<crate::devastation::DevastationLayer>>,
}

impl<'a> ColumnGenerator<'a> {
    pub fn new(
        config: GeneratorConfig,
        registry: &'a (dyn BlockRegistry + Sync),
        block_layers: &BlockLayerConfigJson,
        rock_strata: &RockStrataFile,
        deposits: &DepositsFile,
    ) -> Self {
        let ids = config.block_ids;
        let rock_strata_gen = RockStrataGenerator::new(
            rock_strata,
            config.seed,
            config.map_size_y,
            ids.rock,
            registry,
        );
        let strata_maps = rock_strata_gen.generate_maps(config.region_x, config.region_z);
        let caves = CaveGenerator::new(
            config.seed,
            config.map_size_y,
            config.sea_level,
            config.climate.clone(),
            CaveBlockIds {
                basalt: ids.basalt,
                lava: ids.lava,
            },
        );
        let block_layers_gen = BlockLayerGenerator::new(block_layers, config.seed, registry);
        let deposits_gen = DepositGenerator::new(
            deposits,
            config.seed,
            config.map_size_y,
            registry,
            config.climate.clone(),
        );
        let region_maps = HashMap::from([(
            (config.region_x, config.region_z),
            RegionMaps::generate(&config),
        )]);
        let strata_maps = HashMap::from([((config.region_x, config.region_z), strata_maps)]);
        let map_size_y = config.map_size_y;
        let mut rock_types = Vec::new();
        for variant in &rock_strata.variants {
            let Some(rock_type) = variant.blockcode.split('-').nth(1) else {
                continue;
            };
            if let Some(id) = registry.id(&variant.blockcode) {
                rock_types.push((rock_type.to_string(), id));
            }
        }
        let mut init_rnd = LcgRandom::new(config.seed - 87_698);
        let patch_config = BlockPatchConfig::vanilla(registry, &rock_types, &mut init_rnd);
        let forest_blocks =
            std::array::from_fn(|i| registry.id(&format!("forestfloor-{i}")).unwrap_or(0));
        let wood: serde_json::Value =
            serde_json::from_str(include_str!("../data/woodproperties.json")).unwrap();
        let mut tree_types = Vec::new();
        for variant in wood["variants"].as_array().into_iter().flatten() {
            let code = variant["Code"].as_str().unwrap_or("").to_string();
            let tree_type = match variant["treeType"].as_str().unwrap_or("Any") {
                "Decidious" => TreeType::Decidious,
                "Conifer" => TreeType::Conifer,
                "Tropical" => TreeType::Tropical,
                "Acacia" => TreeType::Acacia,
                _ => TreeType::Any,
            };
            tree_types.push((code, tree_type));
        }
        let forest_floor = ForestFloorSystem::new(
            &patch_config,
            forest_blocks,
            rock_types.clone(),
            512,
            map_size_y,
            tree_types,
        );
        let tree_supplier = TreeSupplier::vanilla(registry, map_size_y);
        let hot_spring_seed = config.seed as i32;
        Self {
            config,
            registry,
            rock_strata: rock_strata_gen,
            provinces: Provinces::vanilla(map_size_y),
            caves,
            block_layers: block_layers_gen,
            deposits: deposits_gen,
            cleaner: FloatingBlockCleaner::new(),
            region_maps,
            strata_maps,
            patch_config,
            forest_mod: 0.0,
            forest_floor,
            tree_supplier,
            rock_types,
            hot_spring_rng: DotNetRandom::new(hot_spring_seed),
            story_locations: Vec::new(),
            devastation: None,
        }
    }

    /// Generate the base terrain, caves and block layers for one chunk column.
    pub fn generate_base(&mut self, chunk_x: i32, chunk_z: i32) -> GeneratedColumn {
        let profile = crate::env_flag!("VS_BASE_PROFILE");
        let started = std::time::Instant::now();
        let config = &self.config;
        let region_x = chunk_x.div_euclid(REGION_CHUNKS);
        let region_z = chunk_z.div_euclid(REGION_CHUNKS);
        let region = self
            .region_maps
            .entry((region_x, region_z))
            .or_insert_with(|| RegionMaps::generate_for(&self.config, region_x, region_z))
            .clone();
        // Cave and deposit climate checks must use the same (possibly
        // story-forced or save-loaded) climate map as the surface terrain.
        self.caves
            .set_climate_map((region_x, region_z), region.climate.clone());
        self.deposits
            .set_climate_map((region_x, region_z), region.climate.clone());
        let maps = TerrainMaps {
            climate: region.climate.clone(),
            landform: region.landform.clone(),
            ocean: region.ocean.clone(),
            upheaval: region.upheaval.clone(),
        };
        let maps_done = std::time::Instant::now();
        let heights =
            generate_chunk_heights(config.seed, config.map_size_y, &maps, chunk_x, chunk_z);
        let heights_done = std::time::Instant::now();
        let mut column = fill_chunk_blocks(
            config.seed,
            config.map_size_y,
            &maps,
            chunk_x,
            chunk_z,
            &heights,
            TerrainBlockIds {
                mantle: config.block_ids.mantle,
                rock: config.block_ids.rock,
                water: config.block_ids.water,
                salt_water: config.block_ids.salt_water,
                lake_ice: config.block_ids.lake_ice,
            },
        );
        let mut y_max = column.rain_height.iter().copied().max().unwrap_or(0) as i32;
        let strata_maps = self
            .strata_maps
            .entry((region_x, region_z))
            .or_insert_with(|| self.rock_strata.generate_maps(region_x, region_z));
        self.rock_strata.apply(
            chunk_x,
            chunk_z,
            &self.provinces,
            Map2D::new(&region.geo, 14, 3, 8),
            strata_maps,
            &mut column,
            self.registry,
        );
        let fill_done = std::time::Instant::now();
        let hot_springs = self.caves.apply(
            chunk_x,
            chunk_z,
            &mut column,
            self.registry,
            &self.story_locations,
        );
        // `GenDevastationLayer` (order 0.399) runs between `GenCaves` (0.3)
        // and `GenBlockLayers` (0.4); block layers skip its soil columns.
        if let Some(devastation) = &self.devastation {
            devastation.apply(chunk_x, chunk_z, &mut column);
            y_max = y_max.max(column.rain_height.iter().copied().max().unwrap_or(0) as i32);
        }
        let caves_done = std::time::Instant::now();
        let lm = LayerMaps {
            climate: Map2D::new(&region.climate, 20, 2, 16),
            forest: Map2D::new(&region.forest, 17, 0, 16),
            beach: Map2D::new(&region.beach, 33, 0, 32),
            biome: Map2D::new(&region.biome, 17, 0, 16),
        };
        let grass_rnd = self
            .block_layers
            .apply(chunk_x, chunk_z, &lm, &mut column, self.registry);
        if profile {
            let layers_done = std::time::Instant::now();
            eprintln!(
                "base {chunk_x}/{chunk_z}: maps={:?} heights={:?} fill={:?} strata+caves={:?} layers={:?} total={:?}",
                maps_done.saturating_duration_since(started),
                heights_done.saturating_duration_since(maps_done),
                fill_done.saturating_duration_since(heights_done),
                caves_done.saturating_duration_since(fill_done),
                layers_done.saturating_duration_since(caves_done),
                layers_done.saturating_duration_since(started)
            );
        }
        GeneratedColumn {
            column,
            y_max,
            hot_springs,
            grass_rnd,
        }
    }

    pub fn config(&self) -> &GeneratorConfig {
        &self.config
    }

    pub fn set_story_locations(&mut self, locations: Vec<crate::story::StoryLocation>) {
        self.story_locations = locations;
    }

    /// `GenDevastationLayer.InitWorldGen` with `loreContent` enabled and a
    /// `devastationarea` story location.
    pub fn set_devastation(
        &mut self,
        layer: Option<std::sync::Arc<crate::devastation::DevastationLayer>>,
    ) {
        self.devastation = layer;
    }

    /// Block-patch configuration resolved by this generator.
    pub fn patch_config(&self) -> &BlockPatchConfig {
        &self.patch_config
    }

    /// `GenVegetationAndPatches.forestMod` (`globalForestation`).
    pub fn set_forest_mod(&mut self, forest_mod: f32) {
        self.forest_mod = forest_mod;
    }

    /// Replace the resolved block-patch set after runtime JSON patches (for
    /// example `loreContent=false`) changed the merged configuration.
    pub fn set_patch_config(&mut self, patch_config: BlockPatchConfig) {
        self.forest_floor.under_tree_patches = patch_config.under_tree_patches.clone();
        self.forest_floor.on_tree_patches = patch_config.on_tree_patches.clone();
        self.forest_floor.chance_multiplier = patch_config.chance_multiplier.clone();
        self.patch_config = patch_config;
    }

    pub fn region_maps(&self) -> &RegionMaps {
        self.region_maps
            .get(&(self.config.region_x, self.config.region_z))
            .expect("primary region maps")
    }

    pub fn region_maps_for(&self, region_x: i32, region_z: i32) -> Option<&RegionMaps> {
        self.region_maps.get(&(region_x, region_z))
    }

    /// Insert externally generated (e.g. story-forced) region maps.
    pub fn set_region_maps(&mut self, region_x: i32, region_z: i32, maps: RegionMaps) {
        self.region_maps.insert((region_x, region_z), maps);
    }

    /// Drop cached region/strata maps outside the active region window.
    pub fn retain_region_maps(&mut self, min_rx: i32, max_rx: i32, min_rz: i32, max_rz: i32) {
        self.region_maps
            .retain(|(rx, rz), _| *rx >= min_rx && *rx <= max_rx && *rz >= min_rz && *rz <= max_rz);
        self.strata_maps
            .retain(|(rx, rz), _| *rx >= min_rx && *rx <= max_rx && *rz >= min_rz && *rz <= max_rz);
    }

    /// Ore and vertical-distortion maps cached for one region.
    pub fn region_ore_data(
        &self,
        region: (i32, i32),
    ) -> (
        std::collections::HashMap<String, Vec<i32>>,
        Option<Vec<i32>>,
        Option<Vec<i32>>,
    ) {
        self.deposits.region_ore_data(region)
    }

    /// Rock-strata maps for a region, generating them when not cached.
    pub fn debug_strata_maps(
        &mut self,
        region_x: i32,
        region_z: i32,
    ) -> crate::rockstrata::RockStrataMaps {
        let rock_strata = &self.rock_strata;
        self.strata_maps
            .entry((region_x, region_z))
            .or_insert_with(|| rock_strata.generate_maps(region_x, region_z))
            .clone()
    }

    /// The loaded tree generators (`/wgen tree`).
    pub fn tree_supplier(&self) -> &TreeSupplier {
        &self.tree_supplier
    }

    /// `strataNoises[i].GenLayer(x, z, size, size)` for every rock stratum.
    pub fn debug_strata_layers(&self, x: i32, z: i32, size: i32) -> Vec<Vec<i32>> {
        self.rock_strata
            .variants
            .iter()
            .map(|variant| {
                variant
                    .generator
                    .as_ref()
                    .map(|generator| generator.gen_layer(x, z, size, size))
                    .unwrap_or_else(|| vec![0; (size * size) as usize])
            })
            .collect()
    }

    /// See [`DepositGenerator::debug_ore_map`].
    pub fn debug_ore_map(&mut self, code: &str, region: (i32, i32)) -> Option<Vec<i32>> {
        self.deposits.debug_ore_map(code, region)
    }

    /// See [`DepositGenerator::debug_vertical_top`].
    pub fn debug_vertical_top(&mut self, region: (i32, i32)) -> Vec<i32> {
        self.deposits.debug_vertical_top(region)
    }

    /// Rock-strata maps currently cached for a region, if any.
    pub fn strata_maps_for(
        &self,
        region_x: i32,
        region_z: i32,
    ) -> Option<&crate::rockstrata::RockStrataMaps> {
        self.strata_maps.get(&(region_x, region_z))
    }

    /// Insert externally loaded rock-strata maps from a save.
    pub fn set_strata_maps(
        &mut self,
        region_x: i32,
        region_z: i32,
        maps: crate::rockstrata::RockStrataMaps,
    ) {
        self.strata_maps.insert((region_x, region_z), maps);
    }

    /// Install the authoritative climate map for cave/deposit climate checks.
    pub fn set_region_climate(&mut self, region_x: i32, region_z: i32, climate: Vec<i32>) {
        self.caves
            .set_climate_map((region_x, region_z), climate.clone());
        self.deposits.set_climate_map((region_x, region_z), climate);
    }

    /// Insert saved ore maps and vertical distortion for one region.
    pub fn set_saved_region_ore_data(
        &mut self,
        region_x: i32,
        region_z: i32,
        ore_maps: &std::collections::HashMap<String, Vec<i32>>,
        vertical_top: Option<Vec<i32>>,
        vertical_bottom: Option<Vec<i32>>,
    ) {
        self.deposits.set_saved_region_data(
            (region_x, region_z),
            ore_maps,
            vertical_top,
            vertical_bottom,
        );
    }

    /// Rock type name (`granite`, `slate`, ...) and the block id of
    /// `rock-<name>`, in vanilla rock-strata order.
    pub fn rock_types(&self) -> &[(String, i32)] {
        &self.rock_types
    }
}

/// An in-memory map of generated columns used while applying passes that read
/// or write neighbouring chunks.
/// Hasher for chunk-coordinate keys. Every worldgen block access goes
/// through a column lookup, so SipHash was a measurable cost. Iteration order
/// of the column map is never relied upon (it was randomised before).
#[derive(Default, Clone, Copy)]
pub struct ChunkKeyHasher(u64);

impl std::hash::Hasher for ChunkKeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.write_u64(i as u32 as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(26) ^ i).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

pub type ColumnMap =
    HashMap<(i32, i32), GeneratedColumn, std::hash::BuildHasherDefault<ChunkKeyHasher>>;

pub struct ColumnWorld<'a> {
    pub columns: ColumnMap,
    pub registry: &'a (dyn BlockRegistry + Sync),
    pub map_size_x: i32,
    pub map_size_y: i32,
    pub map_size_z: i32,
    pub sea_level: i32,
    pub regions: HashMap<(i32, i32), RegionMaps>,
    /// Per-map-region block patch density maps. Vanilla stores these in
    /// `MapRegion.BlockPatchMaps`, so they cannot be shared across regions.
    pub patch_maps_by_region: HashMap<(i32, i32), HashMap<String, PatchMap>>,
    /// Single-region patch maps kept for the comparison harness and tests.
    pub patch_maps: HashMap<String, PatchMap>,
    pub world_seed: i64,
    pub water_block_id: i32,
    pub lake_ice_block_id: i32,
    pub lava_block_id: i32,
    pub rapid_water_block_id: i32,
    pub story_locations: Vec<crate::story::StoryLocation>,
    /// Structure schematic item-code resolver. Set by the server asset layer;
    /// worldgen tests can leave it empty.
    pub item_lookup: Option<std::sync::Arc<dyn Fn(&str) -> Option<i32> + Send + Sync>>,
}

pub(crate) fn schematic_entity_position(data: &str) -> Option<(f64, f64, f64)> {
    let decoded = crate::dungeonmeta::decode_ascii85(data).ok()?;
    let mut offset = 0usize;
    for _ in 0..2 {
        let mut length = 0usize;
        let mut shift = 0;
        loop {
            let byte = *decoded.get(offset)?;
            offset += 1;
            length |= usize::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
            if shift > 28 {
                return None;
            }
        }
        offset = offset.checked_add(length)?;
    }
    offset = offset.checked_add(8)?;
    let (_, tree_len) = vs_treeattr::decode(decoded.get(offset..)?).ok()?;
    offset = offset.checked_add(tree_len)?;
    let x = f64::from_le_bytes(decoded.get(offset..offset + 8)?.try_into().ok()?);
    let y = f64::from_le_bytes(decoded.get(offset + 8..offset + 16)?.try_into().ok()?);
    let z = f64::from_le_bytes(decoded.get(offset + 16..offset + 24)?.try_into().ok()?);
    Some((x, y, z))
}

impl<'a> ColumnWorld<'a> {
    pub fn new(registry: &'a (dyn BlockRegistry + Sync), map_size_y: i32, sea_level: i32) -> Self {
        Self {
            columns: ColumnMap::default(),
            registry,
            map_size_x: 1024000,
            map_size_y,
            map_size_z: 1024000,
            sea_level,
            regions: HashMap::new(),
            patch_maps_by_region: HashMap::new(),
            patch_maps: HashMap::new(),
            world_seed: 0,
            water_block_id: registry.id("water-still-7").unwrap_or(0),
            lake_ice_block_id: registry.id("lakeice").unwrap_or(0),
            lava_block_id: registry.id("lava-still-7").unwrap_or(0),
            rapid_water_block_id: registry.id("rapidwater-still-7").unwrap_or(0),
            story_locations: Vec::new(),
            item_lookup: None,
        }
    }

    pub fn with_item_lookup(
        mut self,
        lookup: std::sync::Arc<dyn Fn(&str) -> Option<i32> + Send + Sync>,
    ) -> Self {
        self.item_lookup = Some(lookup);
        self
    }

    pub fn with_story_locations(mut self, locations: Vec<crate::story::StoryLocation>) -> Self {
        self.story_locations = locations;
        self
    }

    pub fn with_maps(
        mut self,
        map_size_x: i32,
        map_size_z: i32,
        world_seed: i64,
        regions: HashMap<(i32, i32), RegionMaps>,
    ) -> Self {
        self.map_size_x = map_size_x;
        self.map_size_z = map_size_z;
        self.world_seed = world_seed;
        self.regions = regions;
        self
    }

    pub fn region_maps(&self, x: i32, z: i32) -> Option<&RegionMaps> {
        self.regions.get(&(x.div_euclid(512), z.div_euclid(512)))
    }

    /// Replay the writes recorded by one parallel vegetation overlay.
    pub fn apply_chunk_writes(&mut self, writes: crate::chunk_overlay::ChunkWrites) {
        for ((x, y, z), id) in writes.solid {
            if let Some(column) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
                column.set_block(x.rem_euclid(32), y, z.rem_euclid(32), id);
            }
        }
        for ((x, y, z), id) in writes.fluid {
            if let Some(column) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
                column.set_fluid(x.rem_euclid(32), y, z.rem_euclid(32), id);
            }
        }
        for ((x, z), height) in writes.rain_heights {
            if let Some(column) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
                let index = (z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize;
                column.rain_height[index] = height.clamp(0, i32::from(u16::MAX)) as u16;
            }
        }
        for ((x, z), height) in writes.terrain_heights {
            if let Some(column) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
                let index = (z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize;
                column.terrain_height[index] = height.clamp(0, i32::from(u16::MAX)) as u16;
            }
        }
        for (x, y, z, data) in writes.block_entities {
            if let Some(column) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
                column.spawn_block_entity_bytes(x.rem_euclid(32), y, z.rem_euclid(32), &data);
            }
        }
    }

    pub fn insert(&mut self, chunk_x: i32, chunk_z: i32, column: GeneratedColumn) {
        self.columns.insert((chunk_x, chunk_z), column);
    }

    pub fn column(&self, chunk_x: i32, chunk_z: i32) -> Option<&ChunkColumn> {
        self.columns.get(&(chunk_x, chunk_z)).map(|c| &c.column)
    }

    pub fn column_mut(&mut self, chunk_x: i32, chunk_z: i32) -> Option<&mut ChunkColumn> {
        self.columns
            .get_mut(&(chunk_x, chunk_z))
            .map(|c| &mut c.column)
    }

    /// Hide deposits until this column's TerrainFeatures pass. Vanilla
    /// applies a column's deposits immediately before generating that
    /// column's structures, so earlier columns see the pre-deposit blocks.
    pub fn hide_deposits(&mut self, chunk_x: i32, chunk_z: i32) {
        if let Some(column) = self.column_mut(chunk_x, chunk_z) {
            column.deposits_published = false;
            column.deposit_original.clear();
            column.deposit_writes.clear();
        }
    }

    /// Make this column's deposits visible and free the pre-deposit snapshot.
    pub fn publish_deposits(&mut self, chunk_x: i32, chunk_z: i32) {
        if let Some(column) = self.column_mut(chunk_x, chunk_z) {
            // Re-apply this column's final deposit layer. A structure from an
            // earlier TerrainFeatures column may have written into this
            // column; vanilla would run this column's GenDeposits afterwards
            // and therefore the deposit wins.
            let writes = std::mem::take(&mut column.deposit_writes);
            for (index, (solid, fluid)) in writes {
                column.solid[index as usize] = solid;
                column.fluid[index as usize] = fluid;
            }
            column.deposits_published = true;
            column.deposit_original.clear();
        }
    }

    /// Read the current block without applying the unpublished-deposit
    /// visibility snapshot. Used by the deposit callback pass itself.
    pub fn raw_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        if !(0..self.map_size_y).contains(&y) {
            return 0;
        }
        self.column(x.div_euclid(32), z.div_euclid(32))
            .map(|column| column.get_block(x.rem_euclid(32), y, z.rem_euclid(32)))
            .unwrap_or(0)
    }

    pub fn raw_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        if !(0..self.map_size_y).contains(&y) {
            return 0;
        }
        self.column(x.div_euclid(32), z.div_euclid(32))
            .map(|column| column.get_fluid(x.rem_euclid(32), y, z.rem_euclid(32)))
            .unwrap_or(0)
    }

    pub fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        if !(0..self.map_size_y).contains(&y) {
            return 0;
        }
        let Some(column) = self.column(x.div_euclid(32), z.div_euclid(32)) else {
            return 0;
        };
        let index =
            crate::blocklayers::ChunkColumn::index(y, x.rem_euclid(32), z.rem_euclid(32)) as u32;
        if !column.deposits_published {
            if let Some(&(solid, _)) = column.deposit_original.get(&index) {
                return solid;
            }
        }
        column.get_block(x.rem_euclid(32), y, z.rem_euclid(32))
    }

    pub fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        if !(0..self.map_size_y).contains(&y) {
            return 0;
        }
        let Some(column) = self.column(x.div_euclid(32), z.div_euclid(32)) else {
            return 0;
        };
        let index =
            crate::blocklayers::ChunkColumn::index(y, x.rem_euclid(32), z.rem_euclid(32)) as u32;
        if !column.deposits_published {
            if let Some(&(_, fluid)) = column.deposit_original.get(&index) {
                return fluid;
            }
        }
        column.get_fluid(x.rem_euclid(32), y, z.rem_euclid(32))
    }

    pub fn rain_height(&self, x: i32, z: i32) -> i32 {
        self.column(x.div_euclid(32), z.div_euclid(32))
            .map(|c| c.rain_height[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] as i32)
            .unwrap_or(0)
    }

    pub fn set_decor(&mut self, x: i32, y: i32, z: i32, face_and_subposition: i32, id: i32) {
        if let Some(column) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            column.set_decor(
                x.rem_euclid(32),
                y,
                z.rem_euclid(32),
                face_and_subposition,
                id,
            );
        }
    }

    pub fn get_decor(&self, x: i32, y: i32, z: i32, face_and_subposition: i32) -> i32 {
        self.column(x.div_euclid(32), z.div_euclid(32))
            .map(|c| c.get_decor(x.rem_euclid(32), y, z.rem_euclid(32), face_and_subposition))
            .unwrap_or(0)
    }

    pub fn terrain_height(&self, x: i32, z: i32) -> i32 {
        self.column(x.div_euclid(32), z.div_euclid(32))
            .map(|c| c.terrain_height[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] as i32)
            .unwrap_or(0)
    }

    pub fn climate_condition(&self, x: i32, y: i32, z: i32) -> ClimateCondition {
        let Some(region) = self.region_maps(x, z) else {
            return ClimateCondition {
                temperature: 0.0,
                rainfall: 0.0,
                fertility: 0.0,
                forest_density: 0.0,
                shrub_density: 0.0,
                geologic_activity: 0.0,
            };
        };
        let climate = Map2D::new(&region.climate, 20, 2, 16);
        let forest = Map2D::new(&region.forest, 17, 0, 16);
        let shrub = Map2D::new(&region.shrub, 33, 0, 32);
        crate::climate::worldgen_climate_at(
            (x, y, z),
            512,
            self.map_size_y,
            self.sea_level,
            climate,
            forest,
            shrub,
        )
    }

    pub fn climate_corners(&self, chunk_x: i32, chunk_z: i32) -> [i32; 4] {
        let x = chunk_x * 32;
        let z = chunk_z * 32;
        let Some(region) = self.region_maps(x, z) else {
            return [0; 4];
        };
        let map = Map2D::new(&region.climate, 20, 2, 16);
        let rx = chunk_x.rem_euclid(16);
        let rz = chunk_z.rem_euclid(16);
        [
            map.get_unpadded_int(rx, rz),
            map.get_unpadded_int(rx + 1, rz),
            map.get_unpadded_int(rx, rz + 1),
            map.get_unpadded_int(rx + 1, rz + 1),
        ]
    }

    pub fn top_rock_id(&self, x: i32, z: i32) -> i32 {
        self.column(x.div_euclid(32), z.div_euclid(32))
            .map(|c| c.top_rock[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize])
            .unwrap_or(0)
    }

    pub(crate) fn set_solid_id(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if let Some(c) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            c.set_block(x.rem_euclid(32), y, z.rem_euclid(32), id);
        }
    }

    /// `BlockAccessorWorldGenUpdateHeightmap.SetBlock`: update the rain height
    /// map when a block's rain permeability changes. Vegetation, ponds,
    /// rivulets and snow use this accessor in vanilla; structures do not.
    pub fn set_solid_update_heightmap(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if !(0..self.map_size_y).contains(&y) {
            return;
        }
        let lx = x.rem_euclid(32);
        let lz = z.rem_euclid(32);
        let registry = self.registry;
        let old = self.get_solid(x, y, z);
        let old_perm = registry.rain_permeable(old);
        let new_perm = registry.rain_permeable(id);
        let Some(c) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) else {
            return;
        };
        c.set_block(lx, y, lz, id);
        let index = (lz * 32 + lx) as usize;
        if !old_perm && new_perm && c.rain_height[index] as i32 == y && y > 0 {
            let mut yy = y - 1;
            while yy > 0 {
                let fluid = c.get_fluid(lx, yy, lz);
                let below = if fluid != 0 {
                    fluid
                } else {
                    c.get_block(lx, yy, lz)
                };
                if !registry.rain_permeable(below) {
                    break;
                }
                yy -= 1;
            }
            c.rain_height[index] = yy as u16;
        }
        if !new_perm {
            c.rain_height[index] = c.rain_height[index].max(y as u16);
        }
    }

    /// `ModStdWorldGen.UpdateHeightmap`: recompute rain/terrain heights from
    /// the solid layer after a story structure was placed.
    pub fn update_worldgen_heightmap(&mut self, chunk_x: i32, chunk_z: i32) {
        let map_height = self.map_size_y;
        let registry = self.registry;
        let Some(column) = self.column_mut(chunk_x, chunk_z) else {
            return;
        };
        for x in 0..32 {
            for z in 0..32 {
                let mut rain = 0u16;
                let mut terrain = 0u16;
                let mut rain_set = false;
                let mut height_set = false;
                for y in (0..map_height).rev() {
                    let id = column.get_block(x, y, z);
                    if id == 0 {
                        continue;
                    }
                    if !rain_set && !registry.rain_permeable(id) {
                        rain = y as u16;
                        rain_set = true;
                    }
                    if !height_set && registry.side_solid_up(id) {
                        terrain = y as u16;
                        height_set = true;
                    }
                    if rain_set && height_set {
                        break;
                    }
                }
                let index = (z * 32 + x) as usize;
                column.rain_height[index] = rain;
                column.terrain_height[index] = terrain;
            }
        }
    }

    /// `ModStdWorldGen.GenerateGrass` for one chunk column.
    pub fn generate_story_grass(
        &mut self,
        layers: &crate::blocklayers::BlockLayerGenerator,
        chunk_x: i32,
        chunk_z: i32,
    ) {
        let Some(region) = self.region_maps(chunk_x * 32, chunk_z * 32).cloned() else {
            return;
        };
        let Some(entry) = self.columns.get_mut(&(chunk_x, chunk_z)) else {
            return;
        };
        let maps = LayerMaps {
            climate: Map2D::new(&region.climate, 20, 2, 16),
            forest: Map2D::new(&region.forest, 17, 0, 16),
            beach: Map2D::new(&region.beach, 33, 0, 32),
            biome: Map2D::new(&region.biome, 17, 0, 16),
        };
        layers.generate_grass(
            chunk_x,
            chunk_z,
            &mut entry.column,
            &maps,
            &mut entry.grass_rnd,
            self.registry,
        );
    }

    pub(crate) fn set_fluid_id(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if let Some(c) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            c.set_fluid(x.rem_euclid(32), y, z.rem_euclid(32), id);
        }
    }
}

impl PostProcessWorld for ColumnWorld<'_> {
    fn map_size_y(&self) -> i32 {
        self.map_size_y
    }
    fn sea_level(&self) -> i32 {
        self.sea_level
    }
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        ColumnWorld::get_solid(self, x, y, z)
    }
    fn get_occupied(&self, x: i32, y: i32, z: i32) -> i32 {
        let solid = self.get_solid(x, y, z);
        if solid != 0 {
            solid
        } else {
            self.get_fluid(x, y, z)
        }
    }
    fn get_fluid_or_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        let f = self.get_fluid(x, y, z);
        if f != 0 {
            f
        } else {
            self.get_solid(x, y, z)
        }
    }
    fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if let Some(c) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            c.set_block(x.rem_euclid(32), y, z.rem_euclid(32), id);
        }
    }
    fn rain_permeable(&self, id: i32) -> bool {
        self.registry.rain_permeable(id)
    }
    fn side_solid_up(&self, id: i32) -> bool {
        self.registry.side_solid_up(id)
    }
    fn rain_height(&self, x: i32, z: i32) -> i32 {
        ColumnWorld::rain_height(self, x, z)
    }
    fn set_rain_height(&mut self, x: i32, z: i32, y: i32) {
        if let Some(c) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            c.rain_height[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] = y as u16;
        }
    }
    fn worldgen_terrain_height(&self, x: i32, z: i32) -> i32 {
        ColumnWorld::terrain_height(self, x, z)
    }
    fn set_worldgen_terrain_height(&mut self, x: i32, z: i32, y: i32) {
        if let Some(c) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            c.terrain_height[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] = y as u16;
        }
    }
    fn chunk_y_max(&self, chunk_x: i32, chunk_z: i32) -> i32 {
        self.columns
            .get(&(chunk_x, chunk_z))
            .map(|c| c.y_max)
            .unwrap_or(self.map_size_y - 1)
    }
}

impl ColumnGenerator<'_> {
    /// Apply `GenTerraPostProcess` to the centre column. Neighbour columns at
    /// the same stage must already be present in `world`.
    pub fn apply_postprocess<W: crate::postprocess::PostProcessWorld>(
        &self,
        world: &mut W,
        cleaner: &mut crate::postprocess::FloatingBlockCleaner,
        chunk_x: i32,
        chunk_z: i32,
    ) {
        cleaner.process_chunk_column(world, chunk_x, chunk_z);
    }

    /// Apply `GenHotSprings` to the centre column using the locations
    /// recorded by the cave generator in `MapChunk` moddata.
    pub fn apply_hot_springs(&mut self, world: &mut ColumnWorld<'_>, chunk_x: i32, chunk_z: i32) {
        if crate::story::get_blocking_structure_at(
            &self.story_locations,
            chunk_x * 32 + 16,
            chunk_z * 32 + 16,
            crate::storygen::category_hash("hotsprings").unwrap(),
        )
        .is_some()
        {
            return;
        }
        let springs = match world.columns.get(&(chunk_x, chunk_z)) {
            Some(column) if !column.hot_springs.is_empty() => column.hot_springs.clone(),
            _ => return,
        };
        let base_x = chunk_x * 32;
        let base_z = chunk_z * 32;
        let decor_blocks = [
            self.registry.id("hotspringbacteria-87deg").unwrap_or(0),
            self.registry
                .id("hotspringbacteriasmooth-74deg")
                .unwrap_or(0),
            self.registry
                .id("hotspringbacteriasmooth-65deg")
                .unwrap_or(0),
            self.registry
                .id("hotspringbacteriasmooth-55deg")
                .unwrap_or(0),
        ];
        for spring in springs {
            gen_hot_spring(
                world,
                self.registry,
                self.config.block_ids,
                self.config.sea_level,
                self.config.map_size_y,
                base_x,
                base_z,
                spring,
                &decor_blocks,
                &mut self.hot_spring_rng,
            );
        }
    }

    /// Apply `GenDeposits` to the centre column.
    pub fn apply_deposits(&mut self, world: &mut ColumnWorld<'_>, chunk_x: i32, chunk_z: i32) {
        if let Some(column) = world.column_mut(chunk_x, chunk_z) {
            let mut rain_heights = std::collections::HashMap::new();
            rain_heights.insert((chunk_x, chunk_z), column.rain_height.clone());
            self.deposits.apply(
                chunk_x,
                chunk_z,
                column,
                self.registry,
                (
                    chunk_x.div_euclid(REGION_CHUNKS),
                    chunk_z.div_euclid(REGION_CHUNKS),
                ),
                &rain_heights,
            );
        }
    }

    /// Apply `GenPonds` to the centre column.
    pub fn apply_ponds<W: crate::ponds::PondWorld>(
        &self,
        world: &mut W,
        ponds: &mut PondSystem,
        lakebed: &crate::blocklayers::LakeBedLayer,
        chunk_x: i32,
        chunk_z: i32,
    ) {
        if crate::story::get_blocking_structure_at(
            &self.story_locations,
            chunk_x * 32 + 16,
            chunk_z * 32 + 16,
            crate::storygen::category_hash("ponds").unwrap(),
        )
        .is_some()
        {
            return;
        }
        ponds.process_chunk(world, self.registry, lakebed, chunk_x, chunk_z);
    }

    /// Apply `GenRivulets` to the centre column.
    pub fn apply_rivulets<W: crate::rivulets::RivuletWorld>(
        &self,
        world: &mut W,
        rivulets: &mut RivuletSystem,
        chunk_x: i32,
        chunk_z: i32,
    ) {
        rivulets.process_chunk(world, chunk_x, chunk_z);
    }

    /// Apply `GenVegetationAndPatches` to the centre column.
    pub fn apply_vegetation<W: VegetationWorld>(&self, world: &mut W, chunk_x: i32, chunk_z: i32) {
        let Some(region) = world
            .vegetation_region_maps(chunk_x * 32, chunk_z * 32)
            .cloned()
        else {
            return;
        };
        let climate_data = region.climate;
        let forest_data = region.forest;
        let shrub_data = region.shrub;
        let climate_map = Map2D::new(&climate_data, 20, 2, 16);
        let forest_map = Map2D::new(&forest_data, 17, 0, 16);
        let shrub_map = Map2D::new(&shrub_data, 33, 0, 32);
        generate_patches(
            self.config.seed,
            chunk_x,
            chunk_z,
            false,
            &self.patch_config,
            world,
            self.forest_mod,
            climate_map,
            forest_map,
            shrub_map,
            &self.rock_types,
            Some(&self.story_locations),
        );
        let mut rnd = LcgRandom::new(self.config.seed - 87_698);
        generate_shrubs(
            self.config.seed,
            chunk_x,
            chunk_z,
            &self.tree_supplier,
            shrub_map,
            climate_map,
            self.registry,
            &mut rnd,
            world,
            chunk_x * 32,
            chunk_z * 32,
            self.forest_mod,
            Some(&self.story_locations),
        );
        let center = world.vegetation_column(chunk_x, chunk_z).cloned();
        if let Some(center) = center {
            generate_trees(
                self.config.seed,
                chunk_x,
                chunk_z,
                &center,
                forest_map,
                climate_map,
                &self.tree_supplier,
                self.registry,
                &mut rnd,
                self.forest_mod,
                world,
                chunk_x * 32,
                chunk_z * 32,
                Some(&self.forest_floor),
                Some(&self.story_locations),
            );
        }
        generate_patches(
            self.config.seed,
            chunk_x,
            chunk_z,
            true,
            &self.patch_config,
            world,
            self.forest_mod,
            climate_map,
            forest_map,
            shrub_map,
            &self.rock_types,
            Some(&self.story_locations),
        );
    }
}

/// Helpers for the map-region coordinates of a chunk.
pub fn region_of(chunk_x: i32, chunk_z: i32) -> (i32, i32) {
    (
        chunk_x.div_euclid(REGION_CHUNKS),
        chunk_z.div_euclid(REGION_CHUNKS),
    )
}

pub fn chunk_base(chunk_coordinate: i32) -> i32 {
    chunk_coordinate * CHUNK_SIZE
}

impl crate::patches::PatchWorld for ColumnWorld<'_> {
    fn map_size_y(&self) -> i32 {
        self.map_size_y
    }
    fn sea_level(&self) -> i32 {
        self.sea_level
    }
    fn get_block(&self, x: i32, y: i32, z: i32) -> i32 {
        ColumnWorld::get_solid(self, x, y, z)
    }
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        ColumnWorld::get_fluid(self, x, y, z)
    }
    fn set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.set_solid_update_heightmap(x, y, z, id);
    }
    fn is_valid_pos(&self, x: i32, y: i32, z: i32) -> bool {
        x >= 0
            && y >= 0
            && z >= 0
            && x < self.map_size_x
            && y < self.map_size_y
            && z < self.map_size_z
    }
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.columns.contains_key(&(chunk_x, chunk_z))
    }
    fn rain_height(&self, x: i32, z: i32) -> i32 {
        ColumnWorld::rain_height(self, x, z)
    }
    fn terrain_height(&self, x: i32, z: i32) -> i32 {
        ColumnWorld::terrain_height(self, x, z)
    }
    fn patch_density(&self, map_code: &str, x: i32, z: i32) -> i32 {
        let region = (x.div_euclid(512), z.div_euclid(512));
        let map = self
            .patch_maps_by_region
            .get(&region)
            .and_then(|maps| maps.get(map_code))
            .or_else(|| self.patch_maps.get(map_code));
        let Some(map) = map else {
            return 0;
        };
        let lx = x.rem_euclid(512);
        let lz = z.rem_euclid(512);
        let noise = 16.0f32;
        let px = (lx as f32 / 512.0 * noise).clamp(0.0, noise - 1.0);
        let pz = (lz as f32 / 512.0 * noise).clamp(0.0, noise - 1.0);
        let m = Map2D::new(&map.data, map.size, map.pad, 16);
        m.get_unpadded_color_lerped(px, pz)
    }
    fn block_code(&self, id: i32) -> Option<&str> {
        self.registry.code(id)
    }
    fn block_id(&self, code: &str) -> Option<i32> {
        self.registry.id(code)
    }

    fn blocks_matching(&self, pattern: &str) -> Vec<i32> {
        self.registry.blocks_matching(pattern)
    }
    fn replaceable(&self, id: i32) -> i32 {
        self.registry.replaceable(id)
    }
    fn fertility(&self, id: i32) -> i32 {
        self.registry.fertility(id)
    }
    fn side_solid_up(&self, id: i32) -> bool {
        self.registry.side_solid_up(id)
    }
    fn side_solid(&self, id: i32, face: usize) -> bool {
        self.registry.side_solid(id, face)
    }
    fn spawn_block_entity(&mut self, x: i32, y: i32, z: i32, data: &[u8]) {
        let column = self.column_mut(x.div_euclid(32), z.div_euclid(32));
        if let Some(column) = column {
            column.spawn_block_entity_bytes(x.rem_euclid(32), y, z.rem_euclid(32), data);
        }
    }
    fn fluid_code(&self, id: i32) -> Option<&str> {
        self.registry.fluid_code(id)
    }
    fn block_material(&self, id: i32) -> i32 {
        self.registry.material(id)
    }
    fn climate_condition(&self, x: i32, y: i32, z: i32) -> ClimateCondition {
        ColumnWorld::climate_condition(self, x, y, z)
    }
    fn world_seed(&self) -> i64 {
        self.world_seed
    }
}

impl crate::treegen::TreeWorld for ColumnWorld<'_> {
    fn tree_get_block(&self, x: i32, y: i32, z: i32) -> i32 {
        ColumnWorld::get_solid(self, x, y, z)
    }
    fn tree_set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        <ColumnWorld as crate::patches::PatchWorld>::set_block(self, x, y, z, id);
    }
    fn tree_map_size(&self) -> (i32, i32, i32) {
        (self.map_size_x, self.map_size_y, self.map_size_z)
    }
    fn tree_get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        ColumnWorld::get_fluid(self, x, y, z)
    }
    fn tree_rain_height(&self, x: i32, z: i32) -> i32 {
        ColumnWorld::rain_height(self, x, z)
    }
    fn tree_is_side_solid(&self, x: i32, y: i32, z: i32, face: i32) -> bool {
        let id = ColumnWorld::get_solid(self, x, y, z);
        self.registry.side_solid(id, face as usize)
    }
}

impl crate::ponds::PondWorld for ColumnWorld<'_> {
    fn map_size_y(&self) -> i32 {
        self.map_size_y
    }
    fn sea_level(&self) -> i32 {
        self.sea_level
    }
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.columns.contains_key(&(chunk_x, chunk_z))
    }
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        ColumnWorld::get_solid(self, x, y, z)
    }
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        ColumnWorld::get_fluid(self, x, y, z)
    }
    fn set_solid_air(&mut self, x: i32, y: i32, z: i32) {
        self.set_solid_id(x, y, z, 0);
    }
    fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.set_solid_id(x, y, z, id);
    }
    fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.set_fluid_id(x, y, z, id);
    }
    fn rain_height(&self, x: i32, z: i32) -> i32 {
        ColumnWorld::rain_height(self, x, z)
    }
    fn set_rain_height(&mut self, x: i32, z: i32, y: i32) {
        if let Some(c) = self.column_mut(x.div_euclid(32), z.div_euclid(32)) {
            c.rain_height[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] = y as u16;
        }
    }
    fn worldgen_terrain_height(&self, x: i32, z: i32) -> i32 {
        ColumnWorld::terrain_height(self, x, z)
    }
    fn top_rock_id(&self, x: i32, z: i32) -> i32 {
        ColumnWorld::top_rock_id(self, x, z)
    }
    fn climate_corners(&self, chunk_x: i32, chunk_z: i32) -> [i32; 4] {
        ColumnWorld::climate_corners(self, chunk_x, chunk_z)
    }
    fn water_block_id(&self) -> i32 {
        self.water_block_id
    }
    fn lake_ice_block_id(&self) -> i32 {
        self.lake_ice_block_id
    }
    fn block_material(&self, id: i32) -> i32 {
        self.registry.material(id)
    }
    fn block_is_liquid(&self, id: i32) -> bool {
        self.registry.is_liquid(id)
    }
    fn liquid_barrier(&self, id: i32, face: usize, _x: i32, _y: i32, _z: i32) -> f32 {
        if self.registry.side_solid(id, face) {
            1.0
        } else {
            0.0
        }
    }
}

impl crate::rivulets::RivuletWorld for ColumnWorld<'_> {
    fn map_size_y(&self) -> i32 {
        self.map_size_y
    }
    fn sea_level(&self) -> i32 {
        self.sea_level
    }
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.columns.contains_key(&(chunk_x, chunk_z))
    }
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        ColumnWorld::get_solid(self, x, y, z)
    }
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        ColumnWorld::get_fluid(self, x, y, z)
    }
    fn set_solid_air(&mut self, x: i32, y: i32, z: i32) {
        self.set_solid_id(x, y, z, 0);
    }
    fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.set_fluid_id(x, y, z, id);
    }
    fn terrain_height(&self, x: i32, z: i32) -> i32 {
        ColumnWorld::terrain_height(self, x, z)
    }
    fn climate_corners(&self, chunk_x: i32, chunk_z: i32) -> [i32; 4] {
        ColumnWorld::climate_corners(self, chunk_x, chunk_z)
    }
    fn block_material(&self, id: i32) -> i32 {
        self.registry.material(id)
    }
    fn rivulet_structure_at(&self, x: i32, z: i32) -> bool {
        crate::story::get_blocking_structure_at(
            &self.story_locations,
            x,
            z,
            crate::storygen::category_hash("rivulets").unwrap(),
        )
        .is_some()
    }
    fn side_solid_all(&self, id: i32) -> bool {
        self.registry.side_solid_all(id)
    }
    fn water_block_id(&self) -> i32 {
        self.water_block_id
    }
    fn rapid_water_block_id(&self) -> i32 {
        self.rapid_water_block_id
    }
    fn lava_block_id(&self) -> i32 {
        self.lava_block_id
    }
}

/// Port of `GenHotSprings.genHotspring`.
#[allow(clippy::too_many_arguments)]
fn gen_hot_spring(
    world: &mut ColumnWorld<'_>,
    registry: &dyn BlockRegistry,
    ids: GeneratorBlockIds,
    sea_level: i32,
    map_size_y: i32,
    base_x: i32,
    base_z: i32,
    spring: crate::caves::HotSpring,
    decor_blocks: &[i32; 4],
    rnd: &mut DotNetRandom,
) {
    let double_rad = 2.0 * spring.hor_radius as f64;
    let mindx = ((spring.x as f64 - double_rad).clamp(-32.0, 63.0)) as i32;
    let maxdx = ((spring.x as f64 + double_rad + 1.0).clamp(-32.0, 63.0)) as i32;
    let mindz = ((spring.z as f64 - double_rad).clamp(-32.0, 63.0)) as i32;
    let maxdz = ((spring.z as f64 + double_rad + 1.0).clamp(-32.0, 63.0)) as i32;
    let h_radius_sq = double_rad * double_rad;
    let mut min_surface_y = 99999i32;
    let mut max_surface_y = 0i32;
    let mut checks = 0i64;
    let mut sum = 0i64;
    let mut lake_here = false;
    for lx in mindx..=maxdx {
        let xdist_rel = ((lx - spring.x) * (lx - spring.x)) as f64 / h_radius_sq;
        for lz in mindz..=maxdz {
            let zdist_rel = ((lz - spring.z) * (lz - spring.z)) as f64 / h_radius_sq;
            if xdist_rel + zdist_rel < 1.0 {
                let x = base_x + lx;
                let z = base_z + lz;
                if !has_column(world, x, z) {
                    return;
                }
                let surface_y = world.terrain_height(x, z);
                min_surface_y = min_surface_y.min(surface_y);
                max_surface_y = max_surface_y.max(surface_y);
                checks += 1;
                sum += surface_y as i64;
                let fluid = world.get_fluid(x, surface_y + 1, z);
                let boiling = registry
                    .code(fluid)
                    .map(|code| {
                        code.split_once(':')
                            .map(|(_, p)| p)
                            .unwrap_or(code)
                            .starts_with("boilingwater")
                    })
                    .unwrap_or(false);
                lake_here |= fluid != 0 && !boiling;
            }
        }
    }
    if checks == 0 {
        return;
    }
    let avg_surface_y = (sum as f64 / checks as f64).round_ties_even() as i32;
    let surface_roughness = max_surface_y - min_surface_y;
    if lake_here
        || surface_roughness >= 4
        || min_surface_y < sea_level + 1
        || (min_surface_y as f32) > map_size_y as f32 * 0.88
    {
        return;
    }
    for i in mindx..=maxdx {
        let xdist_rel = ((i - spring.x) * (i - spring.x)) as f64 / h_radius_sq;
        for j in mindz..=maxdz {
            let zdist_rel = ((j - spring.z) * (j - spring.z)) as f64 / h_radius_sq;
            let xzdist = xdist_rel + zdist_rel;
            if xzdist < 1.0 {
                gen_hot_spring_column(
                    world,
                    registry,
                    ids,
                    base_x + i,
                    avg_surface_y,
                    base_z + j,
                    xzdist,
                    decor_blocks,
                    rnd,
                );
            }
        }
    }
}

fn has_column(world: &ColumnWorld<'_>, x: i32, z: i32) -> bool {
    world
        .columns
        .contains_key(&(x.div_euclid(32), z.div_euclid(32)))
}

/// Port of `GenHotSprings.genhotSpringColumn`.
#[allow(clippy::too_many_arguments)]
fn gen_hot_spring_column(
    world: &mut ColumnWorld<'_>,
    registry: &dyn BlockRegistry,
    ids: GeneratorBlockIds,
    posx: i32,
    posy: i32,
    posz: i32,
    xzdist: f64,
    decor_blocks: &[i32; 4],
    rnd: &mut DotNetRandom,
) {
    if !has_column(world, posx, posz) {
        return;
    }
    let mut posy = posy;
    let surface_y = world.terrain_height(posx, posz);
    let xzdist = xzdist + (rnd.next_double() / 6.0 - 1.0 / 12.0) * 0.5;
    let here_fluid = world.get_fluid(posx, posy, posz);
    let here_decor = world.get_decor(posx, posy, posz, 4);
    let decor_block_index = (xzdist * 10.0).max(1.0) as i32;
    let mut decor_block = if decor_block_index < 4 {
        Some(decor_blocks[decor_block_index as usize])
    } else {
        None
    };
    for i in 0..(3.min(decor_block_index)) {
        if decor_blocks[i as usize] == here_decor {
            decor_block = Some(decor_blocks[i as usize]);
            break;
        }
    }
    if here_fluid != 0 {
        return;
    }
    let mut gravel_placed = false;
    if rnd.next_double() > xzdist - 0.4 {
        prepare_hot_spring_base(world, ids, posx, posy, posz, surface_y, true, decor_block);
        world.set_solid_id(posx, posy, posz, ids.sludgy_gravel);
        gravel_placed = true;
    }
    if xzdist < 0.1 {
        prepare_hot_spring_base(world, ids, posx, posy, posz, surface_y, false, None);
        world.set_solid_id(posx, posy, posz, 0);
        world.set_fluid_id(posx, posy, posz, ids.boiling_water);
        world.set_decor(posx, posy - 1, posz, 4, decor_blocks[0]);
    } else if let Some(decor) = decor_block {
        prepare_hot_spring_base(world, ids, posx, posy, posz, surface_y, true, Some(decor));
        let upblock = world.get_solid(posx, posy + 1, posz);
        if registry.side_solid(world.get_solid(posx, posy + 2, posz), 4) {
            posy += 2;
        } else if registry.side_solid(upblock, 4) {
            posy += 1;
        }
        world.set_decor(posx, posy, posz, 4, decor);
    } else if xzdist < 0.8 && !gravel_placed {
        prepare_hot_spring_base(world, ids, posx, posy, posz, surface_y, true, None);
    }
}

/// Port of `GenHotSprings.prepareHotSpringBase`.
fn prepare_hot_spring_base(
    world: &mut ColumnWorld<'_>,
    ids: GeneratorBlockIds,
    posx: i32,
    posy: i32,
    posz: i32,
    surface_y: i32,
    prevent_liquid_spill: bool,
    side_decor: Option<i32>,
) {
    for y in posy + 1..=surface_y + 1 {
        let block = world.get_solid(posx, y, posz);
        let fluid = world.get_fluid(posx, y, posz);
        if prevent_liquid_spill && (block == ids.sludgy_gravel || fluid == ids.boiling_water) {
            break;
        }
        world.set_solid_id(posx, y, posz, 0);
        world.set_fluid_id(posx, y, posz, 0);
        world.set_decor(posx, y, posz, 4, 0);
        for (dx, dz) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
            let nx = posx + dx;
            let nz = posz + dz;
            if world.get_fluid(nx, y, nz) != 0 {
                world.set_decor(nx, y - 1, nz, 4, 0);
                world.set_solid_id(nx, y, nz, ids.sludgy_gravel);
                if let Some(decor) = side_decor {
                    world.set_decor(nx, y, nz, 4, decor);
                }
            }
        }
    }
    if let Some(column) = world.column_mut(posx.div_euclid(32), posz.div_euclid(32)) {
        let index = (posz.rem_euclid(32) * 32 + posx.rem_euclid(32)) as usize;
        column.rain_height[index] = posy as u16;
        column.terrain_height[index] = posy as u16;
    }
    for y in (posy - 2)..=posy {
        world.set_decor(posx, y, posz, 4, 0);
        world.set_solid_id(posx, y, posz, ids.sludgy_gravel);
    }
}
