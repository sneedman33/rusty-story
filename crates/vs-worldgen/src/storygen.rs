//! Deterministic selection of vanilla story-structure locations.
//!
//! This ports `GenStoryStructures.DetermineStoryStructures` /
//! `TryAddStoryLocation`. It does not generate the story schematics or the
//! forced landform/climate; it only computes the persisted `StoryLocation`
//! entries that later worldgen passes use as blockers.

use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;

use crate::climate::descale_temperature;
use crate::landforms::Landforms;
use crate::noise::LcgRandom;
use crate::story::StoryLocation;
use crate::storyforce::{ClimateForce, LandformForce};
use crate::structures::load_structure_schematics_with;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldGenStoryStructuresConfigJson {
    #[serde(default)]
    pub schematic_y_offsets: HashMap<String, i32>,
    #[serde(default)]
    pub structures: Vec<WorldGenStoryStructureJson>,
    #[serde(default)]
    pub rocktype_remap_groups: HashMap<String, HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldGenStoryStructureJson {
    pub code: String,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub schematics: Vec<String>,
    #[serde(default)]
    pub placement: String,
    #[serde(default)]
    pub depends_on_structure: Option<String>,
    #[serde(default)]
    pub min_spawn_dist_x: i32,
    #[serde(default)]
    pub max_spawn_dist_x: i32,
    #[serde(default)]
    pub min_spawn_dist_z: i32,
    #[serde(default)]
    pub max_spawn_dist_z: i32,
    #[serde(default)]
    pub landform_radius: i32,
    #[serde(default)]
    pub generation_radius: Option<i32>,
    #[serde(default)]
    pub require_landform: Option<String>,
    #[serde(default)]
    pub force_rain: Option<i32>,
    #[serde(default)]
    pub force_temperature: Option<i32>,
    #[serde(default, alias = "UseWorldgenHeight")]
    pub use_worldgen_height: bool,
    #[serde(default)]
    pub disable_surface_terrain_blending: bool,
    #[serde(default)]
    pub generate_grass: bool,
    #[serde(default)]
    pub rock_type_remap_group: Option<String>,
    #[serde(default, alias = "replacewithblocklayers")]
    pub replace_with_blocklayers: Vec<String>,
    #[serde(default)]
    pub skip_generation_categories: HashMap<String, i32>,
}

/// Vanilla `ModStdWorldGen` category hash constants, used by
/// `WorldGenStoryStructure.Init`.
pub fn category_hash(name: &str) -> Option<i32> {
    Some(match name.to_ascii_lowercase().as_str() {
        "structures" => -1_202_452_250,
        "patches" => 495_251_266,
        "caves" => -770_324_725,
        "trees" => 805_820_457,
        "shrubs" => 1_131_266_453,
        "hotsprings" => 1_856_265_688,
        "rivulets" => 398_589_745,
        "stalag" => 64_972_230,
        "ponds" => 767_436_949,
        "creatures" => -557_608_666,
        "storypatches" => -1_346_290_283,
        _ => return None,
    })
}

struct PreparedStoryStructure {
    config: WorldGenStoryStructureJson,
    size: (i32, i32, i32),
    offset_y: i32,
    skip_flags: HashMap<i32, i32>,
}

impl PreparedStoryStructure {
    fn new(
        config: WorldGenStoryStructureJson,
        assets_root: &Path,
        offsets: &HashMap<String, i32>,
    ) -> Self {
        let mut size = (1, 1, 1);
        let mut offset_y = 0;
        if let Some(pattern) = config.schematics.first() {
            if let Ok(loaded) = load_structure_schematics_with(
                assets_root,
                pattern,
                crate::schematic::is_fluid_code,
            ) {
                if let Some((path, schematic)) = loaded.first() {
                    size = (schematic.size_x, schematic.size_y, schematic.size_z);
                    let key = path.trim_end_matches(".json").to_string();
                    offset_y = offsets.get(&key).copied().unwrap_or(0);
                }
            }
        }
        let skip_flags = config
            .skip_generation_categories
            .iter()
            .filter_map(|(name, radius)| Some((category_hash(name)?, *radius)))
            .collect();
        Self {
            config,
            size,
            offset_y,
            skip_flags,
        }
    }

    fn is_underground(&self) -> bool {
        self.config.placement.eq_ignore_ascii_case("underground")
    }

    fn try_add(
        &self,
        rng: &mut LcgRandom,
        spawn_center: (i32, i32),
        locations: &HashMap<String, StoryLocation>,
        sea_level: i32,
    ) -> Option<StoryLocation> {
        let depends_on = self.config.depends_on_structure.as_deref()?;
        let (base, dir_x) = if depends_on == "spawn" {
            let dir_x = if !(rng.next_float() > 0.5) { 1 } else { -1 };
            (spawn_center, dir_x)
        } else {
            let dependent = locations.get(depends_on)?;
            ((dependent.center.0, dependent.center.2), dependent.dir_x)
        };
        let dir_z = if !(rng.next_float() > 0.5) { 1 } else { -1 };
        let distance_x = self.config.min_spawn_dist_x
            + rng.next_int(self.config.max_spawn_dist_x + 1 - self.config.min_spawn_dist_x);
        let distance_z = self.config.min_spawn_dist_z
            + rng.next_int(self.config.max_spawn_dist_z + 1 - self.config.min_spawn_dist_z);
        let y = if self.is_underground() {
            1
        } else {
            sea_level + self.offset_y
        };
        let center = (base.0 + distance_x * dir_x, y, base.1 + distance_z * dir_z);
        let min_x = center.0 - self.size.0 / 2;
        let min_z = center.2 - self.size.2 / 2;
        let location = (
            (min_x, y, min_z),
            (min_x + self.size.0, y + self.size.1, min_z + self.size.2),
        );
        Some(StoryLocation::new(
            self.config.code.clone(),
            center,
            location,
            self.config.landform_radius,
            self.config.generation_radius,
            dir_x,
            self.skip_flags.clone(),
        ))
    }
}

/// Generate the story locations in config order.
pub fn generate_story_locations(
    config: &WorldGenStoryStructuresConfigJson,
    assets_root: &Path,
    seed: i64,
    map_size_x: i32,
    map_size_z: i32,
    sea_level: i32,
) -> Vec<StoryLocation> {
    let prepared: Vec<PreparedStoryStructure> = config
        .structures
        .iter()
        .cloned()
        .map(|structure| {
            PreparedStoryStructure::new(structure, assets_root, &config.schematic_y_offsets)
        })
        .collect();
    let spawn_center = (map_size_x / 2, map_size_z / 2);
    let mut rng = LcgRandom::new(seed + 1095);
    let mut by_code: HashMap<String, StoryLocation> = HashMap::new();
    let mut ordered = Vec::new();
    for (index, structure) in prepared.iter().enumerate() {
        rng.set_world_seed(seed + 1095 + index as i64);
        let Some(location) = structure.try_add(&mut rng, spawn_center, &by_code, sea_level) else {
            continue;
        };
        by_code.insert(location.code.clone(), location.clone());
        ordered.push(location);
    }
    ordered
}

/// Build the `GenMaps` force windows for the generated story locations.
pub fn build_story_forces(
    config: &WorldGenStoryStructuresConfigJson,
    locations: &[StoryLocation],
    landforms: &Landforms,
) -> (Vec<LandformForce>, Vec<ClimateForce>) {
    let by_code: HashMap<&str, &StoryLocation> = locations
        .iter()
        .map(|location| (location.code.as_str(), location))
        .collect();
    let mut landform_forces = Vec::new();
    let mut climate_forces = Vec::new();
    for structure in &config.structures {
        let Some(location) = by_code.get(structure.code.as_str()) else {
            continue;
        };
        if let Some(code) = &structure.require_landform {
            if let Some(index) = landforms.index_of_code(code) {
                landform_forces.push(LandformForce {
                    center: (location.center.0, location.center.2),
                    radius: structure.landform_radius,
                    landform_index: index,
                });
            }
        }
        if structure.force_rain.is_some() || structure.force_temperature.is_some() {
            let rain = structure.force_rain.unwrap_or(0).clamp(0, 255);
            let temperature = descale_temperature(structure.force_temperature.unwrap_or(0) as f32);
            climate_forces.push(ClimateForce {
                center: (location.center.0, location.center.2),
                radius: structure.landform_radius,
                climate: (temperature << 16) | (rain << 8),
            });
        }
    }
    (landform_forces, climate_forces)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_hashes_match_vanilla() {
        assert_eq!(category_hash("patches"), Some(495_251_266));
        assert_eq!(category_hash("trees"), Some(805_820_457));
        assert_eq!(category_hash("hotsprings"), Some(1_856_265_688));
        assert_eq!(category_hash("unknown"), None);
    }

    #[test]
    fn dependent_locations_use_parent_center() {
        let assets = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets"));
        let config = WorldGenStoryStructuresConfigJson {
            schematic_y_offsets: HashMap::new(),
            rocktype_remap_groups: HashMap::new(),
            structures: vec![
                WorldGenStoryStructureJson {
                    code: "first".to_string(),
                    schematics: vec!["story/raentrance-mid-h3-1".to_string()],
                    placement: "underground".to_string(),
                    depends_on_structure: Some("spawn".to_string()),
                    min_spawn_dist_x: 0,
                    max_spawn_dist_x: 10,
                    min_spawn_dist_z: 0,
                    max_spawn_dist_z: 10,
                    ..empty_structure()
                },
                WorldGenStoryStructureJson {
                    code: "second".to_string(),
                    schematics: vec!["story/raentrance-mid-h3-1".to_string()],
                    placement: "underground".to_string(),
                    depends_on_structure: Some("first".to_string()),
                    min_spawn_dist_x: 0,
                    max_spawn_dist_x: 10,
                    min_spawn_dist_z: 0,
                    max_spawn_dist_z: 10,
                    ..empty_structure()
                },
            ],
        };
        let locations = generate_story_locations(&config, assets, 1234, 1000, 1000, 110);
        assert_eq!(locations.len(), 2);
        assert!(locations[0].center.0.abs_diff(500) <= 10);
        assert!(locations[0].center.2.abs_diff(500) <= 10);
        assert!(locations[1].center.0.abs_diff(locations[0].center.0) <= 10);
        assert!(locations[1].center.2.abs_diff(locations[0].center.2) <= 10);
        assert_eq!(locations[0].center.1, 1);
    }

    #[test]
    fn story_config_accepts_vanilla_key_aliases() {
        let config: WorldGenStoryStructuresConfigJson = serde_json::from_str(
            r#"{
                "schematicYOffsets": {"story/lazaret": 7},
                "structures": [{
                    "code": "lazaret",
                    "placement": "SurfaceRuin",
                    "schematics": ["story/lazaret"],
                    "UseWorldgenHeight": true,
                    "replacewithblocklayers": ["soil-low-normal", "packeddirt"],
                    "rockTypeRemapGroup": "underground",
                    "skipGenerationCategories": {"patches": 10}
                }]
            }"#,
        )
        .unwrap();
        let structure = &config.structures[0];
        assert!(structure.use_worldgen_height);
        assert_eq!(
            structure.replace_with_blocklayers,
            vec!["soil-low-normal".to_string(), "packeddirt".to_string()]
        );
        assert_eq!(
            structure.rock_type_remap_group.as_deref(),
            Some("underground")
        );
        assert_eq!(
            structure.skip_generation_categories.get("patches"),
            Some(&10)
        );
    }

    #[test]
    fn builds_landform_and_climate_forces() {
        let landforms = Landforms::vanilla(256);
        let location = StoryLocation::new(
            "test".to_string(),
            (100, 1, 100),
            ((90, 1, 90), (110, 20, 110)),
            50,
            None,
            1,
            HashMap::new(),
        );
        let config = WorldGenStoryStructuresConfigJson {
            schematic_y_offsets: HashMap::new(),
            rocktype_remap_groups: HashMap::new(),
            structures: vec![WorldGenStoryStructureJson {
                code: "test".to_string(),
                schematics: Vec::new(),
                placement: "surface".to_string(),
                depends_on_structure: Some("spawn".to_string()),
                landform_radius: 50,
                require_landform: Some("veryflat".to_string()),
                force_rain: Some(134),
                force_temperature: Some(10),
                ..empty_structure()
            }],
        };
        let (landform, climate) = build_story_forces(&config, &[location], &landforms);
        assert_eq!(landform.len(), 1);
        assert_eq!(landform[0].center, (100, 100));
        assert_eq!(landform[0].landform_index, 24);
        assert_eq!(climate.len(), 1);
        assert_eq!((climate[0].climate >> 8) & 0xFF, 134);
        assert_eq!((climate[0].climate >> 16) & 0xFF, descale_temperature(10.0));
    }

    fn empty_structure() -> WorldGenStoryStructureJson {
        WorldGenStoryStructureJson {
            code: String::new(),
            group: None,
            schematics: Vec::new(),
            placement: String::new(),
            depends_on_structure: None,
            min_spawn_dist_x: 0,
            max_spawn_dist_x: 0,
            min_spawn_dist_z: 0,
            max_spawn_dist_z: 0,
            landform_radius: 0,
            generation_radius: None,
            require_landform: None,
            force_rain: None,
            force_temperature: None,
            use_worldgen_height: false,
            disable_surface_terrain_blending: false,
            generate_grass: false,
            rock_type_remap_group: None,
            replace_with_blocklayers: Vec::new(),
            skip_generation_categories: HashMap::new(),
        }
    }
}
