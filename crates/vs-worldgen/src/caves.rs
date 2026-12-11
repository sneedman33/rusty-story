//! Port of vanilla `GenCaves` / `GenPartial`.
//!
//! Caves are generated from a 11x11 neighbourhood of chunk partials and may
//! carve into the requested chunk column. The implementation keeps the exact
//! vanilla RNG order and tunnelling math; only lighting side effects are
//! omitted because they do not affect the generated blocks.

use std::collections::HashMap;

use crate::blocklayers::{BlockRegistry, ChunkColumn, Map2D};
use crate::climate::{generate_climate_map, ClimateConfig};
use crate::noise::{fast_cos, fast_sin, LcgRandom, NormalizedSimplexNoise};

pub const CHUNK_RANGE: i32 = 5;
pub const CAVES_PER_CHUNK_COLUMN: f64 = 0.37;

/// A cave-generated hot spring location, stored in the map chunk's
/// `hotspringlocations` moddata in vanilla.
#[derive(Debug, Clone, Copy)]
pub struct HotSpring {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub hor_radius: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct CaveBlockIds {
    pub basalt: i32,
    pub lava: i32,
}

pub struct CaveGenerator {
    world_height: i32,
    sea_level: i32,
    seed: i64,
    config: ClimateConfig,
    basalt_noise: NormalizedSimplexNoise,
    heightvar_noise: NormalizedSimplexNoise,
    climate_cache: HashMap<(i32, i32), Vec<i32>>,
    pub ids: CaveBlockIds,
}

struct CavePartial<'a> {
    generator: &'a mut CaveGenerator,
    column: &'a mut ChunkColumn,
    terrain_height: Vec<u16>,
    rain_height: Vec<u16>,
    cave_height_distort: Vec<u8>,
    chunk_x: i32,
    chunk_z: i32,
    hot_springs: Vec<HotSpring>,
}

impl CaveGenerator {
    pub fn new(
        seed: i64,
        world_height: i32,
        sea_level: i32,
        config: ClimateConfig,
        ids: CaveBlockIds,
    ) -> Self {
        let basalt_noise = NormalizedSimplexNoise::from_default_octaves(
            2,
            0.2857142984867096,
            0.8999999761581421,
            seed + 12,
        );
        let heightvar_noise = NormalizedSimplexNoise::from_default_octaves(
            3,
            0.05000000074505806,
            0.8999999761581421,
            seed + 12,
        );
        Self {
            world_height,
            sea_level,
            seed,
            config,
            basalt_noise,
            heightvar_noise,
            climate_cache: HashMap::new(),
            ids,
        }
    }

    /// Use the region's authoritative climate map. `MapRegion.ClimateMap`
    /// includes story forces and saved-region data, and vanilla's cave pass
    /// reads geologic activity from it rather than regenerating the map.
    pub fn set_climate_map(&mut self, region: (i32, i32), climate: Vec<i32>) {
        self.climate_cache.insert(region, climate);
    }

    /// Apply all cave partials for this chunk column and update the height maps.
    pub fn apply(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
        column: &mut ChunkColumn,
        registry: &dyn BlockRegistry,
        story_locations: &[crate::story::StoryLocation],
    ) -> Vec<HotSpring> {
        if crate::story::get_blocking_structure_at(
            story_locations,
            chunk_x * 32 + 16,
            chunk_z * 32 + 16,
            crate::storygen::category_hash("caves").unwrap(),
        )
        .is_some()
        {
            return Vec::new();
        }
        let cave_height_distort = self.cave_height_distort(chunk_x, chunk_z);
        // `GenPartial.initWorldGen` seeds the partial generator with the raw
        // world seed. `caveRand` (Seed + 123128) is a separate generator used
        // by the tunnel carver and is created per partial below.
        let mut chunk_rand = LcgRandom::new(self.seed);
        let mut hot_springs = Vec::new();
        for dx in -CHUNK_RANGE..=CHUNK_RANGE {
            for dz in -CHUNK_RANGE..=CHUNK_RANGE {
                chunk_rand.init_position_seed(chunk_x + dx, chunk_z + dz);
                let mut terrain_height = column.terrain_height.clone();
                let mut rain_height = column.rain_height.clone();
                {
                    let mut partial = CavePartial {
                        generator: &mut *self,
                        column,
                        terrain_height,
                        rain_height,
                        cave_height_distort: cave_height_distort.clone(),
                        chunk_x,
                        chunk_z,
                        hot_springs: Vec::new(),
                    };
                    partial.generate_partial(&mut chunk_rand, dx, dz, registry);
                    terrain_height = partial.terrain_height;
                    rain_height = partial.rain_height;
                    hot_springs.extend(partial.hot_springs);
                }
                column.terrain_height = terrain_height;
                column.rain_height = rain_height;
            }
        }
        hot_springs
    }

    fn cave_height_distort(&self, chunk_x: i32, chunk_z: i32) -> Vec<u8> {
        let mut out = vec![0u8; 1024];
        for dz in 0..32 {
            for dx in 0..32 {
                let mut val = self
                    .heightvar_noise
                    .noise((32 * chunk_x + dx) as f64, (32 * chunk_z + dz) as f64)
                    - 0.5;
                val = if val > 0.0 {
                    (val - 0.07).max(0.0)
                } else {
                    (val + 0.07).min(0.0)
                };
                out[(dz * 32 + dx) as usize] = (128.0 * val + 127.0) as u8;
            }
        }
        out
    }

    fn geologic_activity(&mut self, posx: i32, posz: i32) -> i32 {
        let region_x = posx.div_euclid(512);
        let region_z = posz.div_euclid(512);
        let climate = self
            .climate_cache
            .entry((region_x, region_z))
            .or_insert_with(|| generate_climate_map(&self.config, region_x, region_z));
        let map = Map2D::new(climate, 20, 2, 16);
        let rl_x = (posx / 32).rem_euclid(16);
        let rl_z = (posz / 32).rem_euclid(16);
        map.get_unpadded_int(rl_x, rl_z) & 0xFF
    }
}

impl<'a> CavePartial<'a> {
    fn generate_partial(
        &mut self,
        chunk_rand: &mut LcgRandom,
        cdx: i32,
        cdz: i32,
        registry: &dyn BlockRegistry,
    ) {
        let quantity_caves = if chunk_rand.next_int(100) < (CAVES_PER_CHUNK_COLUMN * 100.0) as i32 {
            1
        } else {
            0
        };
        let rnd_size = 1024 * (self.generator.world_height - 20);
        let mut quantity = quantity_caves;
        while quantity > 0 {
            quantity -= 1;
            let mut rnd = chunk_rand.next_int(rnd_size);
            let pos_x = cdx * 32 + rnd % 32;
            rnd /= 32;
            let pos_z = cdz * 32 + rnd % 32;
            rnd /= 32;
            let pos_y = rnd + 8;
            let mut hor_angle = chunk_rand.next_float() * (std::f32::consts::PI * 2.0);
            let mut vert_angle = (chunk_rand.next_float() - 0.5) * 0.25;
            let mut horizontal_size = chunk_rand.next_float() * 2.0 + chunk_rand.next_float();
            let mut vertical_size = 0.75 + chunk_rand.next_float() * 0.4;
            rnd = chunk_rand.next_int(500_000_000);
            if rnd % 100 < 4 {
                horizontal_size = chunk_rand.next_float() * 2.0
                    + chunk_rand.next_float()
                    + chunk_rand.next_float();
                vertical_size = 0.25 + chunk_rand.next_float() * 0.2;
            } else if rnd % 100 == 4 {
                horizontal_size = 0.75 + chunk_rand.next_float();
                vertical_size = chunk_rand.next_float() * 2.0 + chunk_rand.next_float();
            }
            rnd /= 100;
            let extra_branchy = pos_y < self.generator.sea_level / 2 && rnd % 50 == 0;
            rnd /= 50;
            let rnd1000 = rnd % 1000;
            rnd /= 1000;
            let large_near_lava_layer = rnd1000 % 10 < 3;
            let curviness = if rnd != 0 {
                if rnd1000 < 30 {
                    0.5
                } else {
                    0.1
                }
            } else {
                0.035
            };
            let mut max_iterations = CHUNK_RANGE * 32 - 16;
            max_iterations -= chunk_rand.next_int(max_iterations / 4);
            let mut cave_rand = LcgRandom::new(chunk_rand.next_int(10_000_000) as i64);
            cave_rand.init_position_seed(self.chunk_x + cdx, self.chunk_z + cdz);
            self.carve_tunnel(
                &mut cave_rand,
                pos_x as f64,
                pos_y as f64,
                pos_z as f64,
                hor_angle,
                vert_angle,
                horizontal_size,
                vertical_size,
                0,
                max_iterations,
                0,
                extra_branchy,
                curviness,
                large_near_lava_layer,
                registry,
            );
            let _ = &mut hor_angle;
            let _ = &mut vert_angle;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn carve_tunnel(
        &mut self,
        cave_rand: &mut LcgRandom,
        mut pos_x: f64,
        mut pos_y: f64,
        mut pos_z: f64,
        mut hor_angle: f32,
        mut vert_angle: f32,
        horizontal_size: f32,
        vertical_size: f32,
        mut current_iteration: i32,
        max_iterations: i32,
        mut branch_level: i32,
        extra_branchy: bool,
        curviness: f32,
        large_near_lava_layer: bool,
        registry: &dyn BlockRegistry,
    ) {
        let mut hor_angle_change = 0.0f32;
        let mut vert_angle_change = 0.0f32;
        let mut hor_radius_gain = 0.0f32;
        let mut hor_radius_loss = 0.0f32;
        let mut hor_radius_gain_accum = 0.0f32;
        let mut hor_radius_loss_accum = 0.0f32;
        let mut ver_height_gain = 0.0f32;
        let mut ver_height_loss = 0.0f32;
        let mut ver_height_gain_accum = 0.0f32;
        let mut ver_height_loss_accum = 0.0f32;
        let mut size_change_speed_accum = 0.15f32;
        let mut size_change_speed_gain = 0.0f32;
        let branch_rand = (branch_level + 1) * if extra_branchy { 12 } else { 25 };
        while current_iteration < max_iterations {
            current_iteration += 1;
            let rel_pos = current_iteration as f32 / max_iterations as f32;
            let mut hor_radius = 1.5
                + fast_sin(rel_pos * std::f32::consts::PI) * horizontal_size
                + hor_radius_gain_accum;
            hor_radius = hor_radius.min(1.0f32.max(hor_radius - hor_radius_loss_accum));
            let mut vert_radius = 1.5
                + fast_sin(rel_pos * std::f32::consts::PI)
                    * (vertical_size + hor_radius_loss_accum / 4.0)
                + ver_height_gain_accum;
            vert_radius = vert_radius.min(0.6f32.max(vert_radius - ver_height_loss_accum));
            let advance_hor = fast_cos(vert_angle);
            let advance_ver = fast_sin(vert_angle);
            if large_near_lava_layer {
                let factor = 1.0 + (1.0 - (pos_y - 12.0).abs() as f32 / 10.0).max(0.0);
                hor_radius *= factor;
                vert_radius *= factor;
            }
            if vert_radius < 1.0 {
                vert_angle *= 0.1;
            }
            pos_x += (fast_cos(hor_angle) * advance_hor) as f64;
            pos_y += advance_ver.clamp(-vert_radius, vert_radius) as f64;
            pos_z += (fast_sin(hor_angle) * advance_hor) as f64;
            vert_angle *= 0.8;
            let rrnd = cave_rand.next_int(800_000);
            if rrnd / 10_000 == 0 {
                size_change_speed_gain = cave_rand.next_float() * cave_rand.next_float() / 2.0;
            }
            let mut gen_hot_spring = false;
            let mut rnd = rrnd % 10_000;
            rnd -= 30;
            if rnd <= 0 {
                hor_angle = cave_rand.next_float() * (std::f32::consts::PI * 2.0);
            } else {
                rnd -= 76;
                if rnd <= 0 {
                    hor_angle +=
                        cave_rand.next_float() * std::f32::consts::PI - std::f32::consts::PI / 2.0;
                } else {
                    rnd -= 60;
                    if rnd <= 0 {
                        hor_radius_gain = cave_rand.next_float() * cave_rand.next_float() * 3.5;
                    } else {
                        rnd -= 60;
                        if rnd <= 0 {
                            hor_radius_loss =
                                cave_rand.next_float() * cave_rand.next_float() * 10.0;
                        } else {
                            rnd -= 50;
                            if rnd <= 0 {
                                if pos_y < (self.generator.sea_level - 10) as f64 {
                                    ver_height_loss =
                                        cave_rand.next_float() * cave_rand.next_float() * 12.0;
                                    hor_radius_gain = hor_radius_gain
                                        .max(cave_rand.next_float() * cave_rand.next_float() * 3.0);
                                }
                            } else {
                                rnd -= 9;
                                if rnd <= 0 {
                                    if pos_y < (self.generator.sea_level - 20) as f64 {
                                        hor_radius_gain = 1.0
                                            + cave_rand.next_float() * cave_rand.next_float() * 5.0;
                                    }
                                } else {
                                    rnd -= 9;
                                    if rnd <= 0 {
                                        ver_height_gain = 2.0
                                            + cave_rand.next_float() * cave_rand.next_float() * 7.0;
                                    } else {
                                        rnd -= 100;
                                        if rnd <= 0 && pos_y < 19.0 {
                                            ver_height_gain = 2.0
                                                + cave_rand.next_float()
                                                    * cave_rand.next_float()
                                                    * 5.0;
                                            hor_radius_gain = 4.0
                                                + cave_rand.next_float()
                                                    * cave_rand.next_float()
                                                    * 9.0;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if pos_y > -5.0 && pos_y < 16.0 && hor_radius > 4.0 && vert_radius > 2.0 {
                gen_hot_spring = true;
            }
            size_change_speed_accum =
                (size_change_speed_accum + size_change_speed_gain * 0.05).max(0.1);
            size_change_speed_gain -= 0.02;
            hor_radius_gain_accum =
                (hor_radius_gain_accum + hor_radius_gain * size_change_speed_accum).max(0.0);
            hor_radius_gain -= 0.45;
            hor_radius_loss_accum =
                (hor_radius_loss_accum + hor_radius_loss * size_change_speed_accum).max(0.0);
            hor_radius_loss -= 0.4;
            ver_height_gain_accum =
                (ver_height_gain_accum + ver_height_gain * size_change_speed_accum).max(0.0);
            ver_height_gain -= 0.45;
            ver_height_loss_accum =
                (ver_height_loss_accum + ver_height_loss * size_change_speed_accum).max(0.0);
            ver_height_loss -= 0.4;
            hor_angle += curviness * hor_angle_change;
            vert_angle += curviness * vert_angle_change;
            vert_angle_change = 0.9 * vert_angle_change
                + cave_rand.next_float_minus_to_plus_one() * cave_rand.next_float() * 3.0;
            hor_angle_change = 0.9 * hor_angle_change
                + cave_rand.next_float_minus_to_plus_one() * cave_rand.next_float();
            if rrnd % 140 == 0 {
                hor_angle_change *= cave_rand.next_float() * 6.0;
            }
            let brand = branch_rand + 2 * (pos_y as i32 - (self.generator.sea_level - 20)).max(0);
            if branch_level < 3
                && (vert_radius > 1.0 || hor_radius > 1.0)
                && cave_rand.next_int(brand) == 0
            {
                let branch_hor_angle = hor_angle
                    + (cave_rand.next_float() + cave_rand.next_float() - 1.0)
                    + std::f32::consts::PI;
                let branch_vert_angle =
                    vert_angle + (cave_rand.next_float() - 0.5) * (cave_rand.next_float() - 0.5);
                let branch_max_iterations = max_iterations
                    - (cave_rand.next_float() as f64 * 0.5 * max_iterations as f64) as i32;
                self.carve_tunnel(
                    cave_rand,
                    pos_x,
                    pos_y + (ver_height_gain_accum / 2.0) as f64,
                    pos_z,
                    branch_hor_angle,
                    branch_vert_angle,
                    horizontal_size,
                    vertical_size + ver_height_gain_accum,
                    current_iteration,
                    branch_max_iterations,
                    branch_level + 1,
                    false,
                    0.1,
                    false,
                    registry,
                );
            }
            if branch_level < 1 && hor_radius > 3.0 && pos_y > 60.0 && cave_rand.next_int(60) == 0 {
                let shaft_hor_angle = hor_angle
                    + (cave_rand.next_float() + cave_rand.next_float() - 1.0)
                    + std::f32::consts::PI;
                let shaft_vert_angle = -1.6707964 + 0.2 * cave_rand.next_float();
                let shaft_max_iterations = max_iterations
                    - (cave_rand.next_float() as f64 * 0.5 * max_iterations as f64) as i32
                    + (pos_y / 5.0 * ((0.5f32 + 0.5 * cave_rand.next_float()) as f64)) as i32;
                self.carve_shaft(
                    cave_rand,
                    pos_x,
                    pos_y + (ver_height_gain_accum / 2.0) as f64,
                    pos_z,
                    shaft_hor_angle,
                    shaft_vert_angle,
                    (hor_radius - 1.0).min(3.5),
                    vertical_size + ver_height_gain_accum,
                    current_iteration,
                    shaft_max_iterations,
                    branch_level,
                    registry,
                );
                branch_level += 1;
            }
            if !(hor_radius >= 2.0 && rrnd % 5 == 0)
                && !(pos_x <= (-hor_radius * 2.0) as f64)
                && !(pos_x >= (32.0 + hor_radius * 2.0) as f64)
                && !(pos_z <= (-hor_radius * 2.0) as f64)
                && !(pos_z >= (32.0 + hor_radius * 2.0) as f64)
            {
                self.set_blocks(
                    hor_radius,
                    vert_radius + ver_height_gain_accum,
                    pos_x,
                    pos_y + (ver_height_gain_accum / 2.0) as f64,
                    pos_z,
                    gen_hot_spring,
                    registry,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn carve_shaft(
        &mut self,
        cave_rand: &mut LcgRandom,
        mut pos_x: f64,
        mut pos_y: f64,
        mut pos_z: f64,
        hor_angle: f32,
        mut vert_angle: f32,
        horizontal_size: f32,
        vertical_size: f32,
        cave_current_iteration: i32,
        max_iterations: i32,
        branch_level: i32,
        registry: &dyn BlockRegistry,
    ) {
        let mut vert_angle_change = 0.0f32;
        let mut current_iteration = 0;
        while current_iteration < max_iterations {
            current_iteration += 1;
            let rel_pos = current_iteration as f32 / max_iterations as f32;
            let hor_radius = horizontal_size * (1.0 - rel_pos * 0.33);
            let vert_radius = hor_radius * vertical_size;
            let advance_hor = fast_cos(vert_angle);
            let advance_ver = fast_sin(vert_angle);
            if vert_radius < 1.0 {
                vert_angle *= 0.1;
            }
            pos_x += (fast_cos(hor_angle) * advance_hor) as f64;
            pos_y += advance_ver.clamp(-vert_radius, vert_radius) as f64;
            pos_z += (fast_sin(hor_angle) * advance_hor) as f64;
            vert_angle += 0.1 * vert_angle_change;
            vert_angle_change = 0.9 * vert_angle_change
                + (cave_rand.next_float() - cave_rand.next_float()) * cave_rand.next_float() / 3.0;
            if max_iterations - current_iteration < 10 {
                let num = 3 + cave_rand.next_int(4);
                for _ in 0..num {
                    let branch_hor_angle = cave_rand.next_float() * (std::f32::consts::PI * 2.0);
                    let branch_vert_angle = (cave_rand.next_float() - 0.5) * 0.25;
                    self.carve_tunnel(
                        cave_rand,
                        pos_x,
                        pos_y,
                        pos_z,
                        branch_hor_angle,
                        branch_vert_angle,
                        horizontal_size + 1.0,
                        vertical_size,
                        cave_current_iteration,
                        max_iterations,
                        1,
                        false,
                        0.1,
                        false,
                        registry,
                    );
                }
                break;
            }
            if (cave_rand.next_int(5) == 0 && hor_radius >= 2.0)
                || pos_x <= (-hor_radius * 2.0) as f64
                || pos_x >= (32.0 + hor_radius * 2.0) as f64
                || pos_z <= (-hor_radius * 2.0) as f64
                || pos_z >= (32.0 + hor_radius * 2.0) as f64
            {
                continue;
            }
            self.set_blocks(
                hor_radius,
                vert_radius,
                pos_x,
                pos_y,
                pos_z,
                false,
                registry,
            );
        }
        let _ = branch_level;
    }

    #[allow(clippy::too_many_arguments)]
    fn set_blocks(
        &mut self,
        hor_radius: f32,
        vert_radius: f32,
        center_x: f64,
        center_y: f64,
        center_z: f64,
        gen_hot_spring: bool,
        registry: &dyn BlockRegistry,
    ) -> bool {
        let world_height = self.generator.world_height;
        let mut hor_radius = hor_radius + 1.0;
        let mut vert_radius = vert_radius + 2.0;
        let num = (center_x - hor_radius as f64).clamp(0.0, 31.0) as i32;
        let maxdx = (center_x + hor_radius as f64 + 1.0).clamp(0.0, 31.0) as i32;
        let mindy =
            (center_y - (vert_radius * 0.7) as f64).clamp(1.0, (world_height - 1) as f64) as i32;
        let maxdy =
            (center_y + vert_radius as f64 + 1.0).clamp(1.0, (world_height - 1) as f64) as i32;
        let mindz = (center_z - hor_radius as f64).clamp(0.0, 31.0) as i32;
        let maxdz = (center_z + hor_radius as f64 + 1.0).clamp(0.0, 31.0) as i32;
        let hr2 = hor_radius as f64 * hor_radius as f64;
        let vr2 = vert_radius as f64 * vert_radius as f64;
        let distort_strength = (vert_radius as f64 / 4.0).clamp(0.0, 0.1);
        for lx in num..=maxdx {
            let xdist_rel = (lx as f64 - center_x) * (lx as f64 - center_x) / hr2;
            for lz in mindz..=maxdz {
                let zdist_rel = (lz as f64 - center_z) * (lz as f64 - center_z) / hr2;
                let heightrnd = (self.cave_height_distort[(lz * 32 + lx) as usize] as i32 - 127)
                    as f64
                    * distort_strength;
                for y in mindy..=maxdy + 10 {
                    let num2 = y as f64 - center_y;
                    let height_off_fac = if num2 > 0.0 {
                        heightrnd * heightrnd
                    } else {
                        0.0
                    };
                    let ydist_rel = num2 * num2 / (vr2 + height_off_fac);
                    if !(xdist_rel + ydist_rel + zdist_rel > 1.0) && y <= world_height - 1 {
                        // Id 0 (no fluid) is never liquid; skip the
                        // registry call for the common empty cell.
                        let fluid = self.column.get_fluid(lx, y, lz);
                        if fluid != 0 && registry.is_liquid(fluid) {
                            return false;
                        }
                    }
                }
            }
        }
        hor_radius -= 1.0;
        vert_radius -= 2.0;
        let minx = (center_x - hor_radius as f64).clamp(0.0, 31.0) as i32;
        let maxx = (center_x + hor_radius as f64 + 1.0).clamp(0.0, 31.0) as i32;
        let minz = (center_z - hor_radius as f64).clamp(0.0, 31.0) as i32;
        let maxz = (center_z + hor_radius as f64 + 1.0).clamp(0.0, 31.0) as i32;
        let miny =
            (center_y - (vert_radius * 0.7) as f64).clamp(1.0, (world_height - 1) as f64) as i32;
        let maxy =
            (center_y + vert_radius as f64 + 1.0).clamp(1.0, (world_height - 1) as f64) as i32;
        let hr2 = hor_radius as f64 * hor_radius as f64;
        let vr2 = vert_radius as f64 * vert_radius as f64;
        let geo_activity = self.generator.geologic_activity(
            self.chunk_x * 32 + center_x as i32,
            self.chunk_z * 32 + center_z as i32,
        );
        if gen_hot_spring
            && geo_activity > 128
            && center_x >= 0.0
            && center_x < 32.0
            && center_z >= 0.0
            && center_z < 32.0
        {
            self.hot_springs.push(HotSpring {
                x: center_x as i32,
                y: center_y as i32,
                z: center_z as i32,
                hor_radius,
            });
        }
        let y_lava_start = geo_activity * 16 / 128;
        for x in minx..=maxx {
            let xdist_rel = (x as f64 - center_x) * (x as f64 - center_x) / hr2;
            for z in minz..=maxz {
                let zdist_rel = (z as f64 - center_z) * (z as f64 - center_z) / hr2;
                let heightrnd = (self.cave_height_distort[(z * 32 + x) as usize] as i32 - 127)
                    as f64
                    * distort_strength;
                let surface_y = self.terrain_height[(z * 32 + x) as usize];
                for y in (miny..=maxy + 10).rev() {
                    let num4 = y as f64 - center_y;
                    let height_off_fac = if num4 > 0.0 {
                        heightrnd
                            * heightrnd
                            * (1.0f64.min((y - surface_y as i32).unsigned_abs() as f64 / 10.0))
                    } else {
                        0.0
                    };
                    let ydist_rel = num4 * num4 / (vr2 + height_off_fac);
                    if y <= world_height - 1 && !(xdist_rel + ydist_rel + zdist_rel > 1.0) {
                        if self.terrain_height[(z * 32 + x) as usize] == y as u16 {
                            self.terrain_height[(z * 32 + x) as usize] = (y - 1) as u16;
                            self.rain_height[(z * 32 + x) as usize] =
                                self.rain_height[(z * 32 + x) as usize].wrapping_sub(1);
                        }
                        if y == 11 {
                            if self.generator.basalt_noise.noise(
                                (self.chunk_x * 32 + x) as f64,
                                (self.chunk_z * 32 + z) as f64,
                            ) > 0.65
                            {
                                self.column.set_block(x, y, z, self.generator.ids.basalt);
                                self.column.set_fluid(x, y, z, 0);
                                self.terrain_height[(z * 32 + x) as usize] =
                                    self.terrain_height[(z * 32 + x) as usize].max(11);
                                self.rain_height[(z * 32 + x) as usize] =
                                    self.rain_height[(z * 32 + x) as usize].max(11);
                            } else {
                                self.column.set_block(x, y, z, 0);
                                if y > y_lava_start {
                                    self.column.set_block(x, y, z, self.generator.ids.basalt);
                                    self.column.set_fluid(x, y, z, 0);
                                } else {
                                    self.column.set_fluid(x, y, z, self.generator.ids.lava);
                                }
                            }
                        } else if y < 12 {
                            self.column.set_block(x, y, z, 0);
                            if y > y_lava_start {
                                self.column.set_block(x, y, z, self.generator.ids.basalt);
                                self.column.set_fluid(x, y, z, 0);
                            } else {
                                self.column.set_fluid(x, y, z, self.generator.ids.lava);
                            }
                        } else {
                            self.column.set_block(x, y, z, 0);
                            self.column.set_fluid(x, y, z, 0);
                        }
                    }
                }
            }
        }
        true
    }
}
