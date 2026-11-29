//! Vanilla forest/biome map generation (`MapLayerWobbledForest`).

use crate::noise::NormalizedSimplexNoise;

const FOREST_MAP_SCALE: i32 = 32;
const REGION_SIZE: i32 = 512;

pub struct ForestMapGenerator {
    noise: NormalizedSimplexNoise,
    noise_x: NormalizedSimplexNoise,
    noise_y: NormalizedSimplexNoise,
    wobble_intensity: f32,
    multiplier: f64,
    offset: f64,
}

impl ForestMapGenerator {
    pub fn new(seed: i64, scale: i32) -> Self {
        let layer_seed = seed;
        let mut frequencies = Vec::with_capacity(3);
        let mut amplitudes = Vec::with_capacity(3);
        for i in 0..3 {
            frequencies.push(3f64.powi(i) / scale as f64);
            amplitudes.push(0.9f64.powi(i));
        }
        let noise = NormalizedSimplexNoise::new(amplitudes, frequencies, layer_seed);
        let noise_x =
            NormalizedSimplexNoise::from_default_octaves(3, 1.0 / 128.0, 0.9, layer_seed + 2);
        let noise_y = NormalizedSimplexNoise::from_default_octaves(
            3,
            1.0 / 128.0,
            0.9,
            layer_seed + 1_231_296,
        );
        Self {
            noise,
            noise_x,
            noise_y,
            wobble_intensity: scale as f32 / 3.0,
            multiplier: 600.0,
            offset: -100.0,
        }
    }

    /// `climate` is the 20x20 climate map with two pixels of padding.
    pub fn gen_layer(
        &self,
        x: i32,
        z: i32,
        size_x: i32,
        size_z: i32,
        climate: &[i32],
        climate_size: usize,
        climate_padding: usize,
        input_inner: i32,
        output_inner: i32,
    ) -> Vec<i32> {
        let mut out = vec![0i32; (size_x * size_z) as usize];
        for zz in 0..size_z {
            for xx in 0..size_x {
                let offset_x = (self.wobble_intensity as f64
                    * self.noise_x.noise((x + xx) as f64, (z + zz) as f64))
                    as i32;
                let offset_z = (self.wobble_intensity as f64
                    * self.noise_y.noise((x + xx) as f64, (z + zz) as f64))
                    as i32;
                let wobbled_x = x + xx + offset_x;
                let wobbled_z = z + zz + offset_z;
                let forest_value = self.offset
                    + self.multiplier * self.noise.noise(wobbled_x as f64, wobbled_z as f64);
                let climate_x = xx * input_inner / output_inner;
                let climate_z = zz * input_inner / output_inner;
                let climate_value = climate[(climate_z as usize + climate_padding) * climate_size
                    + (climate_x as usize + climate_padding)];
                let rain = ((climate_value >> 8) & 0xFF) as f32;
                let temperature = ((climate_value >> 16) & 0xFF) as f32;
                let reduction = (128.0 - rain * temperature / 65_025.0).clamp(0.0, 128.0);
                out[(zz * size_x + xx) as usize] =
                    (forest_value - reduction as f64).clamp(0.0, 255.0) as i32;
            }
        }
        out
    }
}

pub fn generate_forest_map(seed: i64, region_x: i32, region_z: i32, climate: &[i32]) -> Vec<i32> {
    let noise_size = REGION_SIZE / FOREST_MAP_SCALE;
    // GetForestMapGen(seed+2) adds 1.
    let generator = ForestMapGenerator::new(seed + 3, FOREST_MAP_SCALE);
    generator.gen_layer(
        region_x * noise_size,
        region_z * noise_size,
        noise_size + 1,
        noise_size + 1,
        climate,
        20,
        2,
        16,
        16,
    )
}

pub fn generate_shrub_map(seed: i64, region_x: i32, region_z: i32, climate: &[i32]) -> Vec<i32> {
    let scale = 16;
    let noise_size = REGION_SIZE / scale;
    // GetForestMapGen(seed+109) adds 1.
    let generator = ForestMapGenerator::new(seed + 110, scale);
    generator.gen_layer(
        region_x * noise_size,
        region_z * noise_size,
        noise_size + 1,
        noise_size + 1,
        climate,
        20,
        2,
        16,
        noise_size,
    )
}

pub fn generate_biome_map(seed: i64, region_x: i32, region_z: i32, climate: &[i32]) -> Vec<i32> {
    let noise_size = REGION_SIZE / FOREST_MAP_SCALE;
    // GetForestMapGen(seed+223) adds 1.
    let generator = ForestMapGenerator::new(seed + 224, FOREST_MAP_SCALE);
    generator.gen_layer(
        region_x * noise_size,
        region_z * noise_size,
        noise_size + 1,
        noise_size + 1,
        climate,
        20,
        2,
        16,
        noise_size,
    )
}
