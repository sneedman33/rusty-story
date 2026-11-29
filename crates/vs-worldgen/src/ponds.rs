//! Port of vanilla `GenPonds`.
//!
//! Ponds are small pools of rainwater above sea level. Vanilla picks random
//! surface positions per chunk, flood-fills the level surface around the
//! chosen column, and then fills the resulting basin with water. Depending on
//! the size and a random coin flip it also replaces the block under the water
//! with a lake-bed block.

use std::collections::VecDeque;

use crate::blocklayers::{BlockRegistry, LakeBedLayer};
use crate::climate::{bi_lerp_rgb_color, get_rain_fall, get_scaled_adjusted_temperature_float};
use crate::noise::LcgRandom;

/// Block material id of `EnumBlockMaterial.Plant`.
pub const MATERIAL_PLANT: i32 = 13;

/// The world view used by `GenPonds`. All positions are global block
/// coordinates; implementations may span multiple chunk columns.
pub trait PondWorld {
    fn map_size_y(&self) -> i32;
    fn sea_level(&self) -> i32 {
        110
    }
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool;
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32;
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32;
    /// `GetBlock(pos)` layer 0: solid id, falling back to fluid id.
    fn get_occupied(&self, x: i32, y: i32, z: i32) -> i32 {
        let id = self.get_solid(x, y, z);
        if id != 0 {
            id
        } else {
            self.get_fluid(x, y, z)
        }
    }
    /// Clears the solid layer only (`ChunkData.SetBlockAir`).
    fn set_solid_air(&mut self, x: i32, y: i32, z: i32);
    /// Sets the solid layer directly (`ChunkData[index] = id`).
    fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32);
    /// Sets the fluid layer directly (`ChunkData.SetFluid`).
    fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32);
    fn rain_height(&self, x: i32, z: i32) -> i32;
    fn set_rain_height(&mut self, x: i32, z: i32, y: i32);
    fn worldgen_terrain_height(&self, x: i32, z: i32) -> i32;
    fn top_rock_id(&self, x: i32, z: i32) -> i32;
    /// Climate-map RGB corners of the chunk in NW, NE, SW, SE order.
    fn climate_corners(&self, chunk_x: i32, chunk_z: i32) -> [i32; 4];
    fn water_block_id(&self) -> i32;
    fn lake_ice_block_id(&self) -> i32;
    fn block_material(&self, id: i32) -> i32;
    fn block_is_liquid(&self, id: i32) -> bool;
    /// `Block.GetLiquidBarrierHeightOnSide(face, pos)`. Faces are in
    /// `BlockFacing.ALLFACES` order: N, E, S, W, U, D.
    fn liquid_barrier(&self, id: i32, face: usize, x: i32, y: i32, z: i32) -> f32;
}

pub struct PondSystem {
    rand: LcgRandom,
    did_check_position: Vec<i32>,
    iteration: i32,
    search_positions: VecDeque<i32>,
    pond_positions: VecDeque<i32>,
}

const SEARCH_SIZE: i32 = 96;
const MAP_OFFSET: i32 = 32;
const MIN_BOUNDARY: i32 = -31;
const MAX_BOUNDARY: i32 = 63;

impl PondSystem {
    pub fn new(world_seed: i64) -> Self {
        Self {
            rand: LcgRandom::new(world_seed - 12),
            did_check_position: vec![0; (SEARCH_SIZE * SEARCH_SIZE) as usize],
            iteration: 0,
            search_positions: VecDeque::new(),
            pond_positions: VecDeque::new(),
        }
    }

    /// `GenPonds.OnChunkColumnGen`.
    pub fn process_chunk<W: PondWorld>(
        &mut self,
        world: &mut W,
        registry: &dyn BlockRegistry,
        lakebed: &LakeBedLayer,
        chunk_x: i32,
        chunk_z: i32,
    ) {
        let map_height = world.map_size_y();
        self.rand.init_position_seed(chunk_x, chunk_z);
        let max_height = map_height - 1;
        let [up_left, up_right, bot_left, bot_right] = world.climate_corners(chunk_x, chunk_z);
        let climate = bi_lerp_rgb_color(0.5, 0.5, up_left, up_right, bot_left, bot_right);
        let rain = (climate >> 8) & 0xFF;
        let temp = (climate >> 16) & 0xFF;
        let rain_factor = ((4 * (rain - 10)) as f32 / 255.0).max(0.0);
        let sea_level_temp = get_scaled_adjusted_temperature_float(temp, 0);
        let mut max_tries = (rain_factor - (5.0 - sea_level_temp).max(0.0)) * 10.0;

        // `while (maxTries-- > 0f && (!(maxTries < 1f) || !(rand.NextFloat() > maxTries)))`
        loop {
            let previous = max_tries;
            max_tries -= 1.0;
            if !(previous > 0.0) {
                break;
            }
            if max_tries < 1.0 && self.rand.next_float() > max_tries {
                break;
            }
            let dx = self.rand.next_int(32);
            let dz = self.rand.next_int(32);
            let pond_y = world.rain_height(chunk_x * 32 + dx, chunk_z * 32 + dz) + 1;
            if pond_y <= 0 || pond_y >= max_height {
                return;
            }
            self.try_place_pond_at(
                world, registry, lakebed, dx, pond_y, dz, chunk_x, chunk_z, 0,
            );
        }

        let mut tries = 600;
        while tries > 0 {
            tries -= 1;
            let dx = self.rand.next_int(32);
            let dz = self.rand.next_int(32);
            let mut pond_y = (self.rand.next_float()
                * (world.worldgen_terrain_height(chunk_x * 32 + dx, chunk_z * 32 + dz) - 1) as f32)
                as i32;
            if pond_y <= 0 || pond_y >= max_height {
                break;
            }
            let mut block_id = world.get_solid(chunk_x * 32 + dx, pond_y, chunk_z * 32 + dz);
            while block_id == 0 && pond_y > 20 {
                pond_y -= 1;
                block_id = world.get_solid(chunk_x * 32 + dx, pond_y, chunk_z * 32 + dz);
                if block_id != 0 {
                    self.try_place_pond_at(
                        world, registry, lakebed, dx, pond_y, dz, chunk_x, chunk_z, 0,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn try_place_pond_at<W: PondWorld>(
        &mut self,
        world: &mut W,
        registry: &dyn BlockRegistry,
        lakebed: &LakeBedLayer,
        dx: i32,
        pond_y: i32,
        dz: i32,
        chunk_x: i32,
        chunk_z: i32,
        depth: i32,
    ) {
        let water_id = world.water_block_id();
        self.search_positions.clear();
        self.pond_positions.clear();
        let base_x = chunk_x * 32;
        let base_z = chunk_z * 32;
        let start = (dz + MAP_OFFSET) * SEARCH_SIZE + dx + MAP_OFFSET;
        self.search_positions.push_back(start);
        self.pond_positions.push_back(start);
        self.iteration = self.iteration.wrapping_add(1);
        let iteration = self.iteration;
        self.did_check_position[start as usize] = iteration;

        const HORIZONTALS: [(i32, i32, usize); 4] = [
            (0, -1, 0), // north
            (1, 0, 1),  // east
            (0, 1, 2),  // south
            (-1, 0, 3), // west
        ];
        while let Some(position) = self.search_positions.pop_front() {
            let px = position % SEARCH_SIZE - MAP_OFFSET;
            let pz = position / SEARCH_SIZE - MAP_OFFSET;
            for (ox, oz, face) in HORIZONTALS {
                let ndx = px + ox;
                let ndz = pz + oz;
                let array_index = (ndz + MAP_OFFSET) * SEARCH_SIZE + ndx + MAP_OFFSET;
                if self.did_check_position[array_index as usize] == iteration {
                    continue;
                }
                self.did_check_position[array_index as usize] = iteration;
                let world_x = base_x + ndx;
                let world_z = base_z + ndz;
                let below = world.get_occupied(world_x, pond_y - 1, world_z);
                let barrier_up = world.liquid_barrier(below, 4, world_x, pond_y - 1, world_z);
                if ndx <= MIN_BOUNDARY
                    || ndz <= MIN_BOUNDARY
                    || ndx >= MAX_BOUNDARY
                    || ndz >= MAX_BOUNDARY
                    || (barrier_up < 1.0 && below != water_id)
                {
                    self.pond_positions.clear();
                    self.search_positions.clear();
                    return;
                }
                let at_level = world.get_occupied(world_x, pond_y, world_z);
                let opposite = opposite_face(face);
                let barrier = world.liquid_barrier(at_level, opposite, world_x, pond_y, world_z);
                if barrier < 0.9 {
                    self.search_positions.push_back(array_index);
                    self.pond_positions.push_back(array_index);
                }
            }
        }

        let extra_depth = self.rand.next_float() > 0.5;
        let with_seabed = extra_depth || self.pond_positions.len() > 16;
        let map_height = world.map_size_y();
        while let Some(position) = self.pond_positions.pop_front() {
            let px = position % SEARCH_SIZE - MAP_OFFSET + base_x;
            let pz = position / SEARCH_SIZE - MAP_OFFSET + base_z;
            let cur_chunk_x = px.div_euclid(32);
            let cur_chunk_z = pz.div_euclid(32);
            let lx = px.rem_euclid(32);
            let lz = pz.rem_euclid(32);
            if !world.has_chunk(cur_chunk_x, cur_chunk_z) {
                return;
            }
            let [up_left, up_right, bot_left, bot_right] =
                world.climate_corners(cur_chunk_x, cur_chunk_z);
            if world.rain_height(px, pz) < pond_y {
                world.set_rain_height(px, pz, pond_y);
            }
            let climate = bi_lerp_rgb_color(
                lx as f32 / 32.0,
                lz as f32 / 32.0,
                up_left,
                up_right,
                bot_left,
                bot_right,
            );
            let temp = get_scaled_adjusted_temperature_float(
                (climate >> 16) & 0xFF,
                pond_y - world.sea_level(),
            );
            let existing = world.get_solid(px, pond_y, pz);
            if world.block_material(existing) == MATERIAL_PLANT {
                world.set_solid_air(px, pond_y, pz);
                // Block entities are removed in the server integration layer
                // when the generated column is persisted.
            }
            world.set_fluid(
                px,
                pond_y,
                pz,
                if temp < -5.0 {
                    world.lake_ice_block_id()
                } else {
                    water_id
                },
            );
            if !with_seabed {
                continue;
            }
            let below_y = pond_y - 1;
            if world.block_is_liquid(world.get_fluid(px, below_y, pz)) {
                continue;
            }
            let rain_rel = get_rain_fall((climate >> 8) & 0xFF, pond_y) as f32 / 255.0;
            let rock_block_id = world.top_rock_id(px, pz);
            if rock_block_id != 0 {
                let lakebed_id = lakebed.get_suitable(
                    temp,
                    rain_rel,
                    pond_y as f32 / map_height as f32,
                    &mut self.rand,
                    rock_block_id,
                    registry,
                );
                if lakebed_id != 0 {
                    world.set_solid(px, below_y, pz, lakebed_id);
                }
            }
        }
        if extra_depth {
            self.try_place_pond_at(
                world,
                registry,
                lakebed,
                dx,
                pond_y + 1,
                dz,
                chunk_x,
                chunk_z,
                depth + 1,
            );
        }
    }
}

/// `BlockFacing.Opposite.Index` for horizontal faces in N, E, S, W order.
fn opposite_face(face: usize) -> usize {
    match face {
        0 => 2,
        1 => 3,
        2 => 0,
        3 => 1,
        _ => face,
    }
}
