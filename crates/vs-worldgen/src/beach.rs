//! Vanilla beach map generation.

use crate::noise::{positive_mod, NormalizedSimplexNoise};

const BEACH_MAP_SCALE: i32 = 16;
const REGION_SIZE: i32 = 512;

struct PerlinLayer {
    noise: NormalizedSimplexNoise,
    multiplier: f64,
    thresholds: [f64; 6],
}

impl PerlinLayer {
    fn new(seed: i64, scale: i32) -> Self {
        // GetBeachMapGen passes seed+1 into MapLayerPerlin, which uses seed+12321.
        let frequency = (1.0f32 / (scale / 3) as f32) as f64;
        let noise = NormalizedSimplexNoise::from_default_octaves(
            6,
            frequency,
            0.9f32 as f64,
            seed + 12_321,
        );
        Self {
            noise,
            multiplier: 255.0,
            thresholds: [0.20000000298023224; 6],
        }
    }

    fn gen_layer(&self, x: i32, z: i32, size_x: i32, size_z: i32) -> Vec<i32> {
        let mut out = vec![0i32; (size_x * size_z) as usize];
        for zz in 0..size_z {
            for xx in 0..size_x {
                let value = self.noise.noise_thresholded(
                    (x + xx) as f64,
                    (z + zz) as f64,
                    &self.thresholds,
                );
                out[(zz * size_x + xx) as usize] =
                    (self.multiplier * value).clamp(0.0, 255.0) as i32;
            }
        }
        out
    }
}

pub struct BeachMapGenerator {
    parent: PerlinLayer,
    noise_x: NormalizedSimplexNoise,
    noise_y: NormalizedSimplexNoise,
    intensity: f32,
}

impl BeachMapGenerator {
    pub fn new(seed: i64) -> Self {
        let layer_seed = seed + 2274;
        let parent = PerlinLayer::new(layer_seed, BEACH_MAP_SCALE);
        // GetBeachMapGen adds 986876 to the wobble seed.
        let wobble_seed = seed + 2273 + 986_876;
        let base_frequency = (1.0f32 / (BEACH_MAP_SCALE / 2) as f32) as f64;
        let noise_x = NormalizedSimplexNoise::from_default_octaves(
            4,
            base_frequency,
            0.9f32 as f64,
            wobble_seed,
        );
        let noise_y = NormalizedSimplexNoise::from_default_octaves(
            4,
            base_frequency,
            0.9f32 as f64,
            wobble_seed + 1_231_296,
        );
        Self {
            parent,
            noise_x,
            noise_y,
            intensity: 1.0,
        }
    }

    pub fn gen_layer(&mut self, x: i32, z: i32, size_x: i32, size_z: i32) -> Vec<i32> {
        let margin = self.intensity.ceil() as i32;
        let padded_x = size_x + 2 * margin;
        let padded_z = size_z + 2 * margin;
        let input = self
            .parent
            .gen_layer(x - margin, z - margin, padded_x, padded_z);
        let mut out = vec![0i32; (size_x * size_z) as usize];
        for zz in 0..size_z {
            for xx in 0..size_x {
                let offset_x = (self.intensity as f64
                    * self
                        .noise_x
                        .noise((x + xx + margin) as f64, (z + zz + margin) as f64))
                    as i32;
                let offset_y = (self.intensity as f64
                    * self
                        .noise_y
                        .noise((x + xx + margin) as f64, (z + zz + margin) as f64))
                    as i32;
                let new_x = positive_mod(xx + offset_x + margin / 2, padded_x);
                let new_y = positive_mod(zz + offset_y + margin / 2, padded_z);
                out[(zz * size_x + xx) as usize] = input[(new_y * padded_x + new_x) as usize];
            }
        }
        out
    }
}

pub fn generate_beach_map(seed: i64, region_x: i32, region_z: i32) -> Vec<i32> {
    let noise_size = REGION_SIZE / BEACH_MAP_SCALE;
    let mut generator = BeachMapGenerator::new(seed);
    generator.gen_layer(
        region_x * noise_size,
        region_z * noise_size,
        noise_size + 1,
        noise_size + 1,
    )
}
