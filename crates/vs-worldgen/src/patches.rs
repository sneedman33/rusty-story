//! Port of `BlockPatch` / `BlockPatchConfig` worldgen placement.

use std::collections::HashMap;

use serde::Deserialize;

use crate::blocklayers::BlockRegistry;
use crate::climate::{
    get_fertility, get_rain_fall, get_scaled_adjusted_temperature, ClimateCondition,
};
use crate::distributions::{Distribution, NatFloat};
use crate::noise::LcgRandom;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum PatchPlacement {
    #[serde(rename = "ReplaceSurface")]
    ReplaceSurface,
    #[serde(rename = "OnSurface")]
    OnSurface,
    #[serde(rename = "NearWater")]
    NearWater,
    #[serde(rename = "Anywhere")]
    Anywhere,
    #[serde(rename = "Underground")]
    Underground,
    #[serde(rename = "UnderWater")]
    UnderWater,
    #[serde(rename = "NearSeaWater")]
    NearSeaWater,
    #[serde(rename = "UnderSeaWater")]
    UnderSeaWater,
    #[serde(rename = "UnderTrees")]
    UnderTrees,
    #[serde(rename = "OnTrees")]
    OnTrees,
    #[serde(rename = "OnSurfacePlusUnderTrees")]
    OnSurfacePlusUnderTrees,
}

impl Default for PatchPlacement {
    fn default() -> Self {
        Self::OnSurface
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum TreeType {
    #[serde(rename = "Any")]
    Any,
    #[serde(rename = "Decidious")]
    Decidious,
    #[serde(rename = "Conifer")]
    Conifer,
    #[serde(rename = "Tropical")]
    Tropical,
    #[serde(rename = "Acacia")]
    Acacia,
}

impl Default for TreeType {
    fn default() -> Self {
        Self::Any
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockPatchJson {
    #[serde(default = "default_minus_one")]
    pub biome: i32,
    #[serde(default)]
    pub biomes: Option<Vec<i32>>,
    #[serde(default)]
    pub block_codes: Vec<String>,
    #[serde(default = "default_chance")]
    pub chance: f32,
    #[serde(default = "default_min_temp")]
    pub min_temp: i32,
    #[serde(default = "default_max_temp")]
    pub max_temp: i32,
    #[serde(default)]
    pub min_rain: f32,
    #[serde(default = "default_one")]
    pub max_rain: f32,
    #[serde(default)]
    pub min_forest: f32,
    #[serde(default = "default_one")]
    pub max_forest: f32,
    #[serde(default)]
    pub min_shrub: f32,
    #[serde(default = "default_one")]
    pub max_shrub: f32,
    #[serde(default)]
    pub min_fertility: f32,
    #[serde(default = "default_one")]
    pub max_fertility: f32,
    #[serde(default = "default_min_y")]
    pub min_y: f32,
    #[serde(default = "default_one")]
    pub max_y: f32,
    #[serde(default)]
    pub placement: PatchPlacement,
    #[serde(default)]
    pub tree_type: TreeType,
    #[serde(default = "default_offset", deserialize_with = "de_offset_natfloat")]
    pub offset_x: NatFloat,
    #[serde(default = "default_offset", deserialize_with = "de_offset_natfloat")]
    pub offset_z: NatFloat,
    #[serde(default)]
    pub block_code_index: Option<NatFloat>,
    #[serde(
        default = "default_quantity",
        deserialize_with = "de_quantity_natfloat"
    )]
    pub quantity: NatFloat,
    #[serde(default)]
    pub map_code: Option<String>,
    #[serde(default)]
    pub random_map_code_pool: Option<Vec<String>>,
    #[serde(default)]
    pub min_water_depth: i32,
    #[serde(default)]
    pub min_water_depth_p: f32,
    #[serde(default)]
    pub max_water_depth: i32,
    #[serde(default)]
    pub max_water_depth_p: f32,
    #[serde(default = "default_height_diff")]
    pub max_height_differential: i32,
    #[serde(default)]
    pub post_pass: bool,
    #[serde(default)]
    pub pre_pass: bool,
    #[serde(default)]
    pub attributes: Option<serde_json::Value>,
}

fn default_minus_one() -> i32 {
    -1
}
fn default_chance() -> f32 {
    0.05
}
fn default_min_temp() -> i32 {
    -30
}
fn default_max_temp() -> i32 {
    40
}
fn default_one() -> f32 {
    1.0
}
fn default_min_y() -> f32 {
    -0.3
}
fn default_height_diff() -> i32 {
    8
}
fn default_offset() -> NatFloat {
    NatFloat {
        offset: 0.0,
        avg: 0.0,
        var: 5.0,
        dist: crate::distributions::Distribution::Gaussian,
    }
}
fn default_quantity() -> NatFloat {
    NatFloat {
        offset: 0.0,
        avg: 7.0,
        var: 7.0,
        dist: crate::distributions::Distribution::Gaussian,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NatFloatPartial {
    offset: Option<f32>,
    avg: Option<f32>,
    var: Option<f32>,
    dist: Option<crate::distributions::Distribution>,
}

fn merge_natfloat<'de, D>(deserializer: D, mut base: NatFloat) -> Result<NatFloat, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let partial = NatFloatPartial::deserialize(deserializer)?;
    if let Some(v) = partial.offset {
        base.offset = v;
    }
    if let Some(v) = partial.avg {
        base.avg = v;
    }
    if let Some(v) = partial.var {
        base.var = v;
    }
    if let Some(v) = partial.dist {
        base.dist = v;
    }
    Ok(base)
}

fn de_offset_natfloat<'de, D>(deserializer: D) -> Result<NatFloat, D::Error>
where
    D: serde::Deserializer<'de>,
{
    merge_natfloat(deserializer, default_offset())
}

fn de_quantity_natfloat<'de, D>(deserializer: D) -> Result<NatFloat, D::Error>
where
    D: serde::Deserializer<'de>,
{
    merge_natfloat(deserializer, default_quantity())
}

#[derive(Debug, Clone)]
pub struct BlockPatch {
    pub placement: PatchPlacement,
    pub tree_type: TreeType,
    pub chance: f32,
    pub min_temp: i32,
    pub max_temp: i32,
    pub min_rain: f32,
    pub max_rain: f32,
    pub min_forest: f32,
    pub max_forest: f32,
    pub min_shrub: f32,
    pub max_shrub: f32,
    pub min_fertility: f32,
    pub max_fertility: f32,
    pub min_y: f32,
    pub max_y: f32,
    pub block_codes: Vec<String>,
    pub blocks: Vec<i32>,
    pub blocks_by_rock_type: HashMap<i32, Vec<i32>>,
    pub block_code_index: Option<NatFloat>,
    pub offset_x: NatFloat,
    pub offset_z: NatFloat,
    pub quantity: NatFloat,
    pub map_code: Option<String>,
    pub min_water_depth: i32,
    pub max_water_depth: i32,
    pub max_height_differential: i32,
    pub post_pass: bool,
    pub biome: i32,
    pub biomes: Option<Vec<i32>>,
    /// `attributes.height` from the block patch JSON, used by
    /// `BlockSeaweed`/`BlockCrowfoot` underwater placement.
    pub attributes_height: Option<NatFloat>,
    /// `attributes.flowerChance`; Crowfoot defaults to 0.7 when absent.
    pub flower_chance: f32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockPatchConfigJson {
    #[serde(default)]
    pub chance_multiplier: NatFloat,
    #[serde(default)]
    pub patches: Vec<BlockPatchJson>,
}

#[derive(Debug, Clone)]
pub struct BlockPatchConfig {
    pub chance_multiplier: NatFloat,
    pub patches: Vec<BlockPatch>,
    pub patches_non_tree: Vec<BlockPatch>,
    pub under_tree_patches: Vec<BlockPatch>,
    pub on_tree_patches: Vec<BlockPatch>,
}

impl BlockPatch {
    pub fn resolve(
        json: &BlockPatchJson,
        registry: &dyn BlockRegistry,
        rock_types: &[(String, i32)],
        rnd: &mut LcgRandom,
    ) -> Self {
        let mut blocks = Vec::new();
        let mut blocks_by_rock_type: HashMap<i32, Vec<i32>> = HashMap::new();
        for code in &json.block_codes {
            if code.contains("{rocktype}") {
                for (rock, rock_id) in rock_types {
                    let resolved = code.replace("{rocktype}", rock);
                    if let Some(block) = registry.id(&resolved) {
                        blocks_by_rock_type.insert(*rock_id, vec![block]);
                    }
                }
                continue;
            }
            if let Some(block) = registry.id(code) {
                blocks.push(block);
            } else if code.contains('*') {
                blocks.extend(registry.blocks_matching(code));
            }
        }
        let block_code_index = json
            .block_code_index
            .clone()
            .or_else(|| Some(NatFloat::uniform(0.0, blocks.len() as f32)));
        let map_code = match &json.random_map_code_pool {
            Some(pool) if !pool.is_empty() => {
                let index = rnd.next_int(pool.len() as i32) as usize;
                Some(pool[index].clone())
            }
            _ => json.map_code.clone(),
        };
        let attributes_height = json
            .attributes
            .as_ref()
            .and_then(|attrs| attrs.get("height"))
            .and_then(|value| serde_json::from_value::<NatFloat>(value.clone()).ok());
        let flower_chance = json
            .attributes
            .as_ref()
            .and_then(|attrs| attrs.get("flowerChance"))
            .and_then(serde_json::Value::as_f64)
            .map(|value| value as f32)
            .unwrap_or(0.7);
        Self {
            placement: json.placement,
            tree_type: json.tree_type,
            chance: json.chance,
            min_temp: json.min_temp,
            max_temp: json.max_temp,
            min_rain: json.min_rain,
            max_rain: json.max_rain,
            min_forest: json.min_forest,
            max_forest: json.max_forest,
            min_shrub: json.min_shrub,
            max_shrub: json.max_shrub,
            min_fertility: json.min_fertility,
            max_fertility: json.max_fertility,
            min_y: json.min_y,
            max_y: json.max_y,
            block_codes: json.block_codes.clone(),
            blocks,
            blocks_by_rock_type,
            block_code_index,
            offset_x: json.offset_x.clone(),
            offset_z: json.offset_z.clone(),
            quantity: json.quantity.clone(),
            map_code,
            min_water_depth: json.min_water_depth,
            max_water_depth: json.max_water_depth,
            max_height_differential: json.max_height_differential,
            post_pass: json.post_pass,
            biome: json.biome,
            biomes: json.biomes.clone(),
            attributes_height,
            flower_chance,
        }
    }

    pub fn blocks_for_rock(&self, first_block_id: i32) -> &[i32] {
        self.blocks_by_rock_type
            .get(&first_block_id)
            .map(Vec::as_slice)
            .unwrap_or(&self.blocks)
    }

    pub fn is_suitable_under_tree(
        &self,
        climate: &ClimateCondition,
        map_size_y: i32,
        y: i32,
        sea_level: i32,
    ) -> bool {
        if climate.rainfall < self.min_rain || climate.rainfall > self.max_rain {
            return false;
        }
        if climate.temperature < self.min_temp as f32 || climate.temperature > self.max_temp as f32
        {
            return false;
        }
        if climate.forest_density < self.min_forest || climate.forest_density > self.max_forest {
            return false;
        }
        let rel = (y as f32 - sea_level as f32) / (map_size_y as f32 - sea_level as f32);
        if rel < self.min_y || rel > self.max_y {
            return false;
        }
        climate.fertility >= self.min_fertility && climate.fertility <= self.max_fertility
    }

    #[allow(clippy::too_many_arguments)]
    pub fn is_suitable_at(
        &self,
        fluid_code: Option<&str>,
        map_size_y: i32,
        climate: i32,
        y: i32,
        forest_rel: f32,
        shrub_rel: f32,
        biome: i32,
        sea_level: i32,
    ) -> bool {
        if matches!(
            self.placement,
            PatchPlacement::NearWater | PatchPlacement::UnderWater
        ) && fluid_code != Some("water")
        {
            return false;
        }
        if matches!(
            self.placement,
            PatchPlacement::NearSeaWater | PatchPlacement::UnderSeaWater
        ) && fluid_code != Some("saltwater")
        {
            return false;
        }
        if self.biome != -1 {
            return self.biome == biome;
        }
        if let Some(biomes) = &self.biomes {
            return biomes.contains(&biome);
        }
        if forest_rel < self.min_forest
            || forest_rel > self.max_forest
            || shrub_rel < self.min_shrub
            || forest_rel > self.max_shrub
        {
            return false;
        }
        let rain = get_rain_fall((climate >> 8) & 0xFF, y);
        let rain_rel = rain as f32 / 255.0;
        if rain_rel < self.min_rain || rain_rel > self.max_rain {
            return false;
        }
        let temp = get_scaled_adjusted_temperature((climate >> 16) & 0xFF, y - sea_level);
        if temp < self.min_temp || temp > self.max_temp {
            return false;
        }
        let rel = (y as f32 - sea_level as f32) / (map_size_y as f32 - sea_level as f32);
        if rel < self.min_y || rel > self.max_y {
            return false;
        }
        let fertility = get_fertility(rain, temp as f32, rel) as f32 / 255.0;
        fertility >= self.min_fertility && fertility <= self.max_fertility
    }
}

impl BlockPatchConfig {
    pub fn vanilla(
        registry: &dyn BlockRegistry,
        rock_types: &[(String, i32)],
        rnd: &mut LcgRandom,
    ) -> Self {
        Self::from_json(
            crate::data::block_patches_json(),
            registry,
            rock_types,
            rnd,
        )
    }

    /// Build the resolved patch set from a (possibly JSON-patched) merged
    /// `worldgen/blockpatches.json` document.
    pub fn from_json(
        text: &str,
        registry: &dyn BlockRegistry,
        rock_types: &[(String, i32)],
        rnd: &mut LcgRandom,
    ) -> Self {
        let json: BlockPatchConfigJson =
            serde_json::from_str(text).expect("blockpatches");
        Self::from_value(json, registry, rock_types, rnd)
    }

    pub fn from_value(
        json: BlockPatchConfigJson,
        registry: &dyn BlockRegistry,
        rock_types: &[(String, i32)],
        rnd: &mut LcgRandom,
    ) -> Self {
        let mut patches = Vec::with_capacity(json.patches.len());
        for patch in &json.patches {
            patches.push(BlockPatch::resolve(patch, registry, rock_types, rnd));
        }
        let mut patches_non_tree = Vec::new();
        let mut under_tree_patches = Vec::new();
        let mut on_tree_patches = Vec::new();
        for patch in &patches {
            if patch.placement != PatchPlacement::OnTrees
                && patch.placement != PatchPlacement::UnderTrees
            {
                patches_non_tree.push(patch.clone());
            }
            if patch.placement == PatchPlacement::UnderTrees
                || patch.placement == PatchPlacement::OnSurfacePlusUnderTrees
            {
                under_tree_patches.push(patch.clone());
            }
            if patch.placement == PatchPlacement::OnTrees {
                on_tree_patches.push(patch.clone());
            }
        }
        Self {
            chance_multiplier: json.chance_multiplier,
            patches,
            patches_non_tree,
            under_tree_patches,
            on_tree_patches,
        }
    }
}

pub trait PatchWorld {
    fn map_size_y(&self) -> i32;
    fn sea_level(&self) -> i32 {
        110
    }
    fn get_block(&self, x: i32, y: i32, z: i32) -> i32;
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32;
    /// Vanilla `GetBlock(pos)` (layer 0) falls back to the fluid layer when
    /// no solid block is present, so water counts as a liquid for plant
    /// placement checks.
    fn most_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        let solid = self.get_block(x, y, z);
        if solid != 0 {
            solid
        } else {
            self.get_fluid(x, y, z)
        }
    }
    fn set_block(&mut self, x: i32, y: i32, z: i32, id: i32);
    fn is_valid_pos(&self, x: i32, y: i32, z: i32) -> bool;
    fn has_chunk(&self, cx: i32, cz: i32) -> bool;
    fn rain_height(&self, x: i32, z: i32) -> i32;
    fn terrain_height(&self, x: i32, z: i32) -> i32;
    /// `MapChunk.WorldGenTerrainHeightMap` is mutable while a worldgen patch
    /// runs; meteorite craters lower it as they excavate.
    fn set_terrain_height(&mut self, _x: i32, _z: i32, _y: i32) {}
    fn patch_density(&self, map_code: &str, x: i32, z: i32) -> i32 {
        let _ = (map_code, x, z);
        0
    }
    fn block_code(&self, id: i32) -> Option<&str>;
    fn block_id(&self, code: &str) -> Option<i32>;
    fn blocks_matching(&self, pattern: &str) -> Vec<i32>;
    fn replaceable(&self, id: i32) -> i32;
    fn fertility(&self, id: i32) -> i32;
    fn side_solid_up(&self, id: i32) -> bool;
    fn side_solid(&self, id: i32, face: usize) -> bool {
        face == 4 && self.side_solid_up(id)
    }
    fn can_attach_up(&self, id: i32) -> bool {
        self.side_solid_up(id)
    }
    /// Store a raw `TreeAttribute` block-entity payload. Patch generation only
    /// needs this for beehives today; other callers keep the default no-op.
    fn spawn_block_entity(&mut self, _x: i32, _y: i32, _z: i32, _data: &[u8]) {}
    fn fluid_code(&self, id: i32) -> Option<&str>;
    fn block_material(&self, id: i32) -> i32;
    fn climate_condition(&self, x: i32, y: i32, z: i32) -> ClimateCondition;
    fn world_seed(&self) -> i64 {
        0
    }
    fn has_mycelium_host(&self, id: i32) -> bool {
        self.block_code(id)
            .map(|c| c.starts_with("forestfloor-"))
            .unwrap_or(false)
    }
}

fn is_plant_code(code: &str) -> bool {
    code.starts_with("flower-")
        || code.starts_with("fern-")
        || code == "tallfern"
        || code.starts_with("tallgrass-")
        || code.starts_with("tallplant-")
        || code.starts_with("herb-")
        || code.starts_with("mushroom-")
        || code.starts_with("fruitingbush-")
        || code.starts_with("crop-")
        || code.starts_with("flowerlupine-")
}

/// Blocks deriving from vanilla `BlockPlant`, including the aquatic classes.
fn is_plant_block_code(code: &str) -> bool {
    is_plant_code(code)
        || code.starts_with("aquatic-")
        || code.starts_with("aquaticplant-")
        || code.starts_with("seaweed-")
        || code.starts_with("waterlily")
        || code.starts_with("coral-")
}

fn is_water_plant_code(code: &str) -> bool {
    code.starts_with("aquatic-")
        || code.starts_with("aquaticplant-")
        || code.starts_with("seaweed-")
        || code.starts_with("coral-")
}

/// `Block.CodeWithParts(part)` for the part-variant aquatic plants.
fn aquatic_part(world: &dyn PatchWorld, id: i32, part: &str) -> Option<i32> {
    let code = world.block_code(id)?;
    let base = match code.rsplit_once('-') {
        Some((base, "section" | "top" | "tip")) => base,
        _ => code,
    };
    world.block_id(&format!("{base}-{part}"))
}

fn try_place_reeds(world: &mut dyn PatchWorld, id: i32, x: i32, y: i32, z: i32) -> bool {
    let code = world.block_code(id).unwrap_or("").to_string();
    // `maxWaterDepthByType` in reedpapyrus.json.
    let max_water_depth = if code.contains("brownsedge") { 0 } else { 1 };
    if !is_replacable_by(world, world.most_solid(x, y, z), id) {
        return false;
    }
    for dx in -1..=1 {
        for dz in -1..=1 {
            let other = world.most_solid(x + dx, y, z + dz);
            if world
                .block_code(other)
                .is_some_and(|c| c.starts_with("waterlily-giant"))
            {
                return false;
            }
        }
    }
    if world
        .block_code(world.most_solid(x, y, z))
        .is_some_and(is_plant_block_code)
    {
        return false;
    }
    let mut depth = 0;
    let mut below = world.most_solid(x, y - 1, z);
    while world.fluid_code(below) == Some("water") {
        depth += 1;
        if depth > max_water_depth {
            return false;
        }
        let by = y - depth - 1;
        if by <= 0 {
            return false;
        }
        below = world.most_solid(x, by, z);
    }
    if world.fertility(below) > 0 {
        world.set_block(x, y - depth, z, id);
        return true;
    }
    false
}

fn try_place_water_lily(world: &mut dyn PatchWorld, id: i32, x: i32, y: i32, z: i32) -> bool {
    let code = world.block_code(id).unwrap_or("").to_string();
    let giant = code.starts_with("waterlily-giant");
    // `GetBlockBelow(pos, 4, Fluid).Id != 0` rejects water deeper than 3.
    if world.get_fluid(x, y - 4, z) != 0 {
        return false;
    }
    if giant {
        for dx in -2..=2 {
            for dz in -2..=2 {
                if world.most_solid(x + dx, y, z + dz) != 0
                    || world.most_solid(x + dx, y - 1, z + dz) != 0
                {
                    return false;
                }
            }
        }
    } else if world
        .block_code(world.most_solid(x, y - 1, z))
        .is_some_and(is_plant_block_code)
    {
        return false;
    }
    // `BlockWaterLily.CanPlantStay`: water below, air above.
    if world.fluid_code(world.get_fluid(x, y - 1, z)) != Some("water")
        || world.get_fluid(x, y, z) != 0
    {
        return false;
    }
    try_place_base(world, id, x, y, z)
}

fn try_place_seashell(
    world: &mut dyn PatchWorld,
    _id: i32,
    x: i32,
    y: i32,
    z: i32,
    rnd: &mut LcgRandom,
) -> bool {
    // `BlockSeashell.HasBeachyGround`: sand or gravel with a solid top face.
    let below = world.get_block(x, y - 1, z);
    if !world.side_solid_up(below) {
        return false;
    }
    let material = world.block_material(below);
    if material != 2 && material != 3 {
        return false;
    }
    const TYPES: [&str; 7] = [
        "scallop",
        "sundial",
        "turritella",
        "clam",
        "conch",
        "seastar",
        "volute",
    ];
    const COLORS: [&str; 4] = ["latte", "plain", "darkpurple", "cinnamon"];
    const RARE: [&str; 2] = ["seafoam", "turquoise"];
    let ty = TYPES[rnd.next_int(TYPES.len() as i32) as usize];
    let color = if rnd.next_int(100) < 8 {
        RARE[rnd.next_int(RARE.len() as i32) as usize]
    } else {
        COLORS[rnd.next_int(COLORS.len() as i32) as usize]
    };
    let Some(block_id) = world.block_id(&format!("seashell-{ty}-{color}")) else {
        return false;
    };
    if !is_replacable_by(world, world.get_block(x, y, z), block_id) {
        return false;
    }
    world.set_block(x, y, z, block_id);
    true
}

fn try_place_seashell_underwater(
    world: &mut dyn PatchWorld,
    id: i32,
    x: i32,
    y: i32,
    z: i32,
    max_water_depth: i32,
) -> bool {
    let mut depth = 1;
    while depth < max_water_depth {
        let py = y - depth;
        let block = world.most_solid(x, py, z);
        if world.block_code(block).is_some_and(is_water_plant_code)
            || world
                .block_code(block)
                .is_some_and(|c| c.starts_with("seashell-"))
        {
            return false;
        }
        if !world.fluid_code(block).is_some() {
            break;
        }
        depth += 1;
    }
    if depth >= max_water_depth {
        return false;
    }
    let py = y - depth + 1;
    if !is_replacable_by(world, world.get_block(x, py, z), id) {
        return false;
    }
    world.set_block(x, py, z, id);
    true
}

fn place_seaweed_stack(
    world: &mut dyn PatchWorld,
    id: i32,
    ground_y: i32,
    depth: i32,
    height: i32,
    x: i32,
    z: i32,
) {
    let _ = depth;
    let section = aquatic_part(world, id, "section").unwrap_or(id);
    let top = aquatic_part(world, id, "top").unwrap_or(section);
    let mut py = ground_y;
    let mut h = height;
    while h > 1 {
        py += 1;
        world.set_block(x, py, z, section);
        h -= 1;
    }
    py += 1;
    world.set_block(x, py, z, top);
}

fn place_crowfoot_stack(
    world: &mut dyn PatchWorld,
    id: i32,
    ground_y: i32,
    depth: i32,
    height: i32,
    flower: bool,
    x: i32,
    z: i32,
) {
    let _ = depth;
    let section = aquatic_part(world, id, "section").unwrap_or(id);
    let tip = aquatic_part(world, id, "tip").unwrap_or(section);
    let top = aquatic_part(world, id, "top").unwrap_or(tip);
    let mut py = ground_y;
    let mut h = height;
    while h > 1 {
        py += 1;
        world.set_block(x, py, z, section);
        h -= 1;
    }
    py += 1;
    world.set_block(x, py, z, if flower { top } else { tip });
}

fn is_replacable_by(world: &dyn PatchWorld, current_id: i32, desired_id: i32) -> bool {
    let current_replaceable = world.replaceable(current_id);
    if world.fluid_code(current_id).is_some() || current_replaceable >= 6000 {
        return world.replaceable(desired_id) < current_replaceable;
    }
    false
}

fn try_place_base(world: &mut dyn PatchWorld, id: i32, x: i32, y: i32, z: i32) -> bool {
    let current = world.get_block(x, y, z);
    if is_replacable_by(world, current, id) {
        world.set_block(x, y, z, id);
        true
    } else {
        false
    }
}

/// Port of `BlockMeteorite.TryPlaceBlockForWorldGen` (suevite impact
/// breccia, iron core and crater excavation), including its solid-ground
/// checks so an impact never lands on a pond or a steep hillside.
fn try_place_meteorite(
    world: &mut dyn PatchWorld,
    id: i32,
    x: i32,
    y: i32,
    z: i32,
    rnd: &mut LcgRandom,
) -> bool {
    const MATERIAL_STONE: i32 = 6;
    let initial = 2 + rnd.next_int(25);
    let depth = (initial as f32).sqrt().sqrt();
    let crater_radius = (initial as f32).sqrt() * 1.25;
    let solid = |world: &dyn PatchWorld, x: i32, y: i32, z: i32| {
        world.side_solid_up(world.get_block(x, y, z))
    };
    let radius_i = crater_radius as i32;
    if y > 250
        || !solid(world, x, y - 3, z)
        || !solid(world, x, y - depth as i32, z)
        || !solid(world, x + radius_i, y - 1, z)
        || !solid(world, x - radius_i, y - 1, z)
        || !solid(world, x, y - 1, z - radius_i)
        || !solid(world, x, y - 1, z + radius_i)
    {
        return false;
    }
    let heights = [
        world.terrain_height(x - 5, z),
        world.terrain_height(x + 5, z),
        world.terrain_height(x, z + 5),
        world.terrain_height(x, z - 5),
    ];
    if heights.iter().max().copied().unwrap_or(0) - heights.iter().min().copied().unwrap_or(0) > 4 {
        return false;
    }

    let mut tx = x;
    let mut ty = y - depth as i32 - 2;
    let mut tz = z;
    let mut cnt = initial;
    while cnt > 0 {
        cnt -= 1;
        if rnd.next_int(3) == 0 {
            tx += rnd.next_int(3) - 1;
        }
        if rnd.next_int(8) == 0 {
            ty += rnd.next_int(3) - 1;
        }
        if rnd.next_int(3) == 0 {
            tz += rnd.next_int(3) - 1;
        }
        world.set_block(tx, ty, tz, id);
    }

    let suevite = world.block_id("rock-suevite").unwrap_or(0);
    let fragment = world
        .block_id("loosestones-meteorite-iron-free")
        .unwrap_or(0);
    let loose_suevite = world.block_id("loosestones-suevite-free").unwrap_or(0);
    let impact_radius = crater_radius * 1.2;
    let range = impact_radius.ceil() as i32;
    for dx in -range..=range {
        for dz in -range..=range {
            let dist_impact_rock = (dx * dx + dz * dz) as f32 / (impact_radius * impact_radius);
            if dist_impact_rock > 1.0 {
                continue;
            }
            let bx = x + dx;
            let bz = z + dz;
            let surface_y = world.terrain_height(bx, bz);
            let mut q = 3.0 * (2.0 * (1.0 - dist_impact_rock) - 0.2).max(0.0);
            let mut qy = surface_y - depth as i32 - (q as i32 + 1);
            while q > 0.0 && (!(q < 1.0) || !(rnd.next_double() > q as f64)) {
                let block = world.get_block(bx, qy, bz);
                if block != id && world.block_material(block) == MATERIAL_STONE {
                    world.set_block(bx, qy, bz, suevite);
                }
                q -= 1.0;
                qy += 1;
            }

            let dist_to_crater_edge = (dx * dx + dz * dz) as f32 / (crater_radius * crater_radius)
                + rnd.next_double() as f32 * 0.1;
            if dist_to_crater_edge > 1.0 {
                continue;
            }
            let mut q = depth * (1.0 - dist_to_crater_edge);
            let surface_block = world.get_block(bx, surface_y, bz);
            let above_surface = world.get_block(bx, surface_y + 1, bz);
            let above2_surface = world.get_block(bx, surface_y + 2, bz);
            let q_floor = q as i32;
            for i in -2..=q_floor {
                let yy = surface_y - i;
                let set_id = if i == q_floor { surface_block } else { 0 };
                if world.get_fluid(bx, yy, bz) == 0 {
                    world.set_block(bx, yy, bz, set_id);
                }
            }
            world.set_terrain_height(bx, bz, surface_y - q as i32);
            let new_surface = world.terrain_height(bx, bz) + 1;
            if above_surface > 0 {
                world.set_block(bx, new_surface, bz, above_surface);
            }
            if above2_surface > 0 {
                world.set_block(bx, new_surface + 1, bz, above2_surface);
            }
        }
    }

    let mut fragments = 0;
    if rnd.next_int(10) == 0 {
        fragments = rnd.next_int(10);
    } else if rnd.next_int(5) == 0 {
        fragments = rnd.next_int(5);
    }
    while fragments > 0 {
        fragments -= 1;
        let fx = x + (rnd.next_int(11) + rnd.next_int(11)) / 2 - 5;
        let fz = z + (rnd.next_int(11) + rnd.next_int(11)) / 2 - 5;
        let fy = world.terrain_height(fx, fz) + 1;
        if solid(world, fx, fy - 1, fz) {
            let id = if rnd.next_double() < 0.3 {
                fragment
            } else {
                loose_suevite
            };
            world.set_block(fx, fy, fz, id);
        }
    }
    true
}

fn try_place_plant(world: &mut dyn PatchWorld, id: i32, x: i32, y: i32, z: i32) -> bool {
    let below = world.get_block(x, y - 1, z);
    if world.fertility(below) <= 0 {
        return false;
    }
    if world.get_fluid(x, y, z) != 0 {
        return false;
    }
    try_place_base(world, id, x, y, z)
}

/// Port of `BlockBeehive.TryPlaceBlockForWorldGen`. Wild hives replace a
/// vertical log (`wildbeehive-inlog-*`) or hang below branchy leaves, with a
/// `Beehive` block entity so the client can show the harvestable overlay.
fn try_place_beehive(world: &mut dyn PatchWorld, id: i32, x: i32, y: i32, z: i32) -> bool {
    const MATERIAL_AIR: i32 = 0;
    const MATERIAL_WOOD: i32 = 4;
    const MATERIAL_LEAVES: i32 = 5;
    const FACE_DOWN: usize = 5;
    let Some(block_code) = world.block_code(id).map(str::to_string) else {
        return false;
    };
    for i in 2..7 {
        let above_y = y - i;
        let above = world.get_block(x, above_y, z);
        let above_material = world.block_material(above);
        if (above_material != MATERIAL_WOOD && above_material != MATERIAL_LEAVES)
            || !world.side_solid(above, FACE_DOWN)
        {
            continue;
        }
        let target_y = above_y - 1;
        let target = world.get_block(x, target_y, z);
        let target_material = world.block_material(target);
        let below = world.get_block(x, target_y - 1, z);
        if target_material == MATERIAL_WOOD
            && above_material == MATERIAL_WOOD
            && world.block_material(below) == MATERIAL_WOOD
        {
            let above_code = world.block_code(above).unwrap_or("");
            let target_code = world.block_code(target).unwrap_or("");
            if target_code.ends_with("-ud") {
                if let Some(wood) = beehive_wood(above_code) {
                    let inlog_code = format!("wildbeehive-inlog-{wood}");
                    if let Some(inlog_id) = world.block_id(&inlog_code) {
                        world.set_block(x, target_y, z, inlog_id);
                        let data = beehive_block_entity(x, target_y, z, &inlog_code);
                        world.spawn_block_entity(x, target_y, z, &data);
                        return true;
                    }
                }
            }
        }
        if target_material == MATERIAL_LEAVES || target_material == MATERIAL_AIR {
            let surface = world.terrain_height(x, z);
            if y - surface < 4 {
                return false;
            }
            world.set_block(x, target_y, z, id);
            let data = beehive_block_entity(x, target_y, z, &block_code);
            world.spawn_block_entity(x, target_y, z, &data);
            return true;
        }
    }
    false
}

/// `Block.Variant["wood"]` for the wood and leaf blocks a hive attaches to.
fn beehive_wood(code: &str) -> Option<&str> {
    let parts: Vec<&str> = code.split('-').collect();
    if parts.first() == Some(&"log") && parts.get(1) == Some(&"grown") && parts.len() >= 4 {
        return Some(parts[2]);
    }
    if code.starts_with("leaves") {
        const NOT_WOOD: [&str; 20] = [
            "leaves",
            "leavesbranchy",
            "leavesbranchystatic",
            "leavesnarrow",
            "branchy",
            "static",
            "grown",
            "grown1",
            "grown2",
            "grown3",
            "grown4",
            "grown5",
            "grown6",
            "grown7",
            "placed",
            "1",
            "2",
            "3",
            "4",
            "5",
        ];
        return parts
            .iter()
            .rev()
            .find(|part| !NOT_WOOD.contains(*part))
            .copied();
    }
    None
}

fn write_tree_string(out: &mut Vec<u8>, value: &str) {
    let mut length = value.len();
    loop {
        let mut byte = (length & 0x7F) as u8;
        length >>= 7;
        if length != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if length == 0 {
            break;
        }
    }
    out.extend_from_slice(value.as_bytes());
}

fn write_tree_int(out: &mut Vec<u8>, key: &str, value: i32) {
    out.push(1);
    write_tree_string(out, key);
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_tree_double(out: &mut Vec<u8>, key: &str, value: f64) {
    out.push(3);
    write_tree_string(out, key);
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_tree_float(out: &mut Vec<u8>, key: &str, value: f32) {
    out.push(4);
    write_tree_string(out, key);
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_tree_empty(out: &mut Vec<u8>, key: &str) {
    out.push(6);
    write_tree_string(out, key);
    out.push(0);
}

/// Serialize the block entity that `BlockBeehive` creates for a wild hive.
fn beehive_block_entity(x: i32, y: i32, z: i32, block_code: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    write_tree_int(&mut out, "posx", x);
    write_tree_int(&mut out, "posy", y);
    write_tree_int(&mut out, "posz", z);
    out.push(5);
    write_tree_string(&mut out, "blockCode");
    write_tree_string(&mut out, block_code);
    write_tree_int(&mut out, "scanIteration", 0);
    write_tree_int(&mut out, "quantityNearbyFlowers", 0);
    write_tree_int(&mut out, "quantityNearbyHives", 0);
    write_tree_empty(&mut out, "emptyskeps");
    write_tree_int(&mut out, "scanQuantityNearbyFlowers", 0);
    write_tree_int(&mut out, "scanQuantityNearbyHives", 0);
    write_tree_empty(&mut out, "scanEmptySkeps");
    write_tree_int(&mut out, "isWildHive", 1);
    write_tree_int(&mut out, "harvestable", 0);
    write_tree_int(&mut out, "skepToPopX", 0);
    write_tree_int(&mut out, "skepToPopY", 0);
    write_tree_int(&mut out, "skepToPopZ", 0);
    write_tree_double(&mut out, "beginPopStartTotalHours", 0.0);
    write_tree_float(&mut out, "popHiveAfterHours", 0.0);
    write_tree_double(&mut out, "cooldownUntilTotalHours", 0.0);
    write_tree_double(&mut out, "harvestableAtTotalHours", 0.0);
    write_tree_int(&mut out, "hiveHealth", 0);
    write_tree_float(&mut out, "roomness", 0.0);
    write_tree_double(&mut out, "lastCheckedAtTotalHours", 0.0);
    out.push(0);
    out
}

/// `fruittree-branch` `attributes.worldgen` (blocktypes/plant/fruittreebranch.json):
/// `(type, minTemp, maxTemp, minRain, maxRain)`; `chance` defaults to 1.
const FRUIT_TREE_WORLDGEN: [(&str, f32, f32, f32, f32); 12] = [
    ("pinkapple", -5.0, 18.0, 0.5, 1.0),
    ("redapple", -9.0, 18.0, 0.5, 0.9),
    ("yellowapple", 0.0, 22.0, 0.6, 1.0),
    ("cherry", 0.0, 24.0, 0.6, 1.0),
    ("mango", 28.0, 50.0, 0.6, 1.0),
    ("olive", 22.0, 50.0, 0.3, 0.5),
    ("orange", 25.0, 30.0, 0.45, 1.0),
    ("peach", 10.0, 17.0, 0.55, 1.0),
    ("pear", -10.0, 19.0, 0.5, 1.0),
    ("breadfruit", 28.0, 50.0, 0.6, 1.0),
    ("lychee", 22.0, 50.0, 0.6, 1.0),
    ("pomegranate", 22.0, 50.0, 0.3, 0.7),
];

/// Port of `BlockFruitTreeBranch.TryPlaceBlockForWorldGen`: pick a tree type
/// for the local climate and spawn the branch block entity with
/// `FastForwardGrowth`, which the server grows into a full tree on load.
fn try_place_fruit_tree(
    world: &mut dyn PatchWorld,
    id: i32,
    x: i32,
    y: i32,
    z: i32,
    rnd: &mut LcgRandom,
) -> bool {
    if world.fertility(world.get_block(x, y - 1, z)) <= 20 {
        return false;
    }
    let climate = world.climate_condition(x, y, z);
    let len = FRUIT_TREE_WORLDGEN.len();
    let start = rnd.next_int(len as i32) as usize;
    for i in 0..len {
        let (tree_type, min_temp, max_temp, min_rain, max_rain) =
            FRUIT_TREE_WORLDGEN[(i + start) % len];
        if min_temp <= climate.temperature
            && max_temp >= climate.temperature
            && min_rain <= climate.rainfall
            && max_rain >= climate.rainfall
            && rnd.next_float() <= 1.0
        {
            world.set_block(x, y, z, id);
            let fast_forward = 0.2 + 0.8 * rnd.next_float();
            let data = fruit_tree_block_entity(x, y, z, tree_type, fast_forward);
            world.spawn_block_entity(x, y, z, &data);
            return true;
        }
    }
    false
}

/// The `BlockEntityFruitTreeBranch` tree right after worldgen placement.
pub fn fruit_tree_block_entity(x: i32, y: i32, z: i32, tree_type: &str, fast_forward: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(160);
    write_tree_int(&mut out, "posx", x);
    write_tree_int(&mut out, "posy", y);
    write_tree_int(&mut out, "posz", z);
    write_tree_int(&mut out, "partType", 1);
    write_tree_int(&mut out, "foliageState", 1);
    write_tree_int(&mut out, "growthDir", 4);
    out.push(5);
    write_tree_string(&mut out, "treeType");
    write_tree_string(&mut out, tree_type);
    write_tree_int(&mut out, "height", 0);
    write_tree_int(&mut out, "sideGrowth", 0);
    // A root branch: the client's OnBlockRemoved dereferences RootOff.
    write_tree_int(&mut out, "rootOffX", 0);
    write_tree_int(&mut out, "rootOffY", 0);
    write_tree_int(&mut out, "rootOffZ", 0);
    write_tree_int(&mut out, "growTries", 0);
    write_tree_float(&mut out, "fastForwardGrowth", fast_forward);
    write_tree_double(&mut out, "lastGrowthAttemptTotalDays", 0.0);
    out.push(0);
    out
}

fn try_place_solid_ground(world: &mut dyn PatchWorld, id: i32, x: i32, y: i32, z: i32) -> bool {
    let below = world.get_block(x, y - 1, z);
    let ok = world.can_attach_up(below);
    ok && try_place_base(world, id, x, y, z)
}

fn loose_rock_generate(
    world: &mut dyn PatchWorld,
    id: i32,
    x: i32,
    y: i32,
    z: i32,
    rnd: &mut LcgRandom,
) {
    let code = world.block_code(id).unwrap_or("").to_string();
    if code.starts_with("loosestones-") {
        if rnd.next_double() <= 0.2 {
            let parts: Vec<&str> = code.split('-').collect();
            if parts.len() >= 3 {
                let flint = format!("looseflints-{}-{}", parts[1], parts[2]);
                if let Some(flint_id) = world.block_id(&flint) {
                    world.set_block(x, y, z, flint_id);
                    return;
                }
            }
        }
    }
    world.set_block(x, y, z, id);
}

fn loose_try_place(
    world: &mut dyn PatchWorld,
    id: i32,
    x: i32,
    original_y: i32,
    z: i32,
    rnd: &mut LcgRandom,
) -> bool {
    for i in 0..3 {
        let below_y = original_y - 1 - i;
        let below = world.get_block(x, below_y, z);
        let material = world.block_material(below);
        if material == 10 || material == 9 || !world.can_attach_up(below) {
            continue;
        }
        let place_y = below_y + 1;
        if world.replaceable(world.get_block(x, place_y, z)) < 6000 {
            continue;
        }
        loose_rock_generate(world, id, x, place_y, z, rnd);
        return true;
    }
    false
}

fn try_place_loose_rock(
    world: &mut dyn PatchWorld,
    id: i32,
    x: i32,
    y: i32,
    z: i32,
    rnd: &mut LcgRandom,
) -> bool {
    if y < world.sea_level() {
        let q = 3 + rnd.next_int(6);
        for _ in 0..q {
            let tx = x + rnd.next_int(7) - 3;
            let tz = z + rnd.next_int(7) - 3;
            if loose_try_place(world, id, tx, y, tz, rnd) {
                return true;
            }
        }
    }
    loose_try_place(world, id, x, y, z, rnd)
}

fn mushroom_code_hash(code: &str) -> i32 {
    use std::sync::OnceLock;
    static HASHES: OnceLock<std::collections::HashMap<String, i32>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let mut map = std::collections::HashMap::new();
        let path = std::env::var("VS_MUSHROOM_HASHES")
            .unwrap_or_else(|_| "/tmp/opencode/vstrees4/hashes.txt".to_string());
        if let Ok(text) = std::fs::read_to_string(path) {
            for line in text.lines() {
                let mut parts = line.split('\t');
                if let (Some(code), Some(hash)) = (parts.next(), parts.next()) {
                    if let Ok(hash) = hash.parse::<i32>() {
                        map.insert(code.to_string(), hash);
                    }
                }
            }
        }
        map
    });
    if let Some(hash) = hashes.get(code) {
        return *hash;
    }
    let mut hash: u32 = 2_166_136_261;
    for b in code.bytes() {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16_777_619);
    }
    hash as i32
}

fn try_place_mushroom(
    world: &mut dyn PatchWorld,
    id: i32,
    x: i32,
    y: i32,
    z: i32,
    rnd: &mut LcgRandom,
) -> bool {
    let mut root_y = y - 1;
    if !world.has_mycelium_host(world.get_block(x, root_y, z)) {
        root_y -= 1;
        if !world.has_mycelium_host(world.get_block(x, root_y, z)) {
            return false;
        }
    }
    let code = world.block_code(id).unwrap_or("").to_string();
    let mut mycelium_rnd = LcgRandom::new(world.world_seed());
    mycelium_rnd.init_position_seed(mushroom_code_hash(&code), 0);
    if mycelium_rnd.next_double() < 0.33 {
        return true;
    }
    let cnt = 2 + rnd.next_int(11);
    // All chunks in the 7 block radius must be loaded; worldgen always has its
    // three by three working set loaded.
    let min_cx = (x - 7).div_euclid(32);
    let max_cx = (x + 7).div_euclid(32);
    let min_cz = (z - 7).div_euclid(32);
    let max_cz = (z + 7).div_euclid(32);
    for cx in min_cx..=max_cx {
        for cz in min_cz..=max_cz {
            if !world.has_chunk(cx, cz) {
                let _ = rnd.next_double();
                return true;
            }
        }
    }
    for _ in 0..cnt {
        let dx = 7 - rnd.next_int(15);
        let dz = 7 - rnd.next_int(15);
        let tx = x + dx;
        let tz = z + dz;
        let ty = world.terrain_height(tx, tz) + 1;
        let here = world.get_block(tx, ty, tz);
        let below = world.get_block(tx, ty - 1, tz);
        if world.fertility(below) >= 10
            && world.get_fluid(tx, ty, tz) == 0
            && (world.replaceable(here) >= 6000 || here == 0)
        {
            world.set_block(tx, ty, tz, id);
        }
    }
    let _ = rnd.next_double();
    true
}

const STALAG_THICKNESSES: [&str; 6] = ["14", "12", "10", "08", "06", "04"];

fn stalag_thickness_index(code: &str) -> Option<usize> {
    let suffix = code.rsplit('-').next()?;
    STALAG_THICKNESSES.iter().position(|value| *value == suffix)
}

fn stalag_thickness_int(code: &str) -> Option<i32> {
    code.rsplit('-').next()?.parse::<i32>().ok()
}

fn stalag_code(rock: &str, thickness: &str) -> String {
    format!("stalagsection-{rock}-{thickness}")
}

fn rock_variant(world: &dyn PatchWorld, id: i32) -> Option<String> {
    let code = world.block_code(id)?;
    let (_, rock) = code.rsplit_once('-')?;
    Some(rock.to_string())
}

fn grow_stalag_down(
    world: &mut dyn PatchWorld,
    x: i32,
    mut y: i32,
    z: i32,
    rock: &str,
    start: usize,
    rnd: &mut LcgRandom,
) {
    let mut i = start + rnd.next_int(2) as usize;
    while i < STALAG_THICKNESSES.len() {
        let Some(id) = world.block_id(&stalag_code(rock, STALAG_THICKNESSES[i])) else {
            i += 1;
            continue;
        };
        if world.replaceable(world.get_block(x, y, z)) < 6000 {
            break;
        }
        world.set_block(x, y, z, id);
        y -= 1;
        i += 1;
    }
}

fn grow_stalag_up(
    world: &mut dyn PatchWorld,
    x: i32,
    mut y: i32,
    z: i32,
    rock: &str,
    start: usize,
) {
    let mut i = start;
    while i < STALAG_THICKNESSES.len() {
        let Some(id) = world.block_id(&stalag_code(rock, STALAG_THICKNESSES[i])) else {
            i += 1;
            continue;
        };
        let old = world.get_block(x, y, z);
        let old_code = world.block_code(old).unwrap_or("");
        let replaceable = world.replaceable(old) >= 6000;
        let thinner = old_code.starts_with("stalagsection-")
            && stalag_thickness_int(old_code).is_some_and(|old_thickness| {
                old_thickness < STALAG_THICKNESSES[i].parse::<i32>().unwrap_or(0)
            });
        if !replaceable && !thinner {
            break;
        }
        world.set_block(x, y, z, id);
        y += 1;
        i += 1;
    }
}

fn try_gen_stalag(
    world: &mut dyn PatchWorld,
    x: i32,
    y: i32,
    z: i32,
    start: usize,
    thick_off: i32,
    rnd: &mut LcgRandom,
) -> bool {
    let mut did_place = false;
    for dy in 0..5 {
        let block = world.get_block(x, y + dy, z);
        if world.side_solid(block, 5) && world.block_material(block) == 6 {
            if let Some(rock) = rock_variant(world, block) {
                grow_stalag_down(
                    world,
                    x,
                    y + dy - 1,
                    z,
                    &rock,
                    start + thick_off as usize,
                    rnd,
                );
                did_place = true;
            }
            break;
        } else if block != 0 {
            break;
        }
    }
    if !did_place {
        return false;
    }
    for dy in 0..12 {
        let block = world.get_block(x, y - dy, z);
        if world.side_solid(block, 4) && world.block_material(block) == 6 {
            if let Some(rock) = rock_variant(world, block) {
                grow_stalag_up(world, x, y - dy + 1, z, &rock, start + thick_off as usize);
                did_place = true;
            }
            break;
        } else if block != 0
            && !world
                .block_code(block)
                .is_some_and(|code| code.starts_with("stalagsection-"))
        {
            break;
        }
    }
    did_place
}

fn try_place_stalagsection(
    world: &mut dyn PatchWorld,
    id: i32,
    x: i32,
    y: i32,
    z: i32,
    rnd: &mut LcgRandom,
) -> bool {
    if world.replaceable(world.get_block(x, y, z)) < 6000 {
        return false;
    }
    let code = world.block_code(id).unwrap_or("");
    let Some(start) = stalag_thickness_index(code) else {
        return false;
    };
    let tries = 5 + rnd.next_int(25);
    let mut px = x;
    let mut py = y;
    let mut pz = z;
    let mut did_place = false;
    for _ in 0..tries {
        if py < 15 {
            continue;
        }
        let thick_off = rnd.next_int(4);
        did_place |= try_gen_stalag(world, px, py, pz, start, thick_off, rnd);
        px += rnd.next_int(9) - 4;
        py += rnd.next_int(3) - 1;
        pz += rnd.next_int(9) - 4;
    }
    did_place
}

pub fn try_place_worldgen_with_face(
    world: &mut dyn PatchWorld,
    id: i32,
    x: i32,
    y: i32,
    z: i32,
    rnd: &mut LcgRandom,
    face: (i32, i32, i32),
) -> bool {
    let code = world.block_code(id).unwrap_or("");
    if code.starts_with("mushroom-") && matching_side(code, face).is_some() {
        return try_place_side_mushroom(world, id, x, y, z, face);
    }
    try_place_worldgen(world, id, x, y, z, rnd)
}

/// `BlockFacing` code for a horizontal vector, matching the `side` variant
/// used by `mushroom-*` and other `HorizontalAttachable` blocks.
fn face_code(face: (i32, i32, i32)) -> Option<&'static str> {
    match face {
        (0, 0, -1) => Some("north"),
        (1, 0, 0) => Some("east"),
        (0, 0, 1) => Some("south"),
        (-1, 0, 0) => Some("west"),
        _ => None,
    }
}

fn matching_side(code: &str, face: (i32, i32, i32)) -> Option<&'static str> {
    let side = face_code(face)?;
    let suffix = code.rsplit('-').next()?;
    matches!(suffix, "north" | "east" | "south" | "west").then_some(side)
}

/// Place an on-tree mushroom at the air block next to a log. Vanilla does this
/// through a `BlockEntityMycelium` on the log, but the static worldgen form is
/// the same: the `side` variant must point back at the host log. Using the
/// default `-north` variant here made east/south/west mushrooms render
/// detached in the air.
fn try_place_side_mushroom(
    world: &mut dyn PatchWorld,
    id: i32,
    x: i32,
    y: i32,
    z: i32,
    face: (i32, i32, i32),
) -> bool {
    if world.get_block(x, y, z) != 0 {
        return false;
    }
    let Some(side) = matching_side(world.block_code(id).unwrap_or(""), face) else {
        return false;
    };
    let host = world.get_block(x + face.0, y + face.1, z + face.2);
    let Some(host_code) = world.block_code(host) else {
        return false;
    };
    if !host_code.starts_with("log-") || host_code.starts_with("log-resin-") {
        return false;
    }
    let Some(code) = world.block_code(id) else {
        return false;
    };
    let Some((base, _)) = code.rsplit_once('-') else {
        return false;
    };
    let oriented = format!("{base}-{side}");
    let Some(oriented_id) = world.block_id(&oriented) else {
        return false;
    };
    world.set_block(x, y, z, oriented_id);
    true
}

pub fn try_place_worldgen(
    world: &mut dyn PatchWorld,
    id: i32,
    x: i32,
    y: i32,
    z: i32,
    rnd: &mut LcgRandom,
) -> bool {
    let code = world.block_code(id).unwrap_or("").to_string();
    if code.starts_with("tallplant-") {
        return try_place_reeds(world, id, x, y, z);
    }
    if code.starts_with("waterlily") {
        return try_place_water_lily(world, id, x, y, z);
    }
    if code.starts_with("seashell-") {
        return try_place_seashell(world, id, x, y, z, rnd);
    }
    if code.starts_with("stalagsection-") {
        return try_place_stalagsection(world, id, x, y, z, rnd);
    }
    if code.starts_with("mushroom-") {
        return try_place_mushroom(world, id, x, y, z, rnd);
    }
    if code.starts_with("wildbeehive-") && !code.starts_with("wildbeehive-inlog-") {
        return try_place_beehive(world, id, x, y, z);
    }
    if code == "fruittree-branch" {
        return try_place_fruit_tree(world, id, x, y, z, rnd);
    }
    if is_plant_code(&code) {
        try_place_plant(world, id, x, y, z)
    } else if code.starts_with("loosestick-")
        || code.starts_with("loosegears-")
        || code.starts_with("looseores-")
        || code.starts_with("looserubble-")
        || code.starts_with("flotsam-")
    {
        try_place_solid_ground(world, id, x, y, z)
    } else if code.starts_with("loosestones-") || code.starts_with("looseboulders-") {
        try_place_loose_rock(world, id, x, y, z, rnd)
    } else if code.starts_with("meteorite-") {
        try_place_meteorite(world, id, x, y, z, rnd)
    } else {
        try_place_base(world, id, x, y, z)
    }
}

impl BlockPatch {
    fn try_place_underwater(
        &self,
        world: &mut dyn PatchWorld,
        id: i32,
        x: i32,
        y: i32,
        z: i32,
        rnd: &mut LcgRandom,
    ) -> bool {
        let code = world.block_code(id).unwrap_or("").to_string();
        let max_depth = self.max_water_depth;
        if code.starts_with("seashell-") {
            return try_place_seashell_underwater(world, id, x, y, z, max_depth);
        }
        if code.starts_with("aquatic-watercrowfoot-") {
            let mut height_nat = self.attributes_height.clone().unwrap_or(NatFloat {
                offset: 0.0,
                avg: 2.0,
                var: 2.0,
                dist: Distribution::Gaussian,
            });
            let mut depth = 1;
            while depth < max_depth {
                let ground_y = y - depth - 1;
                let block = world.most_solid(x, ground_y, z);
                if world.block_code(block).is_some_and(is_water_plant_code) {
                    return false;
                }
                if world.fertility(block) > 0 {
                    let height = (height_nat.next_float(1.0, rnd) as i32).min(depth);
                    let flower_chance = if self.flower_chance < 0.0 {
                        0.7
                    } else {
                        self.flower_chance
                    };
                    let flower = rnd.next_float() < flower_chance && height == depth;
                    place_crowfoot_stack(world, id, ground_y, depth, height, flower, x, z);
                    return true;
                }
                if world.fluid_code(block).is_none() {
                    return false;
                }
                depth += 1;
            }
            return false;
        }
        if code.starts_with("aquaticplant-") {
            let mut depth = 1;
            while depth < max_depth {
                let ground_y = y - depth - 1;
                let block = world.most_solid(x, ground_y, z);
                if world.block_code(block).is_some_and(is_water_plant_code) {
                    return false;
                }
                if world.fertility(block) > 0 {
                    world.set_block(x, ground_y + 1, z, id);
                    return true;
                }
                if world.fluid_code(block).is_none() {
                    return false;
                }
                depth += 1;
            }
            return false;
        }
        if (code.starts_with("aquatic-")
            && !code.starts_with("aquatic-coral")
            && !code.starts_with("aquatic-watercrowfoot"))
            || code.starts_with("seaweed-")
        {
            let mut height_nat = self.attributes_height.clone().unwrap_or(NatFloat {
                offset: 0.0,
                avg: 3.0,
                var: 3.0,
                dist: Distribution::Gaussian,
            });
            let mut depth = 1;
            while depth < max_depth {
                let ground_y = y - depth - 1;
                let block = world.most_solid(x, ground_y, z);
                if world.block_code(block).is_some_and(is_water_plant_code) {
                    return false;
                }
                if world.fertility(block) > 0 {
                    let height = (height_nat.next_float(1.0, rnd) as i32).min(depth);
                    place_seaweed_stack(world, id, ground_y, depth, height, x, z);
                    return true;
                }
                if world.fluid_code(block).is_none() {
                    return false;
                }
                depth += 1;
            }
            return false;
        }
        // Other underwater blocks use the default `Block` implementation:
        // `TryPlaceBlockForWorldGen` at the patch position.
        try_place_base(world, id, x, y, z)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn generate(
        &self,
        world: &mut dyn PatchWorld,
        rnd: &mut LcgRandom,
        pos_x: i32,
        pos_y: i32,
        pos_z: i32,
        first_block_id: i32,
        intersects: Option<&dyn Fn(i32, i32) -> bool>,
    ) {
        let dbg_p32 = std::env::var("VS_RNG_TRACE").is_ok()
            && self
                .block_codes
                .iter()
                .any(|c| c == "mushroom-bitterbolete-normal");
        if dbg_p32 {
            eprintln!("P32 generate start");
        }
        let mut quantity = self.quantity.clone().next_float(1.0, rnd) + 1.0;
        if dbg_p32 {
            eprintln!("P32 quantity={quantity}");
        }
        let dbg = std::env::var("VS_PATCH_DBG").is_ok();
        let mut dbg_iter = 0;
        if dbg {
            eprintln!("  gen q0={quantity} blocks={:?}", self.block_codes);
        }
        let blocks = self.blocks_for_rock(first_block_id);
        if blocks.is_empty() {
            return;
        }
        let mut offset_x = self.offset_x.clone();
        let mut offset_z = self.offset_z.clone();
        while quantity > 0.0 {
            quantity -= 1.0;
            if quantity >= 1.0 || !(rnd.next_float() > quantity) {
                let x = pos_x + offset_x.next_float(1.0, rnd) as i32;
                let z = pos_z + offset_z.next_float(1.0, rnd) as i32;
                if !world.is_valid_pos(x, 0, z) || intersects.map(|f| f(x, z)).unwrap_or(false) {
                    continue;
                }
                let index = {
                    let mut code_index = self
                        .block_code_index
                        .clone()
                        .unwrap_or_else(|| NatFloat::uniform(0.0, blocks.len() as f32));
                    let raw = code_index.next_float(1.0, rnd) as i32;
                    raw.rem_euclid(blocks.len() as i32) as usize
                };
                let cx = x.div_euclid(32);
                let cz = z.div_euclid(32);
                if !world.has_chunk(cx, cz) {
                    break;
                }
                let lx = x.rem_euclid(32);
                let lz = z.rem_euclid(32);
                let mut y;
                if self.placement == PatchPlacement::Underground {
                    let h = world.terrain_height(x, z);
                    let max = std::cmp::max(1, h - 1);
                    y = rnd.next_int(max);
                } else {
                    y = world.rain_height(x, z) + 1;
                    if self.block_codes.iter().any(|c| c.starts_with("loosestick")) && dbg {
                        eprintln!(
                            "  loose gen target x={x} z={z} rainY={y} posY={pos_y} diff={}",
                            (y - pos_y).abs()
                        );
                    }
                    if (y - pos_y).abs() > self.max_height_differential
                        || y >= world.map_size_y() - 1
                    {
                        continue;
                    }
                    if matches!(
                        self.placement,
                        PatchPlacement::UnderWater | PatchPlacement::UnderSeaWater
                    ) {
                        let fluid = world.get_fluid(x, y - 2, z);
                        if world.fluid_code(fluid).is_none() {
                            continue;
                        }
                        let depth_y = y - std::cmp::max(1, self.min_water_depth);
                        let down = world.get_fluid(x, depth_y, z);
                        let down_code = world.fluid_code(down);
                        if (self.placement == PatchPlacement::UnderWater
                            && down_code != Some("water"))
                            || (self.placement == PatchPlacement::UnderSeaWater
                                && down_code != Some("saltwater"))
                        {
                            continue;
                        }
                        if self.max_water_depth > 0 {
                            let down = world.get_fluid(x, y - (self.max_water_depth + 1), z);
                            let down_code = world.fluid_code(down);
                            if (self.placement == PatchPlacement::UnderWater
                                && down_code == Some("water"))
                                || (self.placement == PatchPlacement::UnderSeaWater
                                    && down_code == Some("saltwater"))
                            {
                                continue;
                            }
                        }
                    }
                }
                let _ = (lx, lz);
                let block_id = blocks[index];
                if dbg_p32 {
                    eprintln!("P32 iter block={block_id}");
                }
                dbg_iter += 1;
                if dbg {
                    eprintln!(
                        "  iter {dbg_iter} q={quantity} x={x} z={z} lx={lx} lz={lz} idx={index}"
                    );
                }
                if matches!(
                    self.placement,
                    PatchPlacement::UnderWater | PatchPlacement::UnderSeaWater
                ) {
                    self.try_place_underwater(world, block_id, x, y, z, rnd);
                } else {
                    try_place_worldgen(world, block_id, x, y, z, rnd);
                }
            } else {
                break;
            }
        }
    }
}

/// Port of vanilla `MapLayerWobbled`, used for `MapRegion.BlockPatchMaps`.
#[derive(Debug, Clone)]
pub struct MapLayerWobbled {
    noisegen: crate::noise::NormalizedSimplexNoise,
    noisegen_x: crate::noise::NormalizedSimplexNoise,
    noisegen_y: crate::noise::NormalizedSimplexNoise,
    multiplier: f32,
    offset: i32,
    wobble_intensity: f64,
}

impl MapLayerWobbled {
    pub fn new(
        seed: i64,
        octaves: usize,
        persistence: f32,
        scale: f32,
        multiplier: f32,
        offset: i32,
    ) -> Self {
        let mut amplitudes = Vec::with_capacity(octaves);
        let mut frequencies = Vec::with_capacity(octaves);
        for i in 0..octaves {
            frequencies.push(3f64.powi(i as i32) / scale as f64);
            amplitudes.push((persistence as f64).powi(i as i32));
        }
        Self {
            noisegen: crate::noise::NormalizedSimplexNoise::new(amplitudes, frequencies, seed),
            noisegen_x: crate::noise::NormalizedSimplexNoise::from_default_octaves(
                3,
                1.0 / 128.0,
                0.9,
                seed + 2,
            ),
            noisegen_y: crate::noise::NormalizedSimplexNoise::from_default_octaves(
                3,
                1.0 / 128.0,
                0.9,
                seed + 1_231_296,
            ),
            multiplier,
            offset,
            wobble_intensity: scale as f64 / 3.0,
        }
    }

    pub fn gen_layer(&self, x: i32, z: i32, size_x: usize, size_z: usize) -> Vec<i32> {
        let mut out = vec![0i32; size_x * size_z];
        for zz in 0..size_z {
            for xx in 0..size_x {
                let px = (x + xx as i32) as f64;
                let pz = (z + zz as i32) as f64;
                let offset_x = (self.wobble_intensity * self.noisegen_x.noise(px, pz)) as i32;
                let offset_y = (self.wobble_intensity * self.noisegen_y.noise(px, pz)) as i32;
                let wobbled_x = px + offset_x as f64;
                let wobbled_z = pz + offset_y as f64;
                let value = self.offset as f64
                    + self.multiplier as f64 * self.noisegen.noise(wobbled_x, wobbled_z);
                out[zz * size_x + xx] = value.clamp(0.0, 255.0) as i32;
            }
        }
        out
    }
}

#[cfg(test)]
mod beehive_tests {
    use super::beehive_wood;

    #[test]
    fn extracts_wood_variant_from_logs_and_leaves() {
        assert_eq!(beehive_wood("log-grown-pine-ud"), Some("pine"));
        assert_eq!(
            beehive_wood("log-grown-baldcypress-ns"),
            Some("baldcypress")
        );
        assert_eq!(beehive_wood("leaves-grown-birch"), Some("birch"));
        assert_eq!(beehive_wood("leavesbranchy-grown-oak"), Some("oak"));
        assert_eq!(
            beehive_wood("leavesnarrow-grown-cypress-1"),
            Some("cypress")
        );
        assert_eq!(beehive_wood("rock-granite"), None);
    }
}

#[cfg(test)]
mod wobbled_tests {
    use super::*;

    #[test]
    fn wobbled_map_is_deterministic() {
        let layer = MapLayerWobbled::new(1747390210 + 112897, 2, 0.9, 32.0, 4000.0, -2500);
        let a = layer.gen_layer(16_000, 16_000, 17, 17);
        let b = layer.gen_layer(16_000, 16_000, 17, 17);
        assert_eq!(a, b);
        assert_eq!(a.len(), 289);
        assert!(a.iter().any(|v| *v > 0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestPatchWorld {
        blocks: HashMap<(i32, i32, i32), i32>,
        fluids: HashMap<(i32, i32, i32), i32>,
        terrain_heights: HashMap<(i32, i32), i32>,
        rain_heights: HashMap<(i32, i32), i32>,
    }

    impl TestPatchWorld {
        fn flat(water: bool) -> Self {
            let mut world = Self {
                blocks: HashMap::new(),
                fluids: HashMap::new(),
                terrain_heights: HashMap::new(),
                rain_heights: HashMap::new(),
            };
            for z in 0..32 {
                for x in 0..32 {
                    world.terrain_heights.insert((x, z), 110);
                    world.rain_heights.insert((x, z), 110);
                    for y in 90..=110 {
                        world.blocks.insert((x, y, z), 1);
                    }
                    if water {
                        world.blocks.remove(&(x, 110, z));
                        world.fluids.insert((x, 110, z), 3);
                    }
                }
            }
            world
        }
    }

    impl PatchWorld for TestPatchWorld {
        fn map_size_y(&self) -> i32 {
            256
        }
        fn get_block(&self, x: i32, y: i32, z: i32) -> i32 {
            self.blocks.get(&(x, y, z)).copied().unwrap_or(0)
        }
        fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
            self.fluids.get(&(x, y, z)).copied().unwrap_or(0)
        }
        fn set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
            self.blocks.insert((x, y, z), id);
        }
        fn is_valid_pos(&self, _x: i32, _y: i32, _z: i32) -> bool {
            true
        }
        fn has_chunk(&self, cx: i32, cz: i32) -> bool {
            cx == 0 && cz == 0
        }
        fn rain_height(&self, x: i32, z: i32) -> i32 {
            self.rain_heights.get(&(x, z)).copied().unwrap_or(110)
        }
        fn terrain_height(&self, x: i32, z: i32) -> i32 {
            self.terrain_heights.get(&(x, z)).copied().unwrap_or(110)
        }
        fn set_terrain_height(&mut self, x: i32, z: i32, y: i32) {
            self.terrain_heights.insert((x, z), y);
        }
        fn block_code(&self, id: i32) -> Option<&str> {
            match id {
                1 => Some("rock-granite"),
                2 => Some("rock-suevite"),
                3 => Some("water-still-7"),
                4 => Some("loosestones-meteorite-iron-free"),
                5 => Some("loosestones-suevite-free"),
                10 => Some("meteorite-iron"),
                20 => Some("mushroom-beardedtooth-normal-north"),
                21 => Some("mushroom-beardedtooth-normal-east"),
                22 => Some("mushroom-beardedtooth-normal-south"),
                23 => Some("mushroom-beardedtooth-normal-west"),
                30 => Some("log-oak-grown-north"),
                _ => None,
            }
        }
        fn block_id(&self, code: &str) -> Option<i32> {
            match code {
                "rock-suevite" => Some(2),
                "loosestones-meteorite-iron-free" => Some(4),
                "loosestones-suevite-free" => Some(5),
                "mushroom-beardedtooth-normal-north" => Some(20),
                "mushroom-beardedtooth-normal-east" => Some(21),
                "mushroom-beardedtooth-normal-south" => Some(22),
                "mushroom-beardedtooth-normal-west" => Some(23),
                "log-oak-grown-north" => Some(30),
                _ => None,
            }
        }
        fn blocks_matching(&self, _pattern: &str) -> Vec<i32> {
            Vec::new()
        }
        fn replaceable(&self, id: i32) -> i32 {
            if id == 0 {
                6000
            } else {
                0
            }
        }
        fn fertility(&self, _id: i32) -> i32 {
            0
        }
        fn side_solid_up(&self, id: i32) -> bool {
            id != 0
        }
        fn fluid_code(&self, id: i32) -> Option<&str> {
            (id == 3).then_some("water")
        }
        fn block_material(&self, id: i32) -> i32 {
            if id != 0 {
                6
            } else {
                0
            }
        }
        fn climate_condition(&self, _x: i32, _y: i32, _z: i32) -> ClimateCondition {
            unimplemented!()
        }
    }

    #[test]
    fn meteorite_rejects_water_surface() {
        let mut world = TestPatchWorld::flat(true);
        let mut rnd = LcgRandom::new(1);
        assert!(!try_place_worldgen(&mut world, 10, 16, 111, 16, &mut rnd));
    }

    #[test]
    fn meteorite_digs_flat_ground() {
        let mut world = TestPatchWorld::flat(false);
        let mut rnd = LcgRandom::new(1);
        assert!(try_place_worldgen(&mut world, 10, 16, 111, 16, &mut rnd));
        assert!(world.terrain_height(16, 16) < 110);
        assert!(world
            .blocks
            .values()
            .any(|id| *id == 10 || *id == 2 || *id == 4 || *id == 5));
    }

    #[test]
    fn on_tree_mushrooms_face_the_host_log() {
        let mut world = TestPatchWorld::flat(false);
        let mut rnd = LcgRandom::new(1);
        let target = (16, 111, 16);
        let cases = [
            ((1, 0, 0), 21),
            ((-1, 0, 0), 23),
            ((0, 0, 1), 22),
            ((0, 0, -1), 20),
        ];
        for (face, expected) in cases {
            world
                .blocks
                .insert((target.0 + face.0, target.1, target.2 + face.2), 30);
            assert!(
                try_place_worldgen_with_face(
                    &mut world,
                    20,
                    target.0,
                    target.1,
                    target.2,
                    &mut rnd,
                    face,
                ),
                "mushroom should attach toward {face:?}"
            );
            assert_eq!(
                world.get_block(target.0, target.1, target.2),
                expected,
                "wrong side variant for {face:?}"
            );
            world.blocks.remove(&(target.0, target.1, target.2));
            world
                .blocks
                .remove(&(target.0 + face.0, target.1, target.2 + face.2));
        }

        // No host log: do not place a floating side mushroom.
        assert!(!try_place_worldgen_with_face(
            &mut world, 20, 16, 111, 16, &mut rnd, (1, 0, 0),
        ));
        assert_eq!(world.get_block(16, 111, 16), 0);
    }
}
