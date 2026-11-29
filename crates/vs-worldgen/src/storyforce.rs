//! Forced landform/climate windows around story structures.
//!
//! Ports `GenMaps.forceLandform`, `forceNoUpheavel` and `ForceClimate`. Story
//! locations are selected before map-region generation, so these forces are
//! applied directly to the freshly generated region maps.

use crate::noise::NormalizedSimplexNoise;

pub const REGION_SIZE: i32 = 512;
const LANDFORM_MAP_SCALE: i32 = 16;
const LANDFORM_PADDING: i32 = 4;
const LANDFORM_MAP_SIZE: usize = 40;
const CLIMATE_MAP_SCALE: i32 = 32;
const CLIMATE_PADDING: i32 = 2;
const CLIMATE_MAP_SIZE: usize = 20;
const UPHEAVAL_NOISE_SIZE: i32 = 16;
const UPHEAVAL_PADDING: i32 = 3;
const UPHEAVAL_MAP_SIZE: usize = 22;

#[derive(Debug, Clone, Copy)]
pub struct LandformForce {
    pub center: (i32, i32),
    pub radius: i32,
    pub landform_index: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct ClimateForce {
    pub center: (i32, i32),
    pub radius: i32,
    pub climate: i32,
}

/// Apply story forces in vanilla order: all landform windows (which also
/// flatten the upheaval map), then all climate windows.
pub fn apply_forces(
    seed: i64,
    region_x: i32,
    region_z: i32,
    landform: &mut [i32],
    climate: &mut [i32],
    upheaval: &mut [i32],
    landform_forces: &[LandformForce],
    climate_forces: &[ClimateForce],
) {
    if landform.len() < LANDFORM_MAP_SIZE * LANDFORM_MAP_SIZE
        || climate.len() < CLIMATE_MAP_SIZE * CLIMATE_MAP_SIZE
        || upheaval.len() < UPHEAVAL_MAP_SIZE * UPHEAVAL_MAP_SIZE
    {
        return;
    }
    let wscale = 2.0 * LANDFORM_MAP_SCALE as f32;
    let noise_x =
        NormalizedSimplexNoise::from_default_octaves(2, 1.0 / wscale as f64, 0.9, seed + 2);
    let noise_z =
        NormalizedSimplexNoise::from_default_octaves(2, 1.0 / wscale as f64, 0.9, seed + 1_231_296);
    for force in landform_forces {
        force_landform(region_x, region_z, landform, *force, &noise_x, &noise_z);
        force_no_upheaval(region_x, region_z, upheaval, *force);
    }
    for force in climate_forces {
        force_climate(region_x, region_z, climate, *force);
    }
}

fn force_landform(
    region_x: i32,
    region_z: i32,
    map: &mut [i32],
    force: LandformForce,
    noise_x: &NormalizedSimplexNoise,
    noise_z: &NormalizedSimplexNoise,
) {
    let noise_size = REGION_SIZE / LANDFORM_MAP_SCALE;
    let inner = LANDFORM_MAP_SIZE as i32 - 2 * LANDFORM_PADDING;
    let wobble_intensity_blocks = 80.0f32;
    let wobble_pixels = wobble_intensity_blocks / REGION_SIZE as f32 * inner as f32;
    let pad_rel =
        LANDFORM_PADDING as f32 / noise_size as f32 + wobble_intensity_blocks / REGION_SIZE as f32;
    let min_lf = -pad_rel;
    let max_lf = 1.0 + pad_rel;
    let radius = force.radius;
    let mut start_x = (force.center.0 - radius) as f32 / REGION_SIZE as f32 - region_x as f32;
    let mut end_x = (force.center.0 + radius) as f32 / REGION_SIZE as f32 - region_x as f32;
    let mut start_z = (force.center.1 - radius) as f32 / REGION_SIZE as f32 - region_z as f32;
    let mut end_z = (force.center.1 + radius) as f32 / REGION_SIZE as f32 - region_z as f32;
    if end_x < min_lf || start_x > max_lf || end_z < min_lf || start_z > max_lf {
        return;
    }
    start_x = start_x.clamp(min_lf, max_lf) * inner as f32 - LANDFORM_PADDING as f32;
    end_x = end_x.clamp(min_lf, max_lf) * inner as f32 + LANDFORM_PADDING as f32;
    start_z = start_z.clamp(min_lf, max_lf) * inner as f32 - LANDFORM_PADDING as f32;
    end_z = end_z.clamp(min_lf, max_lf) * inner as f32 + LANDFORM_PADDING as f32;
    let radius_sq = (radius as f64 / REGION_SIZE as f64 * inner as f64).powi(2);
    let center_x = (force.center.0 as f64 / REGION_SIZE as f64 - region_x as f64) * inner as f64;
    let center_z = (force.center.1 as f64 / REGION_SIZE as f64 - region_z as f64) * inner as f64;
    let mut x = start_x as i32;
    while (x as f32) < end_x {
        let mut z = start_z as i32;
        while (z as f32) < end_z {
            let dist = (x as f64 - center_x).powi(2) + (z as f64 - center_z).powi(2);
            if dist < radius_sq {
                let nx = x as f64 + region_x as f64 * inner as f64;
                let nz = z as f64 + region_z as f64 * inner as f64;
                let offset_x = (wobble_pixels as f64 * noise_x.noise(nx, nz)) as i32;
                let offset_z = (wobble_pixels as f64 * noise_z.noise(nx, nz)) as i32;
                let final_x = x + offset_x + LANDFORM_PADDING;
                let final_z = z + offset_z + LANDFORM_PADDING;
                if final_x >= 0
                    && final_x < LANDFORM_MAP_SIZE as i32
                    && final_z >= 0
                    && final_z < LANDFORM_MAP_SIZE as i32
                {
                    map[(final_z * LANDFORM_MAP_SIZE as i32 + final_x) as usize] =
                        force.landform_index;
                }
            }
            z += 1;
        }
        x += 1;
    }
}

fn force_no_upheaval(region_x: i32, region_z: i32, map: &mut [i32], force: LandformForce) {
    let wobble_intensity_blocks = 80.0f32;
    let pad_rel = UPHEAVAL_PADDING as f32 / UPHEAVAL_NOISE_SIZE as f32
        + wobble_intensity_blocks / REGION_SIZE as f32;
    let min_lf = -pad_rel;
    let max_lf = 1.0 + pad_rel;
    let radius = force.radius + 100;
    let mut start_x = (force.center.0 - radius) as f32 / REGION_SIZE as f32 - region_x as f32;
    let mut end_x = (force.center.0 + radius) as f32 / REGION_SIZE as f32 - region_x as f32;
    let mut start_z = (force.center.1 - radius) as f32 / REGION_SIZE as f32 - region_z as f32;
    let mut end_z = (force.center.1 + radius) as f32 / REGION_SIZE as f32 - region_z as f32;
    if end_x < min_lf || start_x > max_lf || end_z < min_lf || start_z > max_lf {
        return;
    }
    let inner = UPHEAVAL_MAP_SIZE as i32 - 2 * UPHEAVAL_PADDING;
    let radius_sq = (radius as f64 / REGION_SIZE as f64 * inner as f64).powi(2);
    let center_x = (force.center.0 as f64 / REGION_SIZE as f64 - region_x as f64) * inner as f64;
    let center_z = (force.center.1 as f64 / REGION_SIZE as f64 - region_z as f64) * inner as f64;
    start_x = start_x.clamp(min_lf, max_lf) * inner as f32 - UPHEAVAL_PADDING as f32;
    end_x = end_x.clamp(min_lf, max_lf) * inner as f32 + UPHEAVAL_PADDING as f32;
    start_z = start_z.clamp(min_lf, max_lf) * inner as f32 - UPHEAVAL_PADDING as f32;
    end_z = end_z.clamp(min_lf, max_lf) * inner as f32 + UPHEAVAL_PADDING as f32;
    let mut x = start_x as i32;
    while (x as f32) < end_x {
        let mut z = start_z as i32;
        while (z as f32) < end_z {
            let dist = (x as f64 - center_x).powi(2) + (z as f64 - center_z).powi(2);
            if dist < radius_sq {
                let attention = (1.0 - dist / radius_sq).powi(3) * 512.0;
                let final_x = x + UPHEAVAL_PADDING;
                let final_z = z + UPHEAVAL_PADDING;
                if final_x >= 0
                    && final_x < UPHEAVAL_MAP_SIZE as i32
                    && final_z >= 0
                    && final_z < UPHEAVAL_MAP_SIZE as i32
                {
                    let index = (final_z * UPHEAVAL_MAP_SIZE as i32 + final_x) as usize;
                    map[index] = (map[index] as f64 - attention).max(0.0) as i32;
                }
            }
            z += 1;
        }
        x += 1;
    }
}

fn force_climate(region_x: i32, region_z: i32, map: &mut [i32], force: ClimateForce) {
    let noise_size = REGION_SIZE / CLIMATE_MAP_SCALE;
    let inner = CLIMATE_MAP_SIZE as i32 - 2 * CLIMATE_PADDING;
    let wobble_intensity_blocks = 80.0f32;
    let pad_rel =
        CLIMATE_PADDING as f32 / noise_size as f32 + wobble_intensity_blocks / REGION_SIZE as f32;
    let min_lf = -pad_rel;
    let max_lf = 1.0 + pad_rel;
    let transition_dist = 300.0f32;
    let radius = force.radius as f32 + transition_dist;
    let mut start_x = (force.center.0 as f32 - radius) / REGION_SIZE as f32 - region_x as f32;
    let mut end_x = (force.center.0 as f32 + radius) / REGION_SIZE as f32 - region_x as f32;
    let mut start_z = (force.center.1 as f32 - radius) / REGION_SIZE as f32 - region_z as f32;
    let mut end_z = (force.center.1 as f32 + radius) / REGION_SIZE as f32 - region_z as f32;
    if end_x < min_lf || start_x > max_lf || end_z < min_lf || start_z > max_lf {
        return;
    }
    let radius_sq = (radius as f64 / REGION_SIZE as f64 * inner as f64).powi(2);
    let trans_sq = (transition_dist as f64 / REGION_SIZE as f64 * inner as f64).powi(2);
    let start_transition_fade = radius_sq.sqrt() - trans_sq.sqrt();
    let center_x = (force.center.0 as f64 / REGION_SIZE as f64 - region_x as f64) * inner as f64;
    let center_z = (force.center.1 as f64 / REGION_SIZE as f64 - region_z as f64) * inner as f64;
    start_x = start_x.clamp(min_lf, max_lf) * inner as f32 - CLIMATE_PADDING as f32;
    end_x = end_x.clamp(min_lf, max_lf) * inner as f32 + CLIMATE_PADDING as f32;
    start_z = start_z.clamp(min_lf, max_lf) * inner as f32 - CLIMATE_PADDING as f32;
    end_z = end_z.clamp(min_lf, max_lf) * inner as f32 + CLIMATE_PADDING as f32;
    let force_rain = (force.climate >> 8) & 0xFF;
    let force_temperature = (force.climate >> 16) & 0xFF;
    let mut x = start_x as i32;
    while (x as f32) < end_x {
        let mut z = start_z as i32;
        while (z as f32) < end_z {
            let dist = (x as f64 - center_x).powi(2) + (z as f64 - center_z).powi(2);
            if dist < radius_sq {
                let final_x = x + CLIMATE_PADDING;
                let final_z = z + CLIMATE_PADDING;
                if final_x >= 0
                    && final_x < CLIMATE_MAP_SIZE as i32
                    && final_z >= 0
                    && final_z < CLIMATE_MAP_SIZE as i32
                {
                    let index = (final_z * CLIMATE_MAP_SIZE as i32 + final_x) as usize;
                    let old = map[index];
                    let geo = old & 0xFF;
                    let rain = (old >> 8) & 0xFF;
                    let temperature = (old >> 16) & 0xFF;
                    let map_dist = dist.sqrt();
                    let distance_fade_start = (map_dist - start_transition_fade).max(0.0);
                    let lerp = (distance_fade_start / start_transition_fade).min(1.0) as f32;
                    let new_temperature = (force_temperature as f32
                        + (temperature - force_temperature) as f32 * lerp)
                        as i32;
                    let new_rain = (force_rain as f32 + (rain - force_rain) as f32 * lerp) as i32;
                    map[index] = (new_temperature << 16) + (new_rain << 8) + geo;
                }
            }
            z += 1;
        }
        x += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forces_cover_the_centre_and_respect_bounds() {
        let mut landform = vec![1i32; LANDFORM_MAP_SIZE * LANDFORM_MAP_SIZE];
        let mut climate = vec![0x203040i32; CLIMATE_MAP_SIZE * CLIMATE_MAP_SIZE];
        let mut upheaval = vec![500i32; UPHEAVAL_MAP_SIZE * UPHEAVAL_MAP_SIZE];
        apply_forces(
            1747390210,
            998,
            1001,
            &mut landform,
            &mut climate,
            &mut upheaval,
            &[LandformForce {
                center: (511281, 512519),
                radius: 200,
                landform_index: 24,
            }],
            &[ClimateForce {
                center: (511281, 512519),
                radius: 200,
                climate: (descale(10) << 16) | (134 << 8),
            }],
        );
        assert!(landform.iter().any(|value| *value == 24));
        assert!(climate
            .iter()
            .any(|value| ((*value >> 16) & 0xFF) == descale(10)));
        assert!(upheaval.iter().any(|value| *value < 500));
        assert!(upheaval.iter().all(|value| *value >= 0));
    }

    fn descale(temp: i32) -> i32 {
        (((temp as f32 + 20.0) * 4.25) as i32).clamp(0, 255)
    }
}
