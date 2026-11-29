//! Vanilla ocean map generation and box blur.

use crate::noise::{NoiseBase, NormalizedSimplexNoise};

const OCEAN_MAP_SCALE: i32 = 32;
const OCEAN_MAP_PADDING: i32 = 5;
const REGION_SIZE: i32 = 512;
const SPAWN_CHUNK_RADIUS: i32 = 4 * 32;

struct NoiseOcean {
    base: NoiseBase,
    landcover: f32,
    scale: f32,
}

impl NoiseOcean {
    fn new(seed: i64, scale: f32, landcover: f32) -> Self {
        Self {
            base: NoiseBase::new(seed),
            landcover,
            scale,
        }
    }

    fn get_ocean_index_at(&mut self, x: i32, z: i32) -> i32 {
        let xpos = (x as f32 / self.scale) as i32;
        let zpos = (z as f32 / self.scale) as i32;
        self.base.init_position_seed(xpos, zpos);
        if self.base.next_int(10_000) as f64 / 10_000.0 < self.landcover as f64 {
            0
        } else {
            255
        }
    }
}

pub struct OceanMapGenerator {
    ocean: NoiseOcean,
    noise_x: NormalizedSimplexNoise,
    noise_y: NormalizedSimplexNoise,
    wobble_intensity: f32,
    require_land_at: Vec<(i32, i32)>,
}

impl OceanMapGenerator {
    pub fn new(
        seed: i64,
        map_size_x: i32,
        map_size_z: i32,
        landcover: f32,
        oceanscale: f32,
    ) -> Self {
        let layer_seed = seed + 1873;
        let scale = OCEAN_MAP_SCALE as f32 * oceanscale;
        let wobble_intensity = scale;
        let base_frequency = (1.0f32 / scale) as f64;
        let noise_x =
            NormalizedSimplexNoise::from_default_octaves(3, base_frequency, 0.9, layer_seed + 2);
        let noise_y = NormalizedSimplexNoise::from_default_octaves(
            3,
            base_frequency,
            0.9,
            layer_seed + 1_231_296,
        );
        // Vanilla 1.20+ forces a random land area around the spawn. It only
        // matters near the map centre; regions outside that area see an empty
        // requirement list.
        let require_land_at = forced_land_area(seed, (map_size_x + 32) / 2, (map_size_z + 32) / 2);
        Self {
            ocean: NoiseOcean::new(layer_seed, scale, landcover),
            noise_x,
            noise_y,
            wobble_intensity,
            require_land_at,
        }
    }

    pub fn gen_layer(&mut self, x: i32, z: i32, size_x: i32, size_z: i32) -> Vec<i32> {
        let mut out = vec![0i32; (size_x * size_z) as usize];
        for zz in 0..size_z {
            for xx in 0..size_x {
                let nx = x + xx;
                let nz = z + zz;
                let offset_x = (self.wobble_intensity as f64
                    * self.noise_x.noise(nx as f64, nz as f64))
                    as i32;
                let offset_z = (self.wobble_intensity as f64
                    * self.noise_y.noise(nx as f64, nz as f64))
                    as i32;
                let unscaled_x = nx + offset_x;
                let unscaled_z = nz + offset_z;
                let mut oceanicity = self.ocean.get_ocean_index_at(unscaled_x, unscaled_z);
                if oceanicity == 255
                    && self
                        .require_land_at
                        .iter()
                        .any(|(x, z)| *x == nx && *z == nz)
                {
                    oceanicity = 0;
                }
                out[(zz * size_x + xx) as usize] = oceanicity;
            }
        }
        box_blur(&mut out, size_x as usize, size_z as usize, 5);
        out
    }
}

pub fn generate_ocean_map(
    seed: i64,
    map_size_x: i32,
    map_size_z: i32,
    landcover: f32,
    oceanscale: f32,
    region_x: i32,
    region_z: i32,
) -> Vec<i32> {
    let mut generator = OceanMapGenerator::new(seed, map_size_x, map_size_z, landcover, oceanscale);
    let noise_size = REGION_SIZE / OCEAN_MAP_SCALE;
    let size = noise_size + 2 * OCEAN_MAP_PADDING;
    generator.gen_layer(
        region_x * noise_size - OCEAN_MAP_PADDING,
        region_z * noise_size - OCEAN_MAP_PADDING,
        size,
        size,
    )
}

fn forced_land_area(seed: i64, center_x: i32, center_z: i32) -> Vec<(i32, i32)> {
    // Placeholder until the natural-shape pass is ported. The vanilla list is
    // only consumed at exact ocean-map cell coordinates; returning empty keeps
    // non-spawn regions exact.
    let _ = (seed, center_x, center_z, SPAWN_CHUNK_RADIUS);
    Vec::new()
}

fn box_blur(map: &mut [i32], size_x: usize, size_z: usize, range: usize) {
    box_blur_horizontal(map, size_x, size_z, range);
    box_blur_vertical(map, size_x, size_z, range);
}

fn box_blur_horizontal(map: &mut [i32], size_x: usize, size_z: usize, range: usize) {
    let half = (range / 2) as i32;
    let mut new_colors = vec![0u32; size_x];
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
}

fn box_blur_vertical(map: &mut [i32], size_x: usize, size_z: usize, range: usize) {
    let half = (range / 2) as i32;
    let mut new_colors = vec![0u32; size_z];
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
