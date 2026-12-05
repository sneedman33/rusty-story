//! Vanilla landform map generation (`NoiseLandforms` + `MapLayerLandforms`).

use serde::Deserialize;

use crate::climate::{
    get_scaled_adjusted_temperature, ClimateConfig, ClimateNoise, NoiseClimateRealistic,
};
use crate::noise::{NoiseBase, NormalizedSimplexNoise};

const LAND_FORM_MAP_SCALE: i32 = 16;
const LAND_FORM_MAP_PADDING: i32 = 4;
const REGION_SIZE: i32 = 512;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LandformsFile {
    variants: Vec<VariantJson>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VariantJson {
    #[allow(dead_code)]
    code: String,
    #[serde(default)]
    weight: f64,
    #[serde(default)]
    use_climate_map: bool,
    #[serde(default = "default_min_temp")]
    min_temp: f32,
    #[serde(default = "default_max_temp")]
    max_temp: f32,
    #[serde(default)]
    min_rain: i32,
    #[serde(default = "default_max_rain")]
    max_rain: i32,
    #[serde(default)]
    chance: f32,
    #[serde(default)]
    mutations: Vec<VariantJson>,
    #[serde(default)]
    terrain_octaves: Option<Vec<f64>>,
    #[serde(default)]
    terrain_octave_thresholds: Option<Vec<f64>>,
    #[serde(default)]
    terrain_y_key_positions: Option<Vec<f32>>,
    #[serde(default)]
    terrain_y_key_thresholds: Option<Vec<f32>>,
}

fn default_min_temp() -> f32 {
    -50.0
}
fn default_max_temp() -> f32 {
    50.0
}
fn default_max_rain() -> i32 {
    255
}

#[derive(Debug, Clone)]
struct FlatLandform {
    code: String,
    weight: f64,
    use_climate_map: bool,
    min_temp: f32,
    max_temp: f32,
    min_rain: i32,
    max_rain: i32,
    chance: f32,
    mutations: Vec<usize>,
    terrain_octaves: Vec<f64>,
    terrain_octave_thresholds: Vec<f64>,
    terrain_y_thresholds: Vec<f32>,
    y_key_positions: Vec<f32>,
    y_key_thresholds: Vec<f32>,
}

impl FlatLandform {
    fn from_json(value: &VariantJson, parent: Option<&FlatLandform>, map_size_y: i32) -> Self {
        let terrain_octaves = value
            .terrain_octaves
            .clone()
            .or_else(|| parent.map(|parent| parent.terrain_octaves.clone()))
            .unwrap_or_default();
        let terrain_octave_thresholds = value
            .terrain_octave_thresholds
            .clone()
            .or_else(|| parent.map(|parent| parent.terrain_octave_thresholds.clone()))
            .unwrap_or_else(|| vec![0.0; 11]);
        let terrain_y_key_positions = value
            .terrain_y_key_positions
            .clone()
            .or_else(|| parent.map(|parent| parent.y_key_positions.clone()))
            .unwrap_or_default();
        let terrain_y_key_thresholds = value
            .terrain_y_key_thresholds
            .clone()
            .or_else(|| parent.map(|parent| parent.y_key_thresholds.clone()))
            .unwrap_or_default();
        let mut landform = Self {
            code: value.code.clone(),
            weight: value.weight,
            use_climate_map: value.use_climate_map,
            min_temp: value.min_temp,
            max_temp: value.max_temp,
            min_rain: value.min_rain,
            max_rain: value.max_rain,
            chance: value.chance,
            mutations: Vec::new(),
            terrain_octaves,
            terrain_octave_thresholds,
            terrain_y_thresholds: Vec::new(),
            y_key_positions: terrain_y_key_positions,
            y_key_thresholds: terrain_y_key_thresholds,
        };
        landform.init_terrain(map_size_y);
        landform
    }

    fn init_terrain(&mut self, map_size_y: i32) {
        let octaves = 9 + (map_size_y - 256) / 128;
        let octaves = octaves.max(1) as usize;
        if self.terrain_octaves.len() < octaves {
            let last = *self.terrain_octaves.last().unwrap_or(&0.0);
            let mut add_sum = 0.0;
            let mut ext = Vec::with_capacity(octaves - self.terrain_octaves.len());
            for i in 0..octaves - self.terrain_octaves.len() {
                let value = 0.8f64.powi(i as i32 + 1);
                ext.push(last * value);
                add_sum += value;
            }
            let prev_sum: f64 = self.terrain_octaves.iter().sum();
            if prev_sum != 0.0 {
                for value in &mut self.terrain_octaves {
                    *value *= (prev_sum + add_sum) / prev_sum;
                }
            }
            self.terrain_octaves.extend(ext);
        }
        if self.terrain_octave_thresholds.len() < octaves {
            let last = *self.terrain_octave_thresholds.last().unwrap_or(&0.0);
            self.terrain_octave_thresholds.resize(octaves, last);
        }
        self.terrain_y_thresholds = vec![1.0; map_size_y.max(1) as usize];
        let mut cur_threshold = 1.0f32;
        let mut cur_threshold_y = 0.0f32;
        let mut cur_threshold_pos: i32 = -1;
        for y in 0..map_size_y {
            if cur_threshold_pos + 1 >= self.y_key_thresholds.len() as i32 {
                self.terrain_y_thresholds[y as usize] = 1.0;
                continue;
            }
            if (y as f32)
                >= self.y_key_positions[(cur_threshold_pos + 1) as usize] * map_size_y as f32
            {
                cur_threshold_pos += 1;
                cur_threshold = self.y_key_thresholds[cur_threshold_pos as usize];
                cur_threshold_y =
                    self.y_key_positions[cur_threshold_pos as usize] * map_size_y as f32;
            }
            let mut next_threshold = 0.0f32;
            let mut next_threshold_y = map_size_y as f32;
            if cur_threshold_pos + 1 < self.y_key_thresholds.len() as i32 {
                next_threshold = self.y_key_thresholds[(cur_threshold_pos + 1) as usize];
                next_threshold_y =
                    self.y_key_positions[(cur_threshold_pos + 1) as usize] * map_size_y as f32;
            }
            let range = next_threshold_y - cur_threshold_y;
            if range == 0.0 {
                self.terrain_y_thresholds[y as usize] = 1.0;
                continue;
            }
            let distance = (y as f32 - cur_threshold_y) / range;
            self.terrain_y_thresholds[y as usize] =
                1.0 - (cur_threshold + (next_threshold - cur_threshold) * distance);
        }
    }
}

#[derive(Debug, Clone)]
pub struct Landforms {
    /// Base variants first, then all mutations (matching `LandFormsByIndex`).
    flat: Vec<FlatLandform>,
    base_count: usize,
}

impl Landforms {
    pub fn vanilla(map_size_y: i32) -> Self {
        let file: LandformsFile =
            serde_json::from_str(include_str!("../data/landforms.json")).expect("landforms JSON");
        Self::from_json(file, map_size_y)
    }

    fn from_json(file: LandformsFile, map_size_y: i32) -> Self {
        let base_count = file.variants.len();
        let mut flat: Vec<FlatLandform> = file
            .variants
            .iter()
            .map(|variant| FlatLandform::from_json(variant, None, map_size_y))
            .collect();
        // Vanilla `LandFormsByIndex` stores every base variant first, then
        // appends mutations in file order.
        let mut next = base_count;
        for (base_index, variant) in file.variants.iter().enumerate() {
            let mut mutation_indices = Vec::with_capacity(variant.mutations.len());
            for mutation in &variant.mutations {
                mutation_indices.push(next);
                next += 1;
                flat.push(FlatLandform::from_json(
                    mutation,
                    Some(&flat[base_index]),
                    map_size_y,
                ));
            }
            flat[base_index].mutations = mutation_indices;
        }
        Self { flat, base_count }
    }

    /// Index of a landform code in vanilla `LandFormsByIndex` order.
    pub fn index_of_code(&self, code: &str) -> Option<i32> {
        self.flat
            .iter()
            .position(|landform| landform.code == code)
            .map(|index| index as i32)
    }

    pub fn variant_count(&self) -> usize {
        self.flat.len()
    }

    pub fn base_count(&self) -> usize {
        self.base_count
    }

    pub fn terrain_octaves(&self, index: usize) -> &[f64] {
        &self.flat[index].terrain_octaves
    }

    pub fn terrain_octave_thresholds(&self, index: usize) -> &[f64] {
        &self.flat[index].terrain_octave_thresholds
    }

    pub fn terrain_y_thresholds(&self, index: usize) -> &[f32] {
        &self.flat[index].terrain_y_thresholds
    }
}

struct NoiseLandforms {
    base: NoiseBase,
    landforms: Landforms,
    scale: f32,
}

impl NoiseLandforms {
    fn new(seed: i64, landforms: Landforms, scale: f32) -> Self {
        Self {
            base: NoiseBase::new(seed),
            landforms,
            scale,
        }
    }

    fn get_index_at(&mut self, unscaled_x: i32, unscaled_z: i32, temp: i32, rain: i32) -> i32 {
        let xpos = (unscaled_x as f32 / self.scale) as i32;
        let zpos = (unscaled_z as f32 / self.scale) as i32;
        let parent = self.get_parent_index_at(xpos, zpos, temp, rain);
        let mutations = self.landforms.flat[parent as usize].mutations.clone();
        if mutations.is_empty() {
            return parent;
        }
        self.base.init_position_seed(unscaled_x / 2, unscaled_z / 2);
        let mut chance = self.base.next_int(101) as f32 / 100.0;
        for mutation in mutations {
            let variant = &self.landforms.flat[mutation];
            if variant.use_climate_map {
                let rain_out = rain - rain.clamp(variant.min_rain, variant.max_rain);
                let temp_out =
                    temp as f32 - (temp as f32).clamp(variant.min_temp, variant.max_temp);
                if rain_out != 0 || temp_out != 0.0 {
                    continue;
                }
            }
            chance -= variant.chance;
            if chance <= 0.0 {
                return mutation as i32;
            }
        }
        parent
    }

    fn get_parent_index_at(&mut self, xpos: i32, zpos: i32, temp: i32, rain: i32) -> i32 {
        self.base.init_position_seed(xpos, zpos);
        let mut weights = Vec::with_capacity(self.landforms.base_count);
        let mut weight_sum = 0.0;
        for i in 0..self.landforms.base_count {
            let variant = &self.landforms.flat[i];
            let mut weight = variant.weight;
            if variant.use_climate_map {
                let rain_out = rain - rain.clamp(variant.min_rain, variant.max_rain);
                let temp_out =
                    temp as f32 - (temp as f32).clamp(variant.min_temp, variant.max_temp);
                if rain_out != 0 || temp_out != 0.0 {
                    weight = 0.0;
                }
            }
            weights.push(weight);
            weight_sum += weight;
        }
        let mut rand = weight_sum * self.base.next_int(10_000) as f64 / 10_000.0;
        for (index, weight) in weights.iter().enumerate() {
            rand -= weight;
            if rand <= 0.0 {
                return index as i32;
            }
        }
        (weights.len().saturating_sub(1)) as i32
    }
}

pub struct LandformMapGenerator {
    noise_landforms: NoiseLandforms,
    climate: ClimateNoise,
    noise_x: NormalizedSimplexNoise,
    noise_y: NormalizedSimplexNoise,
    wobble_intensity: f32,
}

impl LandformMapGenerator {
    pub fn new(
        seed: i64,
        map_size_y: i32,
        landform_scale: f32,
        climate_config: &ClimateConfig,
    ) -> Self {
        // GenMaps passes seed+4 to GetLandformMapGen, which adds another 12.
        Self::with_climate(
            seed + 16,
            map_size_y,
            landform_scale,
            ClimateNoise::Realistic(NoiseClimateRealistic::new(climate_config)),
        )
    }

    /// `new MapLayerLandforms(layerSeed, climateNoise, api, landformScale)`.
    pub fn with_climate(
        layer_seed: i64,
        map_size_y: i32,
        landform_scale: f32,
        climate: ClimateNoise,
    ) -> Self {
        let scale =
            LAND_FORM_MAP_SCALE as f32 * landform_scale * (1.0f32).max(map_size_y as f32 / 256.0);
        let noise_landforms =
            NoiseLandforms::new(layer_seed, Landforms::vanilla(map_size_y), scale);
        let wobble_scale = 2.0 * LAND_FORM_MAP_SCALE as f32;
        let noise_x = NormalizedSimplexNoise::from_default_octaves(
            2,
            1.0 / wobble_scale as f64,
            0.9,
            layer_seed + 2,
        );
        let noise_y = NormalizedSimplexNoise::from_default_octaves(
            2,
            1.0 / wobble_scale as f64,
            0.9,
            layer_seed + 1_231_296,
        );
        Self {
            noise_landforms,
            climate,
            noise_x,
            noise_y,
            wobble_intensity: LAND_FORM_MAP_SCALE as f32 * 1.5,
        }
    }

    pub fn gen_layer(&mut self, x: i32, z: i32, size_x: i32, size_z: i32) -> Vec<i32> {
        let mut out = vec![0i32; (size_x * size_z) as usize];
        for zz in 0..size_z {
            for xx in 0..size_x {
                let offset_x = (self.wobble_intensity as f64
                    * self.noise_x.noise((x + xx) as f64, (z + zz) as f64)
                    * 1.2000000476837158) as i32;
                let offset_y = (self.wobble_intensity as f64
                    * self.noise_y.noise((x + xx) as f64, (z + zz) as f64)
                    * 1.2000000476837158) as i32;
                let final_x = x + xx + offset_x;
                let final_z = z + zz + offset_y;
                let climate = self
                    .climate
                    .get_lerped_climate_at((final_x / 32) as f64, (final_z / 32) as f64);
                let rain = (climate >> 8) & 0xFF;
                let temp = get_scaled_adjusted_temperature((climate >> 16) & 0xFF, 0);
                out[(zz * size_x + xx) as usize] = self
                    .noise_landforms
                    .get_index_at(final_x, final_z, temp, rain);
            }
        }
        out
    }
}

pub fn generate_landform_map(
    seed: i64,
    map_size_y: i32,
    landform_scale: f32,
    region_x: i32,
    region_z: i32,
) -> Vec<i32> {
    let climate_config = ClimateConfig::realistic(seed, 1_024_000, 100_000, "temperate");
    let mut generator =
        LandformMapGenerator::new(seed, map_size_y, landform_scale, &climate_config);
    let noise_size = REGION_SIZE / LAND_FORM_MAP_SCALE;
    let size = noise_size + 2 * LAND_FORM_MAP_PADDING;
    generator.gen_layer(
        region_x * noise_size - LAND_FORM_MAP_PADDING,
        region_z * noise_size - LAND_FORM_MAP_PADDING,
        size,
        size,
    )
}
