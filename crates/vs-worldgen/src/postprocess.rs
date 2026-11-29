//! Port of vanilla `GenTerraPostProcess`.
//!
//! This runs at the start of the `TerrainFeatures` pass, before hot springs,
//! ponds and deposits. It walks every chunk column bottom-up and, whenever it
//! finds a solid block with air below, flood-fills the connected occupied
//! cluster (solid or fluid). Clusters of at most 40 blocks are considered
//! floating and their solid blocks are removed. Clusters larger than that are
//! grounded enough; the scanned part of them is remembered so the column scan
//! does not start another fill from inside the same cluster.

use std::collections::{HashSet, VecDeque};

/// The subset of the block world used by `GenTerraPostProcess`.
///
/// Vanilla's worldgen block accessor mixes three block views:
/// - `GetBlockIdUnsafe` (solid layer only) for the column scan,
/// - `GetBlockId(pos)` (solid, falling back to fluid) for the flood fill,
/// - `GetBlockId(pos, 3)` (fluid first, then solid) for the rain-height
///   descend loop.
///
/// The accessor used here also updates rain and worldgen terrain heights on
/// every write.
pub trait PostProcessWorld {
    fn map_size_y(&self) -> i32;
    /// `TerraGenConfig.seaLevel` (110 by default).
    fn sea_level(&self) -> i32 {
        110
    }
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32;
    fn get_occupied(&self, x: i32, y: i32, z: i32) -> i32;
    fn get_fluid_or_solid(&self, x: i32, y: i32, z: i32) -> i32;
    /// Sets the solid layer only (`SetBlock` with an air block).
    fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32);
    fn rain_permeable(&self, id: i32) -> bool;
    fn side_solid_up(&self, id: i32) -> bool;
    fn rain_height(&self, x: i32, z: i32) -> i32;
    fn set_rain_height(&mut self, x: i32, z: i32, y: i32);
    fn worldgen_terrain_height(&self, x: i32, z: i32) -> i32;
    fn set_worldgen_terrain_height(&mut self, x: i32, z: i32, y: i32);
    /// `MapChunk.CurrentIncompletePass < EnumWorldGenPass.Vegetation`.
    fn heightmap_updates_enabled(&self) -> bool {
        true
    }
    /// `MapChunk.YMax` as written by `GenTerra`, i.e. the highest rain-height
    /// entry in the column.
    fn chunk_y_max(&self, chunk_x: i32, chunk_z: i32) -> i32 {
        let _ = (chunk_x, chunk_z);
        self.map_size_y() - 1
    }
}

const ARRAY_SIZE: i32 = 41;
const HALF_SIZE: i32 = 20;
const MAX_CLUSTER_NODES: i32 = 40;
/// `(dx << 12) | (dy << 6) | dz`, all components in `0..41`.
const START_COMPRESSED: i32 = (HALF_SIZE << 12) | (HALF_SIZE << 6) | HALF_SIZE;
const START_VISITED: usize =
    (HALF_SIZE * ARRAY_SIZE + HALF_SIZE) as usize * ARRAY_SIZE as usize + HALF_SIZE as usize;

#[derive(Default)]
pub struct FloatingBlockCleaner {
    chunk_visited_nodes: HashSet<u32>,
    solid_nodes: Vec<i32>,
    queue: VecDeque<i32>,
    current_visited: Vec<i32>,
    iteration: i32,
}

impl FloatingBlockCleaner {
    pub fn new() -> Self {
        Self {
            current_visited: vec![0; (ARRAY_SIZE * ARRAY_SIZE * ARRAY_SIZE) as usize],
            ..Default::default()
        }
    }

    /// `GenTerraPostProcess.OnChunkColumnGen` for one chunk column.
    pub fn process_chunk_column<W: PostProcessWorld>(
        &mut self,
        world: &mut W,
        chunk_x: i32,
        chunk_z: i32,
    ) {
        // GenTerraPostProcess subtracts one from TerraGenConfig.seaLevel.
        let sea_level = world.sea_level() - 1;
        let chunk_y = sea_level / 32;
        let y_max = world.chunk_y_max(chunk_x, chunk_z);
        let cy_max = (y_max / 32 + 1).min(world.map_size_y() / 32);
        self.chunk_visited_nodes.clear();
        let base_world_x = chunk_x * 32;
        let base_world_z = chunk_z * 32;
        for cy in chunk_y..cy_max {
            let base_y = cy * 32;
            // `int yStart = ((cy == 0) ? 1 : 0);`
            let mut y_start = if cy == 0 { 1 } else { 0 };
            if base_y < sea_level {
                y_start = sea_level - base_y;
            }
            let mut y_end = 31;
            if base_y + y_end > y_max {
                y_end = y_max - base_y;
            }
            for base_index in 0..1024 {
                let x = base_index % 32;
                let z = base_index / 32;
                let world_x = base_world_x + x;
                let world_z = base_world_z + z;
                // `blockIdBelow` uses the solid-layer `GetBlockIdUnsafe`.
                let mut block_below = if y_start != 0 {
                    world.get_solid(world_x, base_y + y_start - 1, world_z)
                } else {
                    world.get_solid(world_x, base_y - 1, world_z)
                };
                for y in y_start..=y_end {
                    let block = world.get_solid(world_x, base_y + y, world_z);
                    if block != 0 && block_below == 0 {
                        let index3d = y * 1024 + z * 32 + x;
                        if !self.chunk_visited_nodes.contains(&(index3d as u32)) {
                            self.delete_potential_floating_blocks(
                                world,
                                world_x,
                                base_y + y,
                                world_z,
                            );
                        }
                    }
                    block_below = block;
                }
            }
        }
    }

    fn delete_potential_floating_blocks<W: PostProcessWorld>(
        &mut self,
        world: &mut W,
        x: i32,
        y: i32,
        z: i32,
    ) {
        self.solid_nodes.clear();
        self.queue.clear();
        self.queue.push_back(START_COMPRESSED);
        self.solid_nodes.push(START_COMPRESSED);
        // Vanilla uses an int that wraps if it overflows.
        self.iteration = self.iteration.wrapping_add(1);
        let iteration = self.iteration;
        self.current_visited[START_VISITED] = iteration;
        let base_x = x - HALF_SIZE;
        let base_y = y - HALF_SIZE;
        let base_z = z - HALF_SIZE;
        let world_height = world.map_size_y();
        let mut cur_visited_nodes = 1;
        // BlockFacing.ALLFACES = NORTH, EAST, SOUTH, WEST, UP, DOWN.
        const DIRS: [(i32, i32, i32); 6] = [
            (0, 0, -1),
            (1, 0, 0),
            (0, 0, 1),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
        ];
        while let Some(compressed) = self.queue.pop_front() {
            let dx = compressed >> 12;
            let dy = (compressed >> 6) & 0x3F;
            let dz = compressed & 0x3F;
            let px = base_x + dx;
            let py = base_y + dy;
            let pz = base_z + dz;
            for (ox, oy, oz) in DIRS {
                let nx = px + ox;
                let ny = py + oy;
                let nz = pz + oz;
                if ny >= world_height {
                    continue;
                }
                let ndx = nx - base_x;
                let ndy = ny - base_y;
                let ndz = nz - base_z;
                // Vanilla indexes `currentVisited` without a bounds check and
                // would throw for a cluster reaching the edge of the 41^3
                // box. Such a cluster is far larger than 40 nodes; skip it.
                if !(0..ARRAY_SIZE).contains(&ndx)
                    || !(0..ARRAY_SIZE).contains(&ndy)
                    || !(0..ARRAY_SIZE).contains(&ndz)
                {
                    continue;
                }
                let visited_index = ((ndx * ARRAY_SIZE + ndy) * ARRAY_SIZE + ndz) as usize;
                if self.current_visited[visited_index] == iteration {
                    continue;
                }
                self.current_visited[visited_index] = iteration;
                if world.get_occupied(nx, ny, nz) == 0 {
                    continue;
                }
                let new_compressed = (ndx << 12) | (ndy << 6) | ndz;
                cur_visited_nodes += 1;
                if cur_visited_nodes > MAX_CLUSTER_NODES {
                    if !self.solid_nodes.contains(&new_compressed.wrapping_sub(64)) {
                        self.add_to_chunk_visited_nodes_if_same_chunk(nx, ny, nz, x, y, z);
                    }
                    // The branch returns below, so a snapshot is equivalent to
                    // vanilla iterating the list while only mutating
                    // `chunkVisitedNodes`.
                    let nodes = self.solid_nodes.clone();
                    for comp in nodes {
                        if !self.solid_nodes.contains(&comp.wrapping_sub(64)) {
                            let cdx = comp >> 12;
                            let cdy = (comp >> 6) & 0x3F;
                            let cdz = comp & 0x3F;
                            self.add_to_chunk_visited_nodes_if_same_chunk(
                                base_x + cdx,
                                base_y + cdy,
                                base_z + cdz,
                                x,
                                y,
                                z,
                            );
                        }
                    }
                    return;
                }
                self.solid_nodes.push(new_compressed);
                self.queue.push_back(new_compressed);
            }
        }
        for comp in &self.solid_nodes {
            let dx = comp >> 12;
            let dy = (comp >> 6) & 0x3F;
            let dz = comp & 0x3F;
            remove_solid_block(world, base_x + dx, base_y + dy, base_z + dz);
        }
    }

    fn add_to_chunk_visited_nodes_if_same_chunk(
        &mut self,
        npos_x: i32,
        npos_y: i32,
        npos_z: i32,
        orig_x: i32,
        orig_y: i32,
        orig_z: i32,
    ) {
        if npos_y >= orig_y
            && (npos_y != orig_y || (npos_z >= orig_z && (npos_z != orig_z || npos_x >= orig_x)))
            && ((npos_x ^ orig_x) & -32) == 0
            && ((npos_z ^ orig_z) & -32) == 0
            && ((npos_y ^ orig_y) & -32) == 0
        {
            let index3d = ((npos_y & 0x1F) * 32 + (npos_z & 0x1F)) * 32 + (npos_x & 0x1F);
            self.chunk_visited_nodes.insert(index3d as u32);
        }
    }
}

/// `BlockAccessorWorldGenUpdateHeightmap.SetBlock(0, pos)`.
fn remove_solid_block<W: PostProcessWorld>(world: &mut W, x: i32, y: i32, z: i32) {
    let old_id = world.get_solid(x, y, z);
    world.set_solid(x, y, z, 0);

    let old_rain_permeable = world.rain_permeable(old_id);
    let new_rain_permeable = world.rain_permeable(0);
    // Rain height.
    if !new_rain_permeable {
        let prev = world.rain_height(x, z);
        if y > prev {
            world.set_rain_height(x, z, y);
        }
    }
    if !old_rain_permeable && new_rain_permeable && world.rain_height(x, z) == y && y > 0 {
        let mut horizon = y - 1;
        while world.rain_permeable(world.get_fluid_or_solid(x, horizon, z)) && horizon > 0 {
            horizon -= 1;
        }
        world.set_rain_height(x, z, horizon);
    }

    // Worldgen terrain height (only updated before the Vegetation pass).
    if world.heightmap_updates_enabled() {
        let old_side_solid = world.side_solid_up(old_id);
        let new_side_solid = world.side_solid_up(0);
        if !old_side_solid && new_side_solid {
            let prev = world.worldgen_terrain_height(x, z);
            if y > prev {
                world.set_worldgen_terrain_height(x, z, y);
            }
        }
        if old_side_solid && !new_side_solid && world.worldgen_terrain_height(x, z) == y {
            let mut horizon = y - 1;
            while world.rain_permeable(world.get_fluid_or_solid(x, horizon, z)) && horizon > 0 {
                horizon -= 1;
            }
            world.set_worldgen_terrain_height(x, z, horizon);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct TestWorld {
        blocks: HashMap<(i32, i32, i32), i32>,
        fluids: HashMap<(i32, i32, i32), i32>,
        rain: HashMap<(i32, i32), i32>,
        terrain: HashMap<(i32, i32), i32>,
        y_max: i32,
    }

    impl TestWorld {
        fn new() -> Self {
            Self {
                blocks: HashMap::new(),
                fluids: HashMap::new(),
                rain: HashMap::new(),
                terrain: HashMap::new(),
                y_max: 255,
            }
        }
    }

    impl PostProcessWorld for TestWorld {
        fn map_size_y(&self) -> i32 {
            256
        }
        fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
            self.blocks.get(&(x, y, z)).copied().unwrap_or(0)
        }
        fn get_occupied(&self, x: i32, y: i32, z: i32) -> i32 {
            let solid = self.get_solid(x, y, z);
            if solid != 0 {
                solid
            } else {
                self.get_fluid_or_solid(x, y, z)
            }
        }
        fn get_fluid_or_solid(&self, x: i32, y: i32, z: i32) -> i32 {
            self.fluids
                .get(&(x, y, z))
                .copied()
                .filter(|id| *id != 0)
                .unwrap_or_else(|| self.get_solid(x, y, z))
        }
        fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32) {
            if id == 0 {
                self.blocks.remove(&(x, y, z));
            } else {
                self.blocks.insert((x, y, z), id);
            }
        }
        fn rain_permeable(&self, id: i32) -> bool {
            id == 0
        }
        fn side_solid_up(&self, id: i32) -> bool {
            id != 0
        }
        fn rain_height(&self, x: i32, z: i32) -> i32 {
            self.rain
                .get(&(x.rem_euclid(32), z.rem_euclid(32)))
                .copied()
                .unwrap_or(0)
        }
        fn set_rain_height(&mut self, x: i32, z: i32, y: i32) {
            self.rain.insert((x.rem_euclid(32), z.rem_euclid(32)), y);
        }
        fn worldgen_terrain_height(&self, x: i32, z: i32) -> i32 {
            self.terrain
                .get(&(x.rem_euclid(32), z.rem_euclid(32)))
                .copied()
                .unwrap_or(0)
        }
        fn set_worldgen_terrain_height(&mut self, x: i32, z: i32, y: i32) {
            self.terrain.insert((x.rem_euclid(32), z.rem_euclid(32)), y);
        }
        fn chunk_y_max(&self, _cx: i32, _cz: i32) -> i32 {
            self.y_max
        }
    }

    #[test]
    fn removes_small_floating_cluster() {
        let mut w = TestWorld::new();
        for z in 0..32 {
            for x in 0..32 {
                w.blocks.insert((x, 120, z), 1);
                w.rain.insert((x, z), 120);
                w.terrain.insert((x, z), 120);
            }
        }
        // A 2x2x1 floating slab at y=124 above it.
        for z in 10..12 {
            for x in 10..12 {
                w.blocks.insert((x, 124, z), 1);
            }
        }
        let mut cleaner = FloatingBlockCleaner::new();
        cleaner.process_chunk_column(&mut w, 0, 0);
        assert_eq!(w.get_solid(0, 120, 0), 1);
        assert_eq!(w.get_solid(10, 124, 10), 0);
        assert_eq!(w.rain_height(10, 10), 120);
    }

    #[test]
    fn keeps_large_floating_cluster() {
        let mut w = TestWorld::new();
        for z in 0..32 {
            for x in 0..32 {
                w.blocks.insert((x, 120, z), 1);
            }
        }
        // A 5x5x2 floating slab above it (50 blocks).
        for z in 5..10 {
            for x in 5..10 {
                for y in 124..126 {
                    w.blocks.insert((x, y, z), 1);
                }
            }
        }
        let mut cleaner = FloatingBlockCleaner::new();
        cleaner.process_chunk_column(&mut w, 0, 0);
        assert_eq!(w.get_solid(5, 124, 5), 1);
    }

    #[test]
    fn fluid_counts_as_occupied_for_flood_fill() {
        let mut w = TestWorld::new();
        for z in 0..32 {
            for x in 0..32 {
                w.blocks.insert((x, 120, z), 1);
            }
        }
        // A water column that does not touch the ground, with a solid block
        // on top. Vanilla's flood fill counts fluid cells as occupied, so the
        // cluster is 5 nodes and the solid block is removed while the water
        // stays in place.
        w.blocks.remove(&(10, 120, 10));
        for y in 121..125 {
            w.fluids.insert((10, y, 10), 2);
        }
        w.blocks.insert((10, 125, 10), 1);
        let mut cleaner = FloatingBlockCleaner::new();
        cleaner.process_chunk_column(&mut w, 0, 0);
        assert_eq!(w.get_solid(10, 125, 10), 0);
        assert_eq!(w.fluids.get(&(10, 124, 10)), Some(&2));
    }
}
