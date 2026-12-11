//! Vanilla climate map generation.
//!
//! This is the first stage of the world-gen port. The values are compared
//! directly against `MapRegion.ClimateMap` from an official save.

use crate::blocklayers::Map2D;
use crate::fastmath::FloorI32;
use crate::noise::{positive_mod, NoiseBase, NormalizedSimplexNoise};

pub const CLIMATE_MAP_SCALE: i32 = 32;
pub const CLIMATE_MAP_SUB_SCALE: i32 = 16;
pub const CLIMATE_MAP_PADDING: i32 = 2;
pub const REGION_SIZE: i32 = 512;

#[derive(Debug, Clone)]
pub struct ClimateConfig {
    pub seed: i64,
    pub map_size_z: i32,
    pub polar_equator_distance: i32,
    pub starting_min_temp: i32,
    pub starting_max_temp: i32,
    pub global_temperature: f32,
    pub global_precipitation: f32,
    pub geologic_activity: f32,
    /// Vanilla `worldClimate: "patchy"` selects `NoiseClimatePatchy`.
    pub patchy: bool,
}

impl ClimateConfig {
    pub fn realistic(
        seed: i64,
        map_size_z: i32,
        polar_equator_distance: i32,
        starting_climate: &str,
    ) -> Self {
        let (min, max) = match starting_climate {
            "hot" => (28, 32),
            "warm" => (19, 23),
            "cool" => (-5, 1),
            "icy" => (-15, -10),
            _ => (6, 14),
        };
        Self {
            seed,
            map_size_z,
            polar_equator_distance,
            starting_min_temp: min,
            starting_max_temp: max,
            global_temperature: 1.0,
            global_precipitation: 1.0,
            geologic_activity: 0.05,
            patchy: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NoiseClimateRealistic {
    base: NoiseBase,
    half_range: f64,
    z_offset: f64,
    geologic_activity_inv: f32,
    pub temp_mul: f32,
    pub rain_mul: f32,
}

impl NoiseClimateRealistic {
    pub fn new(config: &ClimateConfig) -> Self {
        let base = NoiseBase::new(config.seed + 1);
        let half_range =
            (config.polar_equator_distance / CLIMATE_MAP_SCALE / CLIMATE_MAP_SUB_SCALE) as f64;
        let min_temp = descale_temperature(config.starting_min_temp as f32);
        let max_temp = descale_temperature(config.starting_max_temp as f32);
        let mut rng = base.clone();
        let rnd_temp = min_temp + rng.next_int(max_temp - min_temp + 1);
        let z_per_deg = half_range / 255.0;
        let mapsize_z = (config.map_size_z / CLIMATE_MAP_SCALE / CLIMATE_MAP_SUB_SCALE) as f64;
        let z_offset = rnd_temp as f64 * z_per_deg - mapsize_z / 2.0;
        Self {
            base,
            half_range,
            z_offset,
            geologic_activity_inv: 1.0 / config.geologic_activity.max(0.0001),
            temp_mul: config.global_temperature,
            rain_mul: config.global_precipitation,
        }
    }

    /// `GenMaps.getLatitude`: latitude in -1..1 for a world Z coordinate.
    pub fn latitude(&self, pos_z: f64) -> f64 {
        let p = self.half_range;
        let z = pos_z / (CLIMATE_MAP_SCALE * CLIMATE_MAP_SUB_SCALE) as f64 + self.z_offset;
        let wrapped = (z / 2.0 - p).abs() % (2.0 * p) - p;
        2.0 / p * (p - wrapped.abs()) - 1.0
    }

    pub fn get_climate_at(&mut self, x: i32, z: i32) -> i32 {
        self.base.init_position_seed(x, z);
        self.get_random_climate(x as f64, z as f64)
    }

    pub fn get_lerped_climate_at(&mut self, x: f64, z: f64) -> i32 {
        let xi = x as i32;
        let zi = z as i32;
        self.base.init_position_seed(xi, zi);
        let left_top = self.get_random_climate(x, z);
        self.base.init_position_seed(xi + 1, zi);
        let right_top = self.get_random_climate(x, z);
        self.base.init_position_seed(xi, zi + 1);
        let left_bottom = self.get_random_climate(x, z);
        self.base.init_position_seed(xi + 1, zi + 1);
        let right_bottom = self.get_random_climate(x, z);
        bi_serp_rgb_color(
            (x - xi as f64) as f32,
            (z - zi as f64) as f32,
            left_top,
            right_top,
            left_bottom,
            right_bottom,
        )
    }

    pub fn get_lerped_climate_at_cached(
        &self,
        x: f64,
        z: f64,
        cache: &[i32],
        size_x: usize,
    ) -> i32 {
        let xi = x as i32;
        let zi = z as i32;
        let idx = |x: i32, z: i32| cache[z as usize * size_x + x as usize];
        bi_serp_rgb_color(
            (x - xi as f64) as f32,
            (z - zi as f64) as f32,
            idx(xi, zi),
            idx(xi + 1, zi),
            idx(xi, zi + 1),
            idx(xi + 1, zi + 1),
        )
    }

    fn get_random_climate(&mut self, _pos_x: f64, pos_z: f64) -> i32 {
        let temp_rnd = self.base.next_int(51) - 35;
        let p = self.half_range;
        let z = pos_z + self.z_offset;
        let latitude = (255.0 / p * (p - ((z.abs() % (2.0 * p) - p).abs()))) as i32;
        let temp = (((latitude + temp_rnd) as f32) * self.temp_mul) as i32;
        let temp = temp.clamp(0, 255);
        let rain = ((self.base.next_int(256) as f32) * self.rain_mul) as i32;
        let rain = rain.min(255);
        let random = self.base.next_int(256) as f32 / 255.0;
        let geologic = ((random.powf(self.geologic_activity_inv)) * 255.0).max(0.0) as i32;
        (temp << 16) + (rain << 8) + geologic
    }
}

/// Port of `MapLayerClimate` followed by its vanilla perlin wobble.
pub fn generate_climate_map(config: &ClimateConfig, region_x: i32, region_z: i32) -> Vec<i32> {
    let parent = if config.patchy {
        ClimateLayer {
            noise: ClimateNoise::Patchy(NoiseClimatePatchy::new(config.seed)),
            map_seed: config.seed + 2,
        }
    } else {
        ClimateLayer {
            noise: ClimateNoise::Realistic(NoiseClimateRealistic::new(config)),
            map_seed: config.seed + 2,
        }
    };
    let mut wobble = PerlinWobble::new(config.seed + 3, parent, 6, 0.7, 192.0, 192.0 * 0.15);
    let size = (REGION_SIZE / CLIMATE_MAP_SCALE) + 2 * CLIMATE_MAP_PADDING;
    wobble.gen_layer(
        region_x * (REGION_SIZE / CLIMATE_MAP_SCALE) - CLIMATE_MAP_PADDING,
        region_z * (REGION_SIZE / CLIMATE_MAP_SCALE) - CLIMATE_MAP_PADDING,
        size,
        size,
    )
}

/// `NoiseClimatePatchy`: per-cell random climates, used by vanilla's
/// "patchy" world climate and the `/wgen testmap` debug maps.
#[derive(Debug, Clone)]
pub struct NoiseClimatePatchy {
    base: NoiseBase,
    pub temp_mul: f32,
    pub rain_mul: f32,
}

impl NoiseClimatePatchy {
    pub fn new(seed: i64) -> Self {
        Self {
            base: NoiseBase::new(seed),
            temp_mul: 1.0,
            rain_mul: 1.0,
        }
    }

    fn gauss_rnd3(&mut self, max: i32) -> i32 {
        let a = self.base.next_int(max);
        let b = self.base.next_int(max);
        let c = self.base.next_int(max);
        255.min((a + b + c) / 3)
    }

    fn gauss_rnd2(&mut self, max: i32) -> i32 {
        let a = self.base.next_int(max);
        let b = self.base.next_int(max);
        255.min((a + b) / 2)
    }

    fn get_random_climate(&mut self) -> i32 {
        let rnd = self.base.next_int_fast(127);
        let geologic = 0.max(self.base.next_int(256) - 128) * 2;
        let (temp_mul, rain_mul) = (self.temp_mul, self.rain_mul);
        let scaled = |value: i32, mul: f32| 255.min((value as f32 * mul) as i32);
        let (temperature, rain) = if rnd < 20 {
            let t = scaled(self.gauss_rnd3(60), temp_mul);
            (t, scaled(self.gauss_rnd3(130), rain_mul))
        } else if rnd < 40 {
            let t = scaled(220 + self.gauss_rnd3(75), temp_mul);
            (t, scaled(self.gauss_rnd3(20), rain_mul))
        } else if rnd < 50 {
            let t = scaled(220 + self.gauss_rnd3(75), temp_mul);
            (t, scaled(220 + self.base.next_int(35), rain_mul))
        } else if rnd < 55 {
            let t = scaled(120 + self.base.next_int(60), temp_mul);
            (t, scaled(200 + self.base.next_int(50), rain_mul))
        } else {
            let t = scaled(100 + self.gauss_rnd2(165), temp_mul);
            (t, scaled(self.gauss_rnd3(210 - (150 - t)), rain_mul))
        };
        (temperature << 16) + (rain << 8) + geologic
    }
}

/// The `NoiseClimate` implementations a climate or landform layer reads.
#[derive(Debug, Clone)]
pub enum ClimateNoise {
    Realistic(NoiseClimateRealistic),
    Patchy(NoiseClimatePatchy),
}

impl ClimateNoise {
    pub fn get_climate_at(&mut self, x: i32, z: i32) -> i32 {
        match self {
            Self::Realistic(noise) => noise.get_climate_at(x, z),
            Self::Patchy(noise) => {
                noise.base.init_position_seed(x, z);
                noise.get_random_climate()
            }
        }
    }

    pub fn get_lerped_climate_at(&mut self, x: f64, z: f64) -> i32 {
        match self {
            Self::Realistic(noise) => noise.get_lerped_climate_at(x, z),
            Self::Patchy(noise) => {
                let xi = x as i32;
                let zi = z as i32;
                let mut at = |cx: i32, cz: i32| {
                    noise.base.init_position_seed(cx, cz);
                    noise.get_random_climate()
                };
                let left_top = at(xi, zi);
                let right_top = at(xi + 1, zi);
                let left_bottom = at(xi, zi + 1);
                let right_bottom = at(xi + 1, zi + 1);
                bi_serp_rgb_color(
                    (x - xi as f64) as f32,
                    (z - zi as f64) as f32,
                    left_top,
                    right_top,
                    left_bottom,
                    right_bottom,
                )
            }
        }
    }

    pub fn get_lerped_climate_at_cached(
        &self,
        x: f64,
        z: f64,
        cache: &[i32],
        size_x: usize,
    ) -> i32 {
        match self {
            Self::Realistic(noise) => noise.get_lerped_climate_at_cached(x, z, cache, size_x),
            // NoiseClimatePatchy's cached lerp is identical to the realistic one.
            Self::Patchy(_) => {
                let xi = x as i32;
                let zi = z as i32;
                let idx = |x: i32, z: i32| cache[z as usize * size_x + x as usize];
                bi_serp_rgb_color(
                    (x - xi as f64) as f32,
                    (z - zi as f64) as f32,
                    idx(xi, zi),
                    idx(xi + 1, zi),
                    idx(xi, zi + 1),
                    idx(xi + 1, zi + 1),
                )
            }
        }
    }
}

/// `GenMaps.GetClimateMapGen(seed, noise)` debug output: the
/// `MapLayerClimate` ("Climate 1 - Noise") and its perlin wobble ("Climate 2
/// - Perlin Wobble") layers generated over the same area.
pub fn debug_climate_layers(
    noise: ClimateNoise,
    seed: i64,
    x: i32,
    z: i32,
    size_x: i32,
    size_z: i32,
) -> (Vec<i32>, Vec<i32>) {
    let mut layer = ClimateLayer {
        noise,
        map_seed: seed + 1,
    };
    let raw = layer.gen_layer(x, z, size_x, size_z);
    let mut wobble = PerlinWobble::new(seed + 2, layer, 6, 0.7, 192.0, 192.0 * 0.15);
    (raw, wobble.gen_layer(x, z, size_x, size_z))
}

struct ClimateLayer {
    noise: ClimateNoise,
    #[allow(dead_code)]
    map_seed: i64,
}

impl MapLayer for ClimateLayer {
    fn gen_layer(&mut self, x: i32, z: i32, size_x: i32, size_z: i32) -> Vec<i32> {
        let cache_size_x = (size_x as f32 / CLIMATE_MAP_SUB_SCALE as f32).ceil() as i32 + 1;
        let cache_size_z = (size_z as f32 / CLIMATE_MAP_SUB_SCALE as f32).ceil() as i32 + 1;
        let coord_x = (x as f32 / CLIMATE_MAP_SUB_SCALE as f32).floor_i32();
        let coord_z = (z as f32 / CLIMATE_MAP_SUB_SCALE as f32).floor_i32();
        let mut cache = vec![0i32; (cache_size_x * cache_size_z) as usize];
        for cx in 0..cache_size_x {
            for cz in 0..cache_size_z {
                cache[(cz * cache_size_x + cx) as usize] =
                    self.noise.get_climate_at(coord_x + cx, coord_z + cz);
            }
        }
        let mut out = vec![0i32; (size_x * size_z) as usize];
        for zz in 0..size_z {
            for xx in 0..size_x {
                out[(zz * size_x + xx) as usize] = self.noise.get_lerped_climate_at_cached(
                    xx as f64 / CLIMATE_MAP_SUB_SCALE as f64,
                    zz as f64 / CLIMATE_MAP_SUB_SCALE as f64,
                    &cache,
                    cache_size_x as usize,
                );
            }
        }
        out
    }
}

trait MapLayer {
    fn gen_layer(&mut self, x: i32, z: i32, size_x: i32, size_z: i32) -> Vec<i32>;
}

struct PerlinWobble<L: MapLayer> {
    parent: L,
    noise_x: NormalizedSimplexNoise,
    noise_y: NormalizedSimplexNoise,
    intensity: f32,
}

impl<L: MapLayer> PerlinWobble<L> {
    fn new(
        seed: i64,
        parent: L,
        octaves: usize,
        persistence: f32,
        scale: f32,
        intensity: f32,
    ) -> Self {
        // Vanilla evaluates `1f / scale` in single precision before widening
        // the base frequency to double. Keep that rounding: it shifts the
        // sampled noise enough to change wobble offsets at some coordinates.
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
}

impl<L: MapLayer> MapLayer for PerlinWobble<L> {
    fn gen_layer(&mut self, x: i32, z: i32, size_x: i32, size_z: i32) -> Vec<i32> {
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
                if std::env::var("VS_CLIMATE_RAW_DEBUG").ok().as_deref()
                    == Some(&format!("{},{}", x + xx, z + zz))
                {
                    let nx = self
                        .noise_x
                        .noise((x + xx + margin) as f64, (z + zz + margin) as f64);
                    let ny = self
                        .noise_y
                        .noise((x + xx + margin) as f64, (z + zz + margin) as f64);
                    eprintln!(
                        "raw-debug intensity={:.17e} nx={:.17e} ny={:.17e} px={:.17e} py={:.17e}",
                        self.intensity,
                        nx,
                        ny,
                        self.intensity as f64 * nx,
                        self.intensity as f64 * ny
                    );
                }
                if crate::env_flag!("VS_CLIMATE_DEBUG_ALL") {
                    eprintln!(
                        "wobble-debug {} {} {} {} {} {} {}",
                        x + xx,
                        z + zz,
                        offset_x,
                        offset_y,
                        new_x,
                        new_y,
                        input[(new_y * padded_x + new_x) as usize]
                    );
                }
                if std::env::var("VS_CLIMATE_DEBUG").ok().as_deref()
                    == Some(&format!("{},{}", x + xx, z + zz))
                {
                    eprintln!(
                        "climate-debug out={},{} offset={offset_x},{offset_y} margin={margin} pad={padded_x}x{padded_z} new={new_x},{new_y} parent_global={},{} value={} first_row={:?}",
                        x + xx, z + zz,
                        (x - margin) + new_x,
                        (z - margin) + new_y,
                        input[(new_y * padded_x + new_x) as usize],
                        &input[..padded_x.min(8) as usize]
                    );
                }
                out[(zz * size_x + xx) as usize] = input[(new_y * padded_x + new_x) as usize];
            }
        }
        out
    }
}

pub fn descale_temperature(temperature: f32) -> i32 {
    (((temperature + 20.0) * 4.25) as i32).clamp(0, 255)
}

pub fn get_scaled_adjusted_temperature(unscaled: i32, dist_to_sea_level: i32) -> i32 {
    let v = ((unscaled as f32 - dist_to_sea_level as f32 / 1.5f32) / 4.25f32) as i32 - 20;
    v.clamp(-20, 40)
}

fn smooth_step(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}

fn lerp(v0: f32, v1: f32, t: f32) -> f32 {
    v0 + (v1 - v0) * t
}

fn bi_lerp_and_mask(
    left_top: i32,
    right_top: i32,
    left_bottom: i32,
    right_bottom: i32,
    lx: f32,
    ly: f32,
    mask: i32,
) -> i32 {
    (lerp(
        lerp((left_top & mask) as f32, (right_top & mask) as f32, lx),
        lerp(
            (left_bottom & mask) as f32,
            (right_bottom & mask) as f32,
            lx,
        ),
        ly,
    ) as i32)
        & mask
}

pub fn bi_serp_rgb_color(
    lx: f32,
    ly: f32,
    left_top: i32,
    right_top: i32,
    left_bottom: i32,
    right_bottom: i32,
) -> i32 {
    let lx = smooth_step(lx);
    let ly = smooth_step(ly);
    bi_lerp_and_mask(left_top, right_top, left_bottom, right_bottom, lx, ly, 255)
        + bi_lerp_and_mask(
            left_top,
            right_top,
            left_bottom,
            right_bottom,
            lx,
            ly,
            65280,
        )
        + bi_lerp_and_mask(
            left_top,
            right_top,
            left_bottom,
            right_bottom,
            lx,
            ly,
            16_711_680,
        )
}

/// Port of `Climate.GetScaledAdjustedTemperatureFloat`.
pub fn get_scaled_adjusted_temperature_float(unscaled_temp: i32, dist_to_sea_level: i32) -> f32 {
    (((unscaled_temp as f32) - (dist_to_sea_level as f32) / 1.5f32) / 4.25f32 - 20.0)
        .clamp(-20.0, 40.0)
}

/// Port of `Climate.GetAdjustedTemperature`.
pub fn get_adjusted_temperature(unscaled_temp: i32, dist_to_sea_level: i32) -> i32 {
    ((unscaled_temp as f32) - (dist_to_sea_level as f32) / 1.5f32).clamp(0.0, 255.0) as i32
}

/// Port of `Climate.GetRainFall` with the vanilla sea level of 110.
pub fn get_rain_fall(rainfall: i32, y: i32) -> i32 {
    (rainfall + (y - 110) / 2 + 5 * (8 + 110 - y).clamp(0, 8)).clamp(0, 255)
}

/// Port of `Climate.GetFertilityFromUnscaledTemp`.
pub fn get_fertility_from_unscaled_temp(rain: i32, unscaled_temp: i32, pos_y_rel: f32) -> i32 {
    let f = ((rain as f32) / 2.0f32 + ((rain as f32) * (unscaled_temp as f32) / 512.0f32).max(0.0))
        .min(255.0);
    let weight = 1.0f32 - ((80.0f32 - f) / 80.0f32).max(0.0);
    (f - (50.0f32 * (pos_y_rel - 0.5f32)).max(0.0) * weight).max(0.0) as i32
}

/// Port of `TerraGenConfig.SoilThickness`.
pub fn soil_thickness(
    _rain_rel: f32,
    _temp: f32,
    dist_to_sea_level: i32,
    thickness_var: f32,
) -> f32 {
    let f = 8.0f32 * thickness_var;
    let weight = 1.0f32 - ((4.0f32 - f) / 4.0f32).max(0.0);
    // Vanilla divides the integer distance before converting to float.
    f - ((dist_to_sea_level / 35) as f32) * weight
}

/// Port of `GameMath.BiLerpRgbColor` (lower three bytes interpolated).
pub fn bi_lerp_rgb_color(
    lx: f32,
    ly: f32,
    left_top: i32,
    right_top: i32,
    left_bottom: i32,
    right_bottom: i32,
) -> i32 {
    bi_lerp_and_mask(left_top, right_top, left_bottom, right_bottom, lx, ly, 255)
        + bi_lerp_and_mask(
            left_top,
            right_top,
            left_bottom,
            right_bottom,
            lx,
            ly,
            65_280,
        )
        + bi_lerp_and_mask(
            left_top,
            right_top,
            left_bottom,
            right_bottom,
            lx,
            ly,
            16_711_680,
        )
}

/// Port of `Climate.GetFertility`.
pub fn get_fertility(rain: i32, scaled_temp: f32, pos_y_rel: f32) -> i32 {
    let f = ((rain as f32) / 2.0f32
        + ((rain as f32) * descale_temperature(scaled_temp) as f32 / 512.0f32).max(0.0))
    .min(255.0);
    let weight = 1.0f32 - ((80.0f32 - f) / 80.0f32).max(0.0);
    (f - (50.0f32 * (pos_y_rel - 0.5f32)).max(0.0) * weight).max(0.0) as i32
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ClimateCondition {
    pub temperature: f32,
    pub rainfall: f32,
    pub fertility: f32,
    pub forest_density: f32,
    pub shrub_density: f32,
    pub geologic_activity: f32,
}

/// Worldgen climate sampled the same way as `ServerWorldMap.getWorldGenClimateAt`.
#[allow(clippy::too_many_arguments)]
pub fn worldgen_climate_at(
    pos: (i32, i32, i32),
    region_size: i32,
    map_size_y: i32,
    sea_level: i32,
    climate_map: Map2D<'_>,
    forest_map: Map2D<'_>,
    shrub_map: Map2D<'_>,
) -> ClimateCondition {
    let norm_x = (pos.0 as f64 / region_size as f64 % 1.0) as f32;
    let norm_z = (pos.2 as f64 / region_size as f64 % 1.0) as f32;
    let climate = climate_map.get_unpadded_color_lerped_normalized(norm_x, norm_z);
    let temp = get_scaled_adjusted_temperature_float((climate >> 16) & 0xFF, pos.1 - sea_level);
    let rain = get_rain_fall((climate >> 8) & 0xFF, pos.1);
    let int_rain = rain;
    let height_rel = (pos.1 as f32 - sea_level as f32) / (map_size_y as f32 - sea_level as f32);
    let fertility = get_fertility_from_unscaled_temp(int_rain, (climate >> 16) & 0xFF, height_rel)
        as f32
        / 255.0;
    let forest = forest_map.get_unpadded_color_lerped_normalized(norm_x, norm_z) as f32 / 255.0;
    let shrub =
        (shrub_map.get_unpadded_color_lerped_normalized(norm_x, norm_z) & 0xFF) as f32 / 255.0;
    ClimateCondition {
        temperature: temp,
        rainfall: rain as f32 / 255.0,
        fertility,
        forest_density: forest,
        shrub_density: shrub,
        geologic_activity: (climate & 0xFF) as f32 / 255.0,
    }
}
