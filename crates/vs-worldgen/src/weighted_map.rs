//! Port of vanilla `LerpedWeightedIndex2DMap`.

use crate::fastmath::FloorI32;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy)]
pub struct WeightedIndex {
    pub index: usize,
    pub weight: f32,
}

#[derive(Debug, Clone)]
pub struct LerpedWeightedIndex2DMap {
    size_x: usize,
    top_left_padding: i32,
    groups: Vec<Vec<WeightedIndex>>,
}

impl LerpedWeightedIndex2DMap {
    pub fn new(
        raw_scalar_values: &[i32],
        size_x: usize,
        box_blur_radius: i32,
        data_top_left_padding: i32,
        _data_bottom_right_padding: i32,
    ) -> Self {
        let mut groups = Vec::with_capacity(raw_scalar_values.len());
        for z in 0..size_x {
            for x in 0..size_x {
                let min_x = 0.max(x as i32 - box_blur_radius);
                let min_z = 0.max(z as i32 - box_blur_radius);
                let max_x = (size_x as i32 - 1).min(x as i32 + box_blur_radius);
                let max_z = (size_x as i32 - 1).min(z as i32 + box_blur_radius);
                // `.NET Dictionary` enumeration order for this small map is
                // insertion order, and the float accumulation order affects
                // weights in the last bits. Preserve first-seen order.
                let mut positions: HashMap<i32, usize> = HashMap::new();
                let mut group: Vec<WeightedIndex> = Vec::new();
                let weight_frac = 1.0 / ((max_x - min_x + 1) as f32 * (max_z - min_z + 1) as f32);
                for bx in min_x..=max_x {
                    for bz in min_z..=max_z {
                        let index = raw_scalar_values[(bz as usize) * size_x + bx as usize];
                        if let Some(position) = positions.get(&index) {
                            group[*position].weight += weight_frac;
                        } else {
                            positions.insert(index, group.len());
                            group.push(WeightedIndex {
                                index: index.max(0) as usize,
                                weight: weight_frac,
                            });
                        }
                    }
                }
                groups.push(group);
            }
        }
        Self {
            size_x,
            top_left_padding: data_top_left_padding,
            groups,
        }
    }

    /// Vanilla `this[x, z]`: the lerped weighted indices, sorted by index.
    pub fn lerped_at(&self, x: f32, z: f32) -> Vec<WeightedIndex> {
        fn lerp(left: &[WeightedIndex], right: &[WeightedIndex], t: f32) -> Vec<WeightedIndex> {
            let mut out: Vec<WeightedIndex> = Vec::new();
            let mut add = |index: usize, weight: f32| {
                if let Some(entry) = out.iter_mut().find(|entry| entry.index == index) {
                    entry.weight += weight;
                } else {
                    out.push(WeightedIndex { index, weight });
                }
            };
            for entry in left {
                add(entry.index, (1.0 - t) * entry.weight);
            }
            for entry in right {
                add(entry.index, t * entry.weight);
            }
            out
        }
        let pad = self.top_left_padding;
        let pos_x_left = (x - 0.5).floor_i32();
        let pos_x_right = pos_x_left + 1;
        let pos_z_left = (z - 0.5).floor_i32();
        let pos_z_right = pos_z_left + 1;
        let fx = x - (pos_x_left as f32 + 0.5);
        let fz = z - (pos_z_left as f32 + 0.5);
        let group = |gx: i32, gz: i32| {
            &self.groups[((gz + pad) as usize) * self.size_x + (gx + pad) as usize]
        };
        let top = lerp(
            group(pos_x_left, pos_z_left),
            group(pos_x_right, pos_z_left),
            fx,
        );
        let bottom = lerp(
            group(pos_x_left, pos_z_right),
            group(pos_x_right, pos_z_right),
            fx,
        );
        let mut out = lerp(&top, &bottom, fz);
        out.sort_by_key(|entry| entry.index);
        out
    }

    pub fn weights_at(&self, x: f32, z: f32, output: &mut [f32]) {
        output.fill(0.0);
        let pos_x_left = ((x - 0.5).floor_i32() + self.top_left_padding) as usize;
        let pos_x_right = pos_x_left + 1;
        let pos_z_left = ((z - 0.5).floor_i32() + self.top_left_padding) as usize;
        let pos_z_right = pos_z_left + 1;
        let fx = x - ((pos_x_left as i32 - self.top_left_padding) as f32 + 0.5);
        let fz = z - ((pos_z_left as i32 - self.top_left_padding) as f32 + 0.5);
        half_bilerp(
            &self.groups[pos_z_left * self.size_x + pos_x_left],
            &self.groups[pos_z_left * self.size_x + pos_x_right],
            fx,
            output,
            1.0 - fz,
        );
        half_bilerp(
            &self.groups[pos_z_right * self.size_x + pos_x_left],
            &self.groups[pos_z_right * self.size_x + pos_x_right],
            fx,
            output,
            fz,
        );
    }
}

fn half_bilerp(
    left: &[WeightedIndex],
    right: &[WeightedIndex],
    lerp: f32,
    output: &mut [f32],
    overall_weight: f32,
) {
    for entry in left {
        output[entry.index] += (1.0 - lerp) * entry.weight * overall_weight;
    }
    for entry in right {
        output[entry.index] += lerp * entry.weight * overall_weight;
    }
}
