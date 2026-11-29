//! Port of vanilla `GenRivulets`.
//!
//! Runs at the end of the Vegetation pass. It drills small one-block water or
//! lava streams into cave walls: one variant picks a random stone pocket with
//! exactly five stone neighbours and one air neighbour, the other runs along a
//! short horizontal ledge exposed to air.

use crate::climate::{bi_lerp_rgb_color, get_scaled_adjusted_temperature_float};
use crate::noise::LcgRandom;

const MATERIAL_AIR: i32 = 0;
const MATERIAL_STONE: i32 = 6;

/// The block view used by `GenRivulets`.
pub trait RivuletWorld {
    fn map_size_y(&self) -> i32;
    fn sea_level(&self) -> i32 {
        110
    }
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool;
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32;
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32;
    fn set_solid_air(&mut self, x: i32, y: i32, z: i32);
    fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32);
    fn terrain_height(&self, x: i32, z: i32) -> i32;
    /// Climate-map RGB corners of the chunk in NW, NE, SW, SE order.
    fn climate_corners(&self, chunk_x: i32, chunk_z: i32) -> [i32; 4];
    fn block_material(&self, id: i32) -> i32;
    fn side_solid_all(&self, id: i32) -> bool;
    /// Whether a `SuppressRivulets` structure cuboid grown by one block
    /// contains the position.
    fn suppress_rivulets_at(&self, _x: i32, _y: i32, _z: i32) -> bool {
        false
    }
    /// `GetIntersectingStructure(x, z, RivuletsHashCode) != null`.
    fn rivulet_structure_at(&self, _x: i32, _z: i32) -> bool {
        false
    }
    fn water_block_id(&self) -> i32;
    fn rapid_water_block_id(&self) -> i32;
    fn lava_block_id(&self) -> i32;
}

pub struct RivuletSystem {
    rand: LcgRandom,
    structures_intersecting_chunk: Vec<()>,
}

impl RivuletSystem {
    pub fn new(world_seed: i64) -> Self {
        Self {
            rand: LcgRandom::new(world_seed),
            structures_intersecting_chunk: Vec::new(),
        }
    }

    /// `GenRivulets.OnChunkColumnGen`.
    pub fn process_chunk<W: RivuletWorld>(&mut self, world: &mut W, chunk_x: i32, chunk_z: i32) {
        let map_size_y = world.map_size_y();
        let [up_left, up_right, bot_left, bot_right] = world.climate_corners(chunk_x, chunk_z);
        let climate = bi_lerp_rgb_color(0.5, 0.5, up_left, up_right, bot_left, bot_right);
        let rain = (climate >> 8) & 0xFF;
        let humidity = climate & 0xFF;
        let temp = (climate >> 16) & 0xFF;
        let geo_activity = up_left & 0xFF;
        let geo_activity_y_threshold = geo_activity as f32 / 2.0 * map_size_y as f32 / 256.0;
        let quantity_water_rivulets = 2
            * (((160 * (rain + humidity)) as f32 / 255.0) as i32 * (map_size_y / 32)
                - (100 - temp).max(0));
        let quantity_mountain_side =
            round_random(&mut self.rand, quantity_water_rivulets as f32 / 400.0);
        let quantity_lava_rivers =
            ((500 * geo_activity) as f32 / 255.0 * (map_size_y / 32) as f32) as i32;
        let chance: f32 = 0.025 * 2.0;
        let scaled_temp = get_scaled_adjusted_temperature_float(temp, 0);
        self.rand.init_position_seed(chunk_x, chunk_z);
        if scaled_temp >= -15.0 {
            let mut remaining = quantity_water_rivulets;
            while remaining > 0 {
                remaining -= 1;
                self.try_gen_rivulet(world, chunk_x, chunk_z, geo_activity_y_threshold, false);
            }
            let mut remaining = quantity_mountain_side;
            while remaining > 0 {
                remaining -= 1;
                let block_id = if self.rand.next_double() < chance as f64 {
                    world.rapid_water_block_id()
                } else {
                    world.water_block_id()
                };
                self.try_gen_mountain_side_rivers(world, chunk_x, chunk_z, block_id);
            }
        }
        let mut remaining = quantity_lava_rivers;
        while remaining > 0 {
            remaining -= 1;
            self.try_gen_rivulet(
                world,
                chunk_x,
                chunk_z,
                geo_activity_y_threshold + 10.0,
                true,
            );
        }
    }

    fn try_gen_rivulet<W: RivuletWorld>(
        &mut self,
        world: &mut W,
        chunk_x: i32,
        chunk_z: i32,
        geo_activity_y_threshold: f32,
        lava: bool,
    ) {
        let surface_y = (world.sea_level() as f32 * 1.1) as i32;
        let above_surface_height = world.map_size_y() - surface_y;
        let dx = 1 + self.rand.next_int(30);
        let y = (1
            + self.rand.next_int(surface_y)
            + self.rand.next_int(above_surface_height) * self.rand.next_int(above_surface_height))
        .min(world.map_size_y() - 2);
        let dz = 1 + self.rand.next_int(30);
        let here_surface_y = world.terrain_height(chunk_x * 32 + dx, chunk_z * 32 + dz);
        if (y > here_surface_y && self.rand.next_int(2) == 0)
            || (y as f32) < geo_activity_y_threshold && !lava
            || (y as f32) > geo_activity_y_threshold && lava
        {
            return;
        }
        let mut quantity_solid = 0;
        let mut quantity_air = 0;
        // BlockFacing.ALLFACES = N, E, S, W, U, D.
        const DIRS: [(i32, i32, i32); 6] = [
            (0, 0, -1),
            (1, 0, 0),
            (0, 0, 1),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
        ];
        for (index, (ox, oy, oz)) in DIRS.into_iter().enumerate() {
            let fx = dx + ox;
            let mut fy = y + oy;
            let fz = dz + oz;
            let block_id = world.get_solid(chunk_x * 32 + fx, fy, chunk_z * 32 + fz);
            let material = world.block_material(block_id);
            let solid = material == MATERIAL_STONE;
            if solid {
                quantity_solid += 1;
            }
            if material == MATERIAL_AIR {
                quantity_air += 1;
            }
            if solid {
                continue;
            }
            if index == 4 {
                // UP
                quantity_solid = 0;
            } else if index == 5 {
                // DOWN: vanilla re-reads the block above the candidate.
                fy = y + 1;
                let above = world.get_solid(chunk_x * 32 + fx, fy, chunk_z * 32 + fz);
                if world.block_material(above) != MATERIAL_STONE {
                    quantity_solid = 0;
                }
            }
        }
        if quantity_solid != 5 || quantity_air != 1 {
            return;
        }
        let x = chunk_x * 32 + dx;
        let z = chunk_z * 32 + dz;
        if world.suppress_rivulets_at(x, y, z) {
            return;
        }
        if world.rivulet_structure_at(x, z) {
            return;
        }
        world.set_solid_air(x, y, z);
        world.set_fluid(
            x,
            y,
            z,
            if (y as f32) < geo_activity_y_threshold {
                world.lava_block_id()
            } else {
                world.water_block_id()
            },
        );
    }

    fn try_gen_mountain_side_rivers<W: RivuletWorld>(
        &mut self,
        world: &mut W,
        chunk_x: i32,
        chunk_z: i32,
        liquid_block_id: i32,
    ) {
        let min_y = world.sea_level() as f32 * 1.1 + 10.0;
        let dx = 4 + self.rand.next_int(24);
        let dz = 4 + self.rand.next_int(24);
        let y = world.terrain_height(chunk_x * 32 + dx, chunk_z * 32 + dz) - 2;
        if (y as f32) < min_y
            || (liquid_block_id == world.water_block_id() && y - world.sea_level() > 20)
        {
            return;
        }
        let mut dir: Option<(i32, i32)> = None;
        let mut len = 0;
        const HORIZONTALS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
        for (ox, oz) in HORIZONTALS {
            let fx = dx + ox;
            let fz = dz + oz;
            let block = world.get_solid(chunk_x * 32 + fx, y, chunk_z * 32 + fz);
            if !world.side_solid_all(block) {
                return;
            }
            if dir.is_some() {
                continue;
            }
            len = 1;
            while len <= 4 {
                let fx = dx + ox * len;
                let fz = dz + oz * len;
                let block = world.get_solid(chunk_x * 32 + fx, y, chunk_z * 32 + fz);
                let below = world.get_solid(chunk_x * 32 + fx, y - 1, chunk_z * 32 + fz);
                let below_solid = world.side_solid_all(below);
                let solid = world.side_solid_all(block);
                if (len < 2 && !solid) || !below_solid {
                    break;
                }
                if len >= 2 && world.block_material(block) == MATERIAL_AIR {
                    dir = Some((ox, oz));
                    break;
                }
                len += 1;
            }
        }
        let Some((dir_x, dir_z)) = dir else {
            return;
        };
        for k in 0..=len {
            let x = chunk_x * 32 + dx + k * dir_x;
            let z = chunk_z * 32 + dz + k * dir_z;
            if world.suppress_rivulets_at(x, y, z) {
                return;
            }
            if world.rivulet_structure_at(x, z) {
                return;
            }
        }
        for l in 0..=len {
            let x = chunk_x * 32 + dx + l * dir_x;
            let z = chunk_z * 32 + dz + l * dir_z;
            world.set_solid_air(x, y, z);
            if l == 0 {
                world.set_fluid(x, y, z, liquid_block_id);
            }
        }
    }
}

fn round_random(rand: &mut LcgRandom, value: f32) -> i32 {
    let base = value as i32;
    base + if rand.next_double() < (value - base as f32) as f64 {
        1
    } else {
        0
    }
}
