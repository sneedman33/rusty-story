//! Vanilla story-structure location queries.
//!
//! Story locations are persisted by `GenStoryStructures` and used as blockers
//! by worldgen passes such as `GenDungeons`, `GenRivulets`,
//! `GenVegetationAndPatches` and `GenHotSprings`. This module ports the query
//! rules without generating the story structures themselves.

use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct StoryLocation {
    pub code: String,
    pub center: (i32, i32, i32),
    pub location: ((i32, i32, i32), (i32, i32, i32)),
    pub landform_radius: i32,
    pub generation_radius: Option<i32>,
    /// `StoryStructureLocation.DirX`; dependent locations reuse their parent's
    /// horizontal direction in vanilla.
    pub dir_x: i32,
    pub skip_generation_flags: HashMap<i32, i32>,
    /// `MaxSkipGenerationRadiusSq` from vanilla `StoryStructures.GenCache`.
    pub max_skip_generation_radius_sq: i32,
    /// `StoryStructureLocation.SchematicsSpawned`: story-location structures
    /// placed so far, per structure group.
    pub schematics_spawned: HashMap<String, i32>,
}

impl StoryLocation {
    pub fn new(
        code: String,
        center: (i32, i32, i32),
        location: ((i32, i32, i32), (i32, i32, i32)),
        landform_radius: i32,
        generation_radius: Option<i32>,
        dir_x: i32,
        skip_generation_flags: HashMap<i32, i32>,
    ) -> Self {
        let max_radius = skip_generation_flags.values().copied().max().unwrap_or(0);
        Self {
            code,
            center,
            location,
            landform_radius,
            generation_radius,
            dir_x,
            skip_generation_flags,
            max_skip_generation_radius_sq: max_radius * max_radius,
            schematics_spawned: HashMap::new(),
        }
    }

    /// `Cuboidi.FastCenter`.
    pub fn fast_center(&self) -> (i32, i32, i32) {
        (
            (self.location.0 .0 + self.location.1 .0) / 2,
            (self.location.0 .1 + self.location.1 .1) / 2,
            (self.location.0 .2 + self.location.1 .2) / 2,
        )
    }

    fn contains_horizontally(&self, x: i32, z: i32) -> bool {
        x >= self.location.0 .0
            && x < self.location.1 .0
            && z >= self.location.0 .2
            && z < self.location.1 .2
    }

    fn intersects_rect(&self, x1: i32, z1: i32, x2: i32, z2: i32) -> bool {
        !(x2 <= self.location.0 .0
            || x1 >= self.location.1 .0
            || z2 <= self.location.0 .2
            || z1 >= self.location.1 .2)
    }

    fn max_skip_radius_sq(&self) -> i32 {
        self.max_skip_generation_radius_sq
    }
}

/// `StoryStructures.GetBlockingStructureAt(x, z, category, locations)`.
pub fn get_blocking_structure_at<'a>(
    locations: &'a [StoryLocation],
    x: i32,
    z: i32,
    category: i32,
) -> Option<&'a StoryLocation> {
    for location in locations {
        let check_radius = if category == -1 {
            Some(location.landform_radius)
        } else {
            location.skip_generation_flags.get(&category).copied()
        };
        let Some(check_radius) = check_radius else {
            continue;
        };
        if check_radius == 0 && location.contains_horizontally(x, z) {
            return Some(location);
        }
        let dx = location.center.0 - x;
        let dz = location.center.2 - z;
        if check_radius > 0 && dx * dx + dz * dz < check_radius * check_radius {
            return Some(location);
        }
    }
    None
}

/// `GenStoryStructures.PreventPlacementBroadlyAt` near-structure selection.
///
/// The returned slice contains every story location whose cuboid intersects
/// the 3x3 chunk rectangle or whose fast centre is within the location's
/// `MaxSkipGenerationRadiusSq` of the chunk corner.
pub fn near_structures_at(
    locations: &[StoryLocation],
    chunk_x: i32,
    chunk_z: i32,
) -> Vec<StoryLocation> {
    let x1 = (chunk_x - 1) * 32;
    let z1 = (chunk_z - 1) * 32;
    let x2 = (chunk_x + 2) * 32;
    let z2 = (chunk_z + 2) * 32;
    let cx = chunk_x * 32;
    let cz = chunk_z * 32;
    let mut near = Vec::new();
    for location in locations {
        if location.intersects_rect(x1, z1, x2, z2) {
            near.push(location.clone());
            continue;
        }
        let center = location.fast_center();
        let dx = (center.0 as i64 - cx as i64) as f64;
        let dy = center.1 as f64;
        let dz = (center.2 as i64 - cz as i64) as f64;
        if dx * dx + dy * dy + dz * dz < location.max_skip_radius_sq() as f64 {
            near.push(location.clone());
        }
    }
    near
}

/// `GenStoryStructures.PreventPlacementAt` over a precomputed near list.
pub fn prevent_placement_at(near: &[StoryLocation], x: i32, z: i32, category: i32) -> bool {
    get_blocking_structure_at(near, x, z, category).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location() -> StoryLocation {
        let mut flags = HashMap::new();
        flags.insert(5, 50);
        StoryLocation::new(
            "test".to_string(),
            (110, 65, 110),
            ((100, 50, 100), (120, 80, 120)),
            0,
            None,
            1,
            flags,
        )
    }

    #[test]
    fn blocking_structure_uses_cuboid_and_radius() {
        let locations = vec![location()];
        assert!(get_blocking_structure_at(&locations, 110, 110, -1).is_some());
        assert!(get_blocking_structure_at(&locations, 99, 110, -1).is_none());
        assert!(get_blocking_structure_at(&locations, 150, 110, 5).is_some());
        assert!(get_blocking_structure_at(&locations, 170, 110, 5).is_none());
        assert!(get_blocking_structure_at(&locations, 150, 110, 6).is_none());
    }

    #[test]
    fn near_structures_uses_rect_and_skip_radius() {
        let mut flags = HashMap::new();
        flags.insert(5, 200);
        let far = StoryLocation::new(
            "far".to_string(),
            (500, 0, 500),
            ((490, 0, 490), (510, 10, 510)),
            0,
            None,
            1,
            flags,
        );
        let locations = vec![location(), far];
        // Chunk 3/3 covers x/z 96..128, so the first cuboid intersects it.
        assert_eq!(near_structures_at(&locations, 3, 3).len(), 1);
        // Chunk 14/14 is outside both cuboids but within the far radius.
        assert_eq!(near_structures_at(&locations, 14, 14).len(), 1);
        assert_eq!(near_structures_at(&locations, 40, 40).len(), 0);
    }
}
