//! Port of vanilla `GenBlockLayers`.
//!
//! The generator consumes the terrain height maps and solid/fluid layers
//! produced by `GenTerra`/rock strata and places the configured soil, gravel,
//! sand, snow and lake-bed layers. It deliberately keeps all block ids as
//! caller-supplied values so the same generator can run against the official
//! asset registry and against our own registry in tests.

use serde::Deserialize;

use crate::climate::{
    bi_lerp_rgb_color, get_adjusted_temperature, get_fertility_from_unscaled_temp, get_rain_fall,
    get_scaled_adjusted_temperature_float, soil_thickness,
};
use crate::noise::{murmur_hash3, ClampedSimplexNoise, DotNetRandom, LcgRandom, SimplexNoise};

pub const SEA_LEVEL: i32 = 110;
pub const REGION_CHUNK_SIZE: i32 = 16;

/// Read-only view of a vanilla `IntDataMap2D`.
#[derive(Debug, Clone, Copy)]
pub struct Map2D<'a> {
    pub data: &'a [i32],
    pub size: usize,
    pub top_left_padding: usize,
    pub inner_size: usize,
}

impl<'a> Map2D<'a> {
    pub fn new(data: &'a [i32], size: usize, top_left_padding: usize, inner_size: usize) -> Self {
        Self {
            data,
            size,
            top_left_padding,
            inner_size,
        }
    }

    pub fn get_unpadded_int(&self, x: i32, z: i32) -> i32 {
        let x = x.clamp(0, self.inner_size.saturating_sub(1) as i32) as usize;
        let z = z.clamp(0, self.inner_size.saturating_sub(1) as i32) as usize;
        self.data[(z + self.top_left_padding) * self.size + x + self.top_left_padding]
    }

    pub fn get_unpadded_color_lerped_normalized(&self, x: f32, z: f32) -> i32 {
        self.get_unpadded_color_lerped(x * self.inner_size as f32, z * self.inner_size as f32)
    }

    pub fn get_unpadded_color_lerped(&self, x: f32, z: f32) -> i32 {
        // Vanilla callers stay inside the padded region. Out-of-world chunk
        // requests can produce negative local coordinates; clamp them instead
        // of wrapping through usize and panicking the worldgen worker.
        let x = x.clamp(0.0, self.inner_size.saturating_sub(1) as f32);
        let z = z.clamp(0.0, self.inner_size.saturating_sub(1) as f32);
        let ix = x as i32;
        let iz = z as i32;
        let index =
            (iz as usize + self.top_left_padding) * self.size + ix as usize + self.top_left_padding;
        bi_lerp_rgb_color(
            x - ix as f32,
            z - iz as f32,
            self.data[index],
            self.data[index + 1],
            self.data[index + self.size],
            self.data[index + self.size + 1],
        )
    }
}

/// The block properties `GenBlockLayers` needs. The real server implements
/// this over `vs_assets::AssetRegistry`.
pub trait BlockRegistry {
    fn id(&self, code: &str) -> Option<i32>;
    fn code(&self, id: i32) -> Option<&str>;
    fn material(&self, id: i32) -> i32;
    fn fertility(&self, id: i32) -> i32;
    /// `Block.LightAbsorption` (vanilla defaults to 99 for opaque blocks).
    fn light_absorption(&self, _id: i32) -> i32 {
        0
    }
    /// Optional dense id -> absorption table so the sunlight pass can avoid a
    /// hash lookup for every generated voxel.
    fn light_absorption_table(&self) -> Option<&[u8]> {
        None
    }
    fn is_liquid(&self, _id: i32) -> bool {
        false
    }

    /// `Block.ForFluidsLayer`. Vanilla water, lava and the other liquid block
    /// classes all live on the fluid layer, so the default follows `is_liquid`.
    fn for_fluid_layer(&self, id: i32) -> bool {
        self.is_liquid(id)
    }

    fn rain_permeable(&self, _id: i32) -> bool {
        false
    }

    fn fluid_code(&self, _id: i32) -> Option<&str> {
        None
    }

    fn can_attach_up(&self, id: i32) -> bool {
        self.side_solid_up(id)
    }
    /// All block ids whose code matches the vanilla wildcard `pattern`.
    fn blocks_matching(&self, _pattern: &str) -> Vec<i32> {
        Vec::new()
    }
    fn side_solid_up(&self, _id: i32) -> bool {
        false
    }
    /// `Block.SideSolid[face]`. Faces follow `BlockFacing.ALLFACES`:
    /// N, E, S, W, U, D.
    fn side_solid(&self, id: i32, face: usize) -> bool {
        if face == 4 {
            self.side_solid_up(id)
        } else {
            false
        }
    }
    fn side_solid_all(&self, id: i32) -> bool {
        (0..6).all(|face| self.side_solid(id, face))
    }
    fn replaceable(&self, _id: i32) -> i32 {
        0
    }
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BlockLayerConfigJson {
    pub blocklayers: Vec<BlockLayerJson>,
    pub tallgrass: TallGrassJson,
    #[serde(rename = "lakebedlayer")]
    pub lakebedlayer: LakeBedLayerJson,
    #[serde(rename = "oceanbedlayer")]
    pub oceanbedlayer: LakeBedLayerJson,
    pub snowlayer: SnowLayerJson,
    pub beachlayer: BeachLayerJson,
    pub block_layer_transition_size: f32,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BlockLayerJson {
    pub name: String,
    pub id: String,
    pub block_code: Option<String>,
    #[serde(default)]
    pub block_code_by_min: Vec<BlockLayerCodeByMinJson>,
    #[serde(default)]
    pub block_code_by_biome: Vec<BlockLayerCodeByBiomeJson>,
    #[serde(default = "default_min_temp")]
    pub min_temp: f32,
    #[serde(default = "default_max_temp")]
    pub max_temp: f32,
    #[serde(default)]
    pub min_rain: f32,
    #[serde(default = "default_one")]
    pub max_rain: f32,
    #[serde(default)]
    pub min_fertility: f32,
    #[serde(default = "default_one")]
    pub max_fertility: f32,
    #[serde(default)]
    pub min_y: f32,
    #[serde(default = "default_one")]
    pub max_y: f32,
    #[serde(default = "default_biome")]
    pub biome: i32,
    #[serde(default = "default_one_i32")]
    pub thickness: i32,
    pub noise_amplitudes: Option<Vec<f64>>,
    pub noise_frequencies: Option<Vec<f64>>,
    #[serde(default = "default_half")]
    pub noise_threshold: f64,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BlockLayerCodeByMinJson {
    pub block_code: String,
    #[serde(default = "default_min_temp")]
    pub min_temp: f32,
    #[serde(default)]
    pub min_rain: f32,
    #[serde(default)]
    pub min_fertility: f32,
    #[serde(default = "default_one")]
    pub max_fertility: f32,
    #[serde(default)]
    pub min_y: f32,
    #[serde(default = "default_one")]
    pub max_y: f32,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BlockLayerCodeByBiomeJson {
    pub block_code: String,
    #[serde(default)]
    pub min_y: f32,
    #[serde(default = "default_one")]
    pub max_y: f32,
    #[serde(default = "default_biome")]
    pub biome: i32,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TallGrassJson {
    pub rnd_weight: f32,
    pub perlin_weight: f32,
    #[serde(default)]
    pub block_code_by_min: Vec<TallGrassByMinJson>,
    #[serde(default)]
    pub block_code_by_biome: Vec<TallGrassByBiomeJson>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TallGrassByMinJson {
    pub min_temp: f32,
    pub min_rain: f32,
    pub max_forest: f32,
    pub block_code: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TallGrassByBiomeJson {
    pub biome: i32,
    pub block_code: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct LakeBedLayerJson {
    pub block_code_by_min: Vec<LakeBedByMinJson>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct LakeBedByMinJson {
    #[serde(default = "default_min_temp")]
    pub min_temp: f32,
    #[serde(default)]
    pub min_rain: f32,
    #[serde(default = "default_one")]
    pub max_rain: f32,
    #[serde(default)]
    pub min_y: f32,
    #[serde(default = "default_one")]
    pub max_y: f32,
    pub block_code: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SnowLayerJson {
    pub max_temp: i32,
    pub transition_size: i32,
    pub block_code: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BeachLayerJson {
    pub strength: f32,
    pub block_code: String,
}

fn default_min_temp() -> f32 {
    -30.0
}
fn default_max_temp() -> f32 {
    40.0
}
fn default_one() -> f32 {
    1.0
}
fn default_one_i32() -> i32 {
    1
}
fn default_biome() -> i32 {
    -1
}
fn default_half() -> f64 {
    0.5
}

#[derive(Debug, Clone)]
enum ResolvedCode {
    Static(i32),
    RockTyped(String),
}

impl ResolvedCode {
    fn get_optional(&self, first_block_id: i32, registry: &dyn BlockRegistry) -> Option<i32> {
        match self {
            ResolvedCode::Static(id) => Some(*id),
            ResolvedCode::RockTyped(template) => {
                let code = registry.code(first_block_id)?;
                let rock_type = code.split('-').nth(1)?;
                let resolved = template.replace("{rocktype}", rock_type);
                registry.id(&resolved)
            }
        }
    }

    fn get(&self, first_block_id: i32, registry: &dyn BlockRegistry) -> i32 {
        match self {
            ResolvedCode::Static(id) => *id,
            ResolvedCode::RockTyped(template) => {
                let Some(code) = registry.code(first_block_id) else {
                    return 0;
                };
                let Some(rock_type) = code.split('-').nth(1) else {
                    return 0;
                };
                let resolved = template.replace("{rocktype}", rock_type);
                registry.id(&resolved).unwrap_or(0)
            }
        }
    }
}

fn resolve_code(code: &str, registry: &dyn BlockRegistry) -> ResolvedCode {
    if code.contains("{rocktype}") {
        ResolvedCode::RockTyped(code.to_string())
    } else {
        ResolvedCode::Static(registry.id(code).unwrap_or(0))
    }
}

#[derive(Debug, Clone)]
struct ResolvedCodeByMin {
    code: ResolvedCode,
    min_temp: f32,
    min_rain: f32,
    min_fertility: f32,
    max_fertility: f32,
    min_y: f32,
    max_y: f32,
}

#[derive(Debug, Clone)]
struct ResolvedCodeByBiome {
    code: ResolvedCode,
    min_y: f32,
    max_y: f32,
    biome: i32,
}

#[derive(Debug, Clone)]
struct ResolvedBlockLayer {
    code: Option<ResolvedCode>,
    by_min: Vec<ResolvedCodeByMin>,
    by_biome: Vec<ResolvedCodeByBiome>,
    min_temp: f32,
    max_temp: f32,
    min_rain: f32,
    max_rain: f32,
    min_fertility: f32,
    max_fertility: f32,
    min_y: f32,
    max_y: f32,
    biome: i32,
    thickness: i32,
    noise: Option<ClampedSimplexNoise>,
    noise_threshold: f64,
}

impl ResolvedBlockLayer {
    pub(crate) fn calc_trf_distance(
        &self,
        temperature: f32,
        rain_rel: f32,
        fertility_rel: f32,
    ) -> f32 {
        let temp_dist = (temperature - temperature.clamp(self.min_temp, self.max_temp)).abs();
        let rain_dist = (rain_rel - rain_rel.clamp(self.min_rain, self.max_rain)).abs() * 10.0;
        let fert_dist =
            (fertility_rel - fertility_rel.clamp(self.min_fertility, self.max_fertility)).abs()
                * 10.0;
        temp_dist + rain_dist + fert_dist
    }

    pub(crate) fn calc_y_distance(&self, pos_y: i32, map_height: i32) -> f32 {
        let num = pos_y as f32 / map_height as f32;
        (num - num.clamp(self.min_y, self.max_y)).abs() * 10.0
    }

    pub(crate) fn get_block_id(
        &self,
        pos_rand: f64,
        temperature: f32,
        rain_rel: f32,
        fertility_rel: f32,
        first_block_id: i32,
        pos_x: i32,
        pos_y: i32,
        _pos_z: i32,
        map_height: i32,
        biome: i32,
        registry: &dyn BlockRegistry,
    ) -> i32 {
        if let Some(noise) = &self.noise {
            // `BlockLayer.GetBlockId` uses the 3D normalized noise here.
            // The 3D octave is ported separately; until then the layer is
            // treated as fully enabled (the vanilla layer with noise has a
            // high minimum Y and is not reached in normal terrain).
            if noise.noise(pos_x as f64 / 20.0, pos_y as f64 / 20.0) < self.noise_threshold {
                return 0;
            }
        }
        if let Some(code) = &self.code {
            return code.get(first_block_id, registry);
        }
        let y_rel = pos_y as f32 / map_height as f32;
        for blcv in &self.by_biome {
            if blcv.biome == biome
                && ((y_rel - y_rel.clamp(blcv.min_y, blcv.max_y)).abs() * 10.0) as f64 <= pos_rand
            {
                return blcv.code.get(first_block_id, registry);
            }
        }
        for blcv in &self.by_min {
            let y_dist = (y_rel - y_rel.clamp(blcv.min_y, blcv.max_y)).abs() * 10.0;
            let temp_dist = (temperature - temperature.max(blcv.min_temp)).abs();
            let rain_dist = (rain_rel - rain_rel.max(blcv.min_rain)).abs();
            let fert_dist =
                (fertility_rel - fertility_rel.clamp(blcv.min_fertility, blcv.max_fertility)).abs();
            if (temp_dist + rain_dist + fert_dist + y_dist) as f64 <= pos_rand {
                return blcv.code.get(first_block_id, registry);
            }
        }
        0
    }
}

#[derive(Debug, Clone)]
pub struct LakeBedByMin {
    min_temp: f32,
    min_rain: f32,
    max_rain: f32,
    min_y: f32,
    max_y: f32,
    code: ResolvedCode,
}

impl LakeBedByMin {
    fn suitable(&self, temp: f32, rain: f32, y_rel: f32, rnd: f32) -> bool {
        let trans_distance = self.min_temp - temp + 3.0;
        if rain >= self.min_rain
            && rain <= self.max_rain
            && self.min_y <= y_rel
            && self.max_y >= y_rel
        {
            return trans_distance <= rnd * 3.0;
        }
        false
    }
}

#[derive(Debug, Clone)]
pub struct LakeBedLayer {
    layers: Vec<LakeBedByMin>,
}

impl LakeBedLayer {
    pub fn from_json(json: &LakeBedLayerJson, registry: &dyn BlockRegistry) -> Self {
        Self {
            layers: json
                .block_code_by_min
                .iter()
                .map(|b| LakeBedByMin {
                    min_temp: b.min_temp,
                    min_rain: b.min_rain,
                    max_rain: b.max_rain,
                    min_y: b.min_y,
                    max_y: b.max_y,
                    code: resolve_code(&b.block_code, registry),
                })
                .collect(),
        }
    }

    pub fn get_for_depth(
        &self,
        temp: f32,
        rain: f32,
        y_rel: f32,
        pos_rand: f32,
        first_block_id: i32,
        registry: &dyn BlockRegistry,
    ) -> Option<i32> {
        for layer in &self.layers {
            if layer.suitable(temp, rain, y_rel, pos_rand) {
                return Some(layer.code.get(first_block_id, registry));
            }
        }
        None
    }

    pub fn get_suitable(
        &self,
        temp: f32,
        rain: f32,
        y_rel: f32,
        rnd: &mut LcgRandom,
        first_block_id: i32,
        registry: &dyn BlockRegistry,
    ) -> i32 {
        for layer in &self.layers {
            if layer.suitable(temp, rain, y_rel, rnd.next_float()) {
                return layer.code.get(first_block_id, registry);
            }
        }
        0
    }
}

#[derive(Debug, Clone)]
struct ResolvedTallGrassByMin {
    min_temp: f32,
    min_rain: f32,
    max_forest: f32,
    id: i32,
}

#[derive(Debug, Clone)]
struct ResolvedTallGrassByBiome {
    biome: i32,
    id: i32,
}

#[derive(Debug, Clone)]
struct ResolvedTallGrass {
    rnd_weight: f32,
    perlin_weight: f32,
    by_min: Vec<ResolvedTallGrassByMin>,
    by_biome: Vec<ResolvedTallGrassByBiome>,
}

/// Supplies `GetBlockLayerBlock` to schematic placement. Implemented by
/// `BlockLayerGenerator`; kept as a trait so the schematic core stays
/// independent of the full generator.
pub trait LayerBlockProvider {
    #[allow(clippy::too_many_arguments)]
    fn block_layer_block(
        &self,
        unscaled_rain: i32,
        unscaled_temp: i32,
        pos_y: i32,
        rock_block_id: i32,
        for_depth: i32,
        default_block: i32,
        pos: (i32, i32, i32),
        under_water_depth: i32,
        biome: i32,
        map_height: i32,
        registry: &dyn BlockRegistry,
    ) -> i32;
}

/// Fully resolved block-layer generator.
#[derive(Debug, Clone)]
pub struct BlockLayerGenerator {
    layers: Vec<ResolvedBlockLayer>,
    tallgrass: ResolvedTallGrass,
    lakebed: LakeBedLayer,
    oceanbed: LakeBedLayer,
    grass_density: ClampedSimplexNoise,
    grass_height: ClampedSimplexNoise,
    distort_x: SimplexNoise,
    distort_z: SimplexNoise,
    water_block_id: i32,
    salt_water_block_id: i32,
    lake_ice_block_id: i32,
    boiling_water_block_id: i32,
    beach_code: ResolvedCode,
    seed: i64,
    pub transition_size: f32,
}

/// A mutable chunk column with vanilla's `(y * 32 + z) * 32 + x` indexing.
#[derive(Debug, Clone)]
pub struct ChunkColumn {
    pub map_size_y: i32,
    pub solid: Vec<i32>,
    pub fluid: Vec<i32>,
    pub rain_height: Vec<u16>,
    pub terrain_height: Vec<u16>,
    pub top_rock: Vec<i32>,
    /// Placed decors, keyed by local `(x, y, z, faceAndSubposition)`.
    pub decor: std::collections::HashMap<(u16, u16, u16, u16), i32>,
    /// Raw schematic block-entity data, keyed by local `(x, y, z)`.
    pub block_entities: std::collections::HashMap<(u16, u16, u16), String>,
    /// Raw schematic entity data, together with the structure start position
    /// that vanilla passes to `Entity.DidImportOrExport`.
    pub entities: Vec<((i32, i32, i32), String)>,
    /// Vanilla generates deposits for a column during that column's
    /// TerrainFeatures pass. Structure checks in an earlier column must not
    /// see deposits that belong to a later column, so keep each column's
    /// pre-deposit blocks until the column's turn.
    pub deposits_published: bool,
    /// First pre-deposit `(solid, fluid)` written at a block index while the
    /// column is unpublished.
    pub deposit_original: DepositIndexMap,
    /// `withBlockCallback` deposit placements that need the surrounding
    /// blocks (currently saltpeter coating variants).
    pub pending_coatings: Vec<(i32, i32, i32)>,
    /// Final deposit writes for this column. They are re-applied at the
    /// column's TerrainFeatures turn so a neighbouring structure that ran
    /// earlier cannot permanently overwrite them, matching vanilla's
    /// per-column `GenDeposits` -> `GenStructures` order.
    pub deposit_writes: DepositIndexMap,
}

/// Hasher for block-index keys: one multiply instead of SipHash. The keys
/// are dense in-column indices, never attacker controlled, and iteration
/// order of these maps is never observable (distinct indices).
#[derive(Default, Clone, Copy)]
pub struct BlockIndexHasher(u64);

impl std::hash::Hasher for BlockIndexHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ i as u64).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

pub type DepositIndexMap = std::collections::HashMap<
    u32,
    (i32, i32),
    std::hash::BuildHasherDefault<BlockIndexHasher>,
>;

impl ChunkColumn {
    pub fn new(map_size_y: i32) -> Self {
        Self {
            map_size_y,
            solid: vec![0; (map_size_y * 32 * 32) as usize],
            fluid: vec![0; (map_size_y * 32 * 32) as usize],
            rain_height: vec![0; 1024],
            terrain_height: vec![0; 1024],
            top_rock: vec![0; 1024],
            decor: std::collections::HashMap::new(),
            block_entities: std::collections::HashMap::new(),
            entities: Vec::new(),
            deposits_published: true,
            deposit_original: DepositIndexMap::default(),
            pending_coatings: Vec::new(),
            deposit_writes: DepositIndexMap::default(),
        }
    }

    #[inline]
    pub fn index(y: i32, x: i32, z: i32) -> usize {
        ((y * 32 + z) * 32 + x) as usize
    }

    #[inline]
    pub fn get_block(&self, x: i32, y: i32, z: i32) -> i32 {
        self.solid[Self::index(y, x, z)]
    }

    #[inline]
    pub fn set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        let index = Self::index(y, x, z) as u32;
        if !self.deposits_published && !self.deposit_original.is_empty() {
            self.deposit_original.remove(&index);
        }
        self.solid[index as usize] = id;
    }

    /// Write a deposit block, preserving the first pre-deposit value for
    /// structure checks performed before this column's TerrainFeatures pass.
    #[inline]
    pub fn set_deposit_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        let index = Self::index(y, x, z) as u32;
        self.deposit_original
            .entry(index)
            .or_insert((self.solid[index as usize], self.fluid[index as usize]));
        self.solid[index as usize] = id;
        self.deposit_writes.entry(index).or_insert((0, 0)).0 = id;
    }

    #[inline]
    pub fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        self.fluid[Self::index(y, x, z)]
    }

    #[inline]
    pub fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        let index = Self::index(y, x, z) as u32;
        if !self.deposits_published && !self.deposit_original.is_empty() {
            self.deposit_original.remove(&index);
        }
        self.fluid[index as usize] = id;
    }

    /// Write a deposit fluid value while preserving the pre-deposit state.
    #[inline]
    pub fn set_deposit_fluid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        let index = Self::index(y, x, z) as u32;
        self.deposit_original
            .entry(index)
            .or_insert((self.solid[index as usize], self.fluid[index as usize]));
        self.fluid[index as usize] = id;
        self.deposit_writes.entry(index).or_insert((0, 0)).1 = id;
    }

    #[inline]
    pub fn set_decor(&mut self, x: i32, y: i32, z: i32, face_and_subposition: i32, id: i32) {
        if !(0..32).contains(&x)
            || !(0..32).contains(&z)
            || !(0..self.map_size_y).contains(&y)
            || face_and_subposition < 0
        {
            return;
        }
        let key = (x as u16, y as u16, z as u16, face_and_subposition as u16);
        if id == 0 {
            self.decor.remove(&key);
        } else {
            self.decor.insert(key, id);
        }
    }

    /// Store a block entity whose payload is a raw `TreeAttribute` blob.
    pub fn spawn_block_entity_bytes(&mut self, x: i32, y: i32, z: i32, data: &[u8]) {
        if !(0..32).contains(&x) || !(0..32).contains(&z) || !(0..self.map_size_y).contains(&y) {
            return;
        }
        let encoded = crate::dungeonmeta::encode_ascii85(data);
        self.block_entities
            .insert((x as u16, y as u16, z as u16), encoded);
    }

    pub fn spawn_block_entity(&mut self, x: i32, y: i32, z: i32, data: &str) {
        if !(0..32).contains(&x) || !(0..32).contains(&z) || !(0..self.map_size_y).contains(&y) {
            return;
        }
        self.block_entities
            .insert((x as u16, y as u16, z as u16), data.to_string());
    }

    pub fn add_entity(&mut self, start: (i32, i32, i32), data: &str) {
        self.entities.push((start, data.to_string()));
    }

    #[inline]
    pub fn get_decor(&self, x: i32, y: i32, z: i32, face_and_subposition: i32) -> i32 {
        self.decor
            .get(&(x as u16, y as u16, z as u16, face_and_subposition as u16))
            .copied()
            .unwrap_or(0)
    }
}

/// Maps required by `GenBlockLayers`. All arrays are unpadded where vanilla
/// uses `GetUnpaddedInt`; the climate map keeps its two-pixel padding.
pub struct LayerMaps<'a> {
    pub climate: Map2D<'a>,
    pub forest: Map2D<'a>,
    pub beach: Map2D<'a>,
    pub biome: Map2D<'a>,
}

impl BlockLayerGenerator {
    pub fn new(config: &BlockLayerConfigJson, seed: i64, registry: &dyn BlockRegistry) -> Self {
        let mut rnd = LcgRandom::new(seed);
        let grass_density = ClampedSimplexNoise::new(vec![4.0], vec![0.5], rnd.next_int31() as i64);
        let grass_height = ClampedSimplexNoise::new(vec![1.5], vec![0.5], rnd.next_int31() as i64);

        let layers = config
            .blocklayers
            .iter()
            .enumerate()
            .map(|(i, layer)| {
                let mut layer_rnd = DotNetRandom::new((seed as i32).wrapping_add(i as i32));
                let noise = layer.noise_amplitudes.as_ref().map(|amps| {
                    ClampedSimplexNoise::new(
                        amps.clone(),
                        layer.noise_frequencies.clone().unwrap_or_default(),
                        layer_rnd.next() as i64,
                    )
                });
                ResolvedBlockLayer {
                    code: layer
                        .block_code
                        .as_deref()
                        .map(|c| resolve_code(c, registry)),
                    by_min: layer
                        .block_code_by_min
                        .iter()
                        .map(|b| ResolvedCodeByMin {
                            code: resolve_code(&b.block_code, registry),
                            min_temp: b.min_temp,
                            min_rain: b.min_rain,
                            min_fertility: b.min_fertility,
                            max_fertility: b.max_fertility,
                            min_y: b.min_y,
                            max_y: b.max_y,
                        })
                        .collect(),
                    by_biome: layer
                        .block_code_by_biome
                        .iter()
                        .map(|b| ResolvedCodeByBiome {
                            code: resolve_code(&b.block_code, registry),
                            min_y: b.min_y,
                            max_y: b.max_y,
                            biome: b.biome,
                        })
                        .collect(),
                    min_temp: layer.min_temp,
                    max_temp: layer.max_temp,
                    min_rain: layer.min_rain,
                    max_rain: layer.max_rain,
                    min_fertility: layer.min_fertility,
                    max_fertility: layer.max_fertility,
                    min_y: layer.min_y,
                    max_y: layer.max_y,
                    biome: layer.biome,
                    thickness: layer.thickness,
                    noise,
                    noise_threshold: layer.noise_threshold,
                }
            })
            .collect();

        Self {
            layers,
            tallgrass: ResolvedTallGrass {
                rnd_weight: config.tallgrass.rnd_weight,
                perlin_weight: config.tallgrass.perlin_weight,
                by_min: config
                    .tallgrass
                    .block_code_by_min
                    .iter()
                    .map(|b| ResolvedTallGrassByMin {
                        min_temp: b.min_temp,
                        min_rain: b.min_rain,
                        max_forest: b.max_forest,
                        id: registry.id(&b.block_code).unwrap_or(0),
                    })
                    .collect(),
                by_biome: config
                    .tallgrass
                    .block_code_by_biome
                    .iter()
                    .map(|b| ResolvedTallGrassByBiome {
                        biome: b.biome,
                        id: registry.id(&b.block_code).unwrap_or(0),
                    })
                    .collect(),
            },
            lakebed: LakeBedLayer::from_json(&config.lakebedlayer, registry),
            oceanbed: LakeBedLayer::from_json(&config.oceanbedlayer, registry),
            grass_density,
            grass_height,
            distort_x: SimplexNoise::new(
                vec![14.0, 9.0, 6.0, 3.0],
                vec![0.01, 0.02, 0.04, 0.08],
                SEA_LEVEL as i64 + 20_980,
            ),
            distort_z: SimplexNoise::new(
                vec![14.0, 9.0, 6.0, 3.0],
                vec![0.01, 0.02, 0.04, 0.08],
                SEA_LEVEL as i64 + 20_981,
            ),
            water_block_id: registry.id("water-still-7").unwrap_or(0),
            salt_water_block_id: registry.id("saltwater-still-7").unwrap_or(0),
            lake_ice_block_id: registry.id("lakeice").unwrap_or(0),
            boiling_water_block_id: registry.id("boilingwater-still-7").unwrap_or(0),
            beach_code: resolve_code(&config.beachlayer.block_code, registry),
            seed,
            transition_size: config.block_layer_transition_size,
        }
    }

    /// Apply the block layers and return the LCG state where vanilla's
    /// shared `GenBlockLayers.rnd` would be after this chunk's Terrain pass.
    /// Story structures reuse the continuation for `GenerateGrass`.
    pub fn apply(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        maps: &LayerMaps<'_>,
        column: &mut ChunkColumn,
        registry: &dyn BlockRegistry,
    ) -> LcgRandom {
        let map_height = column.map_size_y;
        let region_chunk_size = REGION_CHUNK_SIZE;
        let rdx = chunk_x.rem_euclid(region_chunk_size);
        let rdz = chunk_z.rem_euclid(region_chunk_size);

        let climate_step = maps.climate.inner_size as f32 / region_chunk_size as f32;
        let forest_step = maps.forest.inner_size as f32 / region_chunk_size as f32;
        let beach_step = maps.beach.inner_size as f32 / region_chunk_size as f32;
        let biome_step = maps.biome.inner_size as f32 / region_chunk_size as f32;

        let forest_up_left = maps.forest.get_unpadded_int(
            (rdx as f32 * forest_step) as i32,
            (rdz as f32 * forest_step) as i32,
        );
        let forest_up_right = maps.forest.get_unpadded_int(
            (rdx as f32 * forest_step + forest_step) as i32,
            (rdz as f32 * forest_step) as i32,
        );
        let forest_bot_left = maps.forest.get_unpadded_int(
            (rdx as f32 * forest_step) as i32,
            (rdz as f32 * forest_step + forest_step) as i32,
        );
        let forest_bot_right = maps.forest.get_unpadded_int(
            (rdx as f32 * forest_step + forest_step) as i32,
            (rdz as f32 * forest_step + forest_step) as i32,
        );
        let beach_up_left = maps.beach.get_unpadded_int(
            (rdx as f32 * beach_step) as i32,
            (rdz as f32 * beach_step) as i32,
        );
        let beach_up_right = maps.beach.get_unpadded_int(
            (rdx as f32 * beach_step + beach_step) as i32,
            (rdz as f32 * beach_step) as i32,
        );
        let beach_bot_left = maps.beach.get_unpadded_int(
            (rdx as f32 * beach_step) as i32,
            (rdz as f32 * beach_step + beach_step) as i32,
        );
        let beach_bot_right = maps.beach.get_unpadded_int(
            (rdx as f32 * beach_step + beach_step) as i32,
            (rdz as f32 * beach_step + beach_step) as i32,
        );

        let _ = map_height;
        let mut rnd = LcgRandom::new(self.seed);
        rnd.init_position_seed(chunk_x, chunk_z);
        self.apply_inner(
            chunk_x,
            chunk_z,
            maps,
            column,
            registry,
            rdx,
            rdz,
            climate_step,
            forest_up_left,
            forest_up_right,
            forest_bot_left,
            forest_bot_right,
            beach_up_left,
            beach_up_right,
            beach_bot_left,
            beach_bot_right,
            biome_step,
            &mut rnd,
        );
        rnd
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_inner(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        maps: &LayerMaps<'_>,
        column: &mut ChunkColumn,
        registry: &dyn BlockRegistry,
        rdx: i32,
        rdz: i32,
        climate_step: f32,
        forest_up_left: i32,
        forest_up_right: i32,
        forest_bot_left: i32,
        forest_bot_right: i32,
        beach_up_left: i32,
        beach_up_right: i32,
        beach_bot_left: i32,
        beach_bot_right: i32,
        biome_step: f32,
        rnd: &mut LcgRandom,
    ) {
        let map_height = column.map_size_y;
        let transition_size = self.transition_size;
        for x in 0..32 {
            for z in 0..32 {
                let biome = maps.biome.get_unpadded_int(
                    (rdx as f32 * biome_step + x as f32 / 32.0 * biome_step) as i32,
                    (rdz as f32 * biome_step + z as f32 / 32.0 * biome_step) as i32,
                );
                let world_x = chunk_x * 32 + x;
                let world_z = chunk_z * 32 + z;
                let distx = self.distort_x.noise(world_x as f64, world_z as f64);
                let distz = self.distort_z.noise(world_x as f64, world_z as f64);
                let rnd_offset = (distx / 5.0) as i32;
                let transition_rand =
                    ((murmur_hash3(world_x, 1, world_z) as f64 / 2_147_483_647.0) + 1.0)
                        * transition_size as f64;
                let pos_y = column.rain_height[(z * 32 + x) as usize] as i32;
                if pos_y >= map_height {
                    continue;
                }
                let unpadded_color_lerped = maps.climate.get_unpadded_color_lerped(
                    rdx as f32 * climate_step + climate_step * (x as f32 + distx as f32) / 32.0,
                    rdz as f32 * climate_step + climate_step * (z as f32 + distz as f32) / 32.0,
                );
                let temp_unscaled = (unpadded_color_lerped >> 16) & 0xFF;
                let temp = get_scaled_adjusted_temperature_float(
                    temp_unscaled,
                    pos_y - SEA_LEVEL + rnd_offset,
                );
                let temp_rel =
                    get_adjusted_temperature(temp_unscaled, pos_y - SEA_LEVEL + rnd_offset) as f32
                        / 255.0;
                let rain_rel =
                    get_rain_fall((unpadded_color_lerped >> 8) & 0xFF, pos_y + rnd_offset) as f32
                        / 255.0;
                let forest_rel = bi_lerp(
                    forest_up_left as f32,
                    forest_up_right as f32,
                    forest_bot_left as f32,
                    forest_bot_right as f32,
                    x as f32 / 32.0,
                    z as f32 / 32.0,
                ) / 255.0;
                let prev_y = pos_y;
                let mut rocky = column.terrain_height[(z * 32 + x) as usize] as i32;
                let rock_block_id = column.get_block(x, rocky, z);
                let material = registry.material(rock_block_id);
                if material != 6 && material != 8 {
                    continue;
                }
                if rocky < SEA_LEVEL {
                    let sea_level_rise =
                        (((0.5 - rain_rel) * 40.0).max(0.0)).min((SEA_LEVEL - rocky) as f32) as i32;
                    let current = column.terrain_height[(z * 32 + x) as usize] as i32;
                    column.terrain_height[(z * 32 + x) as usize] =
                        (rocky + sea_level_rise - 1).max(current) as u16;
                    let mut rise = sea_level_rise;
                    while rise > 0 {
                        column.set_block(x, rocky, z, rock_block_id);
                        column.set_fluid(x, rocky, z, 0);
                        rocky += 1;
                        rise -= 1;
                    }
                }
                let dist_y =
                    (self.distort_x.noise(-(world_x as f64), -(world_z as f64)) / 4.0) as i32;
                let pos_y = self.put_layers(
                    transition_rand,
                    x,
                    z,
                    dist_y,
                    pos_y,
                    world_x,
                    world_z,
                    column,
                    rain_rel,
                    temp,
                    temp_unscaled,
                    biome,
                    registry,
                    rnd,
                );
                if prev_y == SEA_LEVEL - 1 {
                    let beach_rel = bi_lerp(
                        beach_up_left as f32,
                        beach_up_right as f32,
                        beach_bot_left as f32,
                        beach_bot_right as f32,
                        x as f32 / 32.0,
                        z as f32 / 32.0,
                    ) / 255.0;
                    self.gen_beach(x, prev_y, z, column, beach_rel, rock_block_id, registry);
                }
                self.place_tall_grass(
                    x, prev_y, z, column, rain_rel, temp_rel, temp, forest_rel, biome, registry,
                    rnd,
                );
                let _ = pos_y;
            }
        }
    }

    /// Vanilla `ModStdWorldGen.GenerateGrass`, used by story structures after
    /// their schematic was placed. The caller supplies the LCG continuation
    /// from this chunk's block-layer pass.
    #[allow(clippy::too_many_arguments)]
    pub fn generate_grass(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        column: &mut ChunkColumn,
        maps: &LayerMaps<'_>,
        rnd: &mut LcgRandom,
        registry: &dyn BlockRegistry,
    ) {
        let map_height = column.map_size_y;
        let rdx = chunk_x.rem_euclid(REGION_CHUNK_SIZE);
        let rdz = chunk_z.rem_euclid(REGION_CHUNK_SIZE);
        let climate_step = maps.climate.inner_size as f32 / REGION_CHUNK_SIZE as f32;
        let forest_step = maps.forest.inner_size as f32 / REGION_CHUNK_SIZE as f32;
        let forest_up_left = maps.forest.get_unpadded_int(
            (rdx as f32 * forest_step) as i32,
            (rdz as f32 * forest_step) as i32,
        );
        let forest_up_right = maps.forest.get_unpadded_int(
            (rdx as f32 * forest_step + forest_step) as i32,
            (rdz as f32 * forest_step) as i32,
        );
        let forest_bot_left = maps.forest.get_unpadded_int(
            (rdx as f32 * forest_step) as i32,
            (rdz as f32 * forest_step + forest_step) as i32,
        );
        let forest_bot_right = maps.forest.get_unpadded_int(
            (rdx as f32 * forest_step + forest_step) as i32,
            (rdz as f32 * forest_step + forest_step) as i32,
        );
        for x in 0..32 {
            for z in 0..32 {
                let world_x = chunk_x * 32 + x;
                let world_z = chunk_z * 32 + z;
                let (distx, distz, rnd_offset) = self.randomly_adjust_position(world_x, world_z);
                let pos_y = column.rain_height[(z * 32 + x) as usize] as i32;
                if pos_y >= map_height {
                    continue;
                }
                let color = maps.climate.get_unpadded_color_lerped(
                    rdx as f32 * climate_step + climate_step * (x as f32 + distx as f32) / 32.0,
                    rdz as f32 * climate_step + climate_step * (z as f32 + distz as f32) / 32.0,
                );
                let unscaled_temp = (color >> 16) & 0xFF;
                let temp = get_scaled_adjusted_temperature_float(
                    unscaled_temp,
                    pos_y - SEA_LEVEL + rnd_offset,
                );
                let temp_rel =
                    get_adjusted_temperature(unscaled_temp, pos_y - SEA_LEVEL + rnd_offset) as f32
                        / 255.0;
                let rain_rel =
                    get_rain_fall((color >> 8) & 0xFF, pos_y + rnd_offset) as f32 / 255.0;
                let forest_rel = bi_lerp(
                    forest_up_left as f32,
                    forest_up_right as f32,
                    forest_bot_left as f32,
                    forest_bot_right as f32,
                    x as f32 / 32.0,
                    z as f32 / 32.0,
                ) / 255.0;
                let terrain_y = column.terrain_height[(z * 32 + x) as usize] as i32;
                if terrain_y < 0 || terrain_y >= map_height {
                    continue;
                }
                let rock_block = column.get_block(x, terrain_y, z);
                if registry.material(rock_block) == 1 {
                    self.place_tall_grass(
                        x, pos_y, z, column, rain_rel, temp_rel, temp, forest_rel, 0, registry, rnd,
                    );
                }
            }
        }
    }

    /// Vanilla `GenBlockLayers.RandomlyAdjustPosition`.
    pub fn randomly_adjust_position(&self, world_x: i32, world_z: i32) -> (f64, f64, i32) {
        let distx = self.distort_x.noise(world_x as f64, world_z as f64);
        let distz = self.distort_z.noise(world_x as f64, world_z as f64);
        (distx, distz, (distx / 5.0) as i32)
    }

    /// Vanilla `BlockSchematicStructure.GetBlockLayerBlock`, used when a
    /// surface structure replaces soil/grass with the appropriate block layer.
    #[allow(clippy::too_many_arguments)]
    pub fn get_block_layer_block(
        &self,
        unscaled_rain: i32,
        unscaled_temp: i32,
        pos_y: i32,
        rock_block_id: i32,
        for_depth: i32,
        default_block: i32,
        pos: (i32, i32, i32),
        under_water_depth: i32,
        biome: i32,
        map_height: i32,
        registry: &dyn BlockRegistry,
    ) -> i32 {
        let mut for_depth = for_depth;
        let distx = self.distort_x.noise(pos.0 as f64, pos.2 as f64) as f32;
        let temperature = get_scaled_adjusted_temperature_float(
            unscaled_temp,
            pos_y - SEA_LEVEL + (distx / 5.0) as i32,
        );
        let rain_rel = get_rain_fall(unscaled_rain, pos_y) as f32 / 255.0;
        let height_rel = (pos_y - SEA_LEVEL) as f32 / (map_height - SEA_LEVEL) as f32;
        let fertility_rel =
            get_fertility_from_unscaled_temp((rain_rel * 255.0) as i32, unscaled_temp, height_rel)
                as f32
                / 255.0;
        let pos_rand = (murmur_hash3(pos.0, 1, pos.2) as f64 / 2_147_483_647.0 + 1.0)
            * self.transition_size as f64;
        if under_water_depth < 0 {
            for layer in &self.layers {
                let y_dist = layer.calc_y_distance(pos_y, map_height);
                if (layer.calc_trf_distance(temperature, rain_rel, fertility_rel) + y_dist) as f64
                    > pos_rand
                {
                    continue;
                }
                let block_id = layer.get_block_id(
                    pos_rand,
                    temperature,
                    rain_rel,
                    fertility_rel,
                    rock_block_id,
                    pos.0,
                    pos_y,
                    pos.2,
                    map_height,
                    biome,
                    registry,
                );
                if block_id != 0 {
                    if for_depth <= 0 {
                        return block_id;
                    }
                    for_depth -= 1;
                }
            }
        } else if let Some(id) = self.lakebed.get_for_depth(
            temperature,
            rain_rel,
            pos_y as f32 / map_height as f32,
            pos_rand as f32,
            rock_block_id,
            registry,
        ) {
            return id;
        }
        default_block
    }

    #[allow(clippy::too_many_arguments)]
    fn put_layers(
        &self,
        pos_rand: f64,
        x: i32,
        z: i32,
        pos_y_offs: i32,
        start_pos_y: i32,
        world_x: i32,
        world_z: i32,
        column: &mut ChunkColumn,
        rain_rel: f32,
        temp: f32,
        unscaled_temp: i32,
        biome: i32,
        registry: &dyn BlockRegistry,
        rnd: &mut LcgRandom,
    ) -> i32 {
        let mut i = 0usize;
        let mut j = 0usize;
        let mut under_water = false;
        let mut is_ocean = false;
        let mut under_ice = false;
        let mut first = true;
        let mut block_layers_ids = Vec::new();
        let mut layers_under_water = Vec::new();
        let start_pos_y_copy = start_pos_y;
        let mut pos_y = start_pos_y;
        while pos_y > 0 {
            let index = ChunkColumn::index(pos_y, x, z);
            let mut block_id = column.solid[index];
            if block_id == 0 {
                block_id = column.fluid[index];
            }
            pos_y -= 1;
            if block_id != 0 {
                if block_id == self.salt_water_block_id {
                    is_ocean = true;
                    under_water = true;
                    continue;
                }
                if block_id == self.water_block_id || block_id == self.boiling_water_block_id {
                    under_water = true;
                    continue;
                }
                if block_id == self.lake_ice_block_id {
                    under_ice = true;
                    continue;
                }
                if first {
                    column.top_rock[(z * 32 + x) as usize] = block_id;
                    if under_ice {
                        break;
                    }
                    self.load_block_layers(
                        pos_rand,
                        rain_rel,
                        temp,
                        unscaled_temp,
                        start_pos_y_copy + pos_y_offs,
                        pos_y,
                        block_id,
                        is_ocean,
                        biome,
                        x,
                        z,
                        world_x,
                        world_z,
                        &mut block_layers_ids,
                        &mut layers_under_water,
                        column,
                        registry,
                        rnd,
                    );
                    first = false;
                    if !under_water {
                        column.rain_height[(z * 32 + x) as usize] = (pos_y + 1) as u16;
                    }
                }
                if i >= block_layers_ids.len() || (under_water && j >= layers_under_water.len()) {
                    return pos_y;
                }
                let layer_id = if under_water {
                    let id = layers_under_water[j];
                    j += 1;
                    id
                } else {
                    let id = block_layers_ids[i];
                    i += 1;
                    id
                };
                column.solid[index] = layer_id;
                column.fluid[index] = 0;
            } else if (i > 0 && temp > -18.0) || j > 0 {
                return pos_y;
            }
        }
        pos_y
    }

    #[allow(clippy::too_many_arguments)]
    fn load_block_layers(
        &self,
        pos_rand: f64,
        rain_rel: f32,
        temperature: f32,
        unscaled_temp: i32,
        pos_y_start: i32,
        first_block_y: i32,
        first_block_id: i32,
        is_ocean: bool,
        biome: i32,
        _x: i32,
        _z: i32,
        world_x: i32,
        world_z: i32,
        block_layers_ids: &mut Vec<i32>,
        layers_under_water: &mut Vec<i32>,
        column: &ChunkColumn,
        registry: &dyn BlockRegistry,
        rnd: &mut LcgRandom,
    ) {
        let map_height = column.map_size_y;
        let block_pos_y = first_block_y;
        let mut temperature = temperature;
        let mut pos_y = pos_y_start;
        let mut height_rel =
            (pos_y as f32 - SEA_LEVEL as f32) / (map_height as f32 - SEA_LEVEL as f32);
        let mut fertility_rel =
            get_fertility_from_unscaled_temp((rain_rel * 255.0) as i32, unscaled_temp, height_rel)
                as f32
                / 255.0;
        let num = soil_thickness(rain_rel, temperature, pos_y - SEA_LEVEL, 1.0);
        let mut depth = num as i32;
        if num - depth as f32 > rnd.next_float() {
            depth += 1;
        }
        if temperature < -16.0 {
            depth += 10;
        }
        block_layers_ids.clear();
        for layer in &self.layers {
            let mut y_dist = layer.calc_y_distance(pos_y, map_height);
            let mut trf_dist = layer.calc_trf_distance(temperature, rain_rel, fertility_rel);
            if layer.biome != -1 {
                if layer.biome != biome {
                    continue;
                }
                trf_dist = 0.0;
            }
            if (trf_dist + y_dist) as f64 <= pos_rand {
                let block_id = layer.get_block_id(
                    pos_rand,
                    temperature,
                    rain_rel,
                    fertility_rel,
                    first_block_id,
                    world_x,
                    block_pos_y,
                    world_z,
                    map_height,
                    biome,
                    registry,
                );
                if block_id != 0 {
                    block_layers_ids.push(block_id);
                    if layer.thickness > 1 {
                        let mut i = 1;
                        while (i as f32) < layer.thickness as f32 * (1.0 - trf_dist * y_dist) {
                            block_layers_ids.push(block_id);
                            let a = pos_y as f32 / map_height as f32;
                            pos_y -= 1;
                            let b = pos_y as f32 / map_height as f32;
                            y_dist = (a - b.min(layer.max_y)).abs();
                            pos_y -= 1;
                            i += 1;
                        }
                    }
                    pos_y -= 1;
                    temperature =
                        get_scaled_adjusted_temperature_float(unscaled_temp, pos_y - SEA_LEVEL);
                    height_rel =
                        (pos_y as f32 - SEA_LEVEL as f32) / (map_height as f32 - SEA_LEVEL as f32);
                    fertility_rel = get_fertility_from_unscaled_temp(
                        (rain_rel * 255.0) as i32,
                        unscaled_temp,
                        height_rel,
                    ) as f32
                        / 255.0;
                }
            }
            if block_layers_ids.len() >= depth as usize {
                break;
            }
        }
        let lake_bed = if is_ocean {
            &self.oceanbed
        } else {
            &self.lakebed
        };
        let lake_bed_id = lake_bed.get_suitable(
            temperature,
            rain_rel,
            pos_y as f32 / map_height as f32,
            rnd,
            first_block_id,
            registry,
        );
        layers_under_water.clear();
        if lake_bed_id != 0 {
            layers_under_water.push(lake_bed_id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn gen_beach(
        &self,
        x: i32,
        pos_y: i32,
        z: i32,
        column: &mut ChunkColumn,
        beach_rel: f32,
        top_rock_id: i32,
        registry: &dyn BlockRegistry,
    ) {
        let Some(sand_block_id) = self.beach_code.get_optional(top_rock_id, registry) else {
            return;
        };
        if beach_rel as f64 <= 0.5 {
            return;
        }
        let index = ChunkColumn::index(pos_y, x, z);
        if column.solid[index] == 0 {
            return;
        }
        let fluid_id = column.fluid[index];
        if fluid_id != self.water_block_id && fluid_id != self.lake_ice_block_id {
            column.solid[index] = sand_block_id;
            if fluid_id != 0 {
                column.fluid[index] = 0;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_tall_grass(
        &self,
        x: i32,
        pos_y: i32,
        z: i32,
        column: &mut ChunkColumn,
        rain_rel: f32,
        temp_rel: f32,
        temp: f32,
        forest_rel: f32,
        biome: i32,
        registry: &dyn BlockRegistry,
        rnd: &mut LcgRandom,
    ) {
        let rnd_double = rnd.next_double();
        let density = self
            .grass_density
            .noise_with_offset(x as f64, z as f64, -0.5);
        let num = self.tallgrass.rnd_weight as f64 * rnd_double
            + self.tallgrass.perlin_weight as f64 * density;
        let extra_grass = ((rain_rel * temp_rel) as f64 - 0.25).max(0.0);
        let threshold = (forest_rel as f64 - extra_grass).clamp(0.05, 0.99);
        if num <= threshold || pos_y >= column.map_size_y - 1 || pos_y < 1 {
            return;
        }
        let block_id = column.get_block(x, pos_y, z);
        if registry.fertility(block_id) <= rnd.next_int(100) {
            return;
        }
        if !self.tallgrass.by_biome.is_empty() {
            let gh = (self.grass_height.noise(x as f64, z as f64)
                * self.tallgrass.by_biome.len() as f64
                - 1.0)
                .max(0.0);
            let start = gh as usize + usize::from(rnd.next_double() < gh);
            for layer in self.tallgrass.by_biome.iter().skip(start) {
                if layer.biome == -1 || layer.biome == biome {
                    column.set_block(x, pos_y + 1, z, layer.id);
                    return;
                }
            }
        }
        if self.tallgrass.by_min.is_empty() {
            return;
        }
        let gheight = (self.grass_height.noise(x as f64, z as f64)
            * self.tallgrass.by_min.len() as f64
            - 1.0)
            .max(0.0);
        let start = gheight as usize + usize::from(rnd.next_double() < gheight);
        for layer in self.tallgrass.by_min.iter().skip(start) {
            if forest_rel <= layer.max_forest
                && rain_rel >= layer.min_rain
                && temp >= layer.min_temp
            {
                column.set_block(x, pos_y + 1, z, layer.id);
                break;
            }
        }
        let _ = num;
    }
}

fn bi_lerp(a: f32, b: f32, c: f32, d: f32, x: f32, z: f32) -> f32 {
    let top = a + (b - a) * x;
    let bot = c + (d - c) * x;
    top + (bot - top) * z
}

impl LayerBlockProvider for BlockLayerGenerator {
    fn block_layer_block(
        &self,
        unscaled_rain: i32,
        unscaled_temp: i32,
        pos_y: i32,
        rock_block_id: i32,
        for_depth: i32,
        default_block: i32,
        pos: (i32, i32, i32),
        under_water_depth: i32,
        biome: i32,
        map_height: i32,
        registry: &dyn BlockRegistry,
    ) -> i32 {
        BlockLayerGenerator::get_block_layer_block(
            self,
            unscaled_rain,
            unscaled_temp,
            pos_y,
            rock_block_id,
            for_depth,
            default_block,
            pos,
            under_water_depth,
            biome,
            map_height,
            registry,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_sampling_clamps_out_of_world_coordinates() {
        let mut data = vec![0; 16];
        data[5] = 7;
        data[6] = 8;
        data[9] = 9;
        data[10] = 10;
        let map = Map2D::new(&data, 4, 1, 2);
        assert_eq!(map.get_unpadded_int(-5, -5), 7);
        assert_eq!(map.get_unpadded_int(100, 100), 10);
        assert_eq!(map.get_unpadded_color_lerped(-100.0, -100.0), 7);
    }
}
