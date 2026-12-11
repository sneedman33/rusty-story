//! Port of vanilla `GenDeposits` and the disc/child deposit generators.
//!
//! This module covers the vanilla generator families (`disc-followsurface`,
//! `disc-followsealevel`, `disc-anywhere`, `disc-followsurfacebelow` and
//! `childdeposit-pointcloud`). It keeps the exact vanilla RNG order and
//! per-column placement logic.

use crate::fastmath::FloorI32;
use std::collections::HashMap;

use rustc_hash::FxHashMap;

use serde::Deserialize;
use serde_json::Value;

use crate::blocklayers::{BlockRegistry, ChunkColumn, Map2D};
use crate::climate::{
    generate_climate_map, get_rain_fall, get_scaled_adjusted_temperature_float, ClimateConfig,
};
use crate::distributions::NatFloat;
use crate::noise::{LcgRandom, NormalizedSimplexNoise};
use crate::oremap::{generate_ore_map, generate_vertical_distort};

/// Side length of a saved `MapRegion.OreMaps` entry (`512 / 16 + 1`).
const ORE_MAP_SIZE: usize = 33;

const DEPOSIT_CHUNK_RANGE: i32 = 3;
const REGION_SIZE: i32 = 512;
const REGION_CHUNK_SIZE: i32 = 16;
const ORE_MAP_SCALE: i32 = 16;
const DEPOSIT_VERTICAL_DISTORT_SCALE: i32 = 2;
const SEA_LEVEL: i32 = 110;

#[derive(Debug, Clone, Deserialize)]
pub struct DepositsFile {
    #[serde(rename = "chanceMultiplier", default = "default_one")]
    pub chance_multiplier: f32,
    pub variants: Vec<DepositVariantJson>,
}

fn default_one() -> f32 {
    1.0
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DepositVariantJson {
    pub code: String,
    #[serde(default)]
    pub tries_per_chunk: f32,
    pub generator: String,
    #[serde(default)]
    pub with_ore_map: bool,
    #[serde(default = "default_one")]
    pub ore_map_scale: f32,
    #[serde(default = "default_one")]
    pub ore_map_contrast: f32,
    #[serde(default)]
    pub ore_map_sub: f32,
    #[serde(default)]
    pub with_block_callback: bool,
    #[serde(default)]
    pub handbook_page_code: Option<String>,
    #[serde(default = "default_true")]
    pub scale_with_worldheight: bool,
    #[serde(default)]
    pub attributes: Value,
    #[serde(default)]
    pub climate: Option<ClimateConditions>,
    #[serde(default)]
    pub child_deposits: Option<Vec<DepositVariantJson>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClimateConditions {
    #[serde(default = "default_min_temp")]
    pub min_temp: f32,
    #[serde(default = "default_max_temp")]
    pub max_temp: f32,
    #[serde(default)]
    pub min_rain: f32,
    #[serde(default = "default_one")]
    pub max_rain: f32,
    #[serde(default)]
    pub min_y: f32,
    #[serde(default = "default_two")]
    pub max_y: f32,
}

fn default_min_temp() -> f32 {
    -50.0
}
fn default_max_temp() -> f32 {
    50.0
}
fn default_two() -> f32 {
    2.0
}

#[derive(Debug, Clone, Default)]
struct DepositBlockTemplate {
    code: String,
    name: Option<String>,
    allowed_variants: Option<Vec<String>>,
    allowed_variants_by_in_block: Option<HashMap<String, Vec<String>>>,
}

#[derive(Debug, Clone, Default)]
struct ResolvedDepositBlock {
    blocks: Vec<i32>,
    max_grade: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GeneratorKind {
    FollowSurface,
    FollowSealevel,
    Anywhere,
    FollowSurfaceBelow,
    Alluvial,
    Child,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GradeDistribution {
    Random,
    RandomPlusDepthBonus,
}

#[derive(Debug, Clone)]
struct DiscAttributes {
    in_block: DepositBlockTemplate,
    place_block: DepositBlockTemplate,
    surface_block: Option<DepositBlockTemplate>,
    radius: NatFloat,
    thickness: NatFloat,
    depth: NatFloat,
    y_pos_rel: NatFloat,
    surface_block_chance: f32,
    gen_surface_block_chance: f32,
    ignore_parent_test_per_block: bool,
    max_y_roughness: i32,
    with_last_layer_block_callback: bool,
    grade_distribution: GradeDistribution,
    random_tries: NatFloat,
}

impl Default for DiscAttributes {
    fn default() -> Self {
        Self {
            in_block: DepositBlockTemplate::default(),
            place_block: DepositBlockTemplate::default(),
            surface_block: None,
            radius: NatFloat::uniform(10.0, 0.0),
            thickness: NatFloat::uniform(1.0, 0.0),
            depth: NatFloat::uniform(1.0, 0.0),
            y_pos_rel: NatFloat::default(),
            surface_block_chance: 0.05,
            gen_surface_block_chance: 1.0,
            ignore_parent_test_per_block: false,
            max_y_roughness: 999,
            with_last_layer_block_callback: false,
            grade_distribution: GradeDistribution::Random,
            random_tries: NatFloat::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedDepositVariant {
    pub code: String,
    pub tries_per_chunk: f32,
    with_ore_map: bool,
    ore_map_scale: f32,
    ore_map_contrast: f32,
    ore_map_sub: f32,
    with_block_callback: bool,
    pub handbook_page_code: Option<String>,
    scale_with_worldheight: bool,
    generator: GeneratorKind,
    climate: Option<ClimateConditions>,
    attributes: DiscAttributes,
    place_by_in_block: HashMap<i32, ResolvedDepositBlock>,
    surface_by_in_block: HashMap<i32, ResolvedDepositBlock>,
    in_blocks: Vec<i32>,
    children: Vec<ResolvedDepositVariant>,
    parent_code: Option<String>,
    place_below_block: Option<i32>,
}

#[derive(Debug, Clone)]
struct PendingSubDeposit {
    pos: (i32, i32, i32),
    parent_chunk: (i32, i32),
    variant: ResolvedDepositVariant,
}

pub struct DepositGenerator {
    seed: i64,
    world_height: i32,
    chance_multiplier: f32,
    variants: Vec<ResolvedDepositVariant>,
    deposit_rand: LcgRandom,
    propick_rand: LcgRandom,
    distort_noise: NormalizedSimplexNoise,
    /// `distort_noise` at (x/3, z/3) for the columns of one chunk. Many
    /// deposits overlap the same chunk, and the value depends only on the
    /// column, so each column is evaluated once. NaN marks unfilled slots.
    distort_cache: Box<[f64; 1024]>,
    distort_cache_chunk: Option<(i32, i32)>,
    climate_config: ClimateConfig,
    climate_cache: FxHashMap<(i32, i32), Vec<i32>>,
    /// Ore maps per region, then per deposit code, so lookups by `&str`
    /// need no allocation.
    ore_map_cache: FxHashMap<(i32, i32), FxHashMap<String, Vec<i32>>>,
    /// Vertical distort maps per region: (top, bottom).
    vertical_maps: FxHashMap<(i32, i32), (Vec<i32>, Vec<i32>)>,
}

impl DepositGenerator {
    pub fn new(
        file: &DepositsFile,
        seed: i64,
        world_height: i32,
        registry: &dyn BlockRegistry,
        climate_config: ClimateConfig,
    ) -> Self {
        let distort_noise = NormalizedSimplexNoise::from_default_octaves(
            3,
            0.10000000149011612,
            0.8999999761581421,
            1,
        );
        let mut generator = Self {
            seed,
            world_height,
            chance_multiplier: file.chance_multiplier,
            variants: Vec::new(),
            deposit_rand: LcgRandom::new(seed + 34_613),
            propick_rand: LcgRandom::new(seed + 34_613),
            distort_noise,
            distort_cache: Box::new([f64::NAN; 1024]),
            distort_cache_chunk: None,
            climate_config,
            climate_cache: FxHashMap::default(),
            ore_map_cache: FxHashMap::default(),
            vertical_maps: FxHashMap::default(),
        };
        generator.variants = file
            .variants
            .iter()
            .map(|variant| generator.resolve_variant(variant, registry, None))
            .collect();
        generator
    }

    /// Drop cached region maps outside the active region window.
    pub fn retain_regions(&mut self, min_rx: i32, max_rx: i32, min_rz: i32, max_rz: i32) {
        let keep = |rx: i32, rz: i32| rx >= min_rx && rx <= max_rx && rz >= min_rz && rz <= max_rz;
        self.climate_cache.retain(|(rx, rz), _| keep(*rx, *rz));
        self.ore_map_cache.retain(|(rx, rz), _| keep(*rx, *rz));
        self.vertical_maps.retain(|(rx, rz), _| keep(*rx, *rz));
    }

    /// Use the region's authoritative climate map for deposit climate checks.
    pub fn set_climate_map(&mut self, region: (i32, i32), climate: Vec<i32>) {
        self.climate_cache.insert(region, climate);
    }

    /// Replace generated ore/distorion maps with a save's persisted region
    /// data. Vanilla reuses `MapRegion.OreMaps` and the two vertical distort
    /// maps for every chunk generated later in that region.
    pub fn set_saved_region_data(
        &mut self,
        region: (i32, i32),
        ore_maps: &HashMap<String, Vec<i32>>,
        vertical_top: Option<Vec<i32>>,
        vertical_bottom: Option<Vec<i32>>,
    ) {
        for (code, data) in ore_maps {
            if data.len() == ORE_MAP_SIZE * ORE_MAP_SIZE {
                self.ore_map_cache
                    .entry(region)
                    .or_default()
                    .insert(code.clone(), data.clone());
            }
        }
        // Vanilla saves both maps together; a region missing either is
        // regenerated as a pair on first use.
        if let (Some(top), Some(bottom)) = (vertical_top, vertical_bottom) {
            self.vertical_maps.insert(region, (top, bottom));
        }
    }

    /// `MapRegion.OreMaps[code]` (33x33, bottom-right padding 1) for a
    /// region, generated on demand like vanilla's region pass. `None` when
    /// no variant (or child variant) with that code has an ore map.
    pub fn debug_ore_map(&mut self, code: &str, region: (i32, i32)) -> Option<Vec<i32>> {
        fn find<'v>(
            variants: &'v [ResolvedDepositVariant],
            code: &str,
        ) -> Option<&'v ResolvedDepositVariant> {
            variants.iter().find_map(|variant| {
                if variant.code == code && variant.with_ore_map {
                    Some(variant)
                } else {
                    find(&variant.children, code)
                }
            })
        }
        let variant = find(&self.variants, code)?;
        let (scale, contrast, sub) = (
            variant.ore_map_scale,
            variant.ore_map_contrast,
            variant.ore_map_sub,
        );
        let seed = self.seed;
        Some(
            Self::cached_ore_map(&mut self.ore_map_cache, region, code, || {
                generate_ore_map(seed, code, scale, contrast, sub, region.0, region.1)
            })
            .clone(),
        )
    }

    /// `MapRegion.OreMapVerticalDistortTop` (260x260, padding 2).
    pub fn debug_vertical_top(&mut self, region: (i32, i32)) -> Vec<i32> {
        self.vertical_map(region).0.clone()
    }

    /// Ore and vertical-distortion maps cached for one region.
    pub fn region_ore_data(
        &self,
        region: (i32, i32),
    ) -> (
        HashMap<String, Vec<i32>>,
        Option<Vec<i32>>,
        Option<Vec<i32>>,
    ) {
        let ore: HashMap<String, Vec<i32>> = self
            .ore_map_cache
            .get(&region)
            .map(|maps| maps.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let vertical = self.vertical_maps.get(&region);
        (
            ore,
            vertical.map(|(top, _)| top.clone()),
            vertical.map(|(_, bottom)| bottom.clone()),
        )
    }

    fn resolve_variant(
        &self,
        json: &DepositVariantJson,
        registry: &dyn BlockRegistry,
        parent: Option<(&DepositVariantJson, &HashMap<i32, ResolvedDepositBlock>)>,
    ) -> ResolvedDepositVariant {
        let generator = match json.generator.as_str() {
            "disc-followsurface" => GeneratorKind::FollowSurface,
            "disc-followsealevel" => GeneratorKind::FollowSealevel,
            "disc-anywhere" => GeneratorKind::Anywhere,
            "disc-followsurfacebelow" => GeneratorKind::FollowSurfaceBelow,
            "disc-alluvialdeposit" => GeneratorKind::Alluvial,
            "childdeposit-pointcloud" => GeneratorKind::Child,
            _ => GeneratorKind::FollowSurface,
        };
        let mut attrs = parse_attributes(&json.attributes);
        match generator {
            GeneratorKind::FollowSealevel => {
                attrs.y_pos_rel.avg *= SEA_LEVEL as f32;
                attrs.y_pos_rel.var *= SEA_LEVEL as f32;
            }
            GeneratorKind::Anywhere => {
                attrs.y_pos_rel.avg *= self.world_height as f32;
                attrs.y_pos_rel.var *= self.world_height as f32;
            }
            _ => {}
        }
        let mut place_by_in_block = HashMap::new();
        let mut surface_by_in_block = HashMap::new();
        let mut in_blocks = Vec::new();
        if generator != GeneratorKind::Child {
            let in_codes = registry.blocks_matching(&attrs.in_block.code);
            for in_id in in_codes {
                let Some(in_code) = registry.code(in_id) else {
                    continue;
                };
                if let Some(allowed) = &attrs.in_block.allowed_variants {
                    if !wildcard_match_variants(&attrs.in_block.code, in_code, allowed) {
                        continue;
                    }
                }
                if let Some(by_in) = &attrs.in_block.allowed_variants_by_in_block {
                    if !by_in.contains_key(in_code) {
                        continue;
                    }
                }
                in_blocks.push(in_id);
                let key = attrs.in_block.name.clone().unwrap_or_default();
                let value = wildcard_value(&attrs.in_block.code, in_code).unwrap_or_default();
                let resolved =
                    resolve_deposit_block(&attrs.place_block, registry, in_id, &key, &value);
                if !resolved.blocks.is_empty() {
                    place_by_in_block.insert(in_id, resolved);
                }
                if let Some(surface) = &attrs.surface_block {
                    let resolved = resolve_deposit_block(surface, registry, in_id, &key, &value);
                    if !resolved.blocks.is_empty() {
                        surface_by_in_block.insert(in_id, resolved);
                    }
                }
            }
        } else if let Some((parent_json, parent_places)) = parent {
            // `ChildDepositGenerator.ResolveAdd` is called for every block in
            // the parent's resolved `PlaceBlock.Blocks`, so the child map is
            // keyed by the parent *ore* blocks, not by the host rock.
            let parent_attrs = parse_attributes(&parent_json.attributes);
            let key = parent_attrs.in_block.name.clone().unwrap_or_default();
            for (parent_in_id, parent_resolved) in parent_places {
                let Some(parent_in_code) = registry.code(*parent_in_id) else {
                    continue;
                };
                let value =
                    wildcard_value(&parent_attrs.in_block.code, parent_in_code).unwrap_or_default();
                for parent_place_id in &parent_resolved.blocks {
                    let resolved = resolve_deposit_block(
                        &attrs.place_block,
                        registry,
                        *parent_place_id,
                        &key,
                        &value,
                    );
                    if !resolved.blocks.is_empty() {
                        place_by_in_block.insert(*parent_place_id, resolved);
                    }
                    if let Some(surface) = &attrs.surface_block {
                        let resolved = resolve_deposit_block(
                            surface,
                            registry,
                            *parent_place_id,
                            &key,
                            &value,
                        );
                        if !resolved.blocks.is_empty() {
                            surface_by_in_block.insert(*parent_place_id, resolved);
                        }
                    }
                }
            }
        }
        let children = json
            .child_deposits
            .as_ref()
            .map(|children| {
                children
                    .iter()
                    .map(|child| {
                        self.resolve_variant(child, registry, Some((json, &place_by_in_block)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        ResolvedDepositVariant {
            code: json.code.clone(),
            tries_per_chunk: json.tries_per_chunk,
            with_ore_map: json.with_ore_map,
            ore_map_scale: json.ore_map_scale,
            ore_map_contrast: json.ore_map_contrast,
            ore_map_sub: json.ore_map_sub,
            with_block_callback: json.with_block_callback,
            handbook_page_code: json.handbook_page_code.clone(),
            scale_with_worldheight: json.scale_with_worldheight,
            generator,
            climate: json.climate.clone(),
            attributes: attrs,
            place_by_in_block,
            surface_by_in_block,
            in_blocks,
            children,
            parent_code: parent.map(|p| p.0.code.clone()),
            place_below_block: matches!(json.code.as_str(), "peat" | "clay")
                .then(|| registry.id("soil-low-none"))
                .flatten(),
        }
    }

    pub fn apply(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
        column: &mut ChunkColumn,
        registry: &dyn BlockRegistry,
        target_region: (i32, i32),
        rain_heights: &HashMap<(i32, i32), Vec<u16>>,
    ) {
        for dx in -DEPOSIT_CHUNK_RANGE..=DEPOSIT_CHUNK_RANGE {
            for dz in -DEPOSIT_CHUNK_RANGE..=DEPOSIT_CHUNK_RANGE {
                let mut chunk_rand = LcgRandom::new(self.seed);
                chunk_rand.init_position_seed(chunk_x + dx, chunk_z + dz);
                self.generate_partial(
                    chunk_x,
                    chunk_z,
                    dx,
                    dz,
                    column,
                    registry,
                    target_region,
                    rain_heights,
                    &mut chunk_rand,
                );
            }
        }
    }

    /// `GenDeposits.GeneratePartial` for deposits seeded in chunk
    /// `(chunk_x + dx, chunk_z + dz)`, with a caller-owned `chunkRand`.
    #[allow(clippy::too_many_arguments)]
    pub fn generate_partial(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
        dx: i32,
        dz: i32,
        column: &mut ChunkColumn,
        registry: &dyn BlockRegistry,
        target_region: (i32, i32),
        rain_heights: &HashMap<(i32, i32), Vec<u16>>,
        chunk_rand: &mut LcgRandom,
    ) {
        let scale_adjust = self.world_height as f32 / 256.0;
        {
            {
                let from_chunk_x = chunk_x + dx;
                let from_chunk_z = chunk_z + dz;
                let from_base_x = from_chunk_x * 32;
                let from_base_z = from_chunk_z * 32;
                let source_rain = rain_heights
                    .get(&(from_chunk_x, from_chunk_z))
                    .map(Vec::as_slice);
                let mut pending = Vec::new();
                // Borrow the variants out of `self` so each attempt can run
                // against them in place. Only the sampled distributions are
                // mutated by an attempt (Dirac NatFloats zero themselves after
                // the first draw), so they are snapshotted and restored instead
                // of deep-cloning the whole variant per attempt.
                let mut variants = std::mem::take(&mut self.variants);
                for index in 0..variants.len() {
                    // Snapshot the scalar fields needed for the quantity roll
                    // instead of deep-cloning the variant for every source
                    // chunk. The full clone is only needed when a deposit is
                    // actually placed, which is rare.
                    let (
                        with_ore_map,
                        tries_per_chunk,
                        scale_with_worldheight,
                        ore_code,
                        ore_map_scale,
                        ore_map_contrast,
                        ore_map_sub,
                    ) = {
                        let variant = &variants[index];
                        (
                            variant.with_ore_map,
                            variant.tries_per_chunk,
                            variant.scale_with_worldheight,
                            variant.code.as_str(),
                            variant.ore_map_scale,
                            variant.ore_map_contrast,
                            variant.ore_map_sub,
                        )
                    };
                    let quantity_factor = if with_ore_map {
                        self.ore_map_factor_code(
                            ore_code,
                            ore_map_scale,
                            ore_map_contrast,
                            ore_map_sub,
                            from_chunk_x,
                            from_chunk_z,
                        )
                    } else {
                        1.0
                    };
                    let q_modified = tries_per_chunk
                        * quantity_factor
                        * self.chance_multiplier
                        * if scale_with_worldheight {
                            scale_adjust
                        } else {
                            1.0
                        };
                    let mut quantity = q_modified as i32;
                    if (chunk_rand.next_int(100) as f32) < 100.0 * (q_modified - quantity as f32) {
                        quantity += 1;
                    }
                    while quantity > 0 {
                        quantity -= 1;
                        let px = from_base_x + chunk_rand.next_int(32);
                        let pz = from_base_z + chunk_rand.next_int(32);
                        let crseed = chunk_rand.next_int(10_000_000);
                        self.deposit_rand.set_world_seed(crseed as i64);
                        self.deposit_rand
                            .init_position_seed(from_chunk_x, from_chunk_z);
                        let variant = &mut variants[index];
                        let saved = (
                            variant.attributes.radius.clone(),
                            variant.attributes.thickness.clone(),
                            variant.attributes.depth.clone(),
                            variant.attributes.y_pos_rel.clone(),
                            variant.attributes.random_tries.clone(),
                        );
                        self.gen_deposit(
                            chunk_x,
                            chunk_z,
                            column,
                            variant,
                            (px, -99, pz),
                            &mut pending,
                            registry,
                            target_region,
                            source_rain,
                        );
                        (
                            variant.attributes.radius,
                            variant.attributes.thickness,
                            variant.attributes.depth,
                            variant.attributes.y_pos_rel,
                            variant.attributes.random_tries,
                        ) = saved;
                    }
                }
                self.variants = variants;
                for sub in pending {
                    self.deposit_rand
                        .set_world_seed(chunk_rand.next_int(10_000_000) as i64);
                    self.deposit_rand
                        .init_position_seed(from_chunk_x, from_chunk_z);
                    let mut variant = sub.variant;
                    self.gen_deposit(
                        chunk_x,
                        chunk_z,
                        column,
                        &mut variant,
                        sub.pos,
                        &mut Vec::new(),
                        registry,
                        target_region,
                        source_rain,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn gen_deposit(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
        column: &mut ChunkColumn,
        variant: &mut ResolvedDepositVariant,
        mut center: (i32, i32, i32),
        pending: &mut Vec<PendingSubDeposit>,
        registry: &dyn BlockRegistry,
        target_region: (i32, i32),
        source_rain: Option<&[u16]>,
    ) {
        if variant.generator == GeneratorKind::Child {
            self.gen_child(chunk_x, chunk_z, column, variant, center, pending, registry);
            return;
        }
        if variant.climate.is_some() {
            let lx = center.0.rem_euclid(32);
            let lz = center.2.rem_euclid(32);
            center.1 = source_rain
                .and_then(|rain| rain.get((lz * 32 + lx) as usize).copied())
                .map(i32::from)
                .unwrap_or_else(|| column.rain_height[(lz * 32 + lx) as usize] as i32);
        }
        if !self.should_gen_climate(variant, center, target_region) {
            return;
        }
        if variant.generator == GeneratorKind::Alluvial {
            self.gen_alluvial_deposit(chunk_x, chunk_z, column, variant, center, registry);
            return;
        }
        let base_x = chunk_x * 32;
        let base_z = chunk_z * 32;
        let radius = variant
            .attributes
            .radius
            .next_float(1.0, &mut self.deposit_rand)
            .min(64.0) as i32;
        if radius <= 0 {
            return;
        }
        let deform = (self.deposit_rand.next_float() - 0.5).clamp(-0.25, 0.25);
        let radius_x = radius - (radius as f32 * deform) as i32;
        let radius_z = radius + (radius as f32 * deform) as i32;
        if center.0 + radius_x < base_x - 6
            || center.2 + radius_z < base_z - 6
            || center.0 - radius_x >= base_x + 32 + 6
            || center.2 - radius_z >= base_z + 32 + 6
        {
            return;
        }
        let mut ypos = 0.0f32;
        let mut posyi = 0;
        let mut relative_depth = 0.0f32;
        match variant.generator {
            GeneratorKind::FollowSurface => {
                ypos = variant
                    .attributes
                    .y_pos_rel
                    .next_float(1.0, &mut self.deposit_rand);
                center.1 = ypos as i32;
                let lx = center.0 % 32;
                let lz = center.2 % 32;
                if lx < 0 || lz < 0 {
                    relative_depth = 0.0;
                } else {
                    relative_depth =
                        ypos / column.terrain_height[(lz * 32 + lx) as usize].max(1) as f32;
                }
            }
            GeneratorKind::FollowSealevel => {
                ypos = variant
                    .attributes
                    .y_pos_rel
                    .next_float(1.0, &mut self.deposit_rand);
                posyi = ypos as i32;
                relative_depth = ypos / SEA_LEVEL as f32;
                center.1 = posyi;
            }
            GeneratorKind::Anywhere => {
                ypos = variant
                    .attributes
                    .y_pos_rel
                    .next_float(1.0, &mut self.deposit_rand);
                posyi = ypos as i32;
                center.1 = posyi;
                relative_depth = ypos / self.world_height as f32;
            }
            GeneratorKind::FollowSurfaceBelow => {
                ypos = variant
                    .attributes
                    .depth
                    .next_float(1.0, &mut self.deposit_rand);
                posyi = ypos as i32;
                let lx = center.0 % 32;
                let lz = center.2 % 32;
                if lx >= 0 && lz >= 0 {
                    relative_depth =
                        ypos / column.terrain_height[(lz * 32 + lx) as usize].max(1) as f32;
                }
            }
            GeneratorKind::Alluvial | GeneratorKind::Child => {}
        }
        let extra_grade =
            if variant.attributes.grade_distribution == GradeDistribution::RandomPlusDepthBonus {
                round_random(
                    &mut self.deposit_rand,
                    (1.0 - relative_depth).clamp(0.0, 1.0),
                )
            } else {
                0
            };
        let max_grade = variant
            .place_by_in_block
            .values()
            .map(|v| v.max_grade)
            .max()
            .unwrap_or(0);
        let deposit_grade_index = if max_grade != 0 {
            (max_grade as i32 - 1).min(self.deposit_rand.next_int(max_grade as i32) + extra_grade)
        } else {
            0
        };
        let th = variant
            .attributes
            .thickness
            .next_float(1.0, &mut self.deposit_rand);
        let mut deposit_thickness = th as i32;
        if self.deposit_rand.next_float() < th - th as i32 as f32 {
            deposit_thickness += 1;
        }
        let x_rad_sq_inv = 1.0 / (radius_x * radius_x) as f32;
        let z_rad_sq_inv = 1.0 / (radius_z * radius_z) as f32;
        let mut parent_block_ok = false;
        // Borrow the resolved block instead of cloning it for every block
        // position. The old `.cloned()` allocated a fresh Vec for every
        // candidate block inside large ore veins, which was the dominant cost
        // of the deposit pass.
        let mut resolved_place_block: Option<&ResolvedDepositBlock> = None;
        let should_gen_surface = self.deposit_rand.next_float()
            <= variant.attributes.gen_surface_block_chance
            && variant.attributes.surface_block.is_some();
        let mut minx = (base_x - 6).max(center.0 - radius_x);
        let mut maxx = (base_x + 32 + 6).min(center.0 + radius_x);
        let mut minz = (base_z - 6).max(center.2 - radius_z);
        let mut maxz = (base_z + 32 + 6).min(center.2 + radius_z);
        minx = minx.max(base_x);
        maxx = maxx.min(base_x + 32);
        minz = minz.max(base_z);
        maxz = maxz.min(base_z + 32);
        let step = (self.vertical_map(target_region).0.len() as f32).sqrt() as f32;
        let horizontal_step = (step - 4.0) / REGION_CHUNK_SIZE as f32;
        let inv_chunk_area = 1.0 / 1024.0;
        for posx in minx..maxx {
            let lx = posx - base_x;
            let num = posx - center.0;
            let x_sq = (num * num) as f32 * x_rad_sq_inv;
            for posz in minz..maxz {
                let lz = posz - base_z;
                let distz = posz - center.2;
                let distance_to_edge =
                    1.0 - if radius > 3 {
                        self.distort_at(posx, posz) * 0.2
                    } else {
                        0.0
                    } - (x_sq + (distz * distz) as f32 * z_rad_sq_inv) as f64;
                if distance_to_edge < 0.0 {
                    continue;
                }
                let mut posy = center.1;
                self.load_y_and_thickness(
                    variant,
                    column,
                    center,
                    &mut posy,
                    posx,
                    posz,
                    lx,
                    lz,
                    distance_to_edge,
                    ypos,
                    posyi,
                    relative_depth,
                    horizontal_step,
                    target_region,
                );
                // Vanilla computes the thickness (and consumes its random
                // draw) before rejecting out-of-range columns.
                let here_thickness = self.compute_thickness(distance_to_edge, deposit_thickness);
                if posy >= self.world_height
                    || (center.1 - posy).abs() > variant.attributes.max_y_roughness
                {
                    continue;
                }
                for y in 0..here_thickness {
                    if posy <= 1 {
                        continue;
                    }
                    let block_id = column.get_block(lx, posy, lz);
                    if !variant.attributes.ignore_parent_test_per_block || !parent_block_ok {
                        resolved_place_block = variant.place_by_in_block.get(&block_id);
                        parent_block_ok = resolved_place_block.is_some();
                    }
                    if parent_block_ok {
                        if let Some(resolved) = resolved_place_block {
                            if !resolved.blocks.is_empty() {
                                let grade = (deposit_grade_index.max(0) as usize)
                                    .min(resolved.blocks.len() - 1);
                                let place_id = resolved.blocks[grade];
                                let coating = variant.with_block_callback
                                    && registry
                                        .code(place_id)
                                        .map(|code| {
                                            let path = code
                                                .split_once(':')
                                                .map(|(_, p)| p)
                                                .unwrap_or(code);
                                            path.starts_with("saltpeter-")
                                        })
                                        .unwrap_or(false);
                                if coating {
                                    // `BlockFullCoating.TryPlaceBlockForWorldGen`
                                    // chooses a face variant from the surrounding
                                    // solid blocks and rejects high/light/liquid
                                    // positions. Defer until the whole tile's
                                    // deposits are present.
                                    column.pending_coatings.push((lx, posy, lz));
                                } else if variant.with_block_callback
                                    || (variant.attributes.with_last_layer_block_callback
                                        && y == here_thickness - 1)
                                {
                                    column.set_deposit_block(lx, posy, lz, place_id);
                                    column.set_deposit_fluid(lx, posy, lz, 0);
                                    // `BlockSoilDeposit.TryPlaceBlockForWorldGen`
                                    // fills stone directly below the deepest
                                    // peat/clay layer with soil-low-none.
                                    if variant.attributes.with_last_layer_block_callback
                                        && y == here_thickness - 1
                                    {
                                        if let Some(soil_id) = variant.place_below_block {
                                            if posy > 1
                                                && registry.material(column.get_block(
                                                    lx,
                                                    posy - 1,
                                                    lz,
                                                )) == 6
                                            {
                                                column.set_deposit_block(lx, posy - 1, lz, soil_id);
                                                column.set_deposit_fluid(lx, posy - 1, lz, 0);
                                            }
                                        }
                                    }
                                } else {
                                    column.set_deposit_block(lx, posy, lz, place_id);
                                    column.set_deposit_fluid(lx, posy, lz, 0);
                                }
                                for child in &variant.children {
                                    let rnd_val = self.deposit_rand.next_float();
                                    let quantity = child.tries_per_chunk * inv_chunk_area;
                                    if quantity > rnd_val
                                        && self.should_place_adjusted(
                                            child,
                                            posx / 32,
                                            posz / 32,
                                            quantity,
                                            rnd_val,
                                        )
                                    {
                                        // Vanilla stores pending sub-deposits in a
                                        // `Dictionary<BlockPos, DepositVariant>`:
                                        // duplicate positions overwrite the value but
                                        // keep the original insertion order.
                                        if let Some(existing) = pending
                                            .iter_mut()
                                            .find(|entry| entry.pos == (posx, posy, posz))
                                        {
                                            existing.parent_chunk = (chunk_x, chunk_z);
                                            existing.variant = child.clone();
                                        } else {
                                            pending.push(PendingSubDeposit {
                                                pos: (posx, posy, posz),
                                                parent_chunk: (chunk_x, chunk_z),
                                                variant: child.clone(),
                                            });
                                        }
                                    }
                                }
                                if should_gen_surface {
                                    self.try_surface_deposit(
                                        variant, column, lx, lz, posy, block_id, registry,
                                    );
                                }
                            }
                        }
                    }
                    posy -= 1;
                }
            }
        }
    }

    /// `AlluvialDepositGenerator.GenDeposit`: sand/gravel sheets following the
    /// top rock type of the target column.
    fn gen_alluvial_deposit(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
        column: &mut ChunkColumn,
        variant: &mut ResolvedDepositVariant,
        center: (i32, i32, i32),
        registry: &dyn BlockRegistry,
    ) {
        let radius = variant
            .attributes
            .radius
            .next_float(1.0, &mut self.deposit_rand)
            .min(64.0) as i32;
        if radius <= 0 {
            return;
        }
        let deform = (self.deposit_rand.next_float() - 0.5).clamp(-0.25, 0.25);
        let radius_x = radius - (radius as f32 * deform) as i32;
        let radius_z = radius + (radius as f32 * deform) as i32;
        let base_x = chunk_x * 32;
        let base_z = chunk_z * 32;
        if center.0 + radius_x < base_x - 6
            || center.2 + radius_z < base_z - 6
            || center.0 - radius_x >= base_x + 32 + 6
            || center.2 - radius_z >= base_z + 32 + 6
        {
            return;
        }
        let th = variant
            .attributes
            .thickness
            .next_float(1.0, &mut self.deposit_rand);
        let mut deposit_thickness = th as i32;
        if self.deposit_rand.next_float() < th - th as i32 as f32 {
            deposit_thickness += 1;
        }
        let x_rad_sq_inv = 1.0 / (radius_x * radius_x) as f32;
        let z_rad_sq_inv = 1.0 / (radius_z * radius_z) as f32;
        let min_x = (base_x - 6).max(center.0 - radius_x);
        let max_x = (base_x + 32 + 6).min(center.0 + radius_x);
        let min_z = (base_z - 6).max(center.2 - radius_z);
        let max_z = (base_z + 32 + 6).min(center.2 + radius_z);
        let min_x = min_x.max(base_x);
        let max_x = max_x.min(base_x + 32);
        let min_z = min_z.max(base_z);
        let max_z = max_z.min(base_z + 32);
        let sand_max_y = self.world_height as f64 * 0.8;
        let do_gravel = center.1 as f64 > sand_max_y || self.deposit_rand.next_float() > 0.33;
        let mut rock_block_cached = -1;
        let mut alluvial_id: Option<i32> = None;
        for pos_x in min_x..max_x {
            let lx = pos_x - base_x;
            let dist_x = pos_x - center.0;
            let x_sq = (dist_x * dist_x) as f32 * x_rad_sq_inv;
            for pos_z in min_z..max_z {
                let lz = pos_z - base_z;
                let dist_z = pos_z - center.2;
                let mut pos_y = column.terrain_height[(lz * 32 + lx) as usize] as i32;
                if pos_y >= self.world_height
                    || (center.1 - pos_y).abs() > variant.attributes.max_y_roughness
                {
                    continue;
                }
                let rock_id = column.top_rock[(lz * 32 + lx) as usize];
                if rock_id != rock_block_cached {
                    rock_block_cached = rock_id;
                    alluvial_id = registry.code(rock_id).and_then(|code| {
                        let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
                        let rock = path.strip_prefix("rock-")?;
                        let prefix = if do_gravel { "gravel-" } else { "sand-" };
                        registry.id(&format!("{prefix}{rock}"))
                    });
                }
                let Some(alluvial_id) = alluvial_id else {
                    continue;
                };
                let shape = 1.0 - self.distort_at(pos_x, pos_z) * 1.5 + 0.15
                    - (x_sq + (dist_z * dist_z) as f32 * z_rad_sq_inv) as f64;
                if shape < 0.0 {
                    continue;
                }
                let alluvial_material = registry.material(alluvial_id);
                for _ in 0..deposit_thickness {
                    if pos_y <= 1 {
                        continue;
                    }
                    let block_id = column.get_block(lx, pos_y, lz);
                    if alluvial_material != 1 || registry.material(block_id) == 1 {
                        column.set_deposit_block(lx, pos_y, lz, alluvial_id);
                        column.set_deposit_fluid(lx, pos_y, lz, 0);
                        pos_y -= 1;
                    }
                }
            }
        }
    }

    fn gen_child(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
        column: &mut ChunkColumn,
        variant: &mut ResolvedDepositVariant,
        pos: (i32, i32, i32),
        pending: &mut Vec<PendingSubDeposit>,
        registry: &dyn BlockRegistry,
    ) {
        let radius = (variant
            .attributes
            .radius
            .next_float(1.0, &mut self.deposit_rand)
            .min(64.0)) as i32;
        if radius <= 0 {
            return;
        }
        let radius = radius + 1;
        let grade_index = if let Some(allowed) = &variant.attributes.place_block.allowed_variants {
            self.deposit_rand.next_int(allowed.len() as i32) as usize
        } else {
            0
        };
        let should_surface =
            self.deposit_rand.next_float() > 0.35 && variant.attributes.surface_block.is_some();
        let tries = variant
            .attributes
            .random_tries
            .next_float(1.0, &mut self.deposit_rand);
        let mut i = 0;
        while (i as f32) < tries {
            i += 1;
            let tx = pos.0 + self.deposit_rand.next_int(2 * radius + 1) - radius;
            let ty = pos.1 + self.deposit_rand.next_int(2 * radius + 1) - radius;
            let tz = pos.2 + self.deposit_rand.next_int(2 * radius + 1) - radius;
            let lx = tx.rem_euclid(32);
            let lz = tz.rem_euclid(32);
            if ty <= 1 || ty >= self.world_height || lx < 0 || lz < 0 || lx >= 32 || lz >= 32 {
                continue;
            }
            let block_id = column.get_block(lx, ty, lz);
            let Some(resolved) = variant.place_by_in_block.get(&block_id) else {
                continue;
            };
            if resolved.blocks.is_empty() {
                continue;
            }
            let place_id = resolved.blocks[grade_index.min(resolved.blocks.len() - 1)];
            column.set_deposit_block(lx, ty, lz, place_id);
            if !should_surface {
                continue;
            }
            let surface_y =
                (column.rain_height[(lz * 32 + lx) as usize] as i32).min(self.world_height - 2);
            let depth = surface_y - ty;
            // ChildDepositGenerator uses the sea-level-scaled surface chance.
            let sea_level_scale = 9.0 * (SEA_LEVEL as f32 / 110.0);
            let chance = variant.attributes.surface_block_chance
                * (1.11 - depth as f32 / sea_level_scale).max(0.0);
            if surface_y < self.world_height
                && self.deposit_rand.next_float() < chance
                && registry.side_solid_up(column.get_block(lx, surface_y, lz))
            {
                if column.get_block(lx, surface_y + 1, lz) == 0 {
                    if let Some(surface) = variant.surface_by_in_block.get(&block_id) {
                        if !surface.blocks.is_empty() {
                            column.set_deposit_block(lx, surface_y + 1, lz, surface.blocks[0]);
                        }
                    }
                }
            }
        }
        let _ = (chunk_x, chunk_z, pending);
    }

    fn compute_thickness(&mut self, distance_to_edge: f64, deposit_thickness: i32) -> i32 {
        let cur_th = deposit_thickness as f64 * (distance_to_edge * 2.0 - 0.2).clamp(0.0, 1.0);
        let mut value = cur_th as i32;
        if self.deposit_rand.next_double() < cur_th - value as f64 {
            value += 1;
        }
        value
    }

    #[allow(clippy::too_many_arguments)]
    fn load_y_and_thickness(
        &mut self,
        variant: &ResolvedDepositVariant,
        column: &ChunkColumn,
        center: (i32, i32, i32),
        posy: &mut i32,
        pos_x: i32,
        pos_z: i32,
        lx: i32,
        lz: i32,
        distance_to_edge: f64,
        ypos: f32,
        posyi: i32,
        _relative_depth: f32,
        step: f32,
        target_region: (i32, i32),
    ) {
        match variant.generator {
            GeneratorKind::FollowSurface => {
                let terrain = column.terrain_height[(lz * 32 + lx) as usize] as i32;
                *posy = (ypos * terrain as f32) as i32;
                *posy -= self.get_deposit_y_distort(
                    center,
                    *posy,
                    pos_x,
                    pos_z,
                    lx,
                    lz,
                    step,
                    column,
                    target_region,
                );
            }
            GeneratorKind::FollowSealevel => {
                *posy = posyi
                    + self.get_deposit_y_distort(
                        center,
                        posyi,
                        pos_x,
                        pos_z,
                        lx,
                        lz,
                        step,
                        column,
                        target_region,
                    );
            }
            GeneratorKind::Anywhere => {
                let yoff = self.get_deposit_y_distort(
                    center,
                    posyi,
                    pos_x,
                    pos_z,
                    lx,
                    lz,
                    step,
                    column,
                    target_region,
                );
                *posy = posyi + yoff;
            }
            GeneratorKind::FollowSurfaceBelow => {
                *posy = column.terrain_height[(lz * 32 + lx) as usize] as i32 - posyi;
            }
            GeneratorKind::Alluvial | GeneratorKind::Child => {}
        }
        let _ = distance_to_edge;
    }

    fn get_deposit_y_distort(
        &mut self,
        _center: (i32, i32, i32),
        pos_y: i32,
        pos_x: i32,
        pos_z: i32,
        lx: i32,
        lz: i32,
        step: f32,
        _column: &ChunkColumn,
        target_region: (i32, i32),
    ) -> i32 {
        let (top, bottom) = self.vertical_map(target_region);
        let rdx = pos_x / 32 % REGION_CHUNK_SIZE;
        let rdz = pos_z / 32 % REGION_CHUNK_SIZE;
        let x = rdx as f32 * step + step * (lx as f32 / 32.0);
        let z = rdz as f32 * step + step * (lz as f32 / 32.0);
        let top_val = get_int_lerped_correctly(top, 260, 2, x, z) - 20.0;
        let bottom_val = get_int_lerped_correctly(bottom, 260, 2, x, z) - 20.0;
        let y_rel = pos_y as f32 / self.world_height as f32;
        (bottom_val * (1.0 - y_rel) + top_val * y_rel) as i32
    }

    fn vertical_map(&mut self, region: (i32, i32)) -> (&Vec<i32>, &Vec<i32>) {
        let seed = self.seed;
        let (top, bottom) = self.vertical_maps.entry(region).or_insert_with(|| {
            (
                generate_vertical_distort(seed + 28, region.0, region.1),
                generate_vertical_distort(seed + 12, region.0, region.1),
            )
        });
        (top, bottom)
    }

    /// `distort_noise.noise(x / 3, z / 3)`, cached per chunk column.
    fn distort_at(&mut self, x: i32, z: i32) -> f64 {
        let chunk = (x.div_euclid(32), z.div_euclid(32));
        if self.distort_cache_chunk != Some(chunk) {
            self.distort_cache.fill(f64::NAN);
            self.distort_cache_chunk = Some(chunk);
        }
        let slot = (z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize;
        let cached = self.distort_cache[slot];
        if !cached.is_nan() {
            return cached;
        }
        let value = self.distort_noise.noise(x as f64 / 3.0, z as f64 / 3.0);
        // A NaN result would just be recomputed next time.
        self.distort_cache[slot] = value;
        value
    }

    fn cached_ore_map<'c>(
        cache: &'c mut FxHashMap<(i32, i32), FxHashMap<String, Vec<i32>>>,
        region: (i32, i32),
        code: &str,
        generate: impl FnOnce() -> Vec<i32>,
    ) -> &'c Vec<i32> {
        let maps = cache.entry(region).or_default();
        if !maps.contains_key(code) {
            maps.insert(code.to_string(), generate());
        }
        &maps[code]
    }

    fn should_gen_climate(
        &mut self,
        variant: &ResolvedDepositVariant,
        center: (i32, i32, i32),
        _target_region: (i32, i32),
    ) -> bool {
        let Some(climate) = &variant.climate else {
            return true;
        };
        let y = center.1;
        let region = (center.0.div_euclid(512), center.2.div_euclid(512));
        let climate_map = self.climate_map(region);
        let map = Map2D::new(climate_map, 20, 2, 16);
        let norm_x = (center.0 as f64 / REGION_SIZE as f64 % 1.0) as f32;
        let norm_z = (center.2 as f64 / REGION_SIZE as f64 % 1.0) as f32;
        let color = map.get_unpadded_color_lerped(norm_x * 16.0, norm_z * 16.0);
        let rain = get_rain_fall((color >> 8) & 0xFF, y) as f32 / 255.0;
        if rain < climate.min_rain || rain > climate.max_rain {
            return false;
        }
        let temp = get_scaled_adjusted_temperature_float((color >> 16) & 0xFF, y - SEA_LEVEL);
        if temp < climate.min_temp || temp > climate.max_temp {
            return false;
        }
        let y_rel = if y > SEA_LEVEL {
            1.0 + (y - SEA_LEVEL) as f64 / (self.world_height - SEA_LEVEL) as f64
        } else {
            y as f64 / SEA_LEVEL as f64
        };
        y_rel >= climate.min_y as f64 && y_rel <= climate.max_y as f64
    }

    fn climate_map(&mut self, region: (i32, i32)) -> &Vec<i32> {
        self.climate_cache
            .entry(region)
            .or_insert_with(|| generate_climate_map(&self.climate_config, region.0, region.1))
    }

    fn ore_map_factor(
        &mut self,
        variant: &ResolvedDepositVariant,
        chunk_x: i32,
        chunk_z: i32,
    ) -> f32 {
        self.ore_map_factor_code(
            &variant.code,
            variant.ore_map_scale,
            variant.ore_map_contrast,
            variant.ore_map_sub,
            chunk_x,
            chunk_z,
        )
    }

    /// Same as [`ore_map_factor`], but with the variant's scalar fields passed
    /// directly so callers can avoid cloning a whole variant just to query it.
    #[allow(clippy::too_many_arguments)]
    fn ore_map_factor_code(
        &mut self,
        code: &str,
        ore_map_scale: f32,
        ore_map_contrast: f32,
        ore_map_sub: f32,
        chunk_x: i32,
        chunk_z: i32,
    ) -> f32 {
        let region = (chunk_x * 32 / REGION_SIZE, chunk_z * 32 / REGION_SIZE);
        let seed = self.seed;
        let map = Self::cached_ore_map(&mut self.ore_map_cache, region, code, || {
            generate_ore_map(
                seed,
                code,
                ore_map_scale,
                ore_map_contrast,
                ore_map_sub,
                region.0,
                region.1,
            )
        });
        let lx = (chunk_x * 32 + 16).rem_euclid(REGION_SIZE);
        let lz = (chunk_z * 32 + 16).rem_euclid(REGION_SIZE);
        let pos_x = (lx as f32 / REGION_SIZE as f32 * 32.0).clamp(0.0, 31.0);
        let pos_z = (lz as f32 / REGION_SIZE as f32 * 32.0).clamp(0.0, 31.0);
        let map2d = Map2D::new(map, 33, 0, 32);
        let factor = (map2d.get_unpadded_color_lerped(pos_x, pos_z) & 0xFF) as f32 / 255.0;
        if crate::env_flag!("VS_ORE_DBG")
            && code.contains("emerald")
            && chunk_x == 16004
            && chunk_z == 16001
        {
            let ix = pos_x as usize;
            let iz = pos_z as usize;
            eprintln!(
                "ore emerald pos={pos_x},{pos_z} corners={},{},{},{} factor={factor:?} map={:?}",
                map[iz * 33 + ix] & 0xFF,
                map[iz * 33 + ix + 1] & 0xFF,
                map[(iz + 1) * 33 + ix] & 0xFF,
                map[(iz + 1) * 33 + ix + 1] & 0xFF,
                &map[..8]
            );
        }
        factor
    }

    fn should_place_adjusted(
        &mut self,
        child: &ResolvedDepositVariant,
        chunk_x: i32,
        chunk_z: i32,
        quantity: f32,
        rnd_val: f32,
    ) -> bool {
        if child.with_ore_map {
            self.ore_map_factor(child, chunk_x, chunk_z) * quantity > rnd_val
        } else {
            true
        }
    }

    fn try_surface_deposit(
        &mut self,
        variant: &ResolvedDepositVariant,
        column: &mut ChunkColumn,
        lx: i32,
        lz: i32,
        posy: i32,
        in_block_id: i32,
        registry: &dyn BlockRegistry,
    ) {
        let surface_y = column.rain_height[(lz * 32 + lx) as usize] as i32;
        let depth = surface_y - posy;
        let sea_level_scale = 9.0 * (SEA_LEVEL as f32 / 110.0);
        let chance = variant.attributes.surface_block_chance
            * (1.11 - depth as f32 / sea_level_scale).max(0.0);
        if surface_y < self.world_height - 1
            && self.deposit_rand.next_float() < chance
            && registry.side_solid_up(column.get_block(lx, surface_y, lz))
        {
            if column.get_block(lx, surface_y + 1, lz) == 0 {
                if let Some(surface) = variant.surface_by_in_block.get(&in_block_id) {
                    if !surface.blocks.is_empty() {
                        column.set_deposit_block(lx, surface_y + 1, lz, surface.blocks[0]);
                    }
                }
            }
        }
    }

    /// Deposit variants exposed to the prospecting pick, with their handbook
    /// page links. Mirrors `ProPickWorkSpace.OnLoaded`.
    pub fn propick_page_codes(&self) -> HashMap<String, String> {
        let mut result = HashMap::new();
        fn walk(variants: &[ResolvedDepositVariant], result: &mut HashMap<String, String>) {
            for variant in variants {
                if variant.with_ore_map {
                    if let Some(page) = &variant.handbook_page_code {
                        result.insert(variant.code.clone(), page.clone());
                    }
                }
                walk(&variant.children, result);
            }
        }
        walk(&self.variants, &mut result);
        result
    }

    fn find_variant(&self, code: &str) -> Option<&ResolvedDepositVariant> {
        // `ProPickWorkSpace` fills `depositsByCode` in array order, so a
        // duplicated code (vanilla has two `cassiterite` variants) resolves to
        // the last occurrence.
        fn walk<'a>(
            variants: &'a [ResolvedDepositVariant],
            code: &str,
            found: &mut Option<&'a ResolvedDepositVariant>,
        ) {
            for variant in variants {
                if variant.code == code {
                    *found = Some(variant);
                }
                walk(&variant.children, code, found);
            }
        }
        let mut found = None;
        walk(&self.variants, code, &mut found);
        found
    }

    /// `DepositGeneratorBase.GetPropickReading` for disc deposits.
    ///
    /// `column` is the block column from y=0 to the terrain surface, and
    /// `ore_dist` is the signed RGB ore-map sample (`& 0xFF` is the density).
    pub fn propick_reading(
        &mut self,
        code: &str,
        terrain_y: i32,
        ore_dist: i32,
        column: &[i32],
    ) -> Option<(f64, f64)> {
        let variant = self.find_variant(code)?.clone();
        if variant.generator == GeneratorKind::Alluvial || column.is_empty() {
            return None;
        }
        let mut y_source = variant.clone();
        let mut guard = 0;
        while y_source.generator == GeneratorKind::Child {
            guard += 1;
            if guard > 16 {
                break;
            }
            let parent = y_source.parent_code.as_deref()?;
            y_source = self.find_variant(parent)?.clone();
        }
        let (min_y, max_y) = y_min_max(&y_source, terrain_y, &mut self.propick_rand);
        let mut bearing = std::collections::HashSet::new();
        for id in variant.place_by_in_block.keys() {
            bearing.insert(*id);
        }
        let mut quantity = 0usize;
        for (y, block) in column.iter().enumerate() {
            let y = y as f64;
            if y >= min_y && y <= max_y && bearing.contains(block) {
                quantity += 1;
            }
        }
        if bearing.is_empty() {
            return Some((0.0, 0.0));
        }
        let rock_factor = quantity as f64 / column.len() as f64;
        let ore_map_factor = f64::from(ore_dist & 0xFF) / 255.0;
        let total_factor = ore_map_factor * rock_factor;
        if total_factor <= 0.0 {
            return Some((0.0, 0.0));
        }
        let abs_avg = abs_avg_quantity(&variant, self.seed);
        let qchunkblocks = f64::from(terrain_y.max(1)) * 32.0 * 32.0;
        let parts_per_thousand = total_factor * abs_avg / qchunkblocks * 1000.0;
        Some((parts_per_thousand, total_factor))
    }
}

fn y_min_max(variant: &ResolvedDepositVariant, terrain_y: i32, rand: &mut LcgRandom) -> (f64, f64) {
    let terrain = f64::from(terrain_y);
    match variant.generator {
        GeneratorKind::FollowSurface => {
            let mut yrel = 9999.0f32;
            let mut y = variant.attributes.y_pos_rel.clone();
            for _ in 0..100 {
                yrel = yrel.min(y.next_float(1.0, rand));
            }
            (f64::from(yrel) * terrain, terrain)
        }
        GeneratorKind::FollowSealevel | GeneratorKind::Anywhere => {
            let mut min = 99999.0f32;
            let mut max = -99999.0f32;
            let mut y = variant.attributes.y_pos_rel.clone();
            for _ in 0..100 {
                let value = y.next_float(1.0, rand);
                min = min.min(value);
                max = max.max(value);
            }
            (f64::from(min), f64::from(max))
        }
        GeneratorKind::FollowSurfaceBelow => {
            let mut max_depth = 0.0f32;
            let mut depth = variant.attributes.depth.clone();
            for _ in 0..100 {
                max_depth = max_depth.max(depth.next_float(1.0, rand));
            }
            (terrain - f64::from(max_depth), terrain)
        }
        GeneratorKind::Child | GeneratorKind::Alluvial => (terrain, terrain),
    }
}

fn abs_avg_quantity(variant: &ResolvedDepositVariant, seed: i64) -> f64 {
    let mut rand = LcgRandom::new(seed);
    let mut radius = 0.0f32;
    let mut thickness = 0.0f32;
    let mut radius_dist = variant.attributes.radius.clone();
    let mut thickness_dist = variant.attributes.thickness.clone();
    for _ in 0..100 {
        radius += radius_dist.next_float(1.0, &mut rand);
        thickness += thickness_dist.next_float(1.0, &mut rand);
    }
    radius /= 100.0;
    thickness /= 100.0;
    f64::from(thickness * radius * radius * std::f32::consts::PI * variant.tries_per_chunk)
}

fn parse_attributes(value: &Value) -> DiscAttributes {
    let mut attrs = DiscAttributes::default();
    let Some(obj) = value.as_object() else {
        return attrs;
    };
    if let Some(inblock) = obj.get("inblock") {
        attrs.in_block = parse_deposit_block(inblock);
    }
    if let Some(placeblock) = obj.get("placeblock") {
        attrs.place_block = parse_deposit_block(placeblock);
    }
    if let Some(surface) = obj.get("surfaceBlock") {
        attrs.surface_block = Some(parse_deposit_block(surface));
    }
    if let Some(radius) = obj.get("radius") {
        attrs.radius = serde_json::from_value(radius.clone()).unwrap_or_default();
    }
    if let Some(thickness) = obj.get("thickness") {
        attrs.thickness = serde_json::from_value(thickness.clone()).unwrap_or_default();
    }
    if let Some(depth) = obj.get("depth") {
        attrs.depth = serde_json::from_value(depth.clone()).unwrap_or_default();
    }
    if let Some(y) = obj.get("yPosRel") {
        attrs.y_pos_rel = serde_json::from_value(y.clone()).unwrap_or_default();
    }
    if let Some(random_tries) = obj.get("randomTries") {
        attrs.random_tries = serde_json::from_value(random_tries.clone()).unwrap_or_default();
    }
    if let Some(v) = obj.get("surfaceBlockChance").and_then(Value::as_f64) {
        attrs.surface_block_chance = v as f32;
    }
    if let Some(v) = obj.get("genSurfaceBlockChance").and_then(Value::as_f64) {
        attrs.gen_surface_block_chance = v as f32;
    }
    if let Some(v) = obj.get("ignoreParentTestPerBlock").and_then(Value::as_bool) {
        attrs.ignore_parent_test_per_block = v;
    }
    if let Some(v) = obj.get("maxYRoughness").and_then(Value::as_i64) {
        attrs.max_y_roughness = v as i32;
    }
    if let Some(v) = obj
        .get("withLastLayerBlockCallback")
        .and_then(Value::as_bool)
    {
        attrs.with_last_layer_block_callback = v;
    }
    if let Some(v) = obj.get("gradeDistribution").and_then(Value::as_str) {
        attrs.grade_distribution = if v.eq_ignore_ascii_case("RandomPlusDepthBonus") {
            GradeDistribution::RandomPlusDepthBonus
        } else {
            GradeDistribution::Random
        };
    }
    if attrs.y_pos_rel.avg == 0.0 && attrs.y_pos_rel.var == 0.0 {
        // `FollowSealevel`/`Anywhere` scale `avg`/`var` later in Init; keep the
        // JSON defaults (1,1) for missing values like vanilla NatFloat.Zero.
    }
    attrs
}

fn parse_deposit_block(value: &Value) -> DepositBlockTemplate {
    let obj = value.as_object();
    let code = obj
        .and_then(|o| o.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let name = obj
        .and_then(|o| o.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let allowed_variants = obj
        .and_then(|o| o.get("allowedVariants"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
    let allowed_variants_by_in_block = obj
        .and_then(|o| o.get("allowedVariantsByInBlock"))
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        value
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default(),
                    )
                })
                .collect()
        });
    DepositBlockTemplate {
        code,
        name,
        allowed_variants,
        allowed_variants_by_in_block,
    }
}

fn resolve_deposit_block(
    template: &DepositBlockTemplate,
    registry: &dyn BlockRegistry,
    in_block_id: i32,
    key: &str,
    value: &str,
) -> ResolvedDepositBlock {
    let mut resolved_code = template.code.replace(&format!("{{{key}}}"), value);
    if resolved_code.contains('{') {
        resolved_code = resolved_code.replace(
            "{rock}",
            &wildcard_value(&template.code, registry.code(in_block_id).unwrap_or(""))
                .unwrap_or_default(),
        );
    }
    let mut blocks = registry.blocks_matching(&resolved_code);
    let mut max_grade = 0usize;
    if let Some(allowed) = &template.allowed_variants {
        blocks.retain(|id| {
            registry
                .code(*id)
                .map(|code| wildcard_match_variants(&resolved_code, code, allowed))
                .unwrap_or(false)
        });
        max_grade = allowed.len();
    }
    if let Some(by_in) = &template.allowed_variants_by_in_block {
        if let Some(in_code) = registry.code(in_block_id) {
            if let Some(allowed) = by_in.get(in_code) {
                blocks.retain(|id| {
                    registry
                        .code(*id)
                        .and_then(|code| wildcard_value(&resolved_code, code))
                        .map(|value| allowed.contains(&value))
                        .unwrap_or(false)
                });
            } else {
                blocks.clear();
            }
        }
        max_grade = max_grade.max(by_in.values().map(Vec::len).max().unwrap_or(0));
    }
    ResolvedDepositBlock { blocks, max_grade }
}

fn wildcard_match_variants(pattern: &str, code: &str, allowed: &[String]) -> bool {
    wildcard_value(pattern, code)
        .map(|value| allowed.contains(&value))
        .unwrap_or(false)
}

/// First `*` capture from a vanilla wildcard pattern.
fn wildcard_value(pattern: &str, code: &str) -> Option<String> {
    let star = pattern.find('*')?;
    let prefix = &pattern[..star];
    let suffix = &pattern[star + 1..];
    if !code.starts_with(prefix)
        || !code.ends_with(suffix)
        || code.len() < prefix.len() + suffix.len()
    {
        return None;
    }
    Some(code[prefix.len()..code.len() - suffix.len()].to_string())
}

fn round_random(rand: &mut LcgRandom, value: f32) -> i32 {
    // `GameMath.RoundRandom` uses `LCGRandom.NextDouble`, not `NextFloat`.
    let floor = value.floor();
    if rand.next_double() < (value - floor) as f64 {
        floor as i32 + 1
    } else {
        floor as i32
    }
}

fn get_int_lerped_correctly(data: &[i32], size: usize, pad: usize, x: f32, z: f32) -> f32 {
    let pos_x_left = (x - 0.5).floor_i32();
    let pos_z_left = (z - 0.5).floor_i32();
    let fx = x - (pos_x_left as f32 + 0.5);
    let fz = z - (pos_z_left as f32 + 0.5);
    let index = (pos_z_left + pad as i32) * size as i32 + pos_x_left + pad as i32;
    let index = index.max(0) as usize;
    let top = lerp_i32(data[index], data[index + 1], fx);
    let bottom = lerp_i32(data[index + size], data[index + size + 1], fx);
    top + (bottom - top) * fz
}

fn lerp_i32(a: i32, b: i32, t: f32) -> f32 {
    a as f32 + (b - a) as f32 * t
}

const _: () = {
    // Keeps `get_fertility`, `get_scaled_adjusted_temperature` and
    // `EvolvingNatFloat` referenced for the next treegen port while avoiding
    // dead-code warnings in this module's current scope.
};
