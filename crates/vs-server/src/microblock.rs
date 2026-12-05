//! Runtime state for chiseled/microblocks.
//!
//! `BlockEntityMicroBlock` stores a 16³ voxel shape as packed cuboids plus a
//! material table. The client derives its mesh and selection boxes from that
//! tree. This module ports the server-relevant part: cuboid packing, greedy
//! rebuild, collision boxes, voxel edits, model rotation, item drops and the
//! block-entity tree round-trip.

use vs_proto as proto;

use crate::collision::CollisionBox;
use crate::treeattr::{self, Attr, ItemStackAttr, Tree};

const VOLUME: usize = 16 * 16 * 16;
const FULL_CUBE: u32 = 0x00FF_F000;

#[derive(Debug, Clone, Default)]
pub struct MicroblockState {
    pub cuboids: Vec<u32>,
    pub materials: Vec<i32>,
    pub decor_ids: Option<Vec<i32>>,
    pub decor_rot: i32,
    /// `BEBehaviorMicroblockSnowCover` geometry. The visible snow block
    /// variant uses this to tesselate the snow layer over the chisel shape.
    pub snow_cuboids: Option<Vec<u32>>,
    /// `BEBehaviorMicroblockSnowCover.GroundSnowCuboids`: snow resting on
    /// the block below, inside the empty bottom voxel layer.
    pub ground_snow_cuboids: Option<Vec<u32>>,
    /// `BEBehaviorMicroblockSnowCover.aboveCuboids`: runtime-only cache of
    /// the microblock above, captured by the previous snow rebuild.
    pub above_cuboids_cache: Option<Vec<u32>>,
    /// Model rotation in degrees, vanilla stores `(rotation + 360) << 10`.
    pub rotation: i32,
    pub block_name: String,
    pub original_cuboids: Option<Vec<u32>>,
    pub avail_quantities: Option<Vec<i32>>,
    pub emit_side_ao: Option<u8>,
    pub side_solid: Option<u8>,
    pub side_almost_solid: Option<u8>,
}

pub fn unpack_cuboid(packed: u32) -> (u8, u8, u8, u8, u8, u8, u8) {
    let x1 = (packed & 0xF) as u8;
    let y1 = ((packed >> 4) & 0xF) as u8;
    let z1 = ((packed >> 8) & 0xF) as u8;
    let x2 = (((packed >> 12) & 0xF) + 1) as u8;
    let y2 = (((packed >> 16) & 0xF) + 1) as u8;
    let z2 = (((packed >> 20) & 0xF) + 1) as u8;
    let material = ((packed >> 24) & 0xFF) as u8;
    (x1, y1, z1, x2, y2, z2, material)
}

pub fn pack_cuboid(x1: u8, y1: u8, z1: u8, x2: u8, y2: u8, z2: u8, material: u8) -> u32 {
    (x1 as u32)
        | ((y1 as u32) << 4)
        | ((z1 as u32) << 8)
        | (((x2.saturating_sub(1)) as u32) << 12)
        | (((y2.saturating_sub(1)) as u32) << 16)
        | (((z2.saturating_sub(1)) as u32) << 20)
        | ((material as u32) << 24)
}

fn int_array(tree: &Tree, key: &str) -> Option<Vec<i32>> {
    tree.iter().find_map(|(name, value)| {
        if name != key {
            return None;
        }
        match value {
            Attr::IntArray(values) => Some(values.clone()),
            Attr::LongArray(values) => Some(
                values
                    .iter()
                    .map(|value| *value as i32)
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        }
    })
}

fn long_array(tree: &Tree, key: &str) -> Option<Vec<i64>> {
    tree.iter().find_map(|(name, value)| {
        if name != key {
            return None;
        }
        match value {
            Attr::LongArray(values) => Some(values.clone()),
            Attr::IntArray(values) => Some(values.iter().map(|v| *v as i64).collect()),
            _ => None,
        }
    })
}

impl MicroblockState {
    pub fn full_cube(material: i32) -> Self {
        Self {
            cuboids: vec![FULL_CUBE],
            materials: vec![material],
            ..Default::default()
        }
    }

    pub fn from_tree(tree: &Tree, default_material: i32) -> Option<Self> {
        let has_shape = tree.iter().any(|(key, _)| {
            matches!(key.as_str(), "cuboids" | "blockIds" | "materials" | "blockName")
        });
        if !has_shape {
            return None;
        }
        let cuboids = if let Some(values) = int_array(tree, "cuboids") {
            values.into_iter().map(|value| value as u32).collect()
        } else if let Some(values) = long_array(tree, "cuboids") {
            values.into_iter().map(|value| value as u32).collect()
        } else {
            vec![FULL_CUBE]
        };
        let materials = int_array(tree, "materials")
            .or_else(|| {
                tree.iter().find_map(|(key, value)| {
                    if key != "blockIds" {
                        return None;
                    }
                    match value {
                        Attr::IntArray(values) => Some(values.clone()),
                        Attr::StringArray(codes) => Some(
                            codes
                                .iter()
                                .map(|_| default_material)
                                .collect::<Vec<_>>(),
                        ),
                        _ => None,
                    }
                })
            })
            .unwrap_or_else(|| vec![default_material]);
        let rotation_raw = tree
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("rotation", Attr::Int(value)) => Some(*value),
                _ => None,
            })
            .unwrap_or(360 << 10);
        let rotation = ((rotation_raw >> 10) & 0x3FF) - 360;
        Some(Self {
            cuboids,
            materials: if materials.is_empty() {
                vec![default_material]
            } else {
                materials
            },
            decor_ids: int_array(tree, "decorIds"),
            decor_rot: int_array(tree, "decorRot")
                .and_then(|values| values.first().copied())
                .unwrap_or(0),
            snow_cuboids: int_array(tree, "snowcuboids")
                .map(|values| values.into_iter().map(|value| value as u32).collect())
                .or_else(|| {
                    long_array(tree, "snowcuboids")
                        .map(|values| values.into_iter().map(|value| value as u32).collect())
                }),
            ground_snow_cuboids: int_array(tree, "groundSnowCuboids")
                .map(|values| values.into_iter().map(|value| value as u32).collect()),
            above_cuboids_cache: None,
            rotation,
            block_name: tree
                .iter()
                .find_map(|(key, value)| match (key.as_str(), value) {
                    ("blockName", Attr::Str(value)) => Some(value.clone()),
                    _ => None,
                })
                .unwrap_or_default(),
            original_cuboids: int_array(tree, "originalCuboids")
                .map(|values| values.into_iter().map(|value| value as u32).collect()),
            avail_quantities: int_array(tree, "availMaterialQuantities"),
            emit_side_ao: byte_attr(tree, "emitSideAo"),
            side_solid: byte_attr(tree, "sideSolid"),
            side_almost_solid: byte_attr(tree, "sideAlmostSolid"),
        })
    }

    pub fn to_tree(&self) -> Tree {
        let mut tree = Vec::new();
        tree.push((
            "materials".to_string(),
            Attr::IntArray(self.materials.clone()),
        ));
        if let Some(decor_ids) = &self.decor_ids {
            tree.push((
                "decorIds".to_string(),
                Attr::IntArray(decor_ids.clone()),
            ));
        }
        if self.decor_rot != 0 {
            tree.push(("decorRot".to_string(), Attr::Int(self.decor_rot)));
        }
        // `BEBehaviorMicroblockSnowCover.ToTreeAttributes` writes each list
        // only when it is non-empty.
        if let Some(snow) = self.snow_cuboids.as_ref().filter(|list| !list.is_empty()) {
            tree.push((
                "snowcuboids".to_string(),
                Attr::IntArray(snow.iter().map(|value| *value as i32).collect()),
            ));
        }
        if let Some(snow) = self
            .ground_snow_cuboids
            .as_ref()
            .filter(|list| !list.is_empty())
        {
            tree.push((
                "groundSnowCuboids".to_string(),
                Attr::IntArray(snow.iter().map(|value| *value as i32).collect()),
            ));
        }
        tree.push((
            "rotation".to_string(),
            Attr::Int((self.rotation.clamp(-360, 359) + 360) << 10),
        ));
        tree.push((
            "cuboids".to_string(),
            Attr::IntArray(self.cuboids.iter().map(|value| *value as i32).collect()),
        ));
        if let Some(original) = &self.original_cuboids {
            tree.push((
                "originalCuboids".to_string(),
                Attr::IntArray(original.iter().map(|value| *value as i32).collect()),
            ));
        }
        if let Some(quantities) = &self.avail_quantities {
            tree.push((
                "availMaterialQuantities".to_string(),
                Attr::IntArray(quantities.clone()),
            ));
        }
        if let Some(value) = self.emit_side_ao {
            tree.push(("emitSideAo".to_string(), Attr::ByteArray(vec![value])));
        }
        if let Some(value) = self.side_solid {
            tree.push(("sideSolid".to_string(), Attr::ByteArray(vec![value])));
        }
        if let Some(value) = self.side_almost_solid {
            tree.push((
                "sideAlmostSolid".to_string(),
                Attr::ByteArray(vec![value]),
            ));
        }
        tree.push((
            "blockName".to_string(),
            Attr::Str(self.block_name.clone()),
        ));
        tree
    }

    pub fn to_tree_bytes(&self) -> Vec<u8> {
        treeattr::encode(&self.to_tree())
    }

    pub fn from_tree_bytes(data: &[u8], default_material: i32) -> Option<Self> {
        let (tree, _) = treeattr::decode(data).ok()?;
        Self::from_tree(&tree, default_material)
    }

    pub fn from_item_stack(stack: &proto::ItemStack, default_material: i32) -> Option<Self> {
        let data = stack.attributes.as_deref()?;
        Self::from_tree_bytes(data, default_material)
    }

    pub fn drop_item_stack(&self, block_id: i32) -> proto::ItemStack {
        let mut tree = self.to_tree();
        tree.retain(|(key, _)| !matches!(
                key.as_str(),
                "posx" | "posy" | "posz" | "snowcuboids" | "groundSnowCuboids"
            ));
        proto::ItemStack {
            item_class: Some(0),
            item_id: Some(block_id),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&tree)),
        }
    }

    pub fn collision_boxes(&self) -> Vec<CollisionBox> {
        self.cuboids
            .iter()
            .map(|packed| {
                let (x1, y1, z1, x2, y2, z2, _) = unpack_cuboid(*packed);
                CollisionBox {
                    x1: x1 as f64 / 16.0,
                    y1: y1 as f64 / 16.0,
                    z1: z1 as f64 / 16.0,
                    x2: x2 as f64 / 16.0,
                    y2: y2 as f64 / 16.0,
                    z2: z2 as f64 / 16.0,
                }
            })
            .collect()
    }

    pub fn volume_rel(&self) -> f64 {
        let voxels: usize = self
            .cuboids
            .iter()
            .map(|packed| {
                let (x1, y1, z1, x2, y2, z2, _) = unpack_cuboid(*packed);
                (x2 - x1) as usize * (y2 - y1) as usize * (z2 - z1) as usize
            })
            .sum();
        voxels as f64 / VOLUME as f64
    }

    pub fn majority_material(&self) -> i32 {
        let mut totals: Vec<(i32, usize)> = Vec::new();
        for packed in &self.cuboids {
            let (x1, y1, z1, x2, y2, z2, material) = unpack_cuboid(*packed);
            let volume = (x2 - x1) as usize * (y2 - y1) as usize * (z2 - z1) as usize;
            let id = self
                .materials
                .get(material as usize)
                .copied()
                .unwrap_or(0);
            if let Some((_, total)) = totals.iter_mut().find(|(candidate, _)| *candidate == id) {
                *total += volume;
            } else {
                totals.push((id, volume));
            }
        }
        totals
            .into_iter()
            .max_by_key(|(_, volume)| *volume)
            .map(|(id, _)| id)
            .unwrap_or(0)
    }

    fn voxel_grid(&self) -> Vec<u8> {
        let mut grid = vec![0u8; VOLUME];
        for packed in &self.cuboids {
            let (x1, y1, z1, x2, y2, z2, material) = unpack_cuboid(*packed);
            for y in y1..y2 {
                for z in z1..z2 {
                    for x in x1..x2 {
                        grid[(x as usize) + (z as usize) * 16 + (y as usize) * 256] =
                            material.saturating_add(1);
                    }
                }
            }
        }
        grid
    }

    /// `BlockEntityMicroBlock.RebuildCuboidList`: greedy X, Y, Z merge in
    /// scan order `x -> y -> z`.
    pub fn rebuild_cuboids(&mut self) {
        let grid = self.voxel_grid();
        if grid.iter().all(|value| *value == 0) {
            self.cuboids.clear();
            return;
        }
        let mut visited = vec![false; VOLUME];
        let mut cuboids = Vec::new();
        for x in 0..16usize {
            for y in 0..16usize {
                for z in 0..16usize {
                    let index = x + z * 16 + y * 256;
                    let material = grid[index];
                    if material == 0 || visited[index] {
                        continue;
                    }
                    let mut x2 = x + 1;
                    let mut y2 = y + 1;
                    let mut z2 = z + 1;
                    loop {
                        let mut grew = false;
                        if x2 < 16
                            && (y..y2).all(|yy| {
                                (z..z2).all(|zz| {
                                    let i = x2 + zz * 16 + yy * 256;
                                    !visited[i] && grid[i] == material
                                })
                            })
                        {
                            x2 += 1;
                            grew = true;
                        }
                        if y2 < 16
                            && (x..x2).all(|xx| {
                                (z..z2).all(|zz| {
                                    let i = xx + zz * 16 + y2 * 256;
                                    !visited[i] && grid[i] == material
                                })
                            })
                        {
                            y2 += 1;
                            grew = true;
                        }
                        if z2 < 16
                            && (x..x2).all(|xx| {
                                (y..y2).all(|yy| {
                                    let i = xx + z2 * 16 + yy * 256;
                                    !visited[i] && grid[i] == material
                                })
                            })
                        {
                            z2 += 1;
                            grew = true;
                        }
                        if !grew {
                            break;
                        }
                    }
                    for yy in y..y2 {
                        for zz in z..z2 {
                            for xx in x..x2 {
                                visited[xx + zz * 16 + yy * 256] = true;
                            }
                        }
                    }
                    cuboids.push(pack_cuboid(
                        x as u8,
                        y as u8,
                        z as u8,
                        x2 as u8,
                        y2 as u8,
                        z2 as u8,
                        material - 1,
                    ));
                }
            }
        }
        self.cuboids = cuboids;
    }

    /// Change a `size³` voxel cube. Returns false when the block becomes empty
    /// or the requested material quantity is exhausted.
    pub fn set_voxel(
        &mut self,
        voxel: (i32, i32, i32),
        add: bool,
        material_index: usize,
        size: i32,
    ) -> bool {
        let size = size.clamp(1, 16);
        if add {
            let Some(available) = self.avail_quantities.as_ref() else {
                // No quantity table: vanilla permits the edit.
                ();
                return self.apply_voxel(voxel, add, material_index, size);
            };
            let limit = available.get(material_index).copied().unwrap_or(0);
            if limit > 0 {
                let used: i32 = self
                    .cuboids
                    .iter()
                    .map(|packed| {
                        let (x1, y1, z1, x2, y2, z2, material) = unpack_cuboid(*packed);
                        if material as usize == material_index {
                            (x2 - x1) as i32 * (y2 - y1) as i32 * (z2 - z1) as i32
                        } else {
                            0
                        }
                    })
                    .sum();
                if used + size * size * size > limit {
                    return false;
                }
            }
        }
        self.apply_voxel(voxel, add, material_index, size)
    }

    fn apply_voxel(
        &mut self,
        voxel: (i32, i32, i32),
        add: bool,
        material_index: usize,
        size: i32,
    ) -> bool {
        let mut grid = self.voxel_grid();
        let value = if add {
            (material_index + 1).min(255) as u8
        } else {
            0
        };
        for y in voxel.1..(voxel.1 + size) {
            for z in voxel.2..(voxel.2 + size) {
                for x in voxel.0..(voxel.0 + size) {
                    if (0..16).contains(&x) && (0..16).contains(&y) && (0..16).contains(&z) {
                        grid[(x as usize) + (z as usize) * 16 + (y as usize) * 256] = value;
                    }
                }
            }
        }
        if grid.iter().all(|value| *value == 0) {
            self.cuboids.clear();
            return false;
        }
        self.cuboids = cuboids_from_grid(&grid);
        true
    }

    /// Mirror the voxel shape across the X or Z axis, matching
    /// `BlockEntityMicroBlock.FlipVoxels`.
    pub fn flip(&mut self, axis: u8) {
        let flip_one = |packed: u32| {
            let (x1, y1, z1, x2, y2, z2, material) = unpack_cuboid(packed);
            match axis {
                0 => pack_cuboid(16 - x2, y1, z1, 16 - x1, y2, z2, material),
                2 => pack_cuboid(x1, y1, 16 - z2, x2, y2, 16 - z1, material),
                _ => packed,
            }
        };
        for cuboid in &mut self.cuboids {
            *cuboid = flip_one(*cuboid);
        }
        // `BEBehaviorMicroblockSnowCover.RotateModel` with a flip axis drops
        // both snow lists; the caller exchanges to the uncovered block.
        self.clear_snow();
    }

    /// `BlockEntityMicroBlock.sideAlmostSolid[face]` as computed by
    /// `RebuildCuboidList`: at most 32 of the 256 edge voxels on that face
    /// are missing. Face order is N, E, S, W, U, D.
    pub fn side_almost_solid(&self, face: usize) -> bool {
        let grid = self.voxel_grid();
        let mut missing = 0;
        for a in 0..16usize {
            for b in 0..16usize {
                let (x, y, z) = match face {
                    0 => (a, b, 0),
                    1 => (15, b, a),
                    2 => (a, b, 15),
                    3 => (0, b, a),
                    4 => (a, 15, b),
                    _ => (a, 0, b),
                };
                if grid[x + z * 16 + y * 256] == 0 {
                    missing += 1;
                }
            }
        }
        missing <= 32
    }

    /// Drop all snow geometry (`SnowCuboids`/`GroundSnowCuboids.Clear()`).
    pub fn clear_snow(&mut self) {
        self.snow_cuboids = Some(Vec::new());
        self.ground_snow_cuboids = Some(Vec::new());
    }

    /// `BEBehaviorMicroblockSnowCover.buildSnowCuboids`, run from
    /// `RebuildCuboidList` after every voxel edit. `above` holds the voxel
    /// cuboids of a microblock directly above, if any. Like vanilla, the
    /// growth test reads the above-cuboids captured by the previous rebuild,
    /// and the fresh capture only happens when a top-layer cell starts a run.
    pub fn build_snow_cuboids(&mut self, above: Option<&[u32]>) {
        let grid = self.voxel_grid();
        let filled = |x: usize, y: usize, z: usize| grid[x + z * 16 + y * 256] != 0;
        let above_cache = self.above_cuboids_cache.clone().map(|list| {
            list.into_iter()
                .map(unpack_cuboid)
                .collect::<Vec<_>>()
        });
        let above_blocks = |x: usize, z: usize| {
            above_cache.as_ref().is_some_and(|list| {
                list.iter().any(|&(x1, y1, z1, x2, y2, z2, _)| {
                    let (x, z) = (x as u8, z as u8);
                    x >= x1 && x < x2 && 0 >= y1 && 0 < y2 && z >= z1 && z < z2
                })
            })
        };
        let mut visited = [[false; 16]; 16];
        let mut snow = Vec::new();
        let mut ground_snow = Vec::new();
        let mut new_above: Option<Vec<u32>> = None;
        for dy in (0..16usize).rev() {
            for dx in 0..16usize {
                for dz in 0..16usize {
                    if visited[dx][dz] {
                        continue;
                    }
                    let ground = dy == 0 && !filled(dx, dy, dz);
                    if !ground && !filled(dx, dy, dz) {
                        continue;
                    }
                    if dy == 15 && new_above.is_none() {
                        if let Some(above) = above {
                            new_above = Some(above.to_vec());
                        }
                    }
                    let (x1, z1) = (dx, dz);
                    let (mut x2, mut z2) = (dx, dz);
                    loop {
                        let mut grew = false;
                        // TrySnowableSurfaceGrowX
                        if x2 <= 15
                            && (z1..z2).all(|z| {
                                let z = z.min(15);
                                !above_blocks(x2, z)
                                    && filled(x2, dy, z) != ground
                                    && !visited[x2][z]
                                    && !(dy < 15 && filled(x2, dy + 1, z))
                            })
                        {
                            x2 += 1;
                            grew = true;
                        }
                        // TrySnowableSurfaceGrowZ
                        if z2 <= 15
                            && (x1..x2).all(|x| {
                                let x = x.min(15);
                                !above_blocks(x, z2)
                                    && filled(x, dy, z2) != ground
                                    && !visited[x][z2]
                                    && !(dy < 15 && filled(x, dy + 1, z2))
                            })
                        {
                            z2 += 1;
                            grew = true;
                        }
                        if !grew {
                            break;
                        }
                    }
                    if x2 == x1 || z2 == z1 {
                        continue;
                    }
                    for row in visited.iter_mut().take(x2).skip(x1) {
                        for cell in row.iter_mut().take(z2).skip(z1) {
                            *cell = true;
                        }
                    }
                    let packed = pack_cuboid(
                        x1 as u8,
                        dy as u8,
                        z1 as u8,
                        x2 as u8,
                        (dy + 1) as u8,
                        z2 as u8,
                        0,
                    );
                    if ground {
                        ground_snow.push(packed);
                    } else {
                        snow.push(packed);
                    }
                    break;
                }
            }
        }
        self.above_cuboids_cache = new_above;
        self.snow_cuboids = Some(snow);
        self.ground_snow_cuboids = Some(ground_snow);
    }

    pub fn rotate_model(&mut self, degrees: i32) {
        let degrees = ((degrees % 360) + 360) % 360;
        if degrees == 0 {
            return;
        }
        let mut grid = self.voxel_grid();
        for _ in 0..(degrees / 90) {
            let mut next = vec![0u8; VOLUME];
            for y in 0..16 {
                for z in 0..16 {
                    for x in 0..16 {
                        let value = grid[x + z * 16 + y * 256];
                        next[(16 - 1 - z) + x * 16 + y * 256] = value;
                    }
                }
            }
            grid = next;
        }
        self.cuboids = cuboids_from_grid(&grid);
        for list in [&mut self.snow_cuboids, &mut self.ground_snow_cuboids]
            .into_iter()
            .flatten()
        {
            for cuboid in list {
                *cuboid = rotate_cuboid_y(*cuboid, degrees);
            }
        }
        self.rotation = (self.rotation + degrees) % 360;
    }
}

fn rotate_cuboid_y(packed: u32, degrees: i32) -> u32 {
    let (mut x1, y1, mut z1, mut x2, y2, mut z2, material) = unpack_cuboid(packed);
    for _ in 0..(degrees.rem_euclid(360) / 90) {
        let next_x1 = 16 - z2;
        let next_z1 = x1;
        let next_x2 = 16 - z1;
        let next_z2 = x2;
        x1 = next_x1;
        z1 = next_z1;
        x2 = next_x2;
        z2 = next_z2;
    }
    pack_cuboid(x1, y1, z1, x2, y2, z2, material)
}

fn cuboids_from_grid(grid: &[u8]) -> Vec<u32> {
    let mut visited = vec![false; VOLUME];
    let mut cuboids = Vec::new();
    for x in 0..16usize {
        for y in 0..16usize {
            for z in 0..16usize {
                let index = x + z * 16 + y * 256;
                let material = grid[index];
                if material == 0 || visited[index] {
                    continue;
                }
                let mut x2 = x + 1;
                let mut y2 = y + 1;
                let mut z2 = z + 1;
                loop {
                    let mut grew = false;
                    if x2 < 16
                        && (y..y2).all(|yy| {
                            (z..z2).all(|zz| {
                                let i = x2 + zz * 16 + yy * 256;
                                !visited[i] && grid[i] == material
                            })
                        })
                    {
                        x2 += 1;
                        grew = true;
                    }
                    if y2 < 16
                        && (x..x2).all(|xx| {
                            (z..z2).all(|zz| {
                                let i = xx + zz * 16 + y2 * 256;
                                !visited[i] && grid[i] == material
                            })
                        })
                    {
                        y2 += 1;
                        grew = true;
                    }
                    if z2 < 16
                        && (x..x2).all(|xx| {
                            (y..y2).all(|yy| {
                                let i = xx + z2 * 16 + yy * 256;
                                !visited[i] && grid[i] == material
                            })
                        })
                    {
                        z2 += 1;
                        grew = true;
                    }
                    if !grew {
                        break;
                    }
                }
                for yy in y..y2 {
                    for zz in z..z2 {
                        for xx in x..x2 {
                            visited[xx + zz * 16 + yy * 256] = true;
                        }
                    }
                }
                cuboids.push(pack_cuboid(
                    x as u8,
                    y as u8,
                    z as u8,
                    x2 as u8,
                    y2 as u8,
                    z2 as u8,
                    material - 1,
                ));
            }
        }
    }
    cuboids
}

fn byte_attr(tree: &Tree, key: &str) -> Option<u8> {
    tree.iter().find_map(|(name, value)| {
        if name != key {
            return None;
        }
        match value {
            Attr::ByteArray(bytes) => bytes.first().copied(),
            Attr::Int(value) => Some(*value as u8),
            _ => None,
        }
    })
}

/// Build the client block-entity packet for a chiseled block.
pub fn block_entity(pos: (i32, i32, i32), classname: &str, state: &MicroblockState) -> proto::BlockEntity {
    let mut tree = vec![
        ("posx".to_string(), Attr::Int(pos.0)),
        ("posy".to_string(), Attr::Int(pos.1)),
        ("posz".to_string(), Attr::Int(pos.2)),
        (
            "blockCode".to_string(),
            Attr::Str(String::new()),
        ),
    ];
    tree.extend(state.to_tree());
    proto::BlockEntity {
        pos_x: Some(pos.0),
        pos_y: Some(pos.1),
        pos_z: Some(pos.2),
        classname: Some(classname.to_string()),
        data: Some(treeattr::encode(&tree)),
    }
}

#[allow(dead_code)]
fn stack_attr(data: Option<&[u8]>) -> Option<ItemStackAttr> {
    data.and_then(|data| treeattr::decode(data).ok())
        .and_then(|(tree, _)| {
            tree.into_iter().find_map(|(key, value)| match (key.as_str(), value) {
                ("itemstack", Attr::ItemStack(stack)) => stack,
                _ => None,
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_cube_round_trips_and_collides() {
        let state = MicroblockState {
            cuboids: vec![FULL_CUBE],
            materials: vec![123],
            ..Default::default()
        };
        let boxes = state.collision_boxes();
        assert_eq!(boxes.len(), 1);
        assert!((boxes[0].x2 - 1.0).abs() < 1e-9);
        let stack = state.drop_item_stack(456);
        let restored = MicroblockState::from_item_stack(&stack, 123).unwrap();
        assert_eq!(restored.cuboids, vec![FULL_CUBE]);
        assert_eq!(restored.materials, vec![123]);
    }

    #[test]
    fn voxel_edits_rebuild_into_merged_cuboids() {
        let mut state = MicroblockState {
            cuboids: vec![FULL_CUBE],
            materials: vec![1],
            avail_quantities: Some(vec![4096]),
            ..Default::default()
        };
        assert!(state.set_voxel((0, 0, 0), false, 0, 8));
        let volume = state.volume_rel();
        assert!((volume - 0.875).abs() < 1e-9, "volume={volume}");
        let boxes = state.collision_boxes();
        assert!(!boxes.is_empty());
        assert!(boxes.iter().all(|b| b.x2 <= 1.0 && b.y2 <= 1.0 && b.z2 <= 1.0));
    }

    #[test]
    fn rotation_swaps_x_and_z() {
        let mut state = MicroblockState {
            cuboids: vec![pack_cuboid(0, 0, 0, 1, 16, 2, 0)],
            materials: vec![1],
            ..Default::default()
        };
        state.rotate_model(90);
        let (x1, _, z1, x2, _, z2, _) = unpack_cuboid(state.cuboids[0]);
        assert_eq!((x1, z1, x2, z2), (14, 0, 16, 1));
        assert_eq!(state.rotation, 90);
    }
    #[test]
    fn flip_mirrors_cuboids_across_x_and_z() {
        let mut state = MicroblockState {
            cuboids: vec![pack_cuboid(0, 0, 0, 4, 16, 8, 2)],
            materials: vec![1],
            ..Default::default()
        };
        state.flip(0);
        assert_eq!(unpack_cuboid(state.cuboids[0]), (12, 0, 0, 16, 16, 8, 2));
        state.flip(2);
        assert_eq!(unpack_cuboid(state.cuboids[0]), (12, 0, 8, 16, 16, 16, 2));
    }

    #[test]
    fn snow_cuboids_round_trip_rotate_and_clear_on_flip() {
        let mut state = MicroblockState {
            cuboids: vec![pack_cuboid(0, 0, 0, 4, 16, 8, 0)],
            materials: vec![1],
            snow_cuboids: Some(vec![pack_cuboid(0, 8, 0, 16, 16, 16, 0)]),
            ground_snow_cuboids: Some(vec![pack_cuboid(4, 0, 0, 16, 1, 16, 0)]),
            ..Default::default()
        };
        let tree = state.to_tree();
        let restored = MicroblockState::from_tree(&tree, 1).unwrap();
        assert_eq!(restored.snow_cuboids, state.snow_cuboids);
        assert_eq!(restored.ground_snow_cuboids, state.ground_snow_cuboids);
        let dropped = state.drop_item_stack(1);
        let (dropped_tree, _) = treeattr::decode(dropped.attributes.as_deref().unwrap()).unwrap();
        assert!(dropped_tree
            .iter()
            .all(|(key, _)| key != "snowcuboids" && key != "groundSnowCuboids"));
        state.rotate_model(90);
        assert_eq!(
            unpack_cuboid(state.snow_cuboids.as_ref().unwrap()[0]),
            (0, 8, 0, 16, 16, 16, 0)
        );
        assert_eq!(
            unpack_cuboid(state.ground_snow_cuboids.as_ref().unwrap()[0]),
            (0, 0, 4, 16, 1, 16, 0)
        );
        state.flip(0);
        assert_eq!(state.snow_cuboids.as_deref(), Some(&[][..]));
        assert_eq!(state.ground_snow_cuboids.as_deref(), Some(&[][..]));
        // Empty lists are not written.
        assert!(state
            .to_tree()
            .iter()
            .all(|(key, _)| key != "snowcuboids" && key != "groundSnowCuboids"));
    }

    #[test]
    fn build_snow_cuboids_matches_vanilla_greedy_scan() {
        // A half slab (y 0..8) over the west half of the block.
        let mut state = MicroblockState {
            cuboids: vec![pack_cuboid(0, 0, 0, 8, 8, 16, 0)],
            materials: vec![1],
            ..Default::default()
        };
        state.build_snow_cuboids(None);
        // The slab top layer is one snow run, the empty east bottom layer is
        // ground snow.
        let snow: Vec<_> = state
            .snow_cuboids
            .as_ref()
            .unwrap()
            .iter()
            .map(|packed| unpack_cuboid(*packed))
            .collect();
        assert_eq!(snow, vec![(0, 7, 0, 8, 8, 16, 0)]);
        let ground: Vec<_> = state
            .ground_snow_cuboids
            .as_ref()
            .unwrap()
            .iter()
            .map(|packed| unpack_cuboid(*packed))
            .collect();
        assert_eq!(ground, vec![(8, 0, 0, 16, 1, 16, 0)]);

        // A full cube is one top cuboid; nothing reaches the ground.
        let mut cube = MicroblockState::full_cube(1);
        cube.build_snow_cuboids(None);
        assert_eq!(
            cube.snow_cuboids
                .as_ref()
                .unwrap()
                .iter()
                .map(|packed| unpack_cuboid(*packed))
                .collect::<Vec<_>>(),
            vec![(0, 15, 0, 16, 16, 16, 0)]
        );
        assert!(cube.ground_snow_cuboids.as_ref().unwrap().is_empty());

        // The above-cuboid cache only takes effect from the next rebuild.
        let above = [pack_cuboid(0, 0, 0, 16, 4, 8, 0)];
        cube.build_snow_cuboids(Some(&above));
        assert_eq!(cube.snow_cuboids.as_ref().unwrap().len(), 1);
        cube.build_snow_cuboids(Some(&above));
        let covered: Vec<_> = cube
            .snow_cuboids
            .as_ref()
            .unwrap()
            .iter()
            .map(|packed| unpack_cuboid(*packed))
            .collect();
        // The start cell (0,0) still begins a run, but no growth passes
        // under the above shape; the run is abandoned at zero width and the
        // free half z 8..16 forms the next cuboid.
        assert!(covered.iter().all(|c| c.2 >= 8 || c.5 <= 8));
    }

}
