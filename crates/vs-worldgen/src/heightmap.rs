//! Port of the vanilla post-generation heightmap update.
//!
//! The server calls this after all terrain/feature passes; it records the
//! highest non-rain-permeable block and the highest block with a solid top
//! face for every column.

pub struct Heightmaps {
    pub rain: Vec<u16>,
    pub terrain: Vec<u16>,
}

/// `blocks` is indexed as `(y * 32 + z) * 32 + x`, matching `ChunkData`.
pub fn update_heightmap<F, R>(
    blocks: &[i32],
    map_size_y: i32,
    is_solid_up: F,
    is_rain_permeable: R,
) -> Heightmaps
where
    F: Fn(i32) -> bool,
    R: Fn(i32) -> bool,
{
    let mut rain = vec![0u16; 1024];
    let mut terrain = vec![0u16; 1024];
    for x in 0..32 {
        for z in 0..32 {
            let map_index = (z * 32 + x) as usize;
            let mut rain_set = false;
            let mut height_set = false;
            for pos_y in (0..map_size_y).rev() {
                let index = ((pos_y as usize) * 1024 + (z * 32 + x) as usize) as usize;
                let Some(&block_id) = blocks.get(index) else {
                    continue;
                };
                if block_id == 0 {
                    continue;
                }
                if !rain_set && !is_rain_permeable(block_id) {
                    rain[map_index] = pos_y as u16;
                    rain_set = true;
                }
                if !height_set && is_solid_up(block_id) {
                    terrain[map_index] = pos_y as u16;
                    height_set = true;
                }
                if rain_set && height_set {
                    break;
                }
            }
        }
    }
    Heightmaps { rain, terrain }
}
