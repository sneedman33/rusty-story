//! Write overlay used by the parallel vegetation pass.
//!
//! `GenVegetationAndPatches` is seeded per chunk, but trees and patches may
//! write into neighbouring columns. Running it directly on the shared
//! `ColumnWorld` from several threads would need per-block locking. Instead,
//! each chunk generates against a read-only snapshot and records its writes in
//! this overlay. The live worker then replays the overlays in the original
//! chunk order, keeping the same final block values as the serial pass while
//! the expensive tree/noise work runs on every CPU.

use std::collections::HashMap;

use crate::blocklayers::ChunkColumn;
use crate::climate::ClimateCondition;
use crate::generator::{ColumnWorld, RegionMaps, VegetationWorld};
use crate::patches::PatchWorld;
use crate::ponds::PondWorld;
use crate::postprocess::PostProcessWorld;
use crate::rivulets::RivuletWorld;
use crate::treegen::TreeWorld;

#[derive(Default)]
pub struct ChunkWrites {
    pub solid: HashMap<(i32, i32, i32), i32>,
    pub fluid: HashMap<(i32, i32, i32), i32>,
    /// Final rain height for every block column touched by this chunk.
    pub rain_heights: HashMap<(i32, i32), i32>,
    /// Final worldgen terrain height for touched block columns.
    pub terrain_heights: HashMap<(i32, i32), i32>,
    pub block_entities: Vec<(i32, i32, i32, Vec<u8>)>,
}

pub struct ChunkOverlay<'a, 'b> {
    base: &'a ColumnWorld<'b>,
    solid: HashMap<(i32, i32, i32), i32>,
    fluid: HashMap<(i32, i32, i32), i32>,
    rain_heights: HashMap<(i32, i32), i32>,
    terrain_heights: HashMap<(i32, i32), i32>,
    block_entities: Vec<(i32, i32, i32, Vec<u8>)>,
}

impl<'a, 'b> ChunkOverlay<'a, 'b> {
    pub fn new(base: &'a ColumnWorld<'b>) -> Self {
        Self {
            base,
            solid: HashMap::new(),
            fluid: HashMap::new(),
            rain_heights: HashMap::new(),
            terrain_heights: HashMap::new(),
            block_entities: Vec::new(),
        }
    }

    pub fn into_writes(self) -> ChunkWrites {
        ChunkWrites {
            solid: self.solid,
            fluid: self.fluid,
            rain_heights: self.rain_heights,
            terrain_heights: self.terrain_heights,
            block_entities: self.block_entities,
        }
    }

    fn rain_height_at(&self, x: i32, z: i32) -> i32 {
        self.rain_heights
            .get(&(x, z))
            .copied()
            .unwrap_or_else(|| self.base.rain_height(x, z))
    }

    fn terrain_height_at(&self, x: i32, z: i32) -> i32 {
        self.terrain_heights
            .get(&(x, z))
            .copied()
            .unwrap_or_else(|| self.base.terrain_height(x, z))
    }

    fn write_solid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        let old = <Self as PatchWorld>::get_block(self, x, y, z);
        let old_perm = self.base.registry.rain_permeable(old);
        let new_perm = self.base.registry.rain_permeable(id);
        self.solid.insert((x, y, z), id);

        let mut rain = self.rain_height_at(x, z);
        if !old_perm && new_perm && rain == y && y > 0 {
            let mut yy = y - 1;
            while yy > 0 {
                let fluid = <Self as PatchWorld>::get_fluid(self, x, yy, z);
                let below = if fluid != 0 {
                    fluid
                } else {
                    <Self as PatchWorld>::get_block(self, x, yy, z)
                };
                if !self.base.registry.rain_permeable(below) {
                    break;
                }
                yy -= 1;
            }
            rain = yy;
        }
        if !new_perm {
            rain = rain.max(y);
        }
        self.rain_heights.insert((x, z), rain);
    }
}

impl ChunkOverlay<'_, '_> {
    fn write_solid_raw(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.solid.insert((x, y, z), id);
    }

    fn write_fluid_raw(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.fluid.insert((x, y, z), id);
    }
}

impl PatchWorld for ChunkOverlay<'_, '_> {
    fn map_size_y(&self) -> i32 {
        self.base.map_size_y
    }
    fn sea_level(&self) -> i32 {
        self.base.sea_level
    }
    fn get_block(&self, x: i32, y: i32, z: i32) -> i32 {
        self.solid
            .get(&(x, y, z))
            .copied()
            .unwrap_or_else(|| self.base.get_solid(x, y, z))
    }
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        self.fluid
            .get(&(x, y, z))
            .copied()
            .unwrap_or_else(|| self.base.get_fluid(x, y, z))
    }
    fn set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.write_solid(x, y, z, id);
    }
    fn is_valid_pos(&self, x: i32, y: i32, z: i32) -> bool {
        self.base.is_valid_pos(x, y, z)
    }
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.base.columns.contains_key(&(chunk_x, chunk_z))
    }
    fn rain_height(&self, x: i32, z: i32) -> i32 {
        self.rain_height_at(x, z)
    }
    fn terrain_height(&self, x: i32, z: i32) -> i32 {
        self.terrain_height_at(x, z)
    }
    fn set_terrain_height(&mut self, x: i32, z: i32, y: i32) {
        self.terrain_heights.insert((x, z), y);
    }
    fn patch_density(&self, map_code: &str, x: i32, z: i32) -> i32 {
        self.base.patch_density(map_code, x, z)
    }
    fn block_code(&self, id: i32) -> Option<&str> {
        self.base.registry.code(id)
    }
    fn block_id(&self, code: &str) -> Option<i32> {
        self.base.registry.id(code)
    }
    fn blocks_matching(&self, pattern: &str) -> Vec<i32> {
        self.base.registry.blocks_matching(pattern)
    }
    fn replaceable(&self, id: i32) -> i32 {
        self.base.registry.replaceable(id)
    }
    fn fertility(&self, id: i32) -> i32 {
        self.base.registry.fertility(id)
    }
    fn side_solid_up(&self, id: i32) -> bool {
        self.base.registry.side_solid_up(id)
    }
    fn side_solid(&self, id: i32, face: usize) -> bool {
        self.base.registry.side_solid(id, face)
    }
    fn spawn_block_entity(&mut self, x: i32, y: i32, z: i32, data: &[u8]) {
        self.block_entities.push((x, y, z, data.to_vec()));
    }
    fn fluid_code(&self, id: i32) -> Option<&str> {
        self.base.registry.fluid_code(id)
    }
    fn block_material(&self, id: i32) -> i32 {
        self.base.registry.material(id)
    }
    fn climate_condition(&self, x: i32, y: i32, z: i32) -> ClimateCondition {
        self.base.climate_condition(x, y, z)
    }
    fn world_seed(&self) -> i64 {
        self.base.world_seed
    }
}

impl TreeWorld for ChunkOverlay<'_, '_> {
    fn tree_get_block(&self, x: i32, y: i32, z: i32) -> i32 {
        <Self as PatchWorld>::get_block(self, x, y, z)
    }
    fn tree_set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        <Self as PatchWorld>::set_block(self, x, y, z, id);
    }
    fn tree_map_size(&self) -> (i32, i32, i32) {
        (
            self.base.map_size_x,
            self.base.map_size_y,
            self.base.map_size_z,
        )
    }
    fn tree_get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        <Self as PatchWorld>::get_fluid(self, x, y, z)
    }
    fn tree_rain_height(&self, x: i32, z: i32) -> i32 {
        <Self as PatchWorld>::rain_height(self, x, z)
    }
    fn tree_is_side_solid(&self, x: i32, y: i32, z: i32, face: i32) -> bool {
        let id = <Self as PatchWorld>::get_block(self, x, y, z);
        self.base.registry.side_solid(id, face as usize)
    }
}

impl PostProcessWorld for ChunkOverlay<'_, '_> {
    fn map_size_y(&self) -> i32 {
        self.base.map_size_y
    }
    fn sea_level(&self) -> i32 {
        self.base.sea_level
    }
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        <Self as PatchWorld>::get_block(self, x, y, z)
    }
    fn get_occupied(&self, x: i32, y: i32, z: i32) -> i32 {
        let solid = <Self as PatchWorld>::get_block(self, x, y, z);
        if solid != 0 {
            solid
        } else {
            <Self as PatchWorld>::get_fluid(self, x, y, z)
        }
    }
    fn get_fluid_or_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        let fluid = <Self as PatchWorld>::get_fluid(self, x, y, z);
        if fluid != 0 {
            fluid
        } else {
            <Self as PatchWorld>::get_block(self, x, y, z)
        }
    }
    fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.write_solid_raw(x, y, z, id);
    }
    fn rain_permeable(&self, id: i32) -> bool {
        self.base.registry.rain_permeable(id)
    }
    fn side_solid_up(&self, id: i32) -> bool {
        self.base.registry.side_solid_up(id)
    }
    fn rain_height(&self, x: i32, z: i32) -> i32 {
        <Self as PatchWorld>::rain_height(self, x, z)
    }
    fn set_rain_height(&mut self, x: i32, z: i32, y: i32) {
        self.rain_heights.insert((x, z), y);
    }
    fn worldgen_terrain_height(&self, x: i32, z: i32) -> i32 {
        self.terrain_heights
            .get(&(x, z))
            .copied()
            .unwrap_or_else(|| self.base.terrain_height(x, z))
    }
    fn set_worldgen_terrain_height(&mut self, x: i32, z: i32, y: i32) {
        self.terrain_heights.insert((x, z), y);
    }
    fn chunk_y_max(&self, chunk_x: i32, chunk_z: i32) -> i32 {
        <ColumnWorld<'_> as PostProcessWorld>::chunk_y_max(self.base, chunk_x, chunk_z)
    }
}

impl PondWorld for ChunkOverlay<'_, '_> {
    fn map_size_y(&self) -> i32 {
        self.base.map_size_y
    }
    fn sea_level(&self) -> i32 {
        self.base.sea_level
    }
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.base.columns.contains_key(&(chunk_x, chunk_z))
    }
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        <Self as PatchWorld>::get_block(self, x, y, z)
    }
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        <Self as PatchWorld>::get_fluid(self, x, y, z)
    }
    fn set_solid_air(&mut self, x: i32, y: i32, z: i32) {
        self.write_solid_raw(x, y, z, 0);
    }
    fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.write_solid_raw(x, y, z, id);
    }
    fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.write_fluid_raw(x, y, z, id);
    }
    fn rain_height(&self, x: i32, z: i32) -> i32 {
        <Self as PatchWorld>::rain_height(self, x, z)
    }
    fn set_rain_height(&mut self, x: i32, z: i32, y: i32) {
        self.rain_heights.insert((x, z), y);
    }
    fn worldgen_terrain_height(&self, x: i32, z: i32) -> i32 {
        self.base.terrain_height(x, z)
    }
    fn top_rock_id(&self, x: i32, z: i32) -> i32 {
        self.base.top_rock_id(x, z)
    }
    fn climate_corners(&self, chunk_x: i32, chunk_z: i32) -> [i32; 4] {
        self.base.climate_corners(chunk_x, chunk_z)
    }
    fn water_block_id(&self) -> i32 {
        self.base.water_block_id
    }
    fn lake_ice_block_id(&self) -> i32 {
        self.base.lake_ice_block_id
    }
    fn block_material(&self, id: i32) -> i32 {
        self.base.registry.material(id)
    }
    fn block_is_liquid(&self, id: i32) -> bool {
        self.base.registry.is_liquid(id)
    }
    fn liquid_barrier(&self, id: i32, face: usize, _x: i32, _y: i32, _z: i32) -> f32 {
        if self.base.registry.side_solid(id, face) {
            1.0
        } else {
            0.0
        }
    }
}

impl RivuletWorld for ChunkOverlay<'_, '_> {
    fn map_size_y(&self) -> i32 {
        self.base.map_size_y
    }
    fn sea_level(&self) -> i32 {
        self.base.sea_level
    }
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.base.columns.contains_key(&(chunk_x, chunk_z))
    }
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        <Self as PatchWorld>::get_block(self, x, y, z)
    }
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        <Self as PatchWorld>::get_fluid(self, x, y, z)
    }
    fn set_solid_air(&mut self, x: i32, y: i32, z: i32) {
        self.write_solid_raw(x, y, z, 0);
    }
    fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.write_fluid_raw(x, y, z, id);
    }
    fn terrain_height(&self, x: i32, z: i32) -> i32 {
        self.base.terrain_height(x, z)
    }
    fn climate_corners(&self, chunk_x: i32, chunk_z: i32) -> [i32; 4] {
        self.base.climate_corners(chunk_x, chunk_z)
    }
    fn block_material(&self, id: i32) -> i32 {
        self.base.registry.material(id)
    }
    fn side_solid_all(&self, id: i32) -> bool {
        self.base.registry.side_solid_all(id)
    }
    fn rivulet_structure_at(&self, x: i32, z: i32) -> bool {
        <ColumnWorld<'_> as RivuletWorld>::rivulet_structure_at(self.base, x, z)
    }
    fn water_block_id(&self) -> i32 {
        self.base.water_block_id
    }
    fn rapid_water_block_id(&self) -> i32 {
        self.base.rapid_water_block_id
    }
    fn lava_block_id(&self) -> i32 {
        self.base.lava_block_id
    }
}

impl VegetationWorld for ChunkOverlay<'_, '_> {
    fn vegetation_region_maps(&self, x: i32, z: i32) -> Option<&RegionMaps> {
        self.base.region_maps(x, z)
    }
    fn vegetation_column(&self, chunk_x: i32, chunk_z: i32) -> Option<&ChunkColumn> {
        self.base.column(chunk_x, chunk_z)
    }
}
