//! `GenDevastationLayer.OnChunkColumnGeneration` (Terrain pass, execute
//! order 0.399): the cracked devastated-soil crater around the
//! `devastationarea` story location in the present world.

use crate::blocklayers::ChunkColumn;
use crate::noise::{DotNetRandom, NormalizedSimplexNoise, SimplexNoise};

/// Decoded `worldgen/devastationcracks.png`: `pixels[i] & 0xFF`, which is the
/// blue channel of the BGRA bitmap.
#[derive(Clone)]
pub struct DevastationCracks {
    pub width: i32,
    pub height: i32,
    pub values: Vec<u8>,
}

/// Block ids resolved by `InitWorldGen` (missing codes fall back to the
/// default rock, as `GetBlockId` does).
#[derive(Clone, Copy)]
pub struct DevastationBlockIds {
    pub soil: [i32; 11],
    pub growth: i32,
}

pub struct DevastationLayer {
    center: (i32, i32, i32),
    radius: i32,
    dist_distort: SimplexNoise,
    density: NormalizedSimplexNoise,
    cracks: DevastationCracks,
    ids: DevastationBlockIds,
}

impl DevastationLayer {
    /// `InitWorldGen`. Both noises are seeded from the world's sea level,
    /// not the world seed.
    pub fn new(
        center: (i32, i32, i32),
        generation_radius: i32,
        sea_level: i32,
        cracks: DevastationCracks,
        ids: DevastationBlockIds,
    ) -> Self {
        let octaves = vec![14.0, 9.0, 6.0, 3.0];
        Self {
            center,
            radius: generation_radius,
            dist_distort: SimplexNoise::new(
                octaves.clone(),
                vec![0.01, 0.02, 0.04, 0.08],
                i64::from(sea_level) + 20980,
            ),
            density: NormalizedSimplexNoise::new(
                octaves,
                vec![0.04, 0.08, 0.16, 1260.0 / 4095.0],
                i64::from(sea_level) + 20981,
            ),
            cracks,
            ids,
        }
    }

    pub fn center(&self) -> (i32, i32, i32) {
        self.center
    }

    pub fn radius(&self) -> i32 {
        self.radius
    }

    /// `DevastationBlockIds`: the eleven devastated-soil variants.
    pub fn soil_ids(&self) -> [i32; 11] {
        self.ids.soil
    }

    /// `BlockPos.HorDistanceSqTo`, which rounds to float.
    fn hor_distance_sq(&self, x: f64, z: f64) -> f64 {
        let dx = x - f64::from(self.center.0);
        let dz = z - f64::from(self.center.2);
        f64::from((dx * dx + dz * dz) as f32)
    }

    /// `SuppressSmoothing`: chunks whose centre lies inside the generation
    /// radius never get chunk-border height smoothing.
    pub fn suppresses_smoothing(&self, chunk_x: i32, chunk_z: i32) -> bool {
        let dist = self.hor_distance_sq(
            f64::from(chunk_x * 32 + 16),
            f64::from(chunk_z * 32 + 16),
        );
        dist < f64::from((self.radius * self.radius) as f32)
    }

    /// `OnChunkColumnGeneration`. Vanilla rolls the growth placement with
    /// the process-seeded `api.World.Rand`; the port uses a per-column
    /// `System.Random` so regenerated columns stay reproducible.
    pub fn apply(&self, chunk_x: i32, chunk_z: i32, column: &mut ChunkColumn) {
        let radius = self.radius;
        let rpos_x = f64::from(chunk_x * 32 + 16);
        let rpos_z = f64::from(chunk_z * 32 + 16);
        if self.hor_distance_sq(rpos_x, rpos_z) >= f64::from((radius + 200) * (radius + 200)) {
            return;
        }
        let mut rnd = DotNetRandom::new(chunk_x.wrapping_mul(987_654_321) ^ chunk_z.wrapping_mul(123_456_789));
        let count = self.ids.soil.len();
        let noise_max = f64::from(count as f32 - 1.01f32);
        let noise_sub = f64::from(count as f32);
        let noise_mul = f64::from(count as f32 * 2.0);
        let map_size_y = column.map_size_y;
        let (cw, ch) = (self.cracks.width, self.cracks.height);
        for dx in 0..32 {
            for dz in 0..32 {
                let x = chunk_x * 32 + dx;
                let z = chunk_z * 32 + dz;
                let (fx, fz) = (f64::from(x), f64::from(z));
                let density = (self.density.noise(fx, fz) * noise_mul - noise_sub).clamp(0.0, noise_max);
                let extra_dist = self.dist_distort.noise(fx, fz);
                let distance =
                    self.hor_distance_sq(fx, fz) / f64::from(radius * radius);
                let distrel = distance + extra_dist / 30.0;
                if distrel > 1.0 {
                    continue;
                }
                const FULL: f64 = 0.300_000_011_920_928_96;
                const FLAT: f64 = 0.400_000_005_960_464_5;
                let height_mod_mapped =
                    ((distance + extra_dist / 1000.0).clamp(FULL, FLAT) - FULL) * (1.0 - 0.0) / (FLAT - FULL);
                let a = ((1.0 - height_mod_mapped) * 10.0).clamp(0.0, 10.0);
                let offset2 = ((0.600_000_023_841_857_9 - distrel) * 20.0).clamp(0.0, 10.0);
                let num = a.max(offset2 * (height_mod_mapped + 0.2).clamp(0.0, 0.8));
                let index2d = (dz * 32 + dx) as usize;
                let wgen_height = i32::from(column.terrain_height[index2d]);
                let nmap_x = x - self.center.0 + cw / 2;
                let nmap_z = z - self.center.2 + ch / 2;
                let dy = if nmap_x >= 0 && nmap_z >= 0 && nmap_x < cw && nmap_z < ch {
                    i32::from(self.cracks.values[(nmap_z * cw + nmap_x) as usize])
                } else {
                    0
                };
                let height = (num - f64::from(dy as f32 / 30.0)).round_ties_even() as i32;
                let soil = self.ids.soil[density.round_ties_even() as usize];
                for i in height - 10..=height {
                    let y = wgen_height + i;
                    if y < 0 || y >= map_size_y {
                        continue;
                    }
                    column.set_block(dx, y, dz, soil);
                    column.set_fluid(dx, y, dz, 0);
                }
                if height < 0 {
                    for j in height..=0 {
                        let y = wgen_height + j;
                        if y < 0 || y >= map_size_y {
                            continue;
                        }
                        column.set_block(dx, y, dz, 0);
                        column.set_fluid(dx, y, dz, 0);
                    }
                }
                let new_height = (wgen_height + height) as u16;
                column.terrain_height[index2d] = new_height;
                let rain_height = new_height.max(column.rain_height[index2d]);
                column.rain_height[index2d] = rain_height;
                if rnd.next_double() - 0.1 < density && rain_height == new_height {
                    let y = wgen_height + height + 1;
                    if y >= 0 && y < map_size_y {
                        column.set_block(dx, y, dz, self.ids.growth);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer() -> DevastationLayer {
        DevastationLayer::new(
            (1000, 110, 1000),
            700,
            110,
            DevastationCracks {
                width: 4,
                height: 4,
                values: vec![30; 16],
            },
            DevastationBlockIds {
                soil: std::array::from_fn(|i| 100 + i as i32),
                growth: 200,
            },
        )
    }

    #[test]
    fn far_columns_are_untouched() {
        let mut column = ChunkColumn::new(256);
        column.terrain_height.fill(100);
        column.rain_height.fill(100);
        layer().apply(200, 200, &mut column);
        assert!(column.solid.iter().all(|&id| id == 0));
        assert!(column.terrain_height.iter().all(|&h| h == 100));
    }

    #[test]
    fn centre_is_covered_with_devastated_soil() {
        let mut column = ChunkColumn::new(256);
        column.terrain_height.fill(100);
        column.rain_height.fill(100);
        let layer = layer();
        layer.apply(1000 / 32, 1000 / 32, &mut column);
        for index in 0..32 * 32 {
            let (x, z) = ((index % 32) as i32, (index / 32) as i32);
            let top = i32::from(column.terrain_height[index]);
            let id = column.get_block(x, top, z);
            assert!((100..=110).contains(&id), "top {id} at {x},{z}");
            assert!(column.rain_height[index] >= column.terrain_height[index]);
        }
        assert!(layer.suppresses_smoothing(1000 / 32, 1000 / 32));
        assert!(!layer.suppresses_smoothing(0, 0));
    }
}
