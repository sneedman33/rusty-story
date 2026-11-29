//! Experimental flat-world chunk generation.
//!
//! The block layer format is the game's `ChunkDataLayer.Compress` format:
//! a little-endian `-paletteBytes` header, the raw palette, and zstd-compressed
//! bit-packed block indices. Each chunk is 32x32x32 blocks.

use vs_proto as proto;

pub const CHUNK_SIZE: i32 = 32;
pub const CHUNK_HEIGHT: i32 = 32;
pub const BLOCKS_PER_CHUNK: usize = 32 * 32 * 32;

/// Build a single flat chunk.
///
/// `ground_y` is global; the chunk covers block Y `chunk_y * 32 ..= +31`.
pub fn build_flat_chunk(
    chunk_x: i32,
    chunk_y: i32,
    chunk_z: i32,
    ground_y: i32,
    block_id: i32,
) -> proto::ServerChunk {
    let local_ground = (ground_y - chunk_y * CHUNK_HEIGHT).clamp(0, CHUNK_HEIGHT);
    if local_ground == 0 {
        return empty_chunk(chunk_x, chunk_y, chunk_z);
    }

    // Index order used by ChunkDataLayer: x + z*32 + y*1024.
    let mut words = vec![0u32; BLOCKS_PER_CHUNK / 32];
    let mut air_words = vec![0u32; BLOCKS_PER_CHUNK / 32];
    for y in 0..CHUNK_HEIGHT {
        for z in 0..CHUNK_SIZE {
            for x in 0..CHUNK_SIZE {
                let index = (x + z * CHUNK_SIZE + y * CHUNK_SIZE * CHUNK_SIZE) as usize;
                if y < local_ground {
                    words[index / 32] |= 1 << (index % 32);
                } else {
                    air_words[index / 32] |= 1 << (index % 32);
                }
            }
        }
    }

    let mut data_bits = Vec::with_capacity(BLOCKS_PER_CHUNK / 8);
    for word in words {
        data_bits.extend_from_slice(&word.to_le_bytes());
    }
    let compressed =
        zstd::bulk::compress(&data_bits, -3).expect("in-memory zstd compression cannot fail");

    // ArrayConvert.Build(2, [0, block_id], compressed_data, len):
    //   int32 -8, palette[0], palette[1], compressed data.
    let mut blocks = Vec::with_capacity(4 + 8 + compressed.len());
    blocks.extend_from_slice(&(-8i32).to_le_bytes());
    blocks.extend_from_slice(&0i32.to_le_bytes());
    blocks.extend_from_slice(&block_id.to_le_bytes());
    blocks.extend_from_slice(&compressed);

    let (light, light_sat) = if local_ground < CHUNK_HEIGHT {
        let mut air_bits = Vec::with_capacity(BLOCKS_PER_CHUNK / 8);
        for word in air_words {
            air_bits.extend_from_slice(&word.to_le_bytes());
        }
        let light_data =
            zstd::bulk::compress(&air_bits, -3).expect("in-memory zstd compression cannot fail");
        let mut palette = Vec::with_capacity(8);
        palette.extend_from_slice(&0i32.to_le_bytes());
        palette.extend_from_slice(&22i32.to_le_bytes());
        let light_palette =
            zstd::bulk::compress(&palette, -3).expect("in-memory zstd compression cannot fail");
        (Some(light_data), Some(light_palette))
    } else {
        (Some(Vec::new()), Some(Vec::new()))
    };

    proto::ServerChunk {
        blocks: Some(blocks),
        light,
        light_sat,
        liquids: Some(vec![0, 0, 0, 0]),
        light_positions: Vec::new(),
        x: Some(chunk_x),
        y: Some(chunk_y),
        z: Some(chunk_z),
        entities: Vec::new(),
        block_entities: Vec::new(),
        moddata: Some(Vec::new()),
        empty: Some(0),
        decors_pos: Vec::new(),
        decors_ids: Vec::new(),
        compver: Some(2),
    }
}

/// Build a flat `MapChunk` heightmap for a chunk column.
pub fn build_flat_map_chunk(chunk_x: i32, chunk_z: i32, ground_y: i32) -> proto::ServerMapChunk {
    let height = (ground_y.clamp(0, u16::MAX as i32) as u16).to_le_bytes();
    let mut map = Vec::with_capacity(CHUNK_SIZE as usize * CHUNK_SIZE as usize * 2);
    for _ in 0..CHUNK_SIZE * CHUNK_SIZE {
        map.extend_from_slice(&height);
    }

    proto::ServerMapChunk {
        chunk_x: Some(chunk_x),
        chunk_z: Some(chunk_z),
        ymax: Some(ground_y),
        rain_height_map: Some(map.clone()),
        terrain_height_map: Some(map),
        structures: None,
        moddata: None,
    }
}

fn empty_int_map(size: i32, padding: i32) -> proto::IntMap {
    proto::IntMap {
        data: vec![0; size as usize * size as usize],
        size: Some(size),
        top_left_padding: Some(padding),
        bottom_right_padding: Some(padding),
    }
}

pub fn build_flat_map_region(region_x: i32, region_z: i32) -> proto::MapRegion {
    proto::MapRegion {
        region_x: Some(region_x),
        region_z: Some(region_z),
        landform_map: Some(empty_int_map(40, 4)),
        forest_map: Some(empty_int_map(17, 0)),
        climate_map: Some(empty_int_map(20, 2)),
        geologic_province_map: Some(empty_int_map(14, 3)),
        generated_structures: Vec::new(),
        // The client always deserializes this dictionary; empty bytes are a
        // valid empty map, null would throw in ClientMapRegion.UpdateFromPacket.
        moddata: Some(Vec::new()),
        ocean_map: Some(empty_int_map(26, 5)),
    }
}

#[allow(dead_code)]
pub fn build_flat_map_regions_around(
    center_chunk_x: i32,
    center_chunk_z: i32,
    radius: i32,
) -> Vec<proto::MapRegion> {
    const CHUNKS_PER_REGION: i32 = 16;
    let min_x = (center_chunk_x - radius).div_euclid(CHUNKS_PER_REGION);
    let max_x = (center_chunk_x + radius).div_euclid(CHUNKS_PER_REGION);
    let min_z = (center_chunk_z - radius).div_euclid(CHUNKS_PER_REGION);
    let max_z = (center_chunk_z + radius).div_euclid(CHUNKS_PER_REGION);
    let mut regions = Vec::new();
    for z in min_z..=max_z {
        for x in min_x..=max_x {
            regions.push(build_flat_map_region(x, z));
        }
    }
    regions
}

#[allow(dead_code)]
pub fn build_flat_map_chunks(
    spawn_x: i32,
    spawn_z: i32,
    ground_y: i32,
    radius: i32,
) -> Vec<proto::ServerMapChunk> {
    build_flat_map_chunks_around(
        spawn_x.div_euclid(CHUNK_SIZE),
        spawn_z.div_euclid(CHUNK_SIZE),
        ground_y,
        radius,
    )
}

pub fn build_flat_map_chunks_around(
    center_x: i32,
    center_z: i32,
    ground_y: i32,
    radius: i32,
) -> Vec<proto::ServerMapChunk> {
    let mut chunks = Vec::new();
    for z in (center_z - radius)..=(center_z + radius) {
        for x in (center_x - radius)..=(center_x + radius) {
            chunks.push(build_flat_map_chunk(x, z, ground_y));
        }
    }
    chunks
}

pub fn empty_chunk(chunk_x: i32, chunk_y: i32, chunk_z: i32) -> proto::ServerChunk {
    // Full-sunlight empty chunk: light data all ones, palette [0, 22].
    let light_bits = vec![0xFFu8; BLOCKS_PER_CHUNK / 8];
    let light =
        zstd::bulk::compress(&light_bits, -3).expect("in-memory zstd compression cannot fail");
    let palette = [0i32, 22i32]
        .into_iter()
        .flat_map(i32::to_le_bytes)
        .collect::<Vec<_>>();
    let light_sat =
        zstd::bulk::compress(&palette, -3).expect("in-memory zstd compression cannot fail");
    proto::ServerChunk {
        blocks: Some(vec![0, 0, 0, 0]),
        light: Some(light),
        light_sat: Some(light_sat),
        liquids: Some(vec![0, 0, 0, 0]),
        light_positions: Vec::new(),
        x: Some(chunk_x),
        y: Some(chunk_y),
        z: Some(chunk_z),
        entities: Vec::new(),
        block_entities: Vec::new(),
        moddata: Some(Vec::new()),
        empty: Some(1),
        decors_pos: Vec::new(),
        decors_ids: Vec::new(),
        compver: Some(2),
    }
}

/// Build a square column of chunks around a spawn chunk.
#[allow(dead_code)]
pub fn build_flat_world(
    spawn_x: i32,
    spawn_z: i32,
    ground_y: i32,
    radius: i32,
    block_id: i32,
) -> Vec<proto::ServerChunk> {
    build_flat_world_around(
        spawn_x.div_euclid(CHUNK_SIZE),
        spawn_z.div_euclid(CHUNK_SIZE),
        ground_y,
        radius,
        block_id,
    )
}

pub fn build_flat_world_around(
    center_x: i32,
    center_z: i32,
    ground_y: i32,
    radius: i32,
    block_id: i32,
) -> Vec<proto::ServerChunk> {
    let mut chunks = Vec::new();
    for z in (center_z - radius)..=(center_z + radius) {
        for x in (center_x - radius)..=(center_x + radius) {
            for y in 0..8 {
                chunks.push(build_flat_chunk(x, y, z, ground_y, block_id));
            }
        }
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_chunk_has_expected_header() {
        let chunk = build_flat_chunk(10, 2, 20, 100, 11045);
        assert_eq!(chunk.x, Some(10));
        assert_eq!(chunk.y, Some(2));
        assert_eq!(chunk.z, Some(20));
        assert_eq!(chunk.empty, Some(0));
        let blocks = chunk.blocks.unwrap();
        assert_eq!(i32::from_le_bytes(blocks[0..4].try_into().unwrap()), -8);
        assert_eq!(i32::from_le_bytes(blocks[4..8].try_into().unwrap()), 0);
        assert_eq!(i32::from_le_bytes(blocks[8..12].try_into().unwrap()), 11045);
    }

    #[test]
    fn empty_chunk_is_marked_empty() {
        let chunk = build_flat_chunk(10, 6, 20, 100, 11045);
        assert_eq!(chunk.empty, Some(1));
        assert_eq!(chunk.blocks.unwrap(), vec![0, 0, 0, 0]);
    }

    #[test]
    fn flat_map_chunk_has_expected_heights() {
        let map = build_flat_map_chunk(16000, 16000, 100);
        assert_eq!(map.chunk_x, Some(16000));
        assert_eq!(map.chunk_z, Some(16000));
        assert_eq!(map.ymax, Some(100));
        assert_eq!(map.terrain_height_map.as_ref().unwrap().len(), 2048);
        assert_eq!(
            u16::from_le_bytes(map.terrain_height_map.unwrap()[0..2].try_into().unwrap()),
            100
        );
    }

    #[test]
    fn world_has_expected_chunk_count() {
        let chunks = build_flat_world(512000, 512000, 100, 1, 11045);
        assert_eq!(chunks.len(), 3 * 3 * 8);
    }
}
