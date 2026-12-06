//! Vanilla `Dimensions` constants and `EntityPos` internal-Y helpers.
//!
//! Every dimension shares the X/Z plane and is stacked on Y:
//! `InternalY = Y + Dimension * 32768`, internal chunk Y is
//! `cy + Dimension * 1024`. The server keeps blocks, chunk keys and entity
//! positions in these internal coordinates and strips the dimension only
//! where vanilla writes `EntityPos.Y` (entity position packets).

/// `Dimensions.NormalWorld`.
pub const NORMAL_WORLD: i32 = 0;
/// `Dimensions.MiniDimensions` (WorldEdit previews, vehicles).
pub const MINI_DIMENSIONS: i32 = 1;
/// `Dimensions.AltWorld`: the timeswitch past.
pub const ALT_WORLD: i32 = 2;
/// `BlockPos.DimensionBoundary` (`32768`).
pub const DIMENSION_HEIGHT: f64 = 32_768.0;
/// Block Y offset of one dimension.
pub const DIMENSION_BLOCKS: i32 = 32_768;
/// Chunk Y offset of one dimension (`32768 / 32`).
pub const DIMENSION_CHUNKS: i32 = 1_024;

/// `EntityPos.Dimension` derived from an internal Y.
pub fn dimension_of_y(internal_y: f64) -> i32 {
    if internal_y >= DIMENSION_HEIGHT {
        (internal_y / DIMENSION_HEIGHT).floor() as i32
    } else {
        0
    }
}

/// `EntityPos.Y` (dimension-less) for an internal Y.
pub fn local_y(internal_y: f64) -> f64 {
    internal_y - dimension_of_y(internal_y) as f64 * DIMENSION_HEIGHT
}

/// Dimension of an internal block Y (`BlockPos.InternalY / 32768`).
pub fn dimension_of_block_y(internal_y: i32) -> i32 {
    internal_y.div_euclid(DIMENSION_BLOCKS).max(0)
}

/// Dimension of an internal chunk Y.
pub fn dimension_of_chunk_y(internal_cy: i32) -> i32 {
    internal_cy.div_euclid(DIMENSION_CHUNKS).max(0)
}

/// `GameMath.oaatHashMany(int x)`: three rounds of Jenkins one-at-a-time
/// mixing on a signed 32-bit integer (arithmetic shifts, wrapping adds).
pub fn oaat_hash_many(mut x: i32) -> i32 {
    for _ in 0..3 {
        x = x.wrapping_add(x.wrapping_shl(10));
        x ^= x >> 6;
        x = x.wrapping_add(x.wrapping_shl(3));
        x ^= x >> 11;
        x = x.wrapping_add(x.wrapping_shl(15));
    }
    x
}

/// `GameMath.oaatHash(int x, int y)`.
pub fn oaat_hash(x: i32, y: i32) -> i32 {
    oaat_hash_many(x ^ oaat_hash_many(y))
}

/// Block ids used by `GenDevastationLayer.GenerateDim2ChunkColumn`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Dim2TerrainIds {
    /// `GlobalConfig.mantleBlockId`.
    pub mantle: i32,
    /// `GlobalConfig.defaultRockId` (`rock-granite`).
    pub rock: i32,
    /// `soil-medium-none`.
    pub soil: i32,
    /// `soil-medium-normal`.
    pub topsoil: i32,
    /// `tallgrass-medium-free`.
    pub grass_medium: i32,
    /// `tallgrass-tall-free`.
    pub grass_tall: i32,
}

/// `GenDevastationLayer.GenerateDim2ChunkColumn`: the flat past terrain of
/// one timeswitch chunk column, built from the dimension-0
/// `WorldGenTerrainHeightMap` raised by nine blocks. Writes local Y; the
/// caller stores the result at chunk Y `2048 + cy`.
pub fn generate_dim2_column(
    column: &mut vs_worldgen::blocklayers::ChunkColumn,
    chunk_x: i32,
    chunk_z: i32,
    heightmap: &[u16],
    ids: Dim2TerrainIds,
) {
    let map_size_y = column.map_size_y;
    let mut miny = map_size_y - 1;
    let mut y_top = 0;
    for &height in heightmap.iter().take(1024) {
        let height = height as i32 + 9;
        miny = miny.min(height);
        y_top = y_top.max(height);
    }
    let set = |column: &mut vs_worldgen::blocklayers::ChunkColumn, x: i32, y: i32, z: i32, id: i32| {
        let index = vs_worldgen::blocklayers::ChunkColumn::index(y, x, z);
        column.solid[index] = id;
    };
    // `SetBlockBulk(0, 32, 32, mantleBlockId)`.
    for z in 0..32 {
        for x in 0..32 {
            set(column, x, 0, z, ids.mantle);
        }
    }
    let mut y_base = 1;
    while y_base < miny - 3 {
        if y_base >= map_size_y {
            return;
        }
        for z in 0..32 {
            for x in 0..32 {
                set(column, x, y_base, z, ids.rock);
            }
        }
        y_base += 1;
    }
    y_top += 1;
    for pos_y in y_base..=y_top {
        if pos_y >= map_size_y {
            break;
        }
        for lz in 0..32 {
            for lx in 0..32 {
                let terrain_y = heightmap
                    .get((lz * 32 + lx) as usize)
                    .copied()
                    .unwrap_or(0) as i32
                    + 9;
                if pos_y < terrain_y - 2 {
                    set(column, lx, pos_y, lz, ids.rock);
                } else if pos_y < terrain_y {
                    set(column, lx, pos_y, lz, ids.soil);
                } else if pos_y == terrain_y {
                    set(column, lx, pos_y, lz, ids.topsoil);
                } else if pos_y == terrain_y + 1 {
                    // C# `%` truncates, so negative hashes also pass `< 3`.
                    let rand = oaat_hash(lx + chunk_x * 32, lz + chunk_z * 32);
                    if rand % 21 < 3 {
                        let id = if rand % 21 == 0 {
                            ids.grass_tall
                        } else {
                            ids.grass_medium
                        };
                        set(column, lx, pos_y, lz, id);
                    }
                }
            }
        }
    }
    // Keep the column's height maps consistent for lighting.
    for lz in 0..32 {
        for lx in 0..32 {
            let mut top = 0;
            for y in (0..map_size_y).rev() {
                if column.solid[vs_worldgen::blocklayers::ChunkColumn::index(y, lx, lz)] != 0 {
                    top = y;
                    break;
                }
            }
            let index = (lz * 32 + lx) as usize;
            column.rain_height[index] = top as u16;
            column.terrain_height[index] = top as u16;
        }
    }
}

/// Encode `int[]` the way vanilla `SerializerUtil.Serialize<int[]>` does:
/// protobuf-net writes each element as a non-packed field 1 varint.
pub fn encode_int_array(values: &[i32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 3);
    for &value in values {
        out.push(0x08);
        let mut raw = value as i64 as u64;
        loop {
            let byte = (raw & 0x7f) as u8;
            raw >>= 7;
            if raw == 0 {
                out.push(byte);
                break;
            }
            out.push(byte | 0x80);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oaat_hash_matches_vanilla_mixing() {
        // Hand-evaluated C# reference: unchecked int arithmetic.
        fn reference(mut x: i64) -> i32 {
            for _ in 0..3 {
                let v = x as i32;
                let v = v.wrapping_add(v.wrapping_shl(10));
                let v = v ^ (v >> 6);
                let v = v.wrapping_add(v.wrapping_shl(3));
                let v = v ^ (v >> 11);
                let v = v.wrapping_add(v.wrapping_shl(15));
                x = v as i64;
            }
            x as i32
        }
        assert_eq!(oaat_hash_many(0), 0);
        assert_eq!(oaat_hash_many(1), reference(1));
        assert_eq!(oaat_hash(5, -7), reference(5 ^ reference(-7) as i64));
        // The first round of x = 1: 1 + 1024 = 1025; 1025 ^ 16 = 1041;
        // 1041 + 8328 = 9369; 9369 ^ 4 = 9373; 9373 + 9373 * 32768.
        let first = 9373i32.wrapping_add(9373i32.wrapping_shl(15));
        assert_eq!(first, 307_143_837);
    }

    #[test]
    fn dim2_column_follows_heightmap() {
        let ids = Dim2TerrainIds {
            mantle: 1,
            rock: 2,
            soil: 3,
            topsoil: 4,
            grass_medium: 5,
            grass_tall: 6,
        };
        let mut column = vs_worldgen::blocklayers::ChunkColumn::new(256);
        let heightmap = vec![100u16; 1024];
        generate_dim2_column(&mut column, 3, -4, &heightmap, ids);
        let at = |y: i32| column.solid[vs_worldgen::blocklayers::ChunkColumn::index(y, 5, 6)];
        assert_eq!(at(0), 1);
        assert_eq!(at(1), 2);
        assert_eq!(at(106), 2);
        assert_eq!(at(107), 3);
        assert_eq!(at(108), 3);
        assert_eq!(at(109), 4);
        let rand = oaat_hash(5 + 3 * 32, 6 + -4 * 32);
        let expected = if rand % 21 < 3 {
            if rand % 21 == 0 { 6 } else { 5 }
        } else {
            0
        };
        assert_eq!(at(110), expected);
        assert_eq!(at(111), 0);
    }

    #[test]
    fn int_array_matches_protobuf_net() {
        assert_eq!(encode_int_array(&[2, 5]), [0x08, 0x02, 0x08, 0x05]);
        assert_eq!(
            crate::official::decode_int_array(&encode_int_array(&[-3, 400, 3])),
            [-3, 400, 3]
        );
    }

    #[test]
    fn internal_y_splits_into_dimension_and_local_y() {
        assert_eq!(dimension_of_y(110.5), 0);
        assert_eq!(dimension_of_y(65_536.0 + 110.5), 2);
        assert_eq!(local_y(65_536.0 + 110.5), 110.5);
        assert_eq!(local_y(-3.0), -3.0);
        assert_eq!(dimension_of_block_y(65_536 + 4), ALT_WORLD);
        assert_eq!(dimension_of_chunk_y(2_048 + 3), ALT_WORLD);
        assert_eq!(dimension_of_chunk_y(7), NORMAL_WORLD);
    }
}
