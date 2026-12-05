//! Server-side block selection, after vanilla `GameMain.RayTraceForSelection`
//! for a player. Vanilla's server traces each playing client's look ray every
//! tick to keep `EntityPlayer.BlockSelection` current. This server traces on
//! demand for the commands that read `CurrentBlockSelection`.

use vs_assets::AssetRegistry;

use crate::world::{Position, World};

/// `EnumChunkRenderPass.Meta`; these blocks are only selectable while the
/// client renders meta blocks, which is off by default.
const RENDER_PASS_META: i32 = 6;

/// `Vec3d.AheadCopy(range, pitch, yaw) - pos`.
fn look_direction(pitch: f32, yaw: f32, range: f64) -> (f64, f64, f64) {
    let (sin_pitch, cos_pitch) = pitch.sin_cos();
    let (sin_yaw, cos_yaw) = yaw.sin_cos();
    (
        -f64::from(cos_pitch * sin_yaw) * range,
        f64::from(sin_pitch) * range,
        -f64::from(cos_pitch * cos_yaw) * range,
    )
}

/// Slab test of `origin + t * dir` (t in 0..=1) against an AABB. Returns
/// the entry parameter.
fn ray_box(origin: (f64, f64, f64), dir: (f64, f64, f64), min: [f64; 3], max: [f64; 3]) -> Option<f64> {
    let o = [origin.0, origin.1, origin.2];
    let d = [dir.0, dir.1, dir.2];
    let mut t_min = 0.0f64;
    let mut t_max = 1.0f64;
    for axis in 0..3 {
        if d[axis].abs() < 1e-12 {
            if o[axis] < min[axis] || o[axis] > max[axis] {
                return None;
            }
            continue;
        }
        let inv = 1.0 / d[axis];
        let mut t1 = (min[axis] - o[axis]) * inv;
        let mut t2 = (max[axis] - o[axis]) * inv;
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
        }
        t_min = t_min.max(t1);
        t_max = t_max.min(t2);
        if t_min > t_max {
            return None;
        }
    }
    Some(t_min)
}

/// Block selection boxes (`Block.GetSelectionBoxes`) in block-local units.
fn selection_boxes(assets: &AssetRegistry, id: i32) -> Vec<([f64; 3], [f64; 3])> {
    if id <= 0 {
        return Vec::new();
    }
    let Some(block) = assets.block(id) else {
        return vec![([0.0; 3], [1.0; 3])];
    };
    if block.render_pass == Some(RENDER_PASS_META) {
        return Vec::new();
    }
    let scale = |value: Option<i32>| f64::from(value.unwrap_or(0)) / 10_000.0;
    block
        .selection_boxes
        .iter()
        .map(|cube| {
            (
                [scale(cube.minx), scale(cube.miny), scale(cube.minz)],
                [scale(cube.maxx), scale(cube.maxy), scale(cube.maxz)],
            )
        })
        .filter(|(min, max)| (0..3).all(|axis| max[axis] > min[axis]))
        .collect()
}

/// The block a player at `position` looks at within `range` blocks, measured
/// from the eye (`Entity.Pos + LocalEyePos`).
pub fn player_block_selection(
    world: &World,
    assets: &AssetRegistry,
    position: Position,
    eye_height: f64,
    range: f64,
) -> Option<(i32, i32, i32)> {
    let origin = (position.x, position.y + eye_height, position.z);
    let dir = look_direction(position.pitch, position.yaw, range);
    block_selection(origin, dir, |pos| {
        selection_boxes(assets, world.solid_layer(pos))
    })
}

/// Walk the voxels along `origin + t * dir` (t in 0..=1) in order and return
/// the first block whose selection boxes the ray enters.
fn block_selection(
    origin: (f64, f64, f64),
    dir: (f64, f64, f64),
    boxes_at: impl Fn((i32, i32, i32)) -> Vec<([f64; 3], [f64; 3])>,
) -> Option<(i32, i32, i32)> {
    let o = [origin.0, origin.1, origin.2];
    let d = [dir.0, dir.1, dir.2];
    let mut cell = [o[0].floor() as i32, o[1].floor() as i32, o[2].floor() as i32];
    let mut step = [0i32; 3];
    let mut t_next = [f64::INFINITY; 3];
    let mut t_delta = [f64::INFINITY; 3];
    for axis in 0..3 {
        if d[axis] > 0.0 {
            step[axis] = 1;
            t_delta[axis] = 1.0 / d[axis];
            t_next[axis] = (f64::from(cell[axis]) + 1.0 - o[axis]) / d[axis];
        } else if d[axis] < 0.0 {
            step[axis] = -1;
            t_delta[axis] = -1.0 / d[axis];
            t_next[axis] = (f64::from(cell[axis]) - o[axis]) / d[axis];
        }
    }
    let mut t = 0.0;
    while t <= 1.0 {
        let pos = (cell[0], cell[1], cell[2]);
        let hit = boxes_at(pos).into_iter().any(|(min, max)| {
            let base = [f64::from(cell[0]), f64::from(cell[1]), f64::from(cell[2])];
            ray_box(
                origin,
                dir,
                [base[0] + min[0], base[1] + min[1], base[2] + min[2]],
                [base[0] + max[0], base[1] + max[1], base[2] + max[2]],
            )
            .is_some()
        });
        if hit {
            return Some(pos);
        }
        let axis = if t_next[0] <= t_next[1] && t_next[0] <= t_next[2] {
            0
        } else if t_next[1] <= t_next[2] {
            1
        } else {
            2
        };
        if step[axis] == 0 {
            break;
        }
        t = t_next[axis];
        t_next[axis] += t_delta[axis];
        cell[axis] += step[axis];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full(pos: (i32, i32, i32), solid: &[(i32, i32, i32)]) -> Vec<([f64; 3], [f64; 3])> {
        if solid.contains(&pos) {
            vec![([0.0; 3], [1.0; 3])]
        } else {
            Vec::new()
        }
    }

    #[test]
    fn looking_down_selects_block_below_eye() {
        // Pitch -pi/2 looks straight down in vanilla's AheadCopy.
        let dir = look_direction(-std::f32::consts::FRAC_PI_2, 0.0, 5.0);
        assert!(dir.1 < -4.99);
        let solid = [(0, 100, 0)];
        let hit = block_selection((0.5, 102.7, 0.5), dir, |pos| full(pos, &solid));
        assert_eq!(hit, Some((0, 100, 0)));
    }

    #[test]
    fn yaw_zero_looks_towards_negative_z_and_respects_range() {
        let dir = look_direction(0.0, 0.0, 3.0);
        let solid = [(0, 0, -3), (0, 0, -6)];
        assert_eq!(
            block_selection((0.5, 0.5, 0.5), dir, |pos| full(pos, &solid)),
            Some((0, 0, -3))
        );
        let solid = [(0, 0, -6)];
        assert_eq!(block_selection((0.5, 0.5, 0.5), dir, |pos| full(pos, &solid)), None);
    }

    #[test]
    fn partial_selection_box_can_be_missed() {
        // A slab-height box: a ray passing over its top misses the cell.
        let dir = look_direction(0.0, 0.0, 3.0);
        let slab = |pos: (i32, i32, i32)| {
            if pos == (0, 0, -1) {
                vec![([0.0; 3], [1.0, 0.5, 1.0])]
            } else {
                Vec::new()
            }
        };
        assert_eq!(block_selection((0.5, 0.75, 0.5), dir, slab), None);
        assert_eq!(block_selection((0.5, 0.25, 0.5), dir, slab), Some((0, 0, -1)));
    }
}
