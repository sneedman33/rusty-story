//! Vanilla geologic-upheaval map generation.

use crate::noise::NormalizedSimplexNoise;

const UPHEAVAL_MAP_SCALE: i32 = 64;
const UPHEAVAL_MAP_PADDING: i32 = 3;
const REGION_SIZE: i32 = 512;

pub struct UpheavalMapGenerator {
    noise: NormalizedSimplexNoise,
    noise_offset: f64,
    multiplier: f64,
    offset: f64,
}

impl UpheavalMapGenerator {
    pub fn new(seed: i64, upheaval_commonness: f32, scale: i32) -> Self {
        // GetGeoUpheavelMapGen(seed+873) passes its seed directly.
        let layer_seed = seed + 873;
        let noise = NormalizedSimplexNoise::new(
            vec![1.0, 0.5, 0.25, 0.15],
            vec![
                0.5 / scale as f64,
                (1.0f32 / scale as f32) as f64,
                (2.0f32 / scale as f32) as f64,
                (4.0f32 / scale as f32) as f64,
            ],
            layer_seed + 1685,
        );
        Self {
            noise,
            noise_offset: 1.0 - upheaval_commonness as f64,
            multiplier: 600.0,
            offset: -300.0,
        }
    }

    pub fn gen_layer(&mut self, x: i32, z: i32, size_x: i32, size_z: i32) -> Vec<i32> {
        let mut out = vec![0i32; (size_x * size_z) as usize];
        for zz in 0..size_z {
            for xx in 0..size_x {
                let lowres = ((self.noise.noise((x + xx) as f64, (z + zz) as f64)
                    - self.noise_offset)
                    * 15.0)
                    .clamp(0.0, 1.0);
                let out_value = self.offset + self.multiplier;
                out[(zz * size_x + xx) as usize] = (lowres * out_value).clamp(0.0, 255.0) as i32;
            }
        }
        box_blur(&mut out, size_x as usize, size_z as usize, 3);
        out
    }
}

pub fn generate_upheaval_map(
    seed: i64,
    upheaval_commonness: f32,
    region_x: i32,
    region_z: i32,
) -> Vec<i32> {
    let mut generator = UpheavalMapGenerator::new(seed, upheaval_commonness, UPHEAVAL_MAP_SCALE);
    // GenMaps uses `RegionSize / climateMapScale` for the upheaval grid
    // spacing even though the noise layer itself uses `geoUpheavelMapScale`.
    let noise_size = REGION_SIZE / 32;
    let size = noise_size + 2 * UPHEAVAL_MAP_PADDING;
    generator.gen_layer(
        region_x * noise_size - UPHEAVAL_MAP_PADDING,
        region_z * noise_size - UPHEAVAL_MAP_PADDING,
        size,
        size,
    )
}

fn box_blur(map: &mut [i32], size_x: usize, size_z: usize, range: usize) {
    let half = (range / 2) as i32;
    let mut new_colors = vec![0u32; size_x.max(size_z)];
    for y in 0..size_z {
        let mut hits = 0i32;
        let (mut a, mut r, mut g, mut b) = (0i32, 0i32, 0i32, 0i32);
        let row = y * size_x;
        for x in -(half)..(size_x as i32) {
            let old_pixel = x - half - 1;
            if old_pixel >= 0 {
                let col = map[row + old_pixel as usize] as u32;
                if col != 0 {
                    a -= ((col >> 24) & 0xFF) as i32;
                    r -= ((col >> 16) & 0xFF) as i32;
                    g -= ((col >> 8) & 0xFF) as i32;
                    b -= (col & 0xFF) as i32;
                }
                hits -= 1;
            }
            let new_pixel = x + half;
            if new_pixel < size_x as i32 {
                let col = map[row + new_pixel as usize] as u32;
                if col != 0 {
                    a += ((col >> 24) & 0xFF) as i32;
                    r += ((col >> 16) & 0xFF) as i32;
                    g += ((col >> 8) & 0xFF) as i32;
                    b += (col & 0xFF) as i32;
                }
                hits += 1;
            }
            if x >= 0 {
                let denom = hits.max(1);
                new_colors[x as usize] = (((a / denom) as u32 & 0xFF) << 24)
                    | (((r / denom) as u32 & 0xFF) << 16)
                    | (((g / denom) as u32 & 0xFF) << 8)
                    | ((b / denom) as u32 & 0xFF);
            }
        }
        for x in 0..size_x {
            map[row + x] = new_colors[x] as i32;
        }
    }
    for x in 0..size_x {
        let mut hits = 0i32;
        let (mut a, mut r, mut g, mut b) = (0i32, 0i32, 0i32, 0i32);
        let mut index = -(half) * size_x as i32 + x as i32;
        for y in -(half)..(size_z as i32) {
            if y - half - 1 >= 0 {
                let col = map[(index - (half + 1) * size_x as i32) as usize] as u32;
                if col != 0 {
                    a -= ((col >> 24) & 0xFF) as i32;
                    r -= ((col >> 16) & 0xFF) as i32;
                    g -= ((col >> 8) & 0xFF) as i32;
                    b -= (col & 0xFF) as i32;
                }
                hits -= 1;
            }
            if y + half < size_z as i32 {
                let col = map[(index + half * size_x as i32) as usize] as u32;
                if col != 0 {
                    a += ((col >> 24) & 0xFF) as i32;
                    r += ((col >> 16) & 0xFF) as i32;
                    g += ((col >> 8) & 0xFF) as i32;
                    b += (col & 0xFF) as i32;
                }
                hits += 1;
            }
            if y >= 0 {
                let denom = hits.max(1);
                new_colors[y as usize] = (((a / denom) as u32 & 0xFF) << 24)
                    | (((r / denom) as u32 & 0xFF) << 16)
                    | (((g / denom) as u32 & 0xFF) << 8)
                    | ((b / denom) as u32 & 0xFF);
            }
            index += size_x as i32;
        }
        for y in 0..size_z {
            map[y * size_x + x] = new_colors[y] as i32;
        }
    }
}
