//! Vanilla ore maps and deposit vertical-distortion maps.

use crate::noise::{NoiseBase, NormalizedSimplexNoise};

const REGION_SIZE: i32 = 512;
const ORE_MAP_SCALE: i32 = 16;
const ORE_MAP_SUB_SCALE: i32 = 16;
const ORE_MAP_WOBBLE_SCALE: f32 = 110.0;
const DEPOSIT_VERTICAL_DISTORT_SCALE: i32 = 2;

/// `StringUtil.GetNonRandomizedHashCode` for ASCII/UTF-16 strings.
pub fn non_randomized_hash_code(value: &str) -> i32 {
    let units: Vec<u16> = value.encode_utf16().collect();
    let mut hash1: u32 = 352_654_597;
    let mut hash2: u32 = hash1;
    let mut index = 0usize;
    let mut length = units.len() as i32;
    while length > 2 {
        length -= 4;
        let unit = |i: usize| units.get(i).copied().unwrap_or(0) as u32;
        let w0 = unit(index) | (unit(index + 1) << 16);
        let w1 = unit(index + 2) | (unit(index + 3) << 16);
        hash1 = (hash1.rotate_left(5).wrapping_add(hash1)) ^ w0;
        hash2 = (hash2.rotate_left(5).wrapping_add(hash2)) ^ w1;
        index += 4;
    }
    if length > 0 && index < units.len() {
        let w = units[index] as u32 | ((units.get(index + 1).copied().unwrap_or(0) as u32) << 16);
        hash2 = (hash2.rotate_left(5).wrapping_add(hash2)) ^ w;
    }
    hash1.wrapping_add(hash2.wrapping_mul(1_566_083_941)) as i32
}

/// Port of `NoiseOre`.
#[derive(Debug, Clone)]
pub struct NoiseOre {
    base: NoiseBase,
}

impl NoiseOre {
    pub fn new(world_seed: i64) -> Self {
        Self {
            base: NoiseBase::new(world_seed),
        }
    }

    pub fn get_ore_at(&mut self, pos_x: i32, pos_z: i32) -> i32 {
        self.base.init_position_seed(pos_x, pos_z);
        let rnd = self.base.next_int(1024);
        let quality = if self.base.next_int(2) > 0 {
            1
        } else if self.base.next_int(50) <= 15 {
            2
        } else {
            0
        } << 10;
        if rnd < 1 {
            return quality | 0x100 | 0xFF;
        }
        if rnd < 30 {
            return quality | 0xFF;
        }
        if rnd < 105 {
            return quality | (75 + self.base.next_int(100));
        }
        if rnd < 190 {
            return quality | (20 + self.base.next_int(20));
        }
        0
    }

    pub fn get_lerped_ore_value_at(
        &mut self,
        pos_x: f64,
        pos_z: f64,
        cache: &[i32],
        size_x: usize,
        contrast: f32,
        sub: f32,
    ) -> i32 {
        let pos_x_int = pos_x as i32;
        let pos_z_int = pos_z as i32;
        let index = pos_z_int as usize * size_x + pos_x_int as usize;
        let byte = bi_serp_byte(
            (pos_x - pos_x_int as f64) as f32,
            (pos_z - pos_z_int as f64) as f32,
            0,
            cache[index],
            cache[index + 1],
            cache[index + size_x],
            cache[index + size_x + 1],
        );
        let val = ((byte as i32 - 128) as f32 * contrast + 128.0 - sub).clamp(0.0, 255.0) as i32;
        let richness = cache[index + size_x + 1]
            .max(cache[index + size_x])
            .max(cache[index])
            .max(cache[index + 1])
            & 0xFF_0000;
        let hypercommon = cache[index + size_x + 1]
            .max(cache[index + size_x])
            .max(cache[index])
            .max(cache[index + 1])
            & 0xFF00;
        if val != 0 {
            val | richness | hypercommon
        } else {
            0
        }
    }
}

/// Port of `MapLayerOre` (no surrounding wobble).
pub struct MapLayerOre {
    map: NoiseOre,
    zoom_mul: f32,
    contrast: f32,
    sub: f32,
}

impl MapLayerOre {
    pub fn new(map: NoiseOre, zoom_mul: f32, contrast: f32, sub: f32) -> Self {
        Self {
            map,
            zoom_mul,
            contrast,
            sub,
        }
    }

    pub fn gen_layer(&mut self, x_coord: i32, z_coord: i32, size_x: i32, size_z: i32) -> Vec<i32> {
        let scale = ORE_MAP_SUB_SCALE as f32 * self.zoom_mul;
        let cache_size_x = ((size_x as f32 / scale).ceil() as i32 + 1).max(1);
        let cache_size_z = ((size_z as f32 / scale).ceil() as i32 + 1).max(1);
        let cache_start_x = (x_coord as f32 / scale) as i32;
        let cache_start_z = (z_coord as f32 / scale) as i32;
        let mut cache = vec![0i32; (cache_size_x * cache_size_z) as usize];
        for x in 0..cache_size_x {
            for z in 0..cache_size_z {
                cache[(z * cache_size_x + x) as usize] =
                    self.map.get_ore_at(cache_start_x + x, cache_start_z + z);
            }
        }
        let mut out = vec![0i32; (size_x * size_z) as usize];
        for x in 0..size_x {
            for z in 0..size_z {
                out[(z * size_x + x) as usize] = self.map.get_lerped_ore_value_at(
                    x as f64 / scale as f64,
                    z as f64 / scale as f64,
                    &cache,
                    cache_size_x as usize,
                    self.contrast,
                    self.sub,
                );
            }
        }
        out
    }
}

/// Port of `MapLayerPerlinWobble` for the ore map.
pub struct PerlinWobble {
    parent: MapLayerOre,
    noise_x: NormalizedSimplexNoise,
    noise_y: NormalizedSimplexNoise,
    intensity: f32,
}

impl PerlinWobble {
    pub fn new(
        seed: i64,
        parent: MapLayerOre,
        octaves: usize,
        persistence: f32,
        scale: f32,
        intensity: f32,
    ) -> Self {
        // Vanilla computes `1f / scale` in 32-bit float before passing it
        // to the double-precision noise constructor.
        let base_frequency = (1.0f32 / scale) as f64;
        let noise_x = NormalizedSimplexNoise::from_default_octaves(
            octaves,
            base_frequency,
            persistence as f64,
            seed,
        );
        let noise_y = NormalizedSimplexNoise::from_default_octaves(
            octaves,
            base_frequency,
            persistence as f64,
            seed + 1_231_296,
        );
        Self {
            parent,
            noise_x,
            noise_y,
            intensity,
        }
    }

    pub fn gen_layer(&mut self, x_coord: i32, z_coord: i32, size_x: i32, size_z: i32) -> Vec<i32> {
        let margin = self.intensity.ceil() as i32;
        let padded_size_x = size_x + 2 * margin;
        let padded_size_z = size_z + 2 * margin;
        let input = self.parent.gen_layer(
            x_coord - margin,
            z_coord - margin,
            padded_size_x,
            padded_size_z,
        );
        let mut out = vec![0i32; (size_x * size_z) as usize];
        for y in 0..size_z {
            for x in 0..size_x {
                let offset_x = (self.intensity as f64
                    * self
                        .noise_x
                        .noise((x_coord + x + margin) as f64, (z_coord + y + margin) as f64))
                    as i32;
                let offset_y = (self.intensity as f64
                    * self
                        .noise_y
                        .noise((x_coord + x + margin) as f64, (z_coord + y + margin) as f64))
                    as i32;
                let new_x = crate::noise::positive_mod(x + offset_x + margin / 2, padded_size_x);
                let new_y = crate::noise::positive_mod(y + offset_y + margin / 2, padded_size_z);
                out[(y * size_x + x) as usize] = input[(new_y * padded_size_x + new_x) as usize];
            }
        }
        out
    }
}

/// `GenMaps.GetOreMap` for one deposit code.
pub fn generate_ore_map(
    seed: i64,
    code: &str,
    scale_mul: f32,
    contrast: f32,
    sub: f32,
    region_x: i32,
    region_z: i32,
) -> Vec<i32> {
    let hash = non_randomized_hash_code(code);
    // `GenDeposits.getOrCreateMapLayer` adds the hash to an `int` seed, so
    // vanilla relies on 32-bit unchecked overflow here.
    let mixed = (seed as i32).wrapping_add(hash);
    let noise_seed = mixed as i64;
    let map_seed = mixed.wrapping_add(1) as i64;
    let noise = NoiseOre::new(noise_seed);
    let ore_layer = MapLayerOre::new(noise, scale_mul, contrast, sub);
    let size = REGION_SIZE / ORE_MAP_SCALE + 1;
    let mut wobble = PerlinWobble::new(
        map_seed + 2,
        ore_layer,
        5,
        0.85,
        ORE_MAP_WOBBLE_SCALE,
        ORE_MAP_WOBBLE_SCALE * 0.15,
    );
    wobble.gen_layer(
        region_x * (REGION_SIZE / ORE_MAP_SCALE),
        region_z * (REGION_SIZE / ORE_MAP_SCALE),
        size,
        size,
    )
}

/// `GenMaps.GetOreMap(seed, new NoiseOre(seed), ...)` debug output: the
/// `MapLayerOre` ("Ore 1 - Noise") and wobbled ("Ore 1 - Perlin Wobble")
/// layers at `GenLayer(0, 0, 512, 512)`.
pub fn debug_ore_layers(seed: i64, scale_mul: f32, contrast: f32, sub: f32) -> (Vec<i32>, Vec<i32>) {
    let mut layer = MapLayerOre::new(NoiseOre::new(seed), scale_mul, contrast, sub);
    let raw = layer.gen_layer(0, 0, 512, 512);
    let mut wobble = PerlinWobble::new(
        seed + 2,
        layer,
        5,
        0.85,
        ORE_MAP_WOBBLE_SCALE,
        ORE_MAP_WOBBLE_SCALE * 0.15,
    );
    (raw, wobble.gen_layer(0, 0, 512, 512))
}

/// `MapLayerPerlin(seed + 1, 4, 0.8f, 25 * scale, 40, {0.1 x4}).GenLayer`, the
/// layer `GenMaps.GetDepositVerticalDistort(seed)` builds.
pub fn vertical_distort_layer(seed: i64, scale: i32, x: i32, z: i32, size_x: i32, size_z: i32) -> Vec<i32> {
    let noise = NormalizedSimplexNoise::from_default_octaves(
        4,
        (1.0 / (25 * scale) as f32) as f64,
        0.8f32 as f64,
        seed + 1 + 12_321,
    );
    let mut out = vec![0i32; (size_x * size_z) as usize];
    for zz in 0..size_z {
        for xx in 0..size_x {
            let value = noise.noise_thresholded((x + xx) as f64, (z + zz) as f64, &[0.1; 4]);
            out[(zz * size_x + xx) as usize] = ((value * 40.0) as i32).clamp(0, 255);
        }
    }
    out
}

/// `GenMaps.GetDepositVerticalDistort`.
pub fn generate_vertical_distort(seed: i64, region_x: i32, region_z: i32) -> Vec<i32> {
    let noise_size = REGION_SIZE / DEPOSIT_VERTICAL_DISTORT_SCALE;
    let pad = 2;
    let size = noise_size + 2 * pad;
    // `GetDepositVerticalDistort` runs during initWorldGen, before
    // `OnMapRegionGen` lowers TerraGenConfig.depositVerticalDistortScale to 2.
    // The static default is therefore 8 when the layer is constructed.
    let noise = NormalizedSimplexNoise::from_default_octaves(
        4,
        (1.0 / (25 * 8) as f32) as f64,
        0.8f32 as f64,
        seed + 1 + 12_321,
    );
    let mut out = vec![0i32; (size * size) as usize];
    for z in 0..size {
        for x in 0..size {
            let value = noise.noise_thresholded(
                (region_x * noise_size - pad + x) as f64,
                (region_z * noise_size - pad + z) as f64,
                &[0.1; 4],
            );
            out[(z * size + x) as usize] = ((value * 40.0) as i32).clamp(0, 255);
        }
    }
    out
}

fn smooth_step(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}

fn lerp_byte(lx: f32, left: u8, right: u8) -> u8 {
    ((1.0 - lx) * left as f32 + lx * right as f32) as u8
}

fn bi_lerp_byte(
    lx: f32,
    ly: f32,
    left_top: i32,
    right_top: i32,
    left_bottom: i32,
    right_bottom: i32,
) -> u8 {
    let top = lerp_byte(lx, (left_top & 0xFF) as u8, (right_top & 0xFF) as u8);
    let bottom = lerp_byte(lx, (left_bottom & 0xFF) as u8, (right_bottom & 0xFF) as u8);
    lerp_byte(ly, top, bottom)
}

fn bi_serp_byte(
    lx: f32,
    ly: f32,
    _byte_index: i32,
    left_top: i32,
    right_top: i32,
    left_bottom: i32,
    right_bottom: i32,
) -> u8 {
    bi_lerp_byte(
        smooth_step(lx),
        smooth_step(ly),
        left_top,
        right_top,
        left_bottom,
        right_bottom,
    )
}
