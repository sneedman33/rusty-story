//! Placement of story-structure schematics during the Vegetation pass.
//!
//! Ports `GenStoryStructures.OnChunkColumnGen` and the parts of
//! `BlockSchematicPartial.PlacePartial` that story structures use. The
//! deterministic location selection lives in [`crate::storygen`].

use std::collections::HashMap;
use std::path::Path;

use crate::blocklayers::{BlockLayerConfigJson, BlockLayerGenerator, BlockRegistry};
use crate::noise::LcgRandom;
use crate::schematic::{BlockSchematic, PartialPlacement, SchematicMetaBlocks};
use crate::story::StoryLocation;
use crate::storygen::{WorldGenStoryStructureJson, WorldGenStoryStructuresConfigJson};
use crate::structuregen::resolve_remap_patterns;
use crate::structures::{load_structure_schematics_with, WorldGenStructuresConfigJson};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoryPlacement {
    SurfaceRuin,
    Surface,
    Underwater,
    Underground,
    ShallowWater,
}

impl StoryPlacement {
    fn parse(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "surface" => Self::Surface,
            "underwater" => Self::Underwater,
            "underground" => Self::Underground,
            "shallowwater" | "shallow_water" => Self::ShallowWater,
            _ => Self::SurfaceRuin,
        }
    }

    /// `EnumStructurePlacement <= Surface` as used by the story placement
    /// heights and heightmap update.
    fn at_sea_level(self) -> bool {
        matches!(self, Self::SurfaceRuin | Self::Surface)
    }
}

struct PreparedStory {
    code: String,
    group: Option<String>,
    placement: StoryPlacement,
    use_worldgen_height: bool,
    disable_surface_blending: bool,
    generate_grass: bool,
    schematic: BlockSchematic,
    offset_y: i32,
    replace_with_blocklayers: Vec<i32>,
    remaps: Option<HashMap<i32, HashMap<i32, i32>>>,
    location: StoryLocation,
    worldgen_height: Option<i32>,
    rock_block_id: Option<i32>,
}

/// Story-structure placement state for a whole world.
pub struct StoryGen {
    structures: Vec<PreparedStory>,
    meta: SchematicMetaBlocks,
    block_layers: BlockLayerGenerator,
    seed: i64,
}

impl StoryGen {
    /// Resolve every configured story structure against its persisted or
    /// freshly generated location.
    pub fn new(
        config: &WorldGenStoryStructuresConfigJson,
        locations: &[StoryLocation],
        assets_root: &Path,
        registry: &dyn BlockRegistry,
        rock_types: &[(String, i32)],
        seed: i64,
        block_layer_config: &BlockLayerConfigJson,
    ) -> Self {
        let meta = SchematicMetaBlocks {
            filler: registry.id("meta-filler").unwrap_or(0),
            pathway: registry.id("meta-pathway").unwrap_or(0),
            underground: registry.id("meta-underground").unwrap_or(0),
            aboveground: registry.id("meta-aboveground").unwrap_or(0),
            connector: registry.id("meta-connector").unwrap_or(0),
        };
        let remap_base = WorldGenStructuresConfigJson {
            chance_multiplier: 1.0,
            structures: Vec::new(),
            schematic_y_offsets: HashMap::new(),
            rocktype_remap_groups: config.rocktype_remap_groups.clone(),
        };
        let by_code: HashMap<&str, &StoryLocation> = locations
            .iter()
            .map(|location| (location.code.as_str(), location))
            .collect();
        let mut structures = Vec::new();
        for structure in &config.structures {
            let Some(location) = by_code.get(structure.code.as_str()) else {
                continue;
            };
            let Some(prepared) = prepare_structure(
                structure,
                location,
                assets_root,
                registry,
                rock_types,
                &remap_base,
                &config.schematic_y_offsets,
            ) else {
                continue;
            };
            structures.push(prepared);
        }
        Self {
            structures,
            meta,
            block_layers: BlockLayerGenerator::new(block_layer_config, seed, registry),
            seed,
        }
    }

    /// Disable the story grass pass (reference harnesses that start from a
    /// final official chunk dump have no authoritative block-layer RNG state).
    pub fn disable_grass(&mut self) {
        for structure in &mut self.structures {
            structure.generate_grass = false;
        }
    }

    pub fn schematic_size(&self, code: &str) -> Option<(i32, i32, i32)> {
        self.structures
            .iter()
            .find(|structure| structure.code == code)
            .map(|structure| {
                (
                    structure.schematic.size_x,
                    structure.schematic.size_y,
                    structure.schematic.size_z,
                )
            })
    }

    pub fn codes(&self) -> Vec<&str> {
        self.structures
            .iter()
            .map(|structure| structure.code.as_str())
            .collect()
    }

    pub fn location(&self, code: &str) -> Option<&StoryLocation> {
        self.structures
            .iter()
            .find(|structure| structure.code == code)
            .map(|structure| &structure.location)
    }

    /// Rock block chosen for a story structure, as persisted in
    /// `StoryStructureLocation.RockBlockCode`.
    pub fn rock_block_code(&self, code: &str, registry: &dyn BlockRegistry) -> Option<String> {
        let id = self
            .structures
            .iter()
            .find(|structure| structure.code == code)?
            .rock_block_id?;
        registry.code(id).map(|code| code.to_string())
    }

    /// Seed the persisted worldgen height before placement. Used by reference
    /// harnesses when the official world already generated the structure.
    pub fn set_worldgen_height(&mut self, code: &str, height: i32) {
        if let Some(structure) = self
            .structures
            .iter_mut()
            .find(|structure| structure.code == code)
        {
            structure.worldgen_height = Some(height);
        }
    }

    /// Seed the persisted rock choice before placement. Used by reference
    /// harnesses when the official world already generated the structure.
    pub fn set_rock_block(&mut self, code: &str, id: i32) {
        if let Some(structure) = self
            .structures
            .iter_mut()
            .find(|structure| structure.code == code)
        {
            structure.rock_block_id = Some(id);
        }
    }

    /// Run story placement for one chunk column. Returns the number of
    /// schematic blocks placed in this chunk.
    pub fn place_chunk(
        &mut self,
        world: &mut crate::generator::ColumnWorld<'_>,
        chunk_x: i32,
        chunk_z: i32,
    ) -> usize {
        let mut placed = 0;
        for structure in &mut self.structures {
            let (x1, y1, z1) = structure.location.location.0;
            let (x2, _y2, z2) = structure.location.location.1;
            if x2 <= chunk_x * 32
                || x1 >= chunk_x * 32 + 32
                || z2 <= chunk_z * 32
                || z1 >= chunk_z * 32 + 32
            {
                continue;
            }
            let mut start_y = y1;
            if structure.use_worldgen_height {
                let height = *structure
                    .worldgen_height
                    .get_or_insert_with(|| sample_worldgen_height(world, chunk_x, chunk_z, x1, z1));
                start_y = height + structure.offset_y;
            } else if structure.placement == StoryPlacement::SurfaceRuin {
                let height = *structure
                    .worldgen_height
                    .get_or_insert_with(|| sample_worldgen_height(world, chunk_x, chunk_z, x1, z1));
                start_y = height - structure.schematic.size_y + structure.offset_y;
            } else if structure.placement == StoryPlacement::Surface {
                start_y = world.sea_level + structure.offset_y;
            }

            if structure.remaps.is_some() && structure.rock_block_id.is_none() {
                structure.rock_block_id =
                    sample_rock_block(world, chunk_x, chunk_z, structure, start_y, self.seed);
            }
            let rock_block_id = structure
                .rock_block_id
                .unwrap_or_else(|| world.top_rock_id(chunk_x * 32 + 15, chunk_z * 32 + 15));
            let climate = world.climate_corners(chunk_x, chunk_z);
            let options = PartialPlacement {
                chunk_x,
                chunk_z,
                start: (x1, start_y, z1),
                surface_ruin: structure.placement == StoryPlacement::SurfaceRuin,
                surface: structure.placement == StoryPlacement::Surface,
                replace_meta: true,
                remaps: structure.remaps.as_ref(),
                replace_with_blocklayers: &structure.replace_with_blocklayers,
                rock_block_id,
                disable_surface_blending: structure.disable_surface_blending,
                climate,
                layers: &self.block_layers,
            };
            let count = structure
                .schematic
                .place_partial(world, &self.meta, &options);
            placed += count;
            if count > 0 && structure.placement.at_sea_level() {
                world.update_worldgen_heightmap(chunk_x, chunk_z);
            }
            if count > 0 && structure.generate_grass {
                world.generate_story_grass(&self.block_layers, chunk_x, chunk_z);
            }
        }
        placed
    }
}

fn prepare_structure(
    config: &WorldGenStoryStructureJson,
    location: &StoryLocation,
    assets_root: &Path,
    registry: &dyn BlockRegistry,
    rock_types: &[(String, i32)],
    remap_base: &WorldGenStructuresConfigJson,
    offsets: &HashMap<String, i32>,
) -> Option<PreparedStory> {
    let pattern = config.schematics.first()?;
    let loaded = load_structure_schematics_with(assets_root, pattern, |code| {
        let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
        registry
            .id(path)
            .map(|id| registry.for_fluid_layer(id))
            .unwrap_or(false)
    })
    .ok()?;
    // Take ownership of the loaded schematic instead of cloning it: the big
    // story schematics are hundreds of megabytes when parsed, and the clone
    // doubled the transient peak during server start.
    let (path, schematic) = loaded.into_iter().next()?;
    let key = path.trim_end_matches(".json");
    let offset_y = offsets
        .get(key)
        .copied()
        .or_else(|| {
            offsets
                .get(&format!("story/{}", key.trim_start_matches("story/")))
                .copied()
        })
        .unwrap_or(0);
    let replace_with_blocklayers = config
        .replace_with_blocklayers
        .iter()
        .filter_map(|code| {
            let path = code.split_once(':').map(|(_, p)| p).unwrap_or(code);
            registry.id(path)
        })
        .collect();
    let remaps = resolve_remap_patterns(
        config.rock_type_remap_group.as_deref(),
        &HashMap::new(),
        remap_base,
        registry,
        rock_types,
    );
    Some(PreparedStory {
        code: config.code.clone(),
        group: config.group.clone(),
        placement: StoryPlacement::parse(&config.placement),
        use_worldgen_height: config.use_worldgen_height,
        disable_surface_blending: config.disable_surface_terrain_blending,
        generate_grass: config.generate_grass,
        schematic: schematic.clone(),
        offset_y,
        replace_with_blocklayers,
        remaps,
        location: location.clone(),
        worldgen_height: None,
        rock_block_id: None,
    })
}

/// Vanilla reads the start corner's local index from the *current* chunk's
/// height map (including for neighbouring chunks), so reproduce that here.
fn sample_worldgen_height(
    world: &crate::generator::ColumnWorld<'_>,
    chunk_x: i32,
    chunk_z: i32,
    start_x: i32,
    start_z: i32,
) -> i32 {
    world.terrain_height(
        chunk_x * 32 + start_x.rem_euclid(32),
        chunk_z * 32 + start_z.rem_euclid(32),
    )
}

fn sample_rock_block(
    world: &crate::generator::ColumnWorld<'_>,
    chunk_x: i32,
    chunk_z: i32,
    structure: &PreparedStory,
    start_y: i32,
    seed: i64,
) -> Option<i32> {
    let mut rng = LcgRandom::new(seed + 1095);
    rng.init_position_seed(chunk_x, chunk_z);
    let lx = rng.next_int(32);
    let lz = rng.next_int(32);
    let surface = structure.placement.at_sea_level();
    let mut pos_y = if surface {
        world.terrain_height(chunk_x * 32 + lx, chunk_z * 32 + lz)
    } else {
        start_y + structure.schematic.size_y / 2 + rng.next_int(structure.schematic.size_y / 2)
    };
    for _ in 0..10 {
        let block = world.get_solid(chunk_x * 32 + lx, pos_y, chunk_z * 32 + lz);
        if world.registry.material(block) == 6 {
            return Some(block);
        }
        pos_y = if surface {
            pos_y - 1
        } else {
            start_y + structure.schematic.size_y / 2 + rng.next_int(structure.schematic.size_y / 2)
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_parsing_matches_vanilla_names() {
        assert_eq!(
            StoryPlacement::parse("underground"),
            StoryPlacement::Underground
        );
        assert_eq!(
            StoryPlacement::parse("SurfaceRuin"),
            StoryPlacement::SurfaceRuin
        );
        assert_eq!(StoryPlacement::parse("surface"), StoryPlacement::Surface);
        assert!(StoryPlacement::Surface.at_sea_level());
        assert!(!StoryPlacement::Underground.at_sea_level());
    }
}
