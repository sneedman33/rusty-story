//! Vanilla terrain height generation (`GenTerra` height/solidity stage).

use crate::distortion::{apply_isotropic_distortion_threshold, DistortionNoise, GeoUpheavalNoise};
use crate::fastmath::FloorI32;
use crate::landforms::Landforms;
use crate::noise::normalized_noise_value_curve_inverse;
use crate::terrain_noise::NewNormalizedSimplexFractalNoise;
use crate::weighted_map::LerpedWeightedIndex2DMap;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

/// `Landforms::vanilla` parses the landform table and expands the per-height
/// threshold arrays. It is immutable and identical for every column in a
/// world. The cache is process-wide because base columns are generated on
/// short-lived scoped threads; a thread-local copy was rebuilt every tile.
static LANDFORMS_CACHE: LazyLock<Mutex<HashMap<i32, Arc<Landforms>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The 40x40 blurred weighted landform map only changes when generation
/// crosses a region, not for every chunk. Building it allocates 1,600 small
/// vectors/HashMaps, so keep the maps of recently used regions.
static LAND_LERP_CACHE: Mutex<Vec<(Vec<i32>, Arc<LerpedWeightedIndex2DMap>)>> =
    Mutex::new(Vec::new());

/// Regions whose blurred landform maps are kept. One generation tile can
/// straddle four regions, and parallel workers may be in different ones.
const LAND_LERP_CACHE_ENTRIES: usize = 16;

pub(crate) fn landforms_for(map_size_y: i32) -> Arc<Landforms> {
    let mut cache = LANDFORMS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        cache
            .entry(map_size_y)
            .or_insert_with(|| Arc::new(Landforms::vanilla(map_size_y))),
    )
}

fn land_lerp_for(values: &[i32]) -> Arc<LerpedWeightedIndex2DMap> {
    {
        let mut cache = LAND_LERP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(position) = cache
            .iter()
            .position(|(cached, _)| cached.as_slice() == values)
        {
            // Move to the front so eviction drops the least recently used.
            let entry = cache.remove(position);
            let map = Arc::clone(&entry.1);
            cache.insert(0, entry);
            return map;
        }
    }
    // Build outside the lock; two workers racing on a new region both build
    // the same map, which is cheaper than serialising every lookup.
    let map = Arc::new(LerpedWeightedIndex2DMap::new(values, 40, 3, 4, 4));
    let mut cache = LAND_LERP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if !cache.iter().any(|(cached, _)| cached.as_slice() == values) {
        cache.insert(0, (values.to_vec(), Arc::clone(&map)));
        cache.truncate(LAND_LERP_CACHE_ENTRIES);
    }
    map
}

pub const CHUNK_SIZE: i32 = 32;
pub const REGION_SIZE: i32 = 512;
pub const CHUNKS_PER_REGION: i32 = 16;
pub const SEA_LEVEL: i32 = 110;

pub struct TerrainMaps {
    pub climate: Vec<i32>,
    pub landform: Vec<i32>,
    pub ocean: Vec<i32>,
    pub upheaval: Vec<i32>,
}

impl TerrainMaps {
    pub fn get_unpadded(data: &[i32], size: usize, pad: usize, x: i32, z: i32) -> i32 {
        data[(z as usize + pad) * size + x as usize + pad]
    }
}

pub struct ChunkHeights {
    pub terrain: Vec<u16>,
    pub rain: Vec<u16>,
    /// `columns_solid[column][y]` matching the vanilla `ColumnBlockSolidities`.
    pub columns_solid: Vec<Vec<bool>>,
    pub y_base: i32,
    pub y_top: i32,
    /// Per-column flag: true when GenTerra selected salt water.
    pub oceanic: Vec<bool>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct WeightedTaper {
    pub terrain_y_pos: f32,
    pub weight: f32,
}

pub fn generate_chunk_heights(
    seed: i64,
    map_size_y: i32,
    maps: &TerrainMaps,
    chunk_x: i32,
    chunk_z: i32,
) -> ChunkHeights {
    generate_chunk_heights_inner(seed, map_size_y, maps, chunk_x, chunk_z, None)
}

pub fn generate_chunk_heights_smoothed(
    seed: i64,
    map_size_y: i32,
    maps: &TerrainMaps,
    chunk_x: i32,
    chunk_z: i32,
    north: Option<&ChunkHeights>,
    east: Option<&ChunkHeights>,
    south: Option<&ChunkHeights>,
    west: Option<&ChunkHeights>,
) -> ChunkHeights {
    let taper = compute_taper(north, east, south, west);
    generate_chunk_heights_inner(seed, map_size_y, maps, chunk_x, chunk_z, Some(&taper))
}

fn generate_chunk_heights_inner(
    seed: i64,
    map_size_y: i32,
    maps: &TerrainMaps,
    chunk_x: i32,
    chunk_z: i32,
    taper: Option<&[WeightedTaper; 1024]>,
) -> ChunkHeights {
    let region_x = chunk_x.div_euclid(CHUNKS_PER_REGION);
    let region_z = chunk_z.div_euclid(CHUNKS_PER_REGION);
    let rl_x = chunk_x.rem_euclid(CHUNKS_PER_REGION);
    let rl_z = chunk_z.rem_euclid(CHUNKS_PER_REGION);

    let cfac = 16.0 / CHUNKS_PER_REGION as f32;
    let _climate_up_left =
        get_unpadded_climate(&maps.climate, rl_x as f32 * cfac, rl_z as f32 * cfac);
    let _climate_up_right =
        get_unpadded_climate(&maps.climate, rl_x as f32 * cfac + cfac, rl_z as f32 * cfac);
    let _climate_bot_left =
        get_unpadded_climate(&maps.climate, rl_x as f32 * cfac, rl_z as f32 * cfac + cfac);
    let _climate_bot_right = get_unpadded_climate(
        &maps.climate,
        rl_x as f32 * cfac + cfac,
        rl_z as f32 * cfac + cfac,
    );
    let ocean_up_left = get_unpadded(&maps.ocean, 26, 5, rl_x, rl_z);
    let ocean_up_right = get_unpadded(&maps.ocean, 26, 5, rl_x + 1, rl_z);
    let ocean_bot_left = get_unpadded(&maps.ocean, 26, 5, rl_x, rl_z + 1);
    let ocean_bot_right = get_unpadded(&maps.ocean, 26, 5, rl_x + 1, rl_z + 1);
    let upheaval_up_left = get_unpadded(&maps.upheaval, 22, 3, rl_x, rl_z);
    let upheaval_up_right = get_unpadded(&maps.upheaval, 22, 3, rl_x + 1, rl_z);
    let upheaval_bot_left = get_unpadded(&maps.upheaval, 22, 3, rl_x, rl_z + 1);
    let upheaval_bot_right = get_unpadded(&maps.upheaval, 22, 3, rl_x + 1, rl_z + 1);

    let chunk_pixel_size = 32.0 / CHUNKS_PER_REGION as f32;
    let chunk_pixel_block_step = chunk_pixel_size / 32.0;
    let base_x = rl_x as f32 * chunk_pixel_size;
    let base_z = rl_z as f32 * chunk_pixel_size;
    let land_lerp = land_lerp_for(&maps.landform);
    let landforms = landforms_for(map_size_y);
    let terrain_gen_octaves = (9 + (map_size_y - 256) / 128).max(1) as usize;

    let mut weights = vec![0.0f32; landforms.variant_count()];
    land_lerp.weights_at(base_x, base_z, &mut weights);
    let (o0, t0) = interpolate_octaves(&landforms, &weights, terrain_gen_octaves);
    land_lerp.weights_at(base_x + chunk_pixel_size, base_z, &mut weights);
    let (o1, t1) = interpolate_octaves(&landforms, &weights, terrain_gen_octaves);
    land_lerp.weights_at(base_x, base_z + chunk_pixel_size, &mut weights);
    let (o2, t2) = interpolate_octaves(&landforms, &weights, terrain_gen_octaves);
    land_lerp.weights_at(
        base_x + chunk_pixel_size,
        base_z + chunk_pixel_size,
        &mut weights,
    );
    let (o3, t3) = interpolate_octaves(&landforms, &weights, terrain_gen_octaves);

    let noise_scale = (map_size_y as f64 / 256.0).max(1.0);
    let terrain_noise = NewNormalizedSimplexFractalNoise::from_default_octaves(
        terrain_gen_octaves,
        0.00030618621784789723 / noise_scale,
        0.9,
        seed,
    );
    let distort = DistortionNoise::new(seed, noise_scale);
    let geo_upheaval = GeoUpheavalNoise::new(seed, noise_scale);
    let oceanicity_fac = (map_size_y as f32 / 256.0) * 0.33333;
    let taper_threshold = (map_size_y as f32 * 0.9) as i32;
    let mapsize_ym2 = map_size_y - 2;

    let debug_column = std::env::var("VS_TERRAIN_DEBUG_COLUMN").ok();
    let debug_chunk = std::env::var("VS_TERRAIN_DEBUG_CHUNK").ok();
    let mut columns_solid = vec![vec![false; map_size_y as usize]; 1024];
    let mut oceanic = vec![false; 1024];
    let mut layer_fully_solid = vec![true; map_size_y as usize];
    let mut layer_fully_empty = vec![true; map_size_y as usize];
    layer_fully_empty[(map_size_y - 1) as usize] = false;
    let mut active: Vec<(f32, &[f32])> = Vec::new();

    for zz in 0..32 {
        for xx in 0..32 {
            let world_x = chunk_x * 32 + xx;
            let world_z = chunk_z * 32 + zz;
            let fx = xx as f32 / 32.0;
            let fz = zz as f32 / 32.0;
            land_lerp.weights_at(
                base_x + xx as f32 * chunk_pixel_block_step,
                base_z + zz as f32 * chunk_pixel_block_step,
                &mut weights,
            );
            let debug_this_column = debug_column
                .as_deref()
                .map(|value| value == format!("{},{},{},{}", chunk_x, chunk_z, xx, zz))
                .unwrap_or(false);
            if debug_this_column {
                let nonzero: Vec<(usize, f32)> = weights
                    .iter()
                    .enumerate()
                    .filter(|(_, weight)| **weight != 0.0)
                    .map(|(index, weight)| (index, *weight))
                    .collect();
                for (index, weight) in &nonzero {
                    let thresholds = landforms.terrain_y_thresholds(*index);
                    eprintln!(
                        "terrain-debug threshold {index} weight={weight} y100..116={:?}",
                        &thresholds[100..=116.min(thresholds.len() - 1)]
                    );
                }
                eprintln!(
                    "terrain-debug column {xx},{zz} base={base_x},{base_z} weights={nonzero:?}"
                );
            }
            let mut lerped_amplitudes = vec![0.0f64; terrain_gen_octaves];
            let mut lerped_thresholds = vec![0.0f64; terrain_gen_octaves];
            for octave in 0..terrain_gen_octaves {
                lerped_amplitudes[octave] = bi_lerp(
                    o0[octave], o1[octave], o2[octave], o3[octave], fx as f64, fz as f64,
                );
                lerped_thresholds[octave] = bi_lerp(
                    t0[octave], t1[octave], t2[octave], t3[octave], fx as f64, fz as f64,
                );
            }
            let dist = distort.distort(world_x as f64, world_z as f64);
            let dist2 = apply_isotropic_distortion_threshold(
                (dist.0 * 4.0, dist.1 * 4.0),
                40.0,
                763.6753236814714,
            );
            let upheaval_strength = bi_lerp(
                upheaval_up_left as f64,
                upheaval_up_right as f64,
                upheaval_bot_left as f64,
                upheaval_bot_right as f64,
                fx as f64,
                fz as f64,
            ) as f32;
            let oceanicity = bi_lerp(
                ocean_up_left as f64,
                ocean_up_right as f64,
                ocean_bot_left as f64,
                ocean_bot_right as f64,
                fx as f64,
                fz as f64,
            ) as f32
                * oceanicity_fac;
            let dist_geo = apply_isotropic_distortion_threshold(
                (dist.0 * 10.0, dist.1 * 10.0),
                10.0,
                1909.1883092036783,
            );
            let upheaval_noise = geo_upheaval.noise(
                (world_x as f64 + dist_geo.0) / 400.0,
                (world_z as f64 + dist_geo.1) / 400.0,
            ) as f32
                * 0.9;
            let upheaval_multiplier = (0.5f32 - upheaval_noise).min(0.0);
            let num6 = oceanicity + upheaval_strength * upheaval_multiplier;
            let y_slide = num6 - num6.floor();
            let mut column_noise = terrain_noise.for_column(
                0.25,
                &lerped_amplitudes,
                &lerped_thresholds,
                world_x as f64 + dist2.0,
                world_z as f64 + dist2.1,
            );
            let bound_min = column_noise.bound_min;
            let bound_max = column_noise.bound_max;
            if debug_this_column {
                eprintln!(
                    "terrain-debug noise num6={num6} bound={bound_min}..{bound_max} amps={lerped_amplitudes:?} ths={lerped_thresholds:?}"
                );
                let mut col_thresholds = Vec::new();
                for k in 100..=116 {
                    let y_base = ((k as f32 + num6).floor_i32()).clamp(0, mapsize_ym2);
                    let mut threshold = 0.0f64;
                    for (index, weight) in weights.iter().enumerate() {
                        if *weight != 0.0 {
                            let thresholds = landforms.terrain_y_thresholds(index);
                            let y0 = thresholds[y_base as usize];
                            let y1 = thresholds[(y_base + 1) as usize];
                            threshold += (*weight * lerp_f32(y0, y1, y_slide)) as f64;
                        }
                    }
                    col_thresholds.push((k, threshold));
                }
                eprintln!("terrain-debug thresholds {col_thresholds:?}");
                let mut dbg_noise = terrain_noise.for_column(
                    0.25,
                    &lerped_amplitudes,
                    &lerped_thresholds,
                    world_x as f64 + dist2.0,
                    world_z as f64 + dist2.1,
                );
                for (k, threshold) in &col_thresholds {
                    let inv = -normalized_noise_value_curve_inverse(*threshold);
                    let sign = dbg_noise.noise_sign(*k as f64, inv);
                    eprintln!("terrain-debug sign {k} {threshold} {sign}");
                }
            }
            oceanic[(zz * 32 + xx) as usize] = oceanicity > 1.0;
            let solid = &mut columns_solid[(zz * 32 + xx) as usize];
            // Only a handful of landforms carry weight at any column; gather
            // them once (in index order, so the sum order is unchanged).
            active.clear();
            for (index, weight) in weights.iter().enumerate() {
                if *weight != 0.0 {
                    active.push((*weight, landforms.terrain_y_thresholds(index)));
                }
            }

            for k in 1..=mapsize_ym2 {
                let y_base = ((k as f32 + num6).floor_i32()).clamp(0, mapsize_ym2);
                let mut threshold = 0.0f64;
                for &(weight, thresholds) in &active {
                    let y0 = thresholds[y_base as usize];
                    let y1 = thresholds[(y_base + 1) as usize];
                    threshold += (weight * lerp_f32(y0, y1, y_slide)) as f64;
                }
                if k > taper_threshold && num6 < -2.0 {
                    let upheaval_amount = (-num6 as f64).clamp((k - map_size_y) as f64, k as f64);
                    let ceiling_delta = (k - taper_threshold) as f64;
                    threshold += ceiling_delta * upheaval_amount / (40.0 * 255.0);
                }
                if let Some(taper) = taper {
                    let taper = &taper[(zz * 32 + xx) as usize];
                    let num8 = if (k as f32) > taper.terrain_y_pos {
                        1.0
                    } else {
                        -1.0
                    };
                    // The 3D distortion term is zero until the 3D simplex
                    // octave port lands; the taper itself is the dominant
                    // contribution.
                    let target = num8 as f64;
                    threshold += (target - threshold) * taper.weight as f64;
                }
                if debug_this_column && (90..=116).contains(&k) {
                    let inverse = -normalized_noise_value_curve_inverse(threshold);
                    let sign = column_noise.noise_sign(k as f64, inverse);
                    eprintln!("terrain-debug actual {k} {threshold} {sign}");
                }
                if threshold <= bound_min {
                    solid[k as usize] = true;
                    layer_fully_empty[k as usize] = false;
                } else if !(threshold < bound_max) {
                    layer_fully_solid[k as usize] = false;
                    for m in (k + 1)..=mapsize_ym2 {
                        layer_fully_solid[m as usize] = false;
                    }
                    break;
                } else {
                    let inverse = -normalized_noise_value_curve_inverse(threshold);
                    let sign = column_noise.noise_sign(k as f64, inverse);
                    if sign > 0.0 {
                        solid[k as usize] = true;
                        layer_fully_empty[k as usize] = false;
                    } else {
                        layer_fully_solid[k as usize] = false;
                    }
                }
            }
        }
    }

    let mut y_base = 1;
    while y_base < map_size_y - 1 && layer_fully_solid[y_base as usize] {
        y_base += 1;
    }
    let mut y_top = map_size_y - 2;
    while y_top >= y_base && layer_fully_empty[y_top as usize] {
        y_top -= 1;
    }
    if y_top < SEA_LEVEL {
        y_top = SEA_LEVEL;
    }
    y_top += 1;

    let mut terrain = vec![0u16; 1024];
    let mut rain = vec![0u16; 1024];
    for zz in 0..32 {
        for xx in 0..32 {
            let index = (zz * 32 + xx) as usize;
            let solid = &columns_solid[index];
            terrain[index] = (y_base - 1) as u16;
            rain[index] = (y_base - 1) as u16;
            for pos_y in y_base..y_top {
                if solid[pos_y as usize] {
                    terrain[index] = pos_y as u16;
                    rain[index] = pos_y as u16;
                } else if pos_y < SEA_LEVEL && pos_y == SEA_LEVEL - 1 {
                    rain[index] = pos_y as u16;
                }
            }
        }
    }
    if debug_chunk
        .as_deref()
        .map(|value| value == format!("{},{}", chunk_x, chunk_z))
        .unwrap_or(false)
    {
        for (xx, zz) in [(22, 3), (20, 2), (0, 0)] {
            let index = (zz * 32 + xx) as usize;
            eprintln!(
                "terrain-debug heights {xx},{zz} terrain={} rain={} ybase={} ytop={}",
                terrain[index], rain[index], y_base, y_top
            );
        }
    }
    let _ = (region_x, region_z);
    ChunkHeights {
        terrain,
        rain,
        columns_solid,
        y_base,
        y_top,
        oceanic,
    }
}

fn interpolate_octaves(
    landforms: &Landforms,
    weights: &[f32],
    octaves: usize,
) -> (Vec<f64>, Vec<f64>) {
    let mut amplitudes = vec![0.0; octaves];
    let mut thresholds = vec![0.0; octaves];
    for (index, weight) in weights.iter().enumerate() {
        if *weight == 0.0 {
            continue;
        }
        let landform_octaves = landforms.terrain_octaves(index);
        let landform_thresholds = landforms.terrain_octave_thresholds(index);
        for octave in 0..octaves {
            amplitudes[octave] += landform_octaves[octave] * *weight as f64;
            thresholds[octave] += landform_thresholds[octave] * *weight as f64;
        }
    }
    (amplitudes, thresholds)
}

fn bi_lerp(a: f64, b: f64, c: f64, d: f64, x: f64, z: f64) -> f64 {
    let top = a + (b - a) * x;
    let bot = c + (d - c) * x;
    top + (bot - top) * z
}

fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn get_unpadded(data: &[i32], size: usize, pad: usize, x: i32, z: i32) -> i32 {
    data[(z as usize + pad) * size + x as usize + pad]
}

fn get_unpadded_climate(data: &[i32], x: f32, z: f32) -> i32 {
    let x = x as i32;
    let z = z as i32;
    data[(z as usize + 2) * 20 + x as usize + 2]
}

pub fn compute_taper(
    north: Option<&ChunkHeights>,
    east: Option<&ChunkHeights>,
    south: Option<&ChunkHeights>,
    west: Option<&ChunkHeights>,
) -> [WeightedTaper; 1024] {
    let mut taper = [WeightedTaper::default(); 1024];
    for dx in 0..32 {
        for dz in 0..32 {
            let mut sum_weight = 0.0f64;
            let mut ypos = 0.0f64;
            let mut max_weight = 0.0f32;
            let mut add =
                |neighbor: Option<&ChunkHeights>, border_index: usize, dist_to_edge: f32| {
                    if let Some(neighbor) = neighbor {
                        let weight = (1.0 - dist_to_edge).max(0.0);
                        let cardinal_weight = weight * weight;
                        let neib_y_pos = neighbor.terrain[border_index] as f32 + 0.5;
                        ypos += neib_y_pos as f64 * cardinal_weight.max(0.0001) as f64;
                        sum_weight += cardinal_weight as f64;
                        max_weight = max_weight.max(cardinal_weight);
                    }
                };
            add(north, (992 + dx) as usize, dz as f32 / 32.0);
            add(east, (dz * 32) as usize, 1.0 - (dx as f32 + 1.0) / 32.0);
            add(south, dx as usize, 1.0 - (dz as f32 + 1.0) / 32.0);
            add(west, (dz * 32 + 31) as usize, dx as f32 / 32.0);
            taper[(dz * 32 + dx) as usize] = WeightedTaper {
                terrain_y_pos: (ypos / sum_weight.max(0.0001)) as f32,
                weight: max_weight,
            };
        }
    }
    taper
}

/// Block ids needed by the terrain fill pass. The real server resolves these
/// from `GlobalConfig` and the asset registry.
#[derive(Debug, Clone, Copy)]
pub struct TerrainBlockIds {
    pub mantle: i32,
    pub rock: i32,
    pub water: i32,
    pub salt_water: i32,
    pub lake_ice: i32,
}

/// Fill the vanilla solid/fluid layers from a `GenTerra` height result.
pub fn fill_chunk_blocks(
    seed: i64,
    map_size_y: i32,
    maps: &TerrainMaps,
    chunk_x: i32,
    chunk_z: i32,
    heights: &ChunkHeights,
    ids: TerrainBlockIds,
) -> crate::blocklayers::ChunkColumn {
    use crate::blocklayers::ChunkColumn;
    use crate::climate::{bi_lerp_rgb_color, get_scaled_adjusted_temperature_float};

    let mut column = ChunkColumn::new(map_size_y);
    let sea_level = SEA_LEVEL;
    let y_base = heights.y_base;
    let y_top = heights.y_top;

    // Mantle layer and the always-solid rock below the global yBase.
    for x in 0..32 {
        for z in 0..32 {
            column.set_block(x, 0, z, ids.mantle);
        }
    }
    for y in 1..y_base {
        for x in 0..32 {
            for z in 0..32 {
                column.set_block(x, y, z, ids.rock);
            }
        }
    }

    let rl_x = chunk_x.rem_euclid(CHUNKS_PER_REGION);
    let rl_z = chunk_z.rem_euclid(CHUNKS_PER_REGION);
    let cfac = 16.0 / CHUNKS_PER_REGION as f32;
    let climate_up_left =
        get_unpadded_climate(&maps.climate, rl_x as f32 * cfac, rl_z as f32 * cfac);
    let climate_up_right =
        get_unpadded_climate(&maps.climate, rl_x as f32 * cfac + cfac, rl_z as f32 * cfac);
    let climate_bot_left =
        get_unpadded_climate(&maps.climate, rl_x as f32 * cfac, rl_z as f32 * cfac + cfac);
    let climate_bot_right = get_unpadded_climate(
        &maps.climate,
        rl_x as f32 * cfac + cfac,
        rl_z as f32 * cfac + cfac,
    );
    let distort = DistortionNoise::new(seed, (map_size_y as f64 / 256.0).max(1.0));

    for z in 0..32 {
        for x in 0..32 {
            let index = (z * 32 + x) as usize;
            let water_id = if heights.oceanic[index] {
                ids.salt_water
            } else {
                ids.water
            };
            let mut surface_water_id = water_id;
            let solid = &heights.columns_solid[index];
            if y_base < sea_level && water_id != ids.salt_water && !solid[(sea_level - 1) as usize]
            {
                let unscaled_temp = (bi_lerp_rgb_color(
                    x as f32 / 32.0,
                    z as f32 / 32.0,
                    climate_up_left,
                    climate_up_right,
                    climate_bot_left,
                    climate_bot_right,
                ) >> 16)
                    & 0xFF;
                let surface_distort = distort
                    .surface_noise_x((chunk_x * 32 + x) as f64, (chunk_z * 32 + z) as f64)
                    / 20.0;
                if (get_scaled_adjusted_temperature_float(unscaled_temp, 0)
                    + surface_distort as f32)
                    < -15.0
                {
                    surface_water_id = ids.lake_ice;
                }
            }
            column.terrain_height[index] = (y_base - 1) as u16;
            column.rain_height[index] = (y_base - 1) as u16;
            for pos_y in y_base..y_top {
                if solid[pos_y as usize] {
                    column.terrain_height[index] = pos_y as u16;
                    column.rain_height[index] = pos_y as u16;
                    column.set_block(x, pos_y, z, ids.rock);
                } else if pos_y < sea_level {
                    if pos_y == sea_level - 1 {
                        column.rain_height[index] = pos_y as u16;
                        column.set_fluid(x, pos_y, z, surface_water_id);
                    } else {
                        column.set_fluid(x, pos_y, z, water_id);
                    }
                }
            }
        }
    }
    column
}
