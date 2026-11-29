//! Port of `GenSnowLayer`.

use crate::blocklayers::{BlockRegistry, ChunkColumn, Map2D};
use crate::climate::{bi_lerp_rgb_color, get_scaled_adjusted_temperature_float};
use crate::noise::DotNetRandom;

/// Applies the vanilla snow layer pass to one generated chunk column.
///
/// The caller owns the `System.Random(seed)`-compatible RNG because vanilla
/// consumes it across chunk columns in generation order.
#[allow(clippy::too_many_arguments)]
pub fn apply_snow_layer(
    column: &mut ChunkColumn,
    climate_map: Map2D<'_>,
    chunk_x: i32,
    chunk_z: i32,
    rnd: &mut DotNetRandom,
    registry: &dyn BlockRegistry,
    snow_block_id: i32,
    max_temp: i32,
    transition_size: i32,
) {
    let region_chunk_size = 16;
    let rl_x = chunk_x.rem_euclid(region_chunk_size);
    let rl_z = chunk_z.rem_euclid(region_chunk_size);
    let fac = climate_map.inner_size as f32 / region_chunk_size as f32;
    let climate_ul =
        climate_map.get_unpadded_int((rl_x as f32 * fac) as i32, (rl_z as f32 * fac) as i32);
    let climate_ur =
        climate_map.get_unpadded_int((rl_x as f32 * fac + fac) as i32, (rl_z as f32 * fac) as i32);
    let climate_bl =
        climate_map.get_unpadded_int((rl_x as f32 * fac) as i32, (rl_z as f32 * fac + fac) as i32);
    let climate_br = climate_map.get_unpadded_int(
        (rl_x as f32 * fac + fac) as i32,
        (rl_z as f32 * fac + fac) as i32,
    );
    let min_temp = (max_temp - transition_size) as f32;
    for x in 0..32 {
        for z in 0..32 {
            let idx = (z * 32 + x) as usize;
            let mut pos_y = column.rain_height[idx] as i32;
            let climate = bi_lerp_rgb_color(
                x as f32 / 32.0,
                z as f32 / 32.0,
                climate_ul,
                climate_ur,
                climate_bl,
                climate_br,
            );
            let temp = get_scaled_adjusted_temperature_float((climate >> 16) & 0xFF, pos_y - 110);
            if temp > max_temp as f32 {
                continue;
            }
            let trans_distance = temp - min_temp;
            if trans_distance as f64 > rnd.next_double() * transition_size as f64 {
                continue;
            }
            while pos_y < column.map_size_y - 1 && column.get_block(x, pos_y + 1, z) != 0 {
                pos_y += 1;
            }
            if pos_y >= column.map_size_y - 1 {
                continue;
            }
            let mut block_id = column.get_fluid(x, pos_y, z);
            if block_id == 0 {
                block_id = column.get_block(x, pos_y, z);
            }
            if registry.side_solid_up(block_id) {
                column.set_block(x, pos_y + 1, z, snow_block_id);
                column.rain_height[idx] += 1;
            }
        }
    }
}
