//! Layers only vanilla's `/wgen testmap` debug commands draw.

use crate::noise::NoiseBase;

/// `NoiseWind`.
struct NoiseWind {
    base: NoiseBase,
}

const MIN_STRENGTH: i32 = 1;
const MAX_STRENGTH: i32 = 20;

impl NoiseWind {
    fn vector(&mut self, x: i32, z: i32) -> (f32, f32) {
        self.base.init_position_seed(x, z);
        let angle = (self.base.next_int(360) as f64 / 180.0 * std::f64::consts::PI) as f32;
        let length = (self.base.next_int(MAX_STRENGTH - MIN_STRENGTH) + MIN_STRENGTH) as f32;
        (angle, length)
    }

    /// `getWindAt`: vanilla samples the -1 neighbours and weights them with
    /// the inverted fractions.
    fn wind_at(&mut self, x: f64, z: f64) -> (f32, f32) {
        let xi = x as i32;
        let zi = z as i32;
        let left_top = self.vector(xi, zi);
        let right_top = self.vector(xi - 1, zi);
        let left_bottom = self.vector(xi, zi - 1);
        let right_bottom = self.vector(xi - 1, zi - 1);
        let lx = (x - xi as f64) as f32;
        let ly = (z - zi as f64) as f32;
        let lerp = |a: (f32, f32), b: (f32, f32), t: f32| {
            (t * a.0 + (1.0 - t) * b.0, t * a.1 + (1.0 - t) * b.1)
        };
        let top = lerp(left_top, right_top, lx);
        let bottom = lerp(left_bottom, right_bottom, lx);
        lerp(top, bottom, ly)
    }
}

/// `new MapLayerDebugWind(seed).GenLayer(x, z, sizeX, sizeZ)`: a lattice of
/// red points with grey wind vectors.
pub fn debug_wind_layer(seed: i64, x_coord: i32, z_coord: i32, size_x: i32, size_z: i32) -> Vec<i32> {
    let mut wind = NoiseWind {
        base: NoiseBase::new(seed),
    };
    let mut result = vec![0i32; (size_x * size_z) as usize];
    let lattice = 16;
    let zoom = 128.0f32;
    let mut x = 0;
    while x < size_x + lattice {
        let mut z = 0;
        while z < size_z + lattice {
            let (angle, length) = wind.wind_at(
                ((x_coord as f32 + x as f32) / zoom) as f64,
                ((z_coord as f32 + z as f32) / zoom) as f64,
            );
            let dx = (length as f64 * (angle as f64).cos()) as i32;
            let dz = (length as f64 * (angle as f64).sin()) as i32;
            plot_line(&mut result, size_x, x, z, x + dx, z + dz);
            if x < size_x && z < size_z {
                result[(z * size_x + x) as usize] = 0xFF_0000;
            }
            z += lattice;
        }
        x += lattice;
    }
    result
}

/// Vanilla bounds-checks both axes against `sizeX`.
fn plot_line(map: &mut [i32], size_x: i32, mut x0: i32, mut y0: i32, x1: i32, y1: i32) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        if x0 >= 0 && x0 < size_x && y0 >= 0 && y0 < size_x {
            if let Some(cell) = map.get_mut((y0 * size_x + x0) as usize) {
                *cell = 7_895_160;
            }
        }
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wind_layer_marks_lattice_points() {
        let map = debug_wind_layer(1_239_123_913, 0, 0, 64, 64);
        assert_eq!(map[0], 0xFF_0000);
        assert_eq!(map[16 * 64 + 16], 0xFF_0000);
        assert!(map.iter().any(|value| *value == 7_895_160));
    }
}
