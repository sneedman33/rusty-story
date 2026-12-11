//! Port of vanilla `GenRockStrataNew` plus the rock-strata map layers.

use crate::fastmath::FloorI32;
use serde::Deserialize;

use crate::blocklayers::{BlockRegistry, ChunkColumn, Map2D};
use crate::geology::Provinces;
use crate::noise::{SimplexNoise, SimplexNoiseOctave};

const ROCK_STRATA_SCALE: i32 = 16;
const ROCK_STRATA_OCTAVE_SCALE: f64 = 32.0;
const ROCK_STRATA_PADDING: i32 = 2;
const REGION_SIZE: i32 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum RockGroup {
    Sedimentary,
    Metamorphic,
    Igneous,
    Volcanic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum StratumGenDir {
    BottomUp,
    TopDown,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RockStratumJson {
    pub blockcode: String,
    pub amplitudes: Vec<f64>,
    pub frequencies: Vec<f64>,
    pub thresholds: Vec<f64>,
    #[serde(rename = "genDir")]
    pub gen_dir: StratumGenDir,
    #[serde(rename = "rockGroup")]
    pub rock_group: RockGroup,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RockStrataFile {
    pub variants: Vec<RockStratumJson>,
}

#[derive(Debug, Clone)]
pub struct RockStratum {
    pub block_id: i32,
    pub amplitudes: Vec<f64>,
    pub frequencies: Vec<f64>,
    pub thresholds: Vec<f64>,
    pub gen_dir: StratumGenDir,
    pub rock_group: usize,
    pub generator: Option<MapLayerCustomPerlin>,
}

/// `MapLayerCustomPerlin` (2D simplex with per-octave thresholds).
#[derive(Debug, Clone)]
pub struct MapLayerCustomPerlin {
    noise: SimplexNoise,
    thresholds: Vec<f64>,
    clamp_min: i32,
    clamp_max: i32,
}

impl MapLayerCustomPerlin {
    pub fn new(
        seed: i64,
        amplitudes: Vec<f64>,
        frequencies: Vec<f64>,
        thresholds: Vec<f64>,
    ) -> Self {
        Self {
            noise: SimplexNoise::new(amplitudes, frequencies, seed + 12_321),
            thresholds,
            clamp_min: 0,
            clamp_max: 255,
        }
    }

    pub fn gen_layer(&self, x: i32, z: i32, size_x: i32, size_z: i32) -> Vec<i32> {
        let mut out = vec![0i32; (size_x * size_z) as usize];
        for zz in 0..size_z {
            for xx in 0..size_x {
                let value = self.noise.noise_thresholded(
                    (x + xx) as f64,
                    (z + zz) as f64,
                    &self.thresholds,
                );
                out[(zz * size_x + xx) as usize] =
                    (value as i32).clamp(self.clamp_min, self.clamp_max);
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct RockStrataMaps {
    pub maps: Vec<Vec<i32>>,
    pub size: usize,
    pub pad: usize,
}

impl RockStrataMaps {
    pub fn map(&self, index: usize) -> Map2D<'_> {
        Map2D::new(
            &self.maps[index],
            self.size,
            self.pad,
            self.size - 2 * self.pad,
        )
    }
}

pub struct RockStrataGenerator {
    pub variants: Vec<RockStratum>,
    pub default_rock_id: i32,
    pub map_size_y: i32,
    pub seed: i64,
    distort_x: SimplexNoise,
    distort_z: SimplexNoise,
}

impl RockStrataGenerator {
    pub fn new(
        file: &RockStrataFile,
        seed: i64,
        map_size_y: i32,
        default_rock_id: i32,
        registry: &dyn BlockRegistry,
    ) -> Self {
        let mut variants = Vec::with_capacity(file.variants.len());
        for (i, variant) in file.variants.iter().enumerate() {
            let amplitudes: Vec<f64> = variant
                .amplitudes
                .iter()
                .map(|value| value * map_size_y as f64)
                .collect();
            let frequencies: Vec<f64> = variant
                .frequencies
                .iter()
                .map(|value| value / ROCK_STRATA_OCTAVE_SCALE)
                .collect();
            let thresholds: Vec<f64> = variant
                .thresholds
                .iter()
                .map(|value| value * map_size_y as f64)
                .collect();
            let rock_group = variant.rock_group as usize;
            variants.push(RockStratum {
                block_id: registry.id(&variant.blockcode).unwrap_or(0),
                amplitudes: amplitudes.clone(),
                frequencies: frequencies.clone(),
                thresholds: thresholds.clone(),
                gen_dir: variant.gen_dir,
                rock_group,
                generator: Some(MapLayerCustomPerlin::new(
                    seed + 23_423 + i as i64,
                    amplitudes,
                    frequencies,
                    thresholds,
                )),
            });
        }
        Self {
            variants,
            default_rock_id,
            map_size_y,
            seed,
            distort_x: SimplexNoise::new(
                vec![14.0, 9.0, 6.0, 3.0],
                vec![0.01, 0.02, 0.04, 0.08],
                110 + 9_876,
            ),
            distort_z: SimplexNoise::new(
                vec![14.0, 9.0, 6.0, 3.0],
                vec![0.01, 0.02, 0.04, 0.08],
                110 + 9_877,
            ),
        }
    }

    pub fn generate_maps(&self, region_x: i32, region_z: i32) -> RockStrataMaps {
        let noise_size = REGION_SIZE / ROCK_STRATA_SCALE;
        let size = noise_size + 2 * ROCK_STRATA_PADDING;
        let mut maps = Vec::with_capacity(self.variants.len());
        for variant in &self.variants {
            let generator = variant.generator.as_ref().expect("strata generator");
            maps.push(generator.gen_layer(
                region_x * noise_size - ROCK_STRATA_PADDING,
                region_z * noise_size - ROCK_STRATA_PADDING,
                size,
                size,
            ));
        }
        RockStrataMaps {
            maps,
            size: size as usize,
            pad: ROCK_STRATA_PADDING as usize,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        provinces: &Provinces,
        geo_map: Map2D<'_>,
        strata_maps: &RockStrataMaps,
        column: &mut ChunkColumn,
        registry: &dyn BlockRegistry,
    ) {
        let _ = registry;
        // The blurred province map depends only on the region's geo map.
        // Building it allocates one small vector and HashMap per map cell,
        // so build it once per chunk rather than once per block column.
        let province_map = Self::province_map(geo_map);
        let mut indices = vec![0.0f32; provinces.len()];
        for lx in 0..32 {
            for lz in 0..32 {
                self.apply_column_with(
                    chunk_x,
                    chunk_z,
                    provinces,
                    &province_map,
                    &mut indices,
                    strata_maps,
                    column,
                    lx,
                    lz,
                );
            }
        }
    }

    fn province_map(geo_map: Map2D<'_>) -> crate::weighted_map::LerpedWeightedIndex2DMap {
        crate::weighted_map::LerpedWeightedIndex2DMap::new(
            geo_map.data,
            geo_map.size,
            2,
            geo_map.top_left_padding as i32,
            (geo_map.size - geo_map.inner_size - geo_map.top_left_padding) as i32,
        )
    }

    /// `GenRockStrataNew.preLoad` + `genBlockColumn` for one local column.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_column(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        provinces: &Provinces,
        geo_map: Map2D<'_>,
        strata_maps: &RockStrataMaps,
        column: &mut ChunkColumn,
        lx: i32,
        lz: i32,
    ) {
        let province_map = Self::province_map(geo_map);
        let mut indices = vec![0.0f32; provinces.len()];
        self.apply_column_with(
            chunk_x,
            chunk_z,
            provinces,
            &province_map,
            &mut indices,
            strata_maps,
            column,
            lx,
            lz,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_column_with(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        provinces: &Provinces,
        province_map: &crate::weighted_map::LerpedWeightedIndex2DMap,
        indices: &mut [f32],
        strata_maps: &RockStrataMaps,
        column: &mut ChunkColumn,
        lx: i32,
        lz: i32,
    ) {
        let region_chunk_size = 16i32;
        let rdx = chunk_x.rem_euclid(region_chunk_size);
        let rdz = chunk_z.rem_euclid(region_chunk_size);
        let lerp_map_inv = 1.0f32 / 64.0;
        let chunk_in_region_x = rdx as f32 * lerp_map_inv * 32.0;
        let chunk_in_region_z = rdz as f32 * lerp_map_inv * 32.0;

        {
            {
                let yupper_start = column.terrain_height[(lz * 32 + lx) as usize] as i32;
                let mut ylower = 1;
                let mut yupper = yupper_start;
                let rock_id = self.default_rock_id;
                let mut group_max = [0.0f32; 4];
                let mut group_current = [0i32; 4];
                province_map.weights_at(
                    chunk_in_region_x + lx as f32 * lerp_map_inv,
                    chunk_in_region_z + lz as f32 * lerp_map_inv,
                    indices,
                );
                for (index, weight) in indices.iter().enumerate() {
                    if *weight == 0.0 {
                        continue;
                    }
                    if let Some(max) = provinces.rock_strata(index) {
                        for group in 0..4 {
                            group_max[group] += max[group] * *weight;
                        }
                    }
                }
                let distx = self
                    .distort_x
                    .noise((chunk_x * 32 + lx) as f64, (chunk_z * 32 + lz) as f64)
                    as f32;
                let distz = self
                    .distort_z
                    .noise((chunk_x * 32 + lx) as f64, (chunk_z * 32 + lz) as f64)
                    as f32;
                let thickness_distort = ((distx + distz) / 30.0).clamp(0.9, 1.1);
                let mut rock_strata_id: i32 = -1;
                let mut stratum: Option<&RockStratum> = None;
                let mut group = 0usize;
                let mut strata_thickness = 0.0f32;
                while ylower <= yupper {
                    strata_thickness -= 1.0;
                    if strata_thickness <= 0.0 {
                        rock_strata_id += 1;
                        if rock_strata_id as usize >= self.variants.len()
                            || rock_strata_id as usize >= strata_maps.maps.len()
                        {
                            break;
                        }
                        let current = &self.variants[rock_strata_id as usize];
                        stratum = Some(current);
                        let rock_map = strata_maps.map(rock_strata_id as usize);
                        let step = rock_map.inner_size as f32 / region_chunk_size as f32;
                        group = current.rock_group;
                        let val =
                            group_max[group] * thickness_distort - group_current[group] as f32;
                        let mut nx = rdx as f32 * step + step * (lx as f32 + distx) / 32.0;
                        let mut nz = rdz as f32 * step + step * (lz as f32 + distz) / 32.0;
                        nx = nx.max(-1.499);
                        nz = nz.max(-1.499);
                        strata_thickness = val.min(rock_map.get_int_lerped_correctly(nx, nz));
                        if current.rock_group == RockGroup::Sedimentary as usize {
                            strata_thickness -= (yupper - 110).max(0) as f32 * 0.5;
                        }
                        if strata_thickness < 2.0 {
                            strata_thickness = -1.0;
                            continue;
                        }
                        if current.block_id == rock_id {
                            let thickness = strata_thickness as i32;
                            group_current[group] += thickness;
                            if current.gen_dir == StratumGenDir::BottomUp {
                                ylower += thickness;
                            } else {
                                yupper -= thickness;
                            }
                            continue;
                        }
                    }
                    let current = stratum.expect("stratum selected");
                    group_current[group] += 1;
                    if current.gen_dir == StratumGenDir::BottomUp {
                        let y = ylower;
                        if column.get_block(lx, y, lz) == rock_id {
                            column.set_block(lx, y, lz, current.block_id);
                        }
                        ylower += 1;
                    } else {
                        let y = yupper;
                        if column.get_block(lx, y, lz) == rock_id {
                            column.set_block(lx, y, lz, current.block_id);
                        }
                        yupper -= 1;
                    }
                }
            }
        }
    }
}

impl Map2D<'_> {
    /// `IntDataMap2D.GetIntLerpedCorrectly`.
    pub fn get_int_lerped_correctly(&self, x: f32, z: f32) -> f32 {
        let pos_x_left = (x - 0.5).floor_i32();
        let pos_z_left = (z - 0.5).floor_i32();
        let fx = x - (pos_x_left as f32 + 0.5);
        let fz = z - (pos_z_left as f32 + 0.5);
        let size = self.size as i32;
        let pad = self.top_left_padding as i32;
        let index = (pos_z_left + pad) * size + pos_x_left + pad;
        let index = index.max(0) as usize;
        bi_lerp(
            self.data[index],
            self.data[index + 1],
            self.data[index + size as usize],
            self.data[index + size as usize + 1],
            fx,
            fz,
        )
    }
}

fn bi_lerp(a: i32, b: i32, c: i32, d: i32, x: f32, z: f32) -> f32 {
    let top = a as f32 + (b - a) as f32 * x;
    let bot = c as f32 + (d - c) as f32 * x;
    top + (bot - top) * z
}

/// Unused import guard for the octave type; keeps the module's intent clear
/// while the 3D simplex port lives elsewhere.
#[allow(dead_code)]
fn _octave_marker(_: &SimplexNoiseOctave) {}

#[cfg(test)]
mod column_tests {
    use super::*;
    use crate::geology::Provinces;

    struct Reg(Vec<String>);
    impl BlockRegistry for Reg {
        fn id(&self, code: &str) -> Option<i32> {
            let code = code.trim_start_matches("game:");
            self.0.iter().position(|c| c == code).map(|i| i as i32 + 1)
        }
        fn code(&self, id: i32) -> Option<&str> {
            self.0.get((id - 1) as usize).map(String::as_str)
        }
        fn material(&self, _id: i32) -> i32 {
            6
        }
        fn fertility(&self, _id: i32) -> i32 {
            0
        }
    }

    /// `ProPickWorkSpace.GetRockColumn` runs `genBlockColumn` for a single
    /// column; it must produce exactly the strata of the full chunk pass.
    #[test]
    fn single_column_strata_match_full_chunk_pass() {
        let file = crate::data::rock_strata();
        let mut codes: Vec<String> = file.variants.iter().map(|v| v.blockcode.clone()).collect();
        codes.push("rock-granite".to_string());
        let registry = Reg(codes);
        let granite = registry.id("rock-granite").unwrap();
        let generator = RockStrataGenerator::new(&file, 4242, 256, granite, &registry);
        let provinces = Provinces::vanilla(256);
        let strata = generator.generate_maps(3, 5);
        let geo: Vec<i32> = (0..14 * 14)
            .map(|i| (i * 7 % provinces.len()) as i32)
            .collect();
        let (chunk_x, chunk_z) = (3 * 16 + 5, 5 * 16 + 9);
        let mut full = ChunkColumn::new(256);
        for lz in 0..32 {
            for lx in 0..32 {
                let h = 90 + (lx * 3 + lz) % 40;
                full.terrain_height[(lz * 32 + lx) as usize] = h as u16;
                for y in 0..h {
                    full.set_block(lx, y, lz, granite);
                }
            }
        }
        let mut single = full.clone();
        generator.apply(
            chunk_x,
            chunk_z,
            &provinces,
            Map2D::new(&geo, 14, 3, 8),
            &strata,
            &mut full,
            &registry,
        );
        for (lx, lz) in [(0, 0), (17, 4), (31, 31), (9, 26)] {
            generator.apply_column(
                chunk_x,
                chunk_z,
                &provinces,
                Map2D::new(&geo, 14, 3, 8),
                &strata,
                &mut single,
                lx,
                lz,
            );
            let h = i32::from(full.terrain_height[(lz * 32 + lx) as usize]);
            let a: Vec<i32> = (0..h).map(|y| full.get_block(lx, y, lz)).collect();
            let b: Vec<i32> = (0..h).map(|y| single.get_block(lx, y, lz)).collect();
            assert_eq!(a, b, "column {lx},{lz}");
            assert!(
                a.iter().any(|id| *id != granite),
                "strata applied at {lx},{lz}"
            );
        }
    }
}
