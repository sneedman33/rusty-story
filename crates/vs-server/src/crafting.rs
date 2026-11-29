//! Vanilla grid-recipe registry and matching.
//!
//! The server assets packet contains a `gridrecipes` registry as a binary
//! `BinaryWriter` stream, not protobuf. This module decodes it and implements
//! the shaped/shapeless matching rules used by the crafting grid.

use std::collections::HashMap;

use anyhow::{bail, Result};
use tracing::{debug, warn};
use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::binary::BinaryReader;
use crate::treeattr::{self, Attr, Tree};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagCondition {
    conditions: Vec<TagRequirement>,
    disjunctive: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct TagRequirement {
    required: Vec<u16>,
    forbidden: Vec<u16>,
}

impl TagCondition {
    fn matches(&self, tags: &[i32]) -> bool {
        if self.conditions.is_empty() {
            return true;
        }
        let tags: Vec<u16> = tags.iter().map(|tag| *tag as u16).collect();
        let overlaps = |set: &[u16]| set.iter().any(|tag| tags.contains(tag));
        let contained = |set: &[u16]| set.iter().all(|tag| tags.contains(tag));
        if self.disjunctive {
            self.conditions
                .iter()
                .any(|condition| !overlaps(&condition.forbidden) && contained(&condition.required))
        } else {
            self.conditions
                .iter()
                .all(|condition| !overlaps(&condition.forbidden) && overlaps(&condition.required))
        }
    }
}

#[derive(Debug, Clone)]
pub struct Ingredient {
    pub matching_type: i32,
    pub item_class: i32,
    pub code: Option<String>,
    pub quantity: i32,
    pub resolved: Option<proto::ItemStack>,
    pub consume: bool,
    pub durability_change: i32,
    pub allowed_variants: Option<Vec<String>>,
    pub skip_variants: Option<Vec<String>>,
    pub returned_stack: Option<proto::ItemStack>,
    pub recipe_attributes: Option<String>,
    pub id: String,
    pub tags: TagCondition,
}

#[derive(Debug, Clone)]
pub struct GridRecipe {
    pub width: i32,
    pub height: i32,
    pub shapeless: bool,
    pub ingredients: Vec<Option<Ingredient>>,
    pub output: Ingredient,
    pub name: Option<String>,
    pub requires_trait: Option<String>,
    pub average_durability: bool,
    pub copy_attributes_from: Option<String>,
    pub merge_attributes_from: Vec<String>,
    /// Recipe-level JSON attributes (liquid-container requirements, etc.).
    pub attributes: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CraftingMatch {
    pub output: proto::ItemStack,
    /// Crafting-grid slots after the craft, including pie slicing, liquid
    /// content removal, tool wear and every other consume behavior.
    pub grid: Vec<Option<proto::ItemStack>>,
    /// Stacks produced by `returnedStack` ingredients.
    pub returned: Vec<proto::ItemStack>,
    pub recipe_name: Option<String>,
}

#[derive(Debug, Clone)]
struct MatchedIngredient {
    slot: usize,
    ingredient_index: usize,
    quantity: i32,
}

#[derive(Debug, Clone, PartialEq)]
struct IngredientKey {
    item_class: i32,
    code: Option<String>,
    allowed_variants: Option<Vec<String>>,
    skip_variants: Option<Vec<String>>,
    tags: TagCondition,
}

impl IngredientKey {
    fn new(ingredient: &Ingredient) -> Self {
        Self {
            item_class: ingredient.item_class,
            code: ingredient.code.clone(),
            allowed_variants: ingredient.allowed_variants.clone(),
            skip_variants: ingredient.skip_variants.clone(),
            tags: ingredient.tags.clone(),
        }
    }
}

#[derive(Debug)]
struct FastSearchEntry {
    key: IngredientKey,
    representative: Ingredient,
    recipes: Vec<usize>,
}

#[derive(Debug, Default)]
pub struct CraftingRecipes {
    recipes: Vec<GridRecipe>,
    fast_search: Vec<FastSearchEntry>,
    /// Exact-code fast-search entries by item class and normalized code.
    fast_exact: HashMap<(i32, String), Vec<usize>>,
    /// Wildcard, regex and tag-only fast-search entries.
    fast_wildcard: Vec<usize>,
}

impl CraftingRecipes {
    pub fn from_assets(registry: &AssetRegistry) -> Result<Self> {
        let Some(recipe) = registry
            .assets
            .recipes
            .iter()
            .find(|recipe| recipe.code.as_deref() == Some("gridrecipes"))
        else {
            return Ok(Self::default());
        };
        let quantity = recipe.quantity.unwrap_or(0);
        let data = recipe.data.as_deref().unwrap_or_default();
        let mut reader = BinaryReader::new(data);
        let mut recipes = Vec::with_capacity(quantity.max(0) as usize);
        for index in 0..quantity {
            match parse_grid_recipe(&mut reader, registry) {
                Ok(recipe) => recipes.push(recipe),
                Err(err) => {
                    warn!("could not decode grid recipe #{index}: {err:#}");
                    return Ok(Self::with_fast_search(recipes));
                }
            }
        }
        debug!("parsed {} grid recipes", recipes.len());
        Ok(Self::with_fast_search(recipes))
    }

    fn with_fast_search(recipes: Vec<GridRecipe>) -> Self {
        let mut fast_search: Vec<FastSearchEntry> = Vec::new();
        for (recipe_index, recipe) in recipes.iter().enumerate() {
            for ingredient in recipe.ingredients.iter().flatten() {
                let key = IngredientKey::new(ingredient);
                if let Some(entry) = fast_search.iter_mut().find(|entry| entry.key == key) {
                    if !entry.recipes.contains(&recipe_index) {
                        entry.recipes.push(recipe_index);
                    }
                } else {
                    fast_search.push(FastSearchEntry {
                        key,
                        representative: ingredient.clone(),
                        recipes: vec![recipe_index],
                    });
                }
            }
        }
        let mut fast_exact: HashMap<(i32, String), Vec<usize>> = HashMap::new();
        let mut fast_wildcard = Vec::new();
        for (index, entry) in fast_search.iter().enumerate() {
            match entry.key.code.as_deref() {
                Some(code)
                    if !code.contains('*')
                        && !code.contains('(')
                        && !code.contains('{')
                        && !code.contains('[') =>
                {
                    fast_exact
                        .entry((entry.key.item_class, strip_domain(code).to_string()))
                        .or_default()
                        .push(index);
                }
                _ => fast_wildcard.push(index),
            }
        }
        Self {
            recipes,
            fast_search,
            fast_exact,
            fast_wildcard,
        }
    }

    pub fn len(&self) -> usize {
        self.recipes.len()
    }

    #[allow(dead_code)]
    pub fn find_match(
        &self,
        registry: &AssetRegistry,
        grid: &[Option<proto::ItemStack>],
    ) -> Option<CraftingMatch> {
        self.find_match_for(registry, grid, |_| true)
    }

    /// Like `find_match`, but class-exclusive recipes are only available when
    /// the crafting player owns the required trait.
    pub fn find_match_for(
        &self,
        registry: &AssetRegistry,
        grid: &[Option<proto::ItemStack>],
        has_trait: impl Fn(&str) -> bool,
    ) -> Option<CraftingMatch> {
        self.find_match_for_at(registry, grid, 0.0, has_trait)
    }

    /// Like `find_match_for`, with the current calendar time used for
    /// `CarryOverFreshness` on perishable outputs.
    pub fn find_match_for_at(
        &self,
        registry: &AssetRegistry,
        grid: &[Option<proto::ItemStack>],
        total_hours: f64,
        has_trait: impl Fn(&str) -> bool,
    ) -> Option<CraftingMatch> {
        if grid.len() < 9 {
            return None;
        }
        let grid = &grid[..9];
        let candidates = self.candidate_recipes(registry, grid);
        // Vanilla checks shaped recipes first, then shapeless ones, in
        // fast-search candidate order.
        for shapeless in [false, true] {
            for &recipe_index in &candidates {
                let recipe = &self.recipes[recipe_index];
                if recipe.shapeless != shapeless {
                    continue;
                }
                if let Some(required) = recipe.requires_trait.as_deref() {
                    if !has_trait(required) {
                        continue;
                    }
                }
                let matched = if recipe.shapeless {
                    if match_shapeless(registry, recipe, grid) {
                        Some(Vec::new())
                    } else {
                        None
                    }
                } else {
                    match_shaped(registry, recipe, grid)
                };
                let Some(matched) = matched else {
                    continue;
                };
                let Some(output) = generate_output(recipe, self, registry, grid, total_hours)
                else {
                    continue;
                };
                let (grid, returned) =
                    consume_input(recipe, self, registry, grid, &output, &matched);
                return Some(CraftingMatch {
                    output,
                    grid,
                    returned,
                    recipe_name: recipe.name.clone(),
                });
            }
        }
        None
    }

    fn candidate_recipes(
        &self,
        registry: &AssetRegistry,
        grid: &[Option<proto::ItemStack>],
    ) -> Vec<usize> {
        if self.fast_search.is_empty() {
            return (0..self.recipes.len()).collect();
        }
        let mut candidates = Vec::new();
        let mut seen = vec![false; self.recipes.len()];
        for stack in grid.iter().flatten() {
            if stack.stack_size.unwrap_or(0) <= 0 {
                continue;
            }
            let item_class = stack.item_class.unwrap_or(-1);
            let code = collectible_code(registry, item_class, stack.item_id.unwrap_or(0))
                .map(strip_domain)
                .unwrap_or("");
            let mut entries = self.fast_wildcard.clone();
            if let Some(exact) = self.fast_exact.get(&(item_class, code.to_string())) {
                entries.extend_from_slice(exact);
            }
            entries.sort_unstable();
            for entry_index in entries {
                let entry = &self.fast_search[entry_index];
                if ingredient_matches(registry, &entry.representative, stack, false) {
                    for &recipe_index in &entry.recipes {
                        if !seen[recipe_index] {
                            seen[recipe_index] = true;
                            candidates.push(recipe_index);
                        }
                    }
                }
            }
        }
        candidates
    }
}

fn parse_grid_recipe(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<GridRecipe> {
    // RecipeBase
    let name = non_empty(reader.string()?);
    let _show_in_created_by = reader.bool()?;
    let average_durability = reader.bool()?;
    let attributes = if !reader.bool()? {
        Some(reader.string()?)
    } else {
        None
    };
    let requires_trait = if reader.bool()? {
        Some(reader.string()?)
    } else {
        None
    };
    let copy_attributes_from = if reader.bool()? {
        Some(reader.string()?)
    } else {
        None
    };
    let allowed_variant_count = reader.i32()?;
    for _ in 0..allowed_variant_count {
        let _key = reader.string()?;
        let count = reader.i32()?;
        for _ in 0..count {
            let _variant = reader.string()?;
        }
    }
    let skip_variant_count = reader.i32()?;
    for _ in 0..skip_variant_count {
        let _key = reader.string()?;
        let count = reader.i32()?;
        for _ in 0..count {
            let _variant = reader.string()?;
        }
    }
    let merge_count = reader.i32()?;
    let mut merge_attributes_from = Vec::with_capacity(merge_count.max(0) as usize);
    for _ in 0..merge_count {
        merge_attributes_from.push(reader.string()?);
    }

    let width = reader.i32()?;
    let height = reader.i32()?;
    if !(0..=3).contains(&width) || !(0..=3).contains(&height) {
        bail!("invalid recipe size {width}x{height}");
    }
    let shapeless = reader.bool()?;
    let output = parse_ingredient(reader, registry)?;
    let mut ingredients = Vec::with_capacity((width * height) as usize);
    for _ in 0..width * height {
        if reader.bool()? {
            ingredients.push(None);
        } else {
            ingredients.push(Some(parse_ingredient(reader, registry)?));
        }
    }
    let _recipe_group = reader.i32()?;
    let _pattern = reader.string()?;

    Ok(GridRecipe {
        width,
        height,
        shapeless,
        ingredients,
        output,
        name,
        requires_trait,
        average_durability,
        copy_attributes_from,
        merge_attributes_from,
        attributes,
    })
}

pub(crate) fn parse_ingredient(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<Ingredient> {
    let matching_type = reader.i32()?;
    let item_class = reader.i32()?;
    let code = if reader.bool()? {
        Some(reader.string()?)
    } else {
        None
    };
    let quantity = reader.i32()?;
    let resolved = if matching_type == 0 && reader.bool()? {
        Some(reader.item_stack()?)
    } else {
        None
    };
    let consume = reader.bool()?;
    let durability_change = reader.i32()?;
    let allowed_variants = if reader.bool()? {
        let count = reader.i32()?;
        let mut variants = Vec::with_capacity(count.max(0) as usize);
        for _ in 0..count {
            variants.push(reader.string()?);
        }
        Some(variants)
    } else {
        None
    };
    let skip_variants = if reader.bool()? {
        let count = reader.i32()?;
        let mut variants = Vec::with_capacity(count.max(0) as usize);
        for _ in 0..count {
            variants.push(reader.string()?);
        }
        Some(variants)
    } else {
        None
    };
    let returned_stack = if reader.bool()? {
        parse_json_item_stack(reader, registry)?
    } else {
        None
    };
    let recipe_attributes = if reader.bool()? {
        Some(reader.string()?)
    } else {
        None
    };
    let id = reader.string()?;
    let tags = parse_tag_condition(reader)?;
    let resolved = resolved.or_else(|| {
        if matching_type != 0 {
            return None;
        }
        let code = code.as_deref()?;
        let short = code.rsplit(':').next().unwrap_or(code);
        let item_id = if item_class == 0 {
            registry
                .block_by_code(code)
                .or_else(|| registry.block_by_code(short))
                .and_then(|block| block.block_id)
        } else {
            registry
                .item_by_code(code)
                .or_else(|| registry.item_by_code(short))
                .and_then(|item| item.item_id)
        }?;
        Some(proto::ItemStack {
            item_class: Some(item_class),
            item_id: Some(item_id),
            stack_size: Some(quantity.max(1)),
            attributes: None,
        })
    });
    Ok(Ingredient {
        matching_type,
        item_class,
        code,
        quantity,
        resolved,
        consume,
        durability_change,
        allowed_variants,
        skip_variants,
        returned_stack,
        recipe_attributes,
        id,
        tags,
    })
}

fn parse_tag_condition(reader: &mut BinaryReader<'_>) -> Result<TagCondition> {
    let count = reader.u16()? as usize;
    if count == 0 {
        return Ok(TagCondition::default());
    }
    let disjunctive = reader.bool()?;
    let mut conditions = Vec::with_capacity(count);
    for _ in 0..count {
        let required = parse_tag_set(reader)?;
        let forbidden = parse_tag_set(reader)?;
        conditions.push(TagRequirement {
            required,
            forbidden,
        });
    }
    Ok(TagCondition {
        conditions,
        disjunctive,
    })
}

fn parse_tag_set(reader: &mut BinaryReader<'_>) -> Result<Vec<u16>> {
    let count = reader.u16()? as usize;
    let mut tags = Vec::with_capacity(count);
    for _ in 0..count {
        tags.push(reader.u16()?);
    }
    Ok(tags)
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

#[derive(Debug, Clone)]
pub struct KnappingRecipe {
    pub id: i32,
    pub ingredient: Ingredient,
    /// 16x16 work layer, indexed `x + z * 16`.
    pub pattern: Vec<bool>,
    pub output: proto::ItemStack,
}

#[derive(Debug, Default)]
pub struct KnappingRecipes {
    recipes: Vec<KnappingRecipe>,
}

impl KnappingRecipes {
    pub fn from_assets(registry: &AssetRegistry) -> Result<Self> {
        let Some(recipe) = registry
            .assets
            .recipes
            .iter()
            .find(|recipe| recipe.code.as_deref() == Some("knappingrecipes"))
        else {
            return Ok(Self::default());
        };
        let quantity = recipe.quantity.unwrap_or(0);
        let data = recipe.data.as_deref().unwrap_or_default();
        let mut reader = BinaryReader::new(data);
        let mut recipes = Vec::with_capacity(quantity.max(0) as usize);
        for index in 0..quantity {
            match parse_knapping_recipe(&mut reader, registry) {
                Ok(recipe) => recipes.push(recipe),
                Err(err) => {
                    warn!("could not decode knapping recipe #{index}: {err:#}");
                    return Ok(Self { recipes });
                }
            }
        }
        debug!("parsed {} knapping recipes", recipes.len());
        Ok(Self { recipes })
    }

    pub fn get(&self, id: i32) -> Option<&KnappingRecipe> {
        self.recipes.iter().find(|recipe| recipe.id == id)
    }

    #[cfg(test)]
    pub(crate) fn all(&self) -> &[KnappingRecipe] {
        &self.recipes
    }
}

fn parse_knapping_recipe(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<KnappingRecipe> {
    let id = reader.i32()?;
    let ingredient_count = reader.i32()?;
    let mut ingredient = None;
    for _ in 0..ingredient_count.max(0) {
        let mut parsed = parse_ingredient(reader, registry)?;
        if parsed.matching_type == 0 && parsed.resolved.is_none() {
            if let Some(code) = parsed.code.as_deref() {
                let short = code.rsplit(':').next().unwrap_or(code);
                let id = if parsed.item_class == 0 {
                    registry
                        .block_by_code(code)
                        .or_else(|| registry.block_by_code(short))
                        .and_then(|block| block.block_id)
                } else {
                    registry
                        .item_by_code(code)
                        .or_else(|| registry.item_by_code(short))
                        .and_then(|item| item.item_id)
                };
                if let Some(id) = id {
                    parsed.resolved = Some(proto::ItemStack {
                        item_class: Some(parsed.item_class),
                        item_id: Some(id),
                        stack_size: Some(parsed.quantity.max(1)),
                        attributes: None,
                    });
                }
            }
        }
        if ingredient.is_none() {
            ingredient = Some(parsed);
        }
    }
    let Some(ingredient) = ingredient else {
        bail!("knapping recipe {id} has no ingredient");
    };

    let layer_count = reader.i32()?;
    let mut pattern = vec![false; 256];
    for layer in 0..layer_count.max(0) {
        let row_count = reader.i32()?;
        let mut rows = Vec::with_capacity(row_count.max(0) as usize);
        for _ in 0..row_count.max(0) {
            rows.push(reader.string()?);
        }
        if layer != 0 {
            continue;
        }
        let width = rows.len();
        let length = rows.first().map(|row| row.chars().count()).unwrap_or(0);
        if width > 16 || length > 16 {
            bail!("knapping recipe {id} pattern is {width}x{length}");
        }
        let start_x = (16 - width) / 2;
        let start_z = (16 - length) / 2;
        for (x, row) in rows.iter().enumerate() {
            for (z, ch) in row.chars().enumerate() {
                if ch != '_' && ch != ' ' {
                    pattern[start_x + x + (start_z + z) * 16] = true;
                }
            }
        }
    }

    let _name = non_empty(reader.string()?);
    let output = parse_json_item_stack(reader, registry)?
        .ok_or_else(|| anyhow::anyhow!("knapping recipe {id} has no resolved output"))?;
    Ok(KnappingRecipe {
        id,
        ingredient,
        pattern,
        output,
    })
}

#[derive(Debug, Clone)]
pub struct ClayFormingRecipe {
    pub id: i32,
    pub ingredient: Ingredient,
    /// 16x16x16 voxel grid, indexed `x * 256 + y * 16 + z`.
    pub pattern: Vec<bool>,
    pub output: proto::ItemStack,
    #[allow(dead_code)]
    pub name: Option<String>,
}

#[derive(Debug, Default)]
pub struct ClayFormingRecipes {
    recipes: Vec<ClayFormingRecipe>,
}

impl ClayFormingRecipes {
    pub fn from_assets(registry: &AssetRegistry) -> Result<Self> {
        let Some(recipe) = registry
            .assets
            .recipes
            .iter()
            .find(|recipe| recipe.code.as_deref() == Some("clayformingrecipes"))
        else {
            return Ok(Self::default());
        };
        let quantity = recipe.quantity.unwrap_or(0);
        let data = recipe.data.as_deref().unwrap_or_default();
        let mut reader = BinaryReader::new(data);
        let mut recipes = Vec::with_capacity(quantity.max(0) as usize);
        for index in 0..quantity {
            match parse_clay_forming_recipe(&mut reader, registry) {
                Ok(recipe) => recipes.push(recipe),
                Err(err) => {
                    warn!("could not decode clay forming recipe #{index}: {err:#}");
                    return Ok(Self { recipes });
                }
            }
        }
        debug!("parsed {} clay forming recipes", recipes.len());
        Ok(Self { recipes })
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.recipes.len()
    }

    pub fn get(&self, id: i32) -> Option<&ClayFormingRecipe> {
        self.recipes.iter().find(|recipe| recipe.id == id)
    }

    #[allow(dead_code)]
    pub fn all(&self) -> &[ClayFormingRecipe] {
        &self.recipes
    }
}

fn parse_clay_forming_recipe(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<ClayFormingRecipe> {
    let id = reader.i32()?;
    let ingredient_count = reader.i32()?;
    let mut ingredient = None;
    for _ in 0..ingredient_count.max(0) {
        let parsed = parse_ingredient(reader, registry)?;
        if ingredient.is_none() {
            ingredient = Some(parsed);
        }
    }
    let Some(ingredient) = ingredient else {
        bail!("clay forming recipe {id} has no ingredient");
    };

    let layer_count = reader.i32()?;
    let mut layers = Vec::with_capacity(layer_count.max(0) as usize);
    for _ in 0..layer_count.max(0) {
        let row_count = reader.i32()?;
        let mut rows = Vec::with_capacity(row_count.max(0) as usize);
        for _ in 0..row_count.max(0) {
            rows.push(reader.string()?);
        }
        layers.push(rows);
    }
    if layers.len() > 16 {
        bail!("clay forming recipe {id} has {} layers", layers.len());
    }
    let width = layers.first().map(|rows| rows.len()).unwrap_or(0);
    let length = layers
        .first()
        .and_then(|rows| rows.first())
        .map(|row| row.chars().count())
        .unwrap_or(0);
    if width > 16 || length > 16 {
        bail!("clay forming recipe {id} pattern is {width}x{length}");
    }

    let _name = non_empty(reader.string()?);
    let output = parse_json_item_stack(reader, registry)?
        .ok_or_else(|| anyhow::anyhow!("clay forming recipe {id} has no resolved output"))?;

    let mut pattern = vec![false; 16 * 16 * 16];
    let start_x = (16 - width) / 2;
    let start_z = (16 - length) / 2;
    for (y, rows) in layers.iter().enumerate() {
        for (x, row) in rows.iter().enumerate() {
            for (z, ch) in row.chars().enumerate() {
                if ch != '_' && ch != ' ' {
                    pattern[(x + start_x) * 256 + y * 16 + (z + start_z)] = true;
                }
            }
        }
    }

    Ok(ClayFormingRecipe {
        id,
        ingredient,
        pattern,
        output,
        name: _name,
    })
}

#[derive(Debug, Clone)]
pub struct SmithingRecipe {
    pub id: i32,
    pub ingredient: Ingredient,
    /// 16x6x16 voxel target, indexed `(x * 6 + y) * 16 + z`.
    pub voxels: Vec<bool>,
    pub output: proto::ItemStack,
    #[allow(dead_code)]
    pub name: Option<String>,
}

#[derive(Debug, Default)]
pub struct SmithingRecipes {
    recipes: Vec<SmithingRecipe>,
    by_id: HashMap<i32, usize>,
}

impl SmithingRecipes {
    pub fn from_assets(registry: &AssetRegistry) -> Result<Self> {
        let Some(recipe_registry) = registry
            .assets
            .recipes
            .iter()
            .find(|recipe| recipe.code.as_deref() == Some("smithingrecipes"))
        else {
            return Ok(Self::default());
        };
        let quantity = recipe_registry.quantity.unwrap_or(0).max(0) as usize;
        let data = recipe_registry.data.as_deref().unwrap_or_default();
        let mut reader = BinaryReader::new(data);
        let mut recipes = Vec::with_capacity(quantity);
        for index in 0..quantity {
            match parse_smithing_recipe(&mut reader, registry) {
                Ok(recipe) => recipes.push(recipe),
                Err(err) => {
                    warn!("could not decode smithing recipe #{index}: {err:#}");
                    break;
                }
            }
        }
        let mut by_id = HashMap::with_capacity(recipes.len());
        for (index, recipe) in recipes.iter().enumerate() {
            by_id.insert(recipe.id, index);
        }
        debug!("parsed {} smithing recipes", recipes.len());
        Ok(Self { recipes, by_id })
    }

    #[allow(dead_code)]
    pub fn all(&self) -> &[SmithingRecipe] {
        &self.recipes
    }

    pub fn get(&self, id: i32) -> Option<&SmithingRecipe> {
        self.by_id.get(&id).map(|index| &self.recipes[*index])
    }

    pub fn matching(
        &self,
        registry: &AssetRegistry,
        stack: &proto::ItemStack,
    ) -> Vec<&SmithingRecipe> {
        self.recipes
            .iter()
            .filter(|recipe| ingredient_matches(registry, &recipe.ingredient, stack, true))
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct CookingRecipeStack {
    pub code: String,
    pub stack: Option<proto::ItemStack>,
    #[allow(dead_code)]
    pub cooked: Option<proto::ItemStack>,
}

#[derive(Debug, Clone)]
pub struct CookingRecipeIngredient {
    pub min_quantity: i32,
    pub max_quantity: i32,
    #[allow(dead_code)]
    pub portion_size_litres: f32,
    #[allow(dead_code)]
    pub type_name: String,
    pub valid_stacks: Vec<CookingRecipeStack>,
}

#[derive(Debug, Clone)]
pub struct CookingPerishable {
    pub fresh_hours: f32,
    pub transition_hours: f32,
    pub transition_ratio: f32,
    pub transitioned_stack: Option<proto::ItemStack>,
}

#[derive(Debug, Clone)]
pub struct CookingRecipe {
    #[allow(dead_code)]
    pub code: String,
    pub ingredients: Vec<CookingRecipeIngredient>,
    pub cooks_into: Option<proto::ItemStack>,
    #[allow(dead_code)]
    pub is_food: bool,
    pub perishable: Option<CookingPerishable>,
}

#[derive(Debug, Default)]
pub struct CookingRecipes {
    recipes: Vec<CookingRecipe>,
}

impl CookingRecipes {
    pub fn from_assets(registry: &AssetRegistry) -> Result<Self> {
        let Some(recipe_registry) = registry
            .assets
            .recipes
            .iter()
            .find(|recipe| recipe.code.as_deref() == Some("cookingrecipes"))
        else {
            return Ok(Self::default());
        };
        let quantity = recipe_registry.quantity.unwrap_or(0).max(0) as usize;
        let data = recipe_registry.data.as_deref().unwrap_or_default();
        let mut reader = BinaryReader::new(data);
        let mut recipes = Vec::with_capacity(quantity);
        for index in 0..quantity {
            match parse_cooking_recipe(&mut reader, registry) {
                Ok(recipe) => recipes.push(recipe),
                Err(err) => {
                    warn!("could not decode cooking recipe #{index}: {err:#}");
                    break;
                }
            }
        }
        debug!("parsed {} cooking recipes", recipes.len());
        Ok(Self { recipes })
    }

    #[allow(dead_code)]
    pub fn all(&self) -> &[CookingRecipe] {
        &self.recipes
    }

    pub fn by_code(&self, code: &str) -> Option<&CookingRecipe> {
        self.recipes.iter().find(|recipe| recipe.code == code)
    }

    pub fn matching(
        &self,
        registry: &AssetRegistry,
        stacks: &[Option<proto::ItemStack>],
    ) -> Option<(&CookingRecipe, i32)> {
        self.recipes.iter().find_map(|recipe| {
            recipe
                .matching_servings(registry, stacks)
                .map(|servings| (recipe, servings))
        })
    }
}

impl CookingRecipe {
    pub fn matching_servings(
        &self,
        registry: &AssetRegistry,
        stacks: &[Option<proto::ItemStack>],
    ) -> Option<i32> {
        let mut ingredients = self.ingredients.clone();
        let mut quantities = vec![0i32; ingredients.len()];
        let mut servings = i32::MAX;
        for stack in stacks.iter().flatten() {
            let mut found = false;
            for (index, ingredient) in ingredients.iter_mut().enumerate() {
                if quantities[index] >= ingredient.max_quantity {
                    continue;
                }
                let Some(matching) = ingredient.matching_stack(registry, stack) else {
                    continue;
                };
                let unit = matching
                    .stack
                    .as_ref()
                    .and_then(|stack| stack.stack_size)
                    .unwrap_or(1)
                    .max(1);
                let mut portion = stack.stack_size.unwrap_or(1).max(1) / unit;
                if let Some(items_per_litre) = stack_items_per_litre(registry, stack) {
                    portion = ((stack.stack_size.unwrap_or(1).max(1) as f32 / unit as f32)
                        / items_per_litre.max(0.0001)
                        / ingredient.portion_size_litres.max(0.0001))
                        as i32;
                }
                if portion <= 0 {
                    return None;
                }
                servings = servings.min(portion);
                quantities[index] += 1;
                found = true;
                break;
            }
            if !found {
                return None;
            }
        }
        if quantities
            .iter()
            .enumerate()
            .any(|(index, quantity)| *quantity < ingredients[index].min_quantity)
        {
            return None;
        }
        // Vanilla rejects uneven ingredient amounts: every input stack must
        // represent exactly the same number of servings.
        for stack in stacks.iter().flatten() {
            let Some((ingredient, matching)) = ingredients.iter().find_map(|ingredient| {
                ingredient
                    .matching_stack(registry, stack)
                    .map(|matching| (ingredient, matching))
            }) else {
                return None;
            };
            let unit = matching
                .stack
                .as_ref()
                .and_then(|stack| stack.stack_size)
                .unwrap_or(1)
                .max(1);
            if let Some(items_per_litre) = stack_items_per_litre(registry, stack) {
                let expected = (servings as f32
                    * items_per_litre
                    * ingredient.portion_size_litres.max(0.0001))
                .round() as i32;
                if stack.stack_size.unwrap_or(1).max(1) / unit != expected {
                    return None;
                }
            } else if stack.stack_size.unwrap_or(1).max(1) / unit != servings {
                return None;
            }
        }
        (servings != i32::MAX && servings > 0).then_some(servings)
    }
}

impl CookingRecipeIngredient {
    pub fn matching_stack<'a>(
        &'a self,
        registry: &AssetRegistry,
        stack: &proto::ItemStack,
    ) -> Option<&'a CookingRecipeStack> {
        cooking_stack_for(registry, self, stack)
    }
}

fn stack_items_per_litre(registry: &AssetRegistry, stack: &proto::ItemStack) -> Option<f32> {
    let raw = match stack.item_class.unwrap_or(1) {
        0 => registry
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.attributes.as_deref())?,
        _ => registry
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.attributes.as_deref())?,
    };
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    value
        .get("waterTightContainerProps")?
        .get("itemsPerLitre")?
        .as_f64()
        .map(|value| value as f32)
}

fn cooking_stack_for<'a>(
    registry: &AssetRegistry,
    ingredient: &'a CookingRecipeIngredient,
    stack: &proto::ItemStack,
) -> Option<&'a CookingRecipeStack> {
    let actual_code = stack_code(registry, stack)?;
    ingredient.valid_stacks.iter().find(|candidate| {
        wildcard_match(&candidate.code, actual_code)
            || candidate
                .stack
                .as_ref()
                .is_some_and(|expected| expected.item_id == stack.item_id)
    })
}

#[allow(dead_code)]
fn stack_matches_code(
    registry: &AssetRegistry,
    expected: &proto::ItemStack,
    actual: &proto::ItemStack,
) -> bool {
    if expected.item_class != actual.item_class {
        return false;
    }
    if expected.item_id == actual.item_id {
        return true;
    }
    let Some(expected_code) = stack_code(registry, expected) else {
        return false;
    };
    let Some(actual_code) = stack_code(registry, actual) else {
        return false;
    };
    wildcard_match(expected_code, actual_code)
}

fn stack_code<'a>(registry: &'a AssetRegistry, stack: &proto::ItemStack) -> Option<&'a str> {
    match stack.item_class.unwrap_or(1) {
        0 => registry
            .block(stack.item_id.unwrap_or(0))
            .and_then(|b| b.code.as_deref()),
        _ => registry
            .item(stack.item_id.unwrap_or(0))
            .and_then(|i| i.code.as_deref()),
    }
}

#[derive(Debug, Clone)]
pub struct BarrelIngredient {
    pub ingredient: Ingredient,
    #[allow(dead_code)]
    pub consume_quantity: Option<i32>,
    #[allow(dead_code)]
    pub consume_litres: Option<f32>,
    #[allow(dead_code)]
    pub litres: f32,
}

#[derive(Debug, Clone)]
pub struct BarrelRecipe {
    pub code: String,
    pub ingredients: Vec<BarrelIngredient>,
    pub output: proto::ItemStack,
    pub output_litres: f32,
    pub seal_hours: f64,
    #[allow(dead_code)]
    pub name: Option<String>,
}

#[derive(Debug, Default)]
pub struct BarrelRecipes {
    recipes: Vec<BarrelRecipe>,
}

impl BarrelRecipes {
    pub fn from_assets(registry: &AssetRegistry) -> Result<Self> {
        let Some(recipe_registry) = registry
            .assets
            .recipes
            .iter()
            .find(|recipe| recipe.code.as_deref() == Some("barrelrecipes"))
        else {
            return Ok(Self::default());
        };
        let quantity = recipe_registry.quantity.unwrap_or(0).max(0) as usize;
        let data = recipe_registry.data.as_deref().unwrap_or_default();
        let mut reader = BinaryReader::new(data);
        let mut recipes = Vec::with_capacity(quantity);
        for index in 0..quantity {
            match parse_barrel_recipe(&mut reader, registry) {
                Ok(recipe) => recipes.push(recipe),
                Err(err) => {
                    warn!("could not decode barrel recipe #{index}: {err:#}");
                    break;
                }
            }
        }
        debug!("parsed {} barrel recipes", recipes.len());
        Ok(Self { recipes })
    }

    pub fn all(&self) -> &[BarrelRecipe] {
        &self.recipes
    }
}

#[derive(Debug, Clone)]
pub struct AlloyRecipe {
    pub ingredients: Vec<(proto::ItemStack, f32, f32)>,
    pub output: proto::ItemStack,
}

#[derive(Debug, Default)]
pub struct AlloyRecipes {
    recipes: Vec<AlloyRecipe>,
}

impl AlloyRecipes {
    pub fn from_assets(registry: &AssetRegistry) -> Result<Self> {
        let Some(recipe_registry) = registry
            .assets
            .recipes
            .iter()
            .find(|recipe| recipe.code.as_deref() == Some("alloyrecipes"))
        else {
            return Ok(Self::default());
        };
        let quantity = recipe_registry.quantity.unwrap_or(0).max(0) as usize;
        let data = recipe_registry.data.as_deref().unwrap_or_default();
        let mut reader = BinaryReader::new(data);
        let mut recipes = Vec::with_capacity(quantity);
        for index in 0..quantity {
            match parse_alloy_recipe(&mut reader, registry) {
                Ok(recipe) => recipes.push(recipe),
                Err(err) => {
                    warn!("could not decode alloy recipe #{index}: {err:#}");
                    break;
                }
            }
        }
        debug!("parsed {} alloy recipes", recipes.len());
        Ok(Self { recipes })
    }

    pub fn all(&self) -> &[AlloyRecipe] {
        &self.recipes
    }

    /// Match a crucible load against the vanilla alloy ratios.
    ///
    /// Ore and other smeltable inputs are converted to their smelted metal
    /// first, exactly like `AlloyRecipeMatches`. Quantities from several slots
    /// of the same metal are aggregated before the min/max ratio test.
    pub fn matching(
        &self,
        registry: &AssetRegistry,
        stacks: &[proto::ItemStack],
    ) -> Option<(&AlloyRecipe, f32)> {
        let effective: Vec<(proto::ItemStack, f32)> = stacks
            .iter()
            .filter_map(|stack| {
                let size = stack.stack_size.unwrap_or(0).max(0) as f32;
                if size <= 0.0 {
                    return None;
                }
                if crate::heating::melting_point(registry, stack) > 0.0 {
                    if let Some(smelted) = crate::heating::smelted_stack(registry, stack) {
                        let ratio = crate::heating::smelt_ratio(registry, stack).max(1) as f32;
                        let output_size = smelted.stack_size.unwrap_or(1).max(1) as f32;
                        return Some((smelted, size * output_size / ratio));
                    }
                }
                Some((stack.clone(), size))
            })
            .collect();
        if effective.is_empty() {
            return None;
        }
        'recipes: for recipe in &self.recipes {
            let mut amounts = vec![0.0f32; recipe.ingredients.len()];
            for (stack, size) in &effective {
                let mut matched = false;
                for (index, (ingredient, _, _)) in recipe.ingredients.iter().enumerate() {
                    if stack_matches_code(registry, ingredient, stack) {
                        amounts[index] += size;
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    continue 'recipes;
                }
            }
            let total: f32 = amounts.iter().sum();
            if total <= 0.0 {
                continue;
            }
            for (index, (_, min, max)) in recipe.ingredients.iter().enumerate() {
                // AlloyRecipe.Matches compares round(amount / total * 10000)
                // against round(minRatio * 10000) and round(maxRatio * 10000).
                let ratio = (amounts[index] / total * 10_000.0).round() as i32;
                let min = (*min * 10_000.0).round() as i32;
                let max = (*max * 10_000.0).round() as i32;
                if ratio < min || ratio > max {
                    continue 'recipes;
                }
            }
            return Some((recipe, total));
        }
        None
    }
}

struct RecipeBaseFields {
    name: Option<String>,
    #[allow(dead_code)]
    requires_trait: Option<String>,
    #[allow(dead_code)]
    attributes: Option<String>,
}

fn parse_recipe_base(reader: &mut BinaryReader<'_>) -> Result<RecipeBaseFields> {
    let name = non_empty(reader.string()?);
    let _show_in_created_by = reader.bool()?;
    let _average_durability = reader.bool()?;
    let attributes = if !reader.bool()? {
        Some(reader.string()?)
    } else {
        None
    };
    let requires_trait = if reader.bool()? {
        Some(reader.string()?)
    } else {
        None
    };
    if reader.bool()? {
        let _copy_attributes_from = reader.string()?;
    }
    let allowed_variant_count = reader.i32()?.max(0);
    for _ in 0..allowed_variant_count {
        let _key = reader.string()?;
        let count = reader.i32()?.max(0);
        for _ in 0..count {
            let _variant = reader.string()?;
        }
    }
    let skip_variant_count = reader.i32()?.max(0);
    for _ in 0..skip_variant_count {
        let _key = reader.string()?;
        let count = reader.i32()?.max(0);
        for _ in 0..count {
            let _variant = reader.string()?;
        }
    }
    let merge_count = reader.i32()?.max(0);
    for _ in 0..merge_count {
        let _code = reader.string()?;
    }
    Ok(RecipeBaseFields {
        name,
        requires_trait,
        attributes,
    })
}

fn read_string_array(reader: &mut BinaryReader<'_>) -> Result<Vec<String>> {
    let count = reader.i32()?.max(0) as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(reader.string()?);
    }
    Ok(out)
}

fn parse_smithing_recipe(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<SmithingRecipe> {
    let id = reader.i32()?;
    let ingredient_count = reader.i32()?.max(0) as usize;
    let mut ingredients = Vec::with_capacity(ingredient_count);
    for _ in 0..ingredient_count {
        ingredients.push(parse_ingredient(reader, registry)?);
    }
    if ingredients.len() != 1 {
        bail!("smithing recipe {id} has {} ingredients", ingredients.len());
    }
    let layer_count = reader.i32()?.max(0) as usize;
    let mut layers = Vec::with_capacity(layer_count);
    for _ in 0..layer_count {
        layers.push(read_string_array(reader)?);
    }
    let name = non_empty(reader.string()?);
    let output = parse_json_item_stack(reader, registry)?
        .ok_or_else(|| anyhow::anyhow!("smithing recipe {id} has no output"))?;

    let width = layers.first().map(|rows| rows.len()).unwrap_or(0);
    let length = layers
        .first()
        .and_then(|rows| rows.first())
        .map(|row| row.len())
        .unwrap_or(0);
    let mut voxels = vec![false; 16 * 6 * 16];
    let start_x = (16usize.saturating_sub(width)) / 2;
    let start_z = (16usize.saturating_sub(length)) / 2;
    for (y, rows) in layers.iter().enumerate().take(6) {
        for (x, row) in rows.iter().enumerate().take(16) {
            for (z, ch) in row.chars().enumerate().take(16) {
                if ch != '_' && ch != ' ' {
                    // LayeredVoxelRecipe rotates the X/Z axes for smithing.
                    let vx = z + start_z;
                    let vz = x + start_x;
                    if vx < 16 && vz < 16 {
                        voxels[(vx * 6 + y) * 16 + vz] = true;
                    }
                }
            }
        }
    }
    Ok(SmithingRecipe {
        id,
        ingredient: ingredients.remove(0),
        voxels,
        output,
        name,
    })
}

fn parse_cooking_recipe(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<CookingRecipe> {
    let code = reader.string()?;
    let ingredient_count = reader.i32()?.max(0) as usize;
    let mut ingredients = Vec::with_capacity(ingredient_count);
    for _ in 0..ingredient_count {
        ingredients.push(parse_cooking_ingredient(reader, registry)?);
    }
    if !reader.bool()? {
        let _shape = reader.string()?;
    }
    let perishable = parse_transitionable_properties(reader, registry)?;
    let cooks_into = if reader.bool()? {
        parse_json_item_stack(reader, registry)?
    } else {
        None
    };
    let is_food = reader.bool()?;
    Ok(CookingRecipe {
        code,
        ingredients,
        cooks_into,
        is_food,
        perishable,
    })
}

fn parse_cooking_ingredient(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<CookingRecipeIngredient> {
    let _code = reader.string()?;
    let min_quantity = reader.i32()?;
    let max_quantity = reader.i32()?;
    let portion_size_litres = reader.f32()?;
    let type_name = reader.string()?;
    let valid_count = reader.i32()?.max(0) as usize;
    let mut valid_stacks = Vec::with_capacity(valid_count);
    for _ in 0..valid_count {
        let (code, stack) = parse_json_item_stack_raw(reader, registry)?;
        if !reader.bool()? {
            let _shape_element = reader.string()?;
        }
        if !reader.bool()? {
            let _texture_from = reader.string()?;
            let _texture_to = reader.string()?;
        }
        let cooked = if !reader.bool()? {
            parse_json_item_stack(reader, registry)?
        } else {
            None
        };
        valid_stacks.push(CookingRecipeStack {
            code,
            stack,
            cooked,
        });
    }
    Ok(CookingRecipeIngredient {
        min_quantity,
        max_quantity,
        portion_size_litres,
        type_name,
        valid_stacks,
    })
}

fn parse_transitionable_properties(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<Option<CookingPerishable>> {
    let transition_type = reader.u16()?;
    let fresh_hours = parse_nat_float(reader)?;
    let transition_hours = parse_nat_float(reader)?;
    let transitioned_stack = parse_json_item_stack(reader, registry)?;
    let transition_ratio = reader.f32()?;
    // Type 0 is Perish. Other transitions are not part of meal freshness.
    if transition_type != 0 {
        return Ok(None);
    }
    Ok(Some(CookingPerishable {
        fresh_hours,
        transition_hours,
        transition_ratio,
        transitioned_stack,
    }))
}

fn parse_nat_float(reader: &mut BinaryReader<'_>) -> Result<f32> {
    let offset = reader.f32()?;
    let average = reader.f32()?;
    let _variance = reader.f32()?;
    let _distribution = reader.u8()?;
    Ok(offset + average)
}

fn parse_barrel_recipe(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<BarrelRecipe> {
    let base = parse_recipe_base(reader)?;
    let code = reader.string()?;
    let ingredient_count = reader.i32()?.max(0) as usize;
    let mut ingredients = Vec::with_capacity(ingredient_count);
    for _ in 0..ingredient_count {
        let ingredient = parse_ingredient(reader, registry)?;
        let consume_quantity = reader.bool()?.then(|| reader.i32()).transpose()?;
        let consume_litres = reader.bool()?.then(|| reader.f32()).transpose()?;
        let litres = reader.f32()?;
        ingredients.push(BarrelIngredient {
            ingredient,
            consume_quantity,
            consume_litres,
            litres,
        });
    }
    let output = parse_json_item_stack(reader, registry)?
        .ok_or_else(|| anyhow::anyhow!("barrel recipe {code} has no output"))?;
    let output_litres = reader.f32()?;
    let seal_hours = reader.f64()?;
    Ok(BarrelRecipe {
        code,
        ingredients,
        output,
        output_litres,
        seal_hours,
        name: base.name,
    })
}

fn parse_alloy_recipe(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<AlloyRecipe> {
    let ingredient_count = reader.i32()?.max(0) as usize;
    let mut ingredients = Vec::with_capacity(ingredient_count);
    for _ in 0..ingredient_count {
        let stack = parse_json_item_stack(reader, registry)?
            .ok_or_else(|| anyhow::anyhow!("alloy ingredient did not resolve"))?;
        let min_ratio = reader.f32()?;
        let max_ratio = reader.f32()?;
        ingredients.push((stack, min_ratio, max_ratio));
    }
    let output = parse_json_item_stack(reader, registry)?
        .ok_or_else(|| anyhow::anyhow!("alloy recipe has no output"))?;
    Ok(AlloyRecipe {
        ingredients,
        output,
    })
}

pub(crate) fn parse_json_item_stack_public(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<Option<proto::ItemStack>> {
    parse_json_item_stack(reader, registry)
}

fn parse_json_item_stack(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<Option<proto::ItemStack>> {
    Ok(parse_json_item_stack_raw(reader, registry)?.1)
}

fn parse_json_item_stack_raw(
    reader: &mut BinaryReader<'_>,
    registry: &AssetRegistry,
) -> Result<(String, Option<proto::ItemStack>)> {
    let item_type = reader.i16()? as i32;
    let code = reader.string()?;
    let stack_size = reader.i32()?.max(1);
    let resolved = if reader.bool()? {
        Some(reader.item_stack()?)
    } else {
        None
    };
    if reader.bool()? {
        let _attributes = reader.string()?;
    }
    if let Some(mut stack) = resolved {
        if stack.stack_size.unwrap_or(0) <= 0 {
            stack.stack_size = Some(stack_size);
        }
        return Ok((code, Some(stack)));
    }
    let short = code.rsplit(':').next().unwrap_or(&code);
    let id = if item_type == 0 {
        registry
            .block_by_code(&code)
            .or_else(|| registry.block_by_code(short))
            .and_then(|block| block.block_id)
    } else {
        registry
            .item_by_code(&code)
            .or_else(|| registry.item_by_code(short))
            .and_then(|item| item.item_id)
    };
    Ok((
        code,
        id.map(|id| proto::ItemStack {
            item_class: Some(item_type),
            item_id: Some(id),
            stack_size: Some(stack_size),
            attributes: None,
        }),
    ))
}

fn match_shaped(
    registry: &AssetRegistry,
    recipe: &GridRecipe,
    grid: &[Option<proto::ItemStack>],
) -> Option<Vec<MatchedIngredient>> {
    let grid_width = 3;
    let grid_height = 3;
    if grid_width < recipe.width || grid_height < recipe.height {
        return None;
    }
    for col_start in 0..=grid_width - recipe.width {
        for row_start in 0..=grid_height - recipe.height {
            let mut matched = Vec::new();
            let mut ok = true;
            for col in 0..grid_width {
                for row in 0..grid_height {
                    let grid_index = (row * grid_width + col) as usize;
                    let input = grid[grid_index].as_ref();
                    let recipe_col = col - col_start;
                    let recipe_row = row - row_start;
                    let ingredient = if recipe_col >= 0
                        && recipe_col < recipe.width
                        && recipe_row >= 0
                        && recipe_row < recipe.height
                    {
                        let index = (recipe_row * recipe.width + recipe_col) as usize;
                        recipe
                            .ingredients
                            .get(index)
                            .and_then(|entry| entry.as_ref().map(|ingredient| (index, ingredient)))
                    } else {
                        None
                    };
                    match (input, ingredient) {
                        (None, None) => {}
                        (Some(stack), Some((ingredient_index, ingredient))) => {
                            if !ingredient_matches(registry, ingredient, stack, true)
                                || !matches_for_crafting(registry, recipe, ingredient, stack)
                            {
                                ok = false;
                                break;
                            }
                            matched.push(MatchedIngredient {
                                slot: grid_index,
                                ingredient_index,
                                quantity: ingredient.quantity.max(1),
                            });
                        }
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok {
                    break;
                }
            }
            if ok {
                return Some(matched);
            }
        }
    }
    None
}

fn match_shapeless(
    registry: &AssetRegistry,
    recipe: &GridRecipe,
    grid: &[Option<proto::ItemStack>],
) -> bool {
    // RecipeBase.MatchesShapeLess: merge identical supplied stacks, then
    // satisfy wildcard and tool ingredients, then exact ingredient stacks.
    let mut supplied: Vec<proto::ItemStack> = Vec::new();
    for stack in grid.iter().flatten() {
        if let Some(existing) = supplied
            .iter_mut()
            .find(|existing| stack_satisfies(existing, stack))
        {
            existing.stack_size =
                Some(existing.stack_size.unwrap_or(0) + stack.stack_size.unwrap_or(0));
        } else {
            supplied.push(stack.clone());
        }
    }

    for ingredient in recipe
        .ingredients
        .iter()
        .flatten()
        .filter(|ingredient| ingredient.matching_type != 0)
    {
        let mut found = None;
        for (index, input) in supplied.iter().enumerate() {
            if ingredient.item_class == input.item_class.unwrap_or(-1)
                && wildcard_matches_allowed(
                    ingredient.code.as_deref(),
                    collectible_code(
                        registry,
                        input.item_class.unwrap_or(-1),
                        input.item_id.unwrap_or(0),
                    ),
                    ingredient.allowed_variants.as_deref(),
                )
                && input.stack_size.unwrap_or(0) >= ingredient.quantity
                && ingredient.tags.matches(collectible_tags(
                    registry,
                    input.item_class.unwrap_or(-1),
                    input.item_id.unwrap_or(0),
                ))
                && matches_for_crafting(registry, recipe, ingredient, input)
            {
                found = Some(index);
                break;
            }
        }
        let Some(index) = found else {
            return false;
        };
        supplied.remove(index);
    }

    // Merge exact ingredient stacks, preserving their order.
    let mut ingredient_stacks: Vec<(proto::ItemStack, &Ingredient)> = Vec::new();
    for ingredient in recipe
        .ingredients
        .iter()
        .flatten()
        .filter(|ingredient| ingredient.matching_type == 0)
    {
        let Some(resolved) = ingredient.resolved.as_ref() else {
            continue;
        };
        let mut merged = false;
        if ingredient.recipe_attributes.is_none() {
            if let Some((stack, _)) = ingredient_stacks
                .iter_mut()
                .find(|(stack, _)| stack_equals(stack, resolved))
            {
                stack.stack_size =
                    Some(stack.stack_size.unwrap_or(0) + resolved.stack_size.unwrap_or(0));
                merged = true;
            }
        }
        if !merged {
            ingredient_stacks.push((resolved.clone(), ingredient));
        }
    }

    if ingredient_stacks.len() != supplied.len() {
        return false;
    }

    for (stack, ingredient) in ingredient_stacks {
        let mut found = None;
        for (index, input) in supplied.iter().enumerate() {
            if stack_satisfies(&stack, input)
                && stack.stack_size.unwrap_or(0) <= input.stack_size.unwrap_or(0)
                && matches_for_crafting(registry, recipe, ingredient, input)
            {
                found = Some(index);
                break;
            }
        }
        let Some(index) = found else {
            return false;
        };
        supplied.remove(index);
    }
    true
}

fn consume_input(
    recipe: &GridRecipe,
    recipes: &CraftingRecipes,
    registry: &AssetRegistry,
    grid: &[Option<proto::ItemStack>],
    output: &proto::ItemStack,
    matched: &[MatchedIngredient],
) -> (Vec<Option<proto::ItemStack>>, Vec<proto::ItemStack>) {
    let mut grid: Vec<Option<proto::ItemStack>> = grid.to_vec();
    let mut returned = Vec::new();

    // CollectibleBehaviorWearable.ConsumeCraftingIngredients: repair recipes
    // consume the worn item and one material from every other input slot.
    if has_behavior(registry, output, "Wearable")
        && recipe
            .name
            .as_deref()
            .is_some_and(|name| name.contains("repair"))
    {
        if let Some(plan) = repair_plan(recipe, recipes, registry, grid.as_slice(), output) {
            for stack in grid.iter_mut() {
                let Some(current) = stack.as_mut() else {
                    continue;
                };
                if current.item_class == output.item_class && current.item_id == output.item_id {
                    *stack = None;
                } else if plan.mat_cost > 0 {
                    let take = current.stack_size.unwrap_or(0).min(plan.mat_cost);
                    let left = current.stack_size.unwrap_or(0) - take;
                    if left <= 0 {
                        *stack = None;
                    } else {
                        current.stack_size = Some(left);
                    }
                }
            }
            return (grid, returned);
        }
    }

    // BlockMicroBlock.ConsumeCraftingIngredients: one item from every input
    // slot that contributes any material used by the combined chiseled block.
    if is_microblock(registry, output) && recipe.name.as_deref() == Some("chiseledblockcombine") {
        apply_microblock_consumption(registry, output, &mut grid);
        return (grid, returned);
    }

    if recipe.shapeless {
        consume_shapeless(registry, recipe, &mut grid, &mut returned);
    } else {
        consume_shaped(registry, recipe, &mut grid, matched, &mut returned);
    }
    (grid, returned)
}

fn consume_shaped(
    registry: &AssetRegistry,
    recipe: &GridRecipe,
    grid: &mut [Option<proto::ItemStack>],
    matched: &[MatchedIngredient],
    returned: &mut Vec<proto::ItemStack>,
) {
    for matched in matched {
        let Some(ingredient) = recipe
            .ingredients
            .get(matched.ingredient_index)
            .and_then(Option::as_ref)
        else {
            continue;
        };
        let Some(stack) = grid[matched.slot].take() else {
            continue;
        };
        grid[matched.slot] = consume_stack(
            registry,
            recipe,
            ingredient,
            stack,
            matched.quantity,
            returned,
        );
    }
}

fn consume_shapeless(
    registry: &AssetRegistry,
    recipe: &GridRecipe,
    grid: &mut [Option<proto::ItemStack>],
    returned: &mut Vec<proto::ItemStack>,
) {
    let mut exact: Vec<Ingredient> = Vec::new();
    let mut wildcard_and_tools: Vec<Ingredient> = Vec::new();
    for ingredient in recipe.ingredients.iter().flatten() {
        if ingredient.matching_type != 0 || !ingredient.consume {
            wildcard_and_tools.push(ingredient.clone());
            continue;
        }
        let Some(resolved) = ingredient.resolved.as_ref() else {
            continue;
        };
        if let Some(existing) = exact.iter_mut().find(|existing| {
            existing
                .resolved
                .as_ref()
                .is_some_and(|existing| stack_satisfies(existing, resolved))
        }) {
            if let Some(existing) = existing.resolved.as_mut() {
                existing.stack_size =
                    Some(existing.stack_size.unwrap_or(0) + resolved.stack_size.unwrap_or(0));
            }
        } else {
            exact.push(ingredient.clone());
        }
    }

    for slot in 0..grid.len() {
        let Some(mut stack) = grid[slot].take() else {
            continue;
        };

        if let Some(index) = exact.iter().position(|ingredient| {
            ingredient
                .resolved
                .as_ref()
                .is_some_and(|resolved| stack_satisfies(resolved, &stack))
        }) {
            let ingredient = exact[index].clone();
            let Some(resolved) = ingredient.resolved.as_ref() else {
                continue;
            };
            let stack_size = resolved.stack_size.unwrap_or(0);
            let quantity = stack_size.min(stack.stack_size.unwrap_or(0));
            if let Some(next) =
                consume_stack(registry, recipe, &ingredient, stack, quantity, returned)
            {
                stack = next;
            } else {
                if stack_size - quantity <= 0 {
                    exact.remove(index);
                }
                continue;
            }
            if stack_size - quantity <= 0 {
                exact.remove(index);
            }
        }

        if let Some(index) = wildcard_and_tools.iter().position(|ingredient| {
            ingredient.item_class == stack.item_class.unwrap_or(-1)
                && wildcard_matches_allowed(
                    ingredient.code.as_deref(),
                    collectible_code(
                        registry,
                        stack.item_class.unwrap_or(-1),
                        stack.item_id.unwrap_or(0),
                    ),
                    ingredient.allowed_variants.as_deref(),
                )
                && ingredient.tags.matches(collectible_tags(
                    registry,
                    stack.item_class.unwrap_or(-1),
                    stack.item_id.unwrap_or(0),
                ))
        }) {
            let mut ingredient = wildcard_and_tools[index].clone();
            let quantity = ingredient.quantity.min(stack.stack_size.unwrap_or(0));
            if let Some(next) =
                consume_stack(registry, recipe, &ingredient, stack, quantity, returned)
            {
                stack = next;
            } else {
                wildcard_and_tools.remove(index);
                continue;
            }
            if !ingredient.consume {
                wildcard_and_tools.remove(index);
            } else {
                ingredient.quantity -= quantity;
                if ingredient.quantity <= 0 {
                    wildcard_and_tools.remove(index);
                } else {
                    wildcard_and_tools[index] = ingredient;
                }
            }
        }

        grid[slot] = if stack.stack_size.unwrap_or(0) > 0 {
            Some(stack)
        } else {
            None
        };
    }
}

fn consume_stack(
    registry: &AssetRegistry,
    recipe: &GridRecipe,
    ingredient: &Ingredient,
    mut stack: proto::ItemStack,
    quantity: i32,
    returned: &mut Vec<proto::ItemStack>,
) -> Option<proto::ItemStack> {
    if collectible_bool_attr(registry, &stack, "noConsumeOnCrafting") {
        return Some(stack);
    }

    // BlockLiquidContainerBase.OnConsumedByCrafting.
    if is_liquid_container(registry, &stack) {
        if let Some(props) = liquid_props(recipe, ingredient) {
            if props.consume_container {
                let left = stack.stack_size.unwrap_or(0) - quantity;
                if left <= 0 {
                    return None;
                }
                stack.stack_size = Some(left);
            } else if let Some(content) = get_content(registry, &stack) {
                let stack_size = stack.stack_size.unwrap_or(1).max(1);
                let amount = ((items_per_litre(registry, &content) * props.litres)
                    / stack_size as f32) as i32;
                let content = take_content(content, amount);
                set_content(&mut stack, content);
            }
            return Some(stack);
        }
    }

    // BlockPie.OnConsumedByCrafting.
    if recipe.name.as_deref() == Some("pieslice") && is_pie(registry, &stack) {
        let mut source = Some(stack);
        let _slice = take_pie_slice(&mut source);
        if let Some(mut source) = source {
            if stack_int(&source, "pieSize").unwrap_or(0) == 1 {
                set_stack_float(&mut source, "quantityServings", 0.25);
                set_stack_bool(&mut source, "bakeable", false);
            }
            return Some(source);
        }
        return None;
    }

    if ingredient.consume {
        if let Some(returned_stack) = &ingredient.returned_stack {
            returned.push(returned_stack.clone());
        }
        let left = stack.stack_size.unwrap_or(0) - quantity;
        if left <= 0 {
            return None;
        }
        stack.stack_size = Some(left);
        Some(stack)
    } else if ingredient.durability_change < 0 {
        damage_buffs(&mut stack);
        let max = max_durability_for_stack(Some(registry), &stack);
        let remaining = remaining_durability(&stack, max) + ingredient.durability_change;
        if remaining <= 0 {
            None
        } else {
            set_stack_int(&mut stack, "durability", remaining.min(max.max(remaining)));
            Some(stack)
        }
    } else {
        Some(stack)
    }
}

fn take_pie_slice(source: &mut Option<proto::ItemStack>) -> Option<proto::ItemStack> {
    let mut source_stack = source.take()?;
    let mut out = source_stack.clone();
    let size = stack_int(&source_stack, "pieSize").unwrap_or(0);
    let has_servings = has_stack_attr(&source_stack, "quantityServings");
    let servings = stack_float(&source_stack, "quantityServings").unwrap_or(0.0);
    if size <= 1 && !has_servings {
        set_stack_float(&mut out, "quantityServings", 0.25);
    } else {
        set_stack_int(&mut source_stack, "pieSize", size - 1);
        if has_servings {
            set_stack_float(&mut source_stack, "quantityServings", servings - 0.25);
        }
        set_stack_int(&mut out, "pieSize", 1);
        set_stack_float(&mut out, "quantityServings", 0.25);
        *source = Some(source_stack);
    }
    set_stack_bool(&mut out, "bakeable", false);
    Some(out)
}

fn apply_microblock_consumption(
    registry: &AssetRegistry,
    output: &proto::ItemStack,
    grid: &mut [Option<proto::ItemStack>],
) {
    let consumed = stack_int_array(output, "materials").unwrap_or_default();
    for stack in grid.iter_mut() {
        let Some(current) = stack.as_mut() else {
            continue;
        };
        let provided = microblock_materials(registry, current);
        if consumed.iter().any(|id| provided.contains(id)) {
            let left = current.stack_size.unwrap_or(0) - 1;
            if left <= 0 {
                *stack = None;
            } else {
                current.stack_size = Some(left);
            }
        }
    }
}

fn microblock_materials(registry: &AssetRegistry, stack: &proto::ItemStack) -> Vec<i32> {
    if let Some(ids) = stack_int_array(stack, "materials") {
        return ids;
    }
    if let Some(codes) = stack_string_array(stack, "materials") {
        return codes
            .iter()
            .filter_map(|code| {
                registry
                    .block_by_code(code)
                    .or_else(|| registry.block_by_code(code.rsplit(':').next().unwrap_or(code)))
                    .and_then(|block| block.block_id)
            })
            .collect();
    }
    Vec::new()
}

fn matches_for_crafting(
    registry: &AssetRegistry,
    recipe: &GridRecipe,
    ingredient: &Ingredient,
    stack: &proto::ItemStack,
) -> bool {
    if !ingredient.consume && ingredient.durability_change < 0 {
        let max = max_durability_for_stack(Some(registry), stack);
        if remaining_durability(stack, max) + ingredient.durability_change < 0 {
            return false;
        }
    }

    if is_liquid_container(registry, stack) {
        if let Some(props) = liquid_props(recipe, ingredient) {
            if !liquid_content_matches(registry, stack, &props) {
                return false;
            }
        }
    }

    if recipe.name.as_deref() == Some("pieslice") && is_pie(registry, stack) {
        if stack_int(stack, "pieSize").unwrap_or(0) <= 1 {
            return false;
        }
    }

    if is_microblock(registry, stack) {
        if stack_string_array(stack, "materials").is_some_and(|materials| materials.len() > 2) {
            return false;
        }
    }

    if is_fishing_pole(registry, stack)
        && recipe.ingredients.iter().flatten().any(|ingredient| {
            ingredient
                .resolved
                .as_ref()
                .is_some_and(|stack| collectible_bool_attr(registry, stack, "isFishBait"))
        })
        && has_stack_attr(stack, "fishingBait")
    {
        return false;
    }

    true
}

#[derive(Debug, Clone)]
struct LiquidProps {
    required_content: serde_json::Value,
    litres: f32,
    consume_container: bool,
}

fn liquid_props(recipe: &GridRecipe, ingredient: &Ingredient) -> Option<LiquidProps> {
    if let Some(raw) = ingredient.recipe_attributes.as_deref() {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
            if value.get("requiresContent").is_some() {
                return LiquidProps::from_value(&value);
            }
        }
    }
    let raw = recipe.attributes.as_deref()?;
    let value = serde_json::from_str::<serde_json::Value>(raw).ok()?;
    LiquidProps::from_value(value.get("liquidContainerProps")?)
}

impl LiquidProps {
    fn from_value(value: &serde_json::Value) -> Option<Self> {
        Some(Self {
            required_content: value.get("requiresContent")?.clone(),
            litres: value
                .get("requiresLitres")
                .and_then(|value| value.as_f64())
                .unwrap_or(0.0) as f32,
            consume_container: value
                .get("consumeContainer")
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        })
    }
}

fn liquid_content_matches(
    registry: &AssetRegistry,
    container: &proto::ItemStack,
    props: &LiquidProps,
) -> bool {
    let Some(content) = get_content(registry, container) else {
        return false;
    };
    let item_type = props
        .required_content
        .get("type")
        .and_then(|value| value.as_str())
        .unwrap_or("block");
    let item_class = i32::from(item_type == "item");
    if content.item_class != Some(item_class) {
        return false;
    }
    let Some(code) = props
        .required_content
        .get("code")
        .and_then(|value| value.as_str())
    else {
        return false;
    };
    let Some(content_code) = collectible_code(
        registry,
        content.item_class.unwrap_or(-1),
        content.item_id.unwrap_or(0),
    ) else {
        return false;
    };
    if code.contains('*') {
        if !wildcard_match(strip_domain(code), strip_domain(content_code)) {
            return false;
        }
    } else if strip_domain(code) != strip_domain(content_code) {
        return false;
    }
    if !attributes_are_ignored_only(content.attributes.as_deref()) {
        return false;
    }
    let stack_size = container.stack_size.unwrap_or(1).max(1);
    let needed = ((items_per_litre(registry, &content) * props.litres) as i32) / stack_size;
    content.stack_size.unwrap_or(0) >= needed
}

fn get_content(registry: &AssetRegistry, container: &proto::ItemStack) -> Option<proto::ItemStack> {
    let (tree, _) = treeattr::decode(container.attributes.as_deref()?).ok()?;
    if let Some((_, Attr::Tree(contents))) = tree.iter().find(|(key, _)| key == "contents") {
        for (key, value) in contents {
            if key == "0" {
                if let Attr::ItemStack(Some(stack)) = value {
                    return Some(item_stack_from_attr(registry, stack));
                }
            }
        }
    }
    if let Some((_, Attr::TreeArray(contents))) = tree.iter().find(|(key, _)| key == "ucontents") {
        if let Some(entry) = contents.first() {
            return item_stack_from_json_tree(registry, entry);
        }
    }
    None
}

fn set_content(container: &mut proto::ItemStack, content: Option<proto::ItemStack>) {
    let mut tree = stack_attributes(container);
    tree.retain(|(key, _)| key != "contents" && key != "ucontents");
    if let Some(content) = content {
        tree.push((
            "contents".to_string(),
            Attr::Tree(vec![(
                "0".to_string(),
                Attr::ItemStack(Some(treeattr::ItemStackAttr::from_proto(&content))),
            )]),
        ));
    }
    set_stack_attributes(container, tree);
}

fn take_content(mut content: proto::ItemStack, quantity: i32) -> Option<proto::ItemStack> {
    if quantity <= 0 {
        return Some(content);
    }
    let left = content.stack_size.unwrap_or(0) - quantity;
    if left <= 0 {
        None
    } else {
        content.stack_size = Some(left);
        Some(content)
    }
}

fn items_per_litre(registry: &AssetRegistry, stack: &proto::ItemStack) -> f32 {
    collectible_json(registry, stack)
        .and_then(|json| {
            json.get("waterTightContainerProps")
                .and_then(|props| props.get("itemsPerLitre"))
                .and_then(|value| value.as_f64())
        })
        .unwrap_or(1.0) as f32
}

fn item_stack_from_attr(
    _registry: &AssetRegistry,
    stack: &treeattr::ItemStackAttr,
) -> proto::ItemStack {
    proto::ItemStack {
        item_class: Some(stack.class),
        item_id: Some(stack.id),
        stack_size: Some(stack.size),
        attributes: if stack.attributes.is_empty() {
            None
        } else {
            Some(treeattr::encode(&stack.attributes))
        },
    }
}

fn item_stack_from_json_tree(registry: &AssetRegistry, tree: &Tree) -> Option<proto::ItemStack> {
    let item_type = tree
        .iter()
        .find(|(key, _)| key == "type")
        .and_then(|(_, value)| match value {
            Attr::Str(value) => Some(value.as_str()),
            _ => None,
        })
        .unwrap_or("block");
    let code = tree
        .iter()
        .find(|(key, _)| key == "code")
        .and_then(|(_, value)| match value {
            Attr::Str(value) => Some(value.as_str()),
            _ => None,
        })?;
    let quantity = tree
        .iter()
        .find(|(key, _)| key == "quantity")
        .and_then(|(_, value)| match value {
            Attr::Int(value) => Some(*value),
            _ => None,
        })
        .unwrap_or(1);
    let item_class = i32::from(item_type == "item");
    let short = code.rsplit(':').next().unwrap_or(code);
    let id = if item_class == 0 {
        registry
            .block_by_code(code)
            .or_else(|| registry.block_by_code(short))
            .and_then(|block| block.block_id)
    } else {
        registry
            .item_by_code(code)
            .or_else(|| registry.item_by_code(short))
            .and_then(|item| item.item_id)
    }?;
    let attributes = tree
        .iter()
        .find(|(key, _)| key == "attributes")
        .and_then(|(_, value)| match value {
            Attr::Tree(tree) => Some(treeattr::encode(tree)),
            _ => None,
        });
    Some(proto::ItemStack {
        item_class: Some(item_class),
        item_id: Some(id),
        stack_size: Some(quantity),
        attributes,
    })
}

fn collectible_class<'a>(registry: &'a AssetRegistry, stack: &proto::ItemStack) -> Option<&'a str> {
    match stack.item_class {
        Some(0) => registry
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.blockclass.as_deref()),
        _ => registry
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.item_class.as_deref()),
    }
}

fn is_liquid_container(registry: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    collectible_class(registry, stack).is_some_and(|class| {
        class.contains("LiquidContainer")
            || matches!(
                class,
                "BlockBucket" | "BlockBarrel" | "BlockBoiler" | "BlockCondenser"
            )
    })
}

fn is_pie(registry: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    collectible_class(registry, stack) == Some("BlockPie")
}

fn is_microblock(registry: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    collectible_class(registry, stack)
        .is_some_and(|class| class == "BlockMicroBlock" || class.starts_with("BlockChisel"))
}

fn is_nugget(registry: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    collectible_class(registry, stack) == Some("ItemNugget")
        || collectible_code(
            registry,
            stack.item_class.unwrap_or(-1),
            stack.item_id.unwrap_or(0),
        )
        .is_some_and(|code| code.starts_with("nugget-"))
}

fn is_fishing_pole(registry: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    collectible_class(registry, stack) == Some("ItemFishingPole")
}

fn has_behavior(registry: &AssetRegistry, stack: &proto::ItemStack, behavior: &str) -> bool {
    collectible_behaviors(registry, stack)
        .iter()
        .any(|code| *code == behavior)
}

fn collectible_bool_attr(registry: &AssetRegistry, stack: &proto::ItemStack, key: &str) -> bool {
    collectible_json(registry, stack)
        .and_then(|json| json.get(key).and_then(|value| value.as_bool()))
        .unwrap_or(false)
}

fn has_stack_attr(stack: &proto::ItemStack, key: &str) -> bool {
    stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok())
        .is_some_and(|(tree, _)| tree.iter().any(|(existing, _)| existing == key))
}

fn stack_int_array(stack: &proto::ItemStack, key: &str) -> Option<Vec<i32>> {
    let (tree, _) = treeattr::decode(stack.attributes.as_deref()?).ok()?;
    tree.iter().find_map(|(existing, value)| {
        (existing == key).then(|| match value {
            Attr::IntArray(values) => Some(values.clone()),
            _ => None,
        })?
    })
}

fn stack_string_array(stack: &proto::ItemStack, key: &str) -> Option<Vec<String>> {
    let (tree, _) = treeattr::decode(stack.attributes.as_deref()?).ok()?;
    tree.iter().find_map(|(existing, value)| {
        (existing == key).then(|| match value {
            Attr::StringArray(values) => Some(values.clone()),
            _ => None,
        })?
    })
}

fn stack_float(stack: &proto::ItemStack, key: &str) -> Option<f32> {
    let (tree, _) = treeattr::decode(stack.attributes.as_deref()?).ok()?;
    treeattr::get_float_path(&tree, key)
}

fn stack_int(stack: &proto::ItemStack, key: &str) -> Option<i32> {
    stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::get_int_attribute(data, key))
}

fn set_stack_int_array(stack: &mut proto::ItemStack, key: &str, values: &[i32]) {
    let mut attributes = stack_attributes(stack);
    attributes.retain(|(existing, _)| existing != key);
    attributes.push((key.to_string(), Attr::IntArray(values.to_vec())));
    set_stack_attributes(stack, attributes);
}

fn set_stack_itemstack(stack: &mut proto::ItemStack, key: &str, value: &proto::ItemStack) {
    let mut attributes = stack_attributes(stack);
    attributes.retain(|(existing, _)| existing != key);
    attributes.push((
        key.to_string(),
        Attr::ItemStack(Some(treeattr::ItemStackAttr::from_proto(value))),
    ));
    set_stack_attributes(stack, attributes);
}

fn set_stack_bool(stack: &mut proto::ItemStack, key: &str, value: bool) {
    let mut attributes = stack_attributes(stack);
    treeattr::set_bool_path(&mut attributes, key, value);
    set_stack_attributes(stack, attributes);
}

fn stack_satisfies(reference: &proto::ItemStack, candidate: &proto::ItemStack) -> bool {
    reference.item_class == candidate.item_class
        && reference.item_id == candidate.item_id
        && attributes_subset(
            reference.attributes.as_deref(),
            candidate.attributes.as_deref(),
        )
}

fn stack_equals(left: &proto::ItemStack, right: &proto::ItemStack) -> bool {
    left.item_class == right.item_class
        && left.item_id == right.item_id
        && attributes_equal(
            left.attributes.as_deref(),
            right.attributes.as_deref(),
            &[
                "temperature",
                "toolMode",
                "renderVariant",
                "transitionstate",
            ],
        )
}

fn wildcard_matches_allowed(
    pattern: Option<&str>,
    code: Option<&str>,
    allowed: Option<&[String]>,
) -> bool {
    let Some(pattern) = pattern else {
        return true;
    };
    if pattern == "*:*" {
        return true;
    }
    let Some(code) = code else {
        return false;
    };
    let pattern = strip_domain(pattern);
    let code = strip_domain(code);
    if !wildcard_match(pattern, code) {
        return false;
    }
    if let Some(allowed) = allowed {
        let variant = wildcard_value(pattern, code);
        let matched = variant
            .as_ref()
            .is_some_and(|value| allowed.iter().any(|entry| entry == value))
            || allowed.iter().any(|entry| wildcard_match(entry, code));
        if !matched {
            return false;
        }
    }
    true
}

pub(crate) fn ingredient_matches(
    registry: &AssetRegistry,
    ingredient: &Ingredient,
    stack: &proto::ItemStack,
    check_stack_size: bool,
) -> bool {
    let stack_class = stack.item_class.unwrap_or(-1);
    let stack_id = stack.item_id.unwrap_or(0);
    let stack_size = stack.stack_size.unwrap_or(0);
    if stack_id == 0 {
        return false;
    }
    if ingredient.matching_type == 0 {
        let Some(resolved) = ingredient.resolved.as_ref() else {
            return false;
        };
        if resolved.item_class != Some(stack_class) {
            return false;
        }
        if resolved.item_id != Some(stack_id) {
            return false;
        }
        if !attributes_subset(resolved.attributes.as_deref(), stack.attributes.as_deref()) {
            return false;
        }
        return !check_stack_size || stack_size >= ingredient.quantity.max(1);
    }
    if ingredient.item_class != stack_class {
        return false;
    }
    if !check_stack_size || stack_size >= ingredient.quantity.max(1) {
        // Size is checked below after code/tag checks.
    } else {
        return false;
    }
    if ingredient.matching_type != 5 {
        let Some(pattern) = ingredient.code.as_deref() else {
            return false;
        };
        let Some(code) = collectible_code(registry, stack_class, stack_id) else {
            return false;
        };
        if !wildcard_matches_variants(
            pattern,
            code,
            ingredient.allowed_variants.as_deref(),
            ingredient.skip_variants.as_deref(),
        ) {
            return false;
        }
    }
    if !ingredient
        .tags
        .matches(collectible_tags(registry, stack_class, stack_id))
    {
        return false;
    }
    !check_stack_size || stack_size >= ingredient.quantity.max(1)
}

fn collectible_tags(registry: &AssetRegistry, item_class: i32, id: i32) -> &[i32] {
    if item_class == 0 {
        registry
            .block(id)
            .map(|block| block.tags.as_slice())
            .unwrap_or(&[])
    } else {
        registry
            .item(id)
            .map(|item| item.tags.as_slice())
            .unwrap_or(&[])
    }
}

fn wildcard_matches_variants(
    pattern: &str,
    code: &str,
    allowed: Option<&[String]>,
    skip: Option<&[String]>,
) -> bool {
    // WildcardUtil.Match short-circuits the universal "*:*" code before it
    // applies allowed or skip variant filters.
    if pattern == "*:*" {
        return true;
    }
    let pattern = strip_domain(pattern);
    let code = strip_domain(code);
    if !wildcard_match(pattern, code) {
        return false;
    }
    let variant = wildcard_value(pattern, code);
    if let Some(skip) = skip {
        if skip.iter().any(|entry| {
            if let Some(value) = &variant {
                entry == value || wildcard_match(entry, code)
            } else {
                wildcard_match(entry, code)
            }
        }) {
            return false;
        }
    }
    if let Some(allowed) = allowed {
        let matched = variant
            .as_ref()
            .is_some_and(|value| allowed.iter().any(|entry| entry == value))
            || allowed.iter().any(|entry| wildcard_match(entry, code));
        if !matched {
            return false;
        }
    }
    true
}

fn wildcard_value(pattern: &str, code: &str) -> Option<String> {
    let star = pattern.find('*')?;
    if pattern[star + 1..].contains('*') {
        return None;
    }
    let prefix = &pattern[..star];
    let suffix = &pattern[star + 1..];
    if !code.starts_with(prefix) || !code.ends_with(suffix) {
        return None;
    }
    let end = code.len().saturating_sub(suffix.len());
    (end >= prefix.len()).then(|| code[prefix.len()..end].to_string())
}

fn generate_output(
    recipe: &GridRecipe,
    recipes: &CraftingRecipes,
    registry: &AssetRegistry,
    grid: &[Option<proto::ItemStack>],
    total_hours: f64,
) -> Option<proto::ItemStack> {
    let mut output = recipe.output.resolved.clone()?;
    let mut attributes = stack_attributes(&output);
    let mut changed_attributes = false;

    // RecipeBase.GenerateOutputStack: CopyAttributesFrom and
    // MergeAttributesFrom both merge the output attributes over the input
    // attributes.
    if let Some(copy_id) = recipe.copy_attributes_from.as_deref() {
        if let Some(input) = input_for_ingredient_id(recipe, registry, grid, copy_id) {
            let mut merged = stack_attributes(input);
            merge_tree(&mut merged, &attributes);
            attributes = merged;
            changed_attributes = true;
        }
    }
    for merge_id in &recipe.merge_attributes_from {
        if let Some(input) = input_for_ingredient_id(recipe, registry, grid, merge_id) {
            let mut merged = stack_attributes(input);
            merge_tree(&mut merged, &attributes);
            attributes = merged;
            changed_attributes = true;
        }
    }
    if changed_attributes {
        set_stack_attributes(&mut output, attributes);
    }

    if output.item_class == Some(1) {
        // ItemFishingPole.OnCreatedByCrafting does not call base, so it has
        // no durability averaging or other item hooks.
        if is_fishing_pole(registry, &output) {
            apply_fishing_bait(registry, &mut output, grid);
            return Some(output);
        }

        // ItemNugget.OnCreatedByCrafting runs before the base hooks.
        if is_nugget(registry, &output) {
            if let Some(units) = grid.iter().flatten().find_map(|stack| {
                (collectible_class(registry, stack) == Some("ItemOre")).then(|| {
                    collectible_json(registry, stack)
                        .and_then(|json| json.get("metalUnits").and_then(|value| value.as_i64()))
                        .unwrap_or(5)
                })
            }) {
                output.stack_size = Some(((units / 5) as i32).max(1));
            }
        }

        // CollectibleBehaviorWearable.OnCreatedByCrafting.
        if has_behavior(registry, &output, "Wearable") {
            set_stack_float(&mut output, "condition", 1.0);
            if recipe
                .name
                .as_deref()
                .is_some_and(|name| name.contains("repair"))
            {
                if let Some(plan) = repair_plan(recipe, recipes, registry, grid, &output) {
                    set_stack_int(&mut output, "durability", plan.new_durability);
                }
            }
        }

        // CollectibleBehaviorBuffable.OnCreatedByCrafting.
        if has_behavior(registry, &output, "Buffable") {
            apply_quenchable_buffs(recipe, grid, &mut output);
        }

        // CollectibleObject.OnCreatedByCrafting default behavior. Blocks
        // override OnCreatedByCrafting without calling this code.
        if recipe.average_durability {
            let output_max = max_durability_for_stack(Some(registry), &output);
            let mut relative_sum = 0.0f32;
            let mut count = 0.0f32;
            for stack in grid.iter().flatten() {
                let max = max_durability_for_stack(Some(registry), stack);
                if max == 0 {
                    relative_sum += 0.125;
                    count += 0.125;
                } else if !is_tool_input(recipe, registry, stack) {
                    count += 1.0;
                    relative_sum += remaining_durability(stack, max) as f32 / max as f32;
                }
            }
            if count > 0.0 {
                let average = relative_sum / count;
                if average < 1.0 {
                    let durability = ((average * output_max as f32) as i32).max(1);
                    set_stack_int(&mut output, "durability", durability);
                }
            }
        }
        carry_over_freshness(registry, grid, &mut output, total_hours);
        return Some(output);
    }

    // Block.OnCreatedByCrafting only runs block behaviors. BlockPie replaces
    // the output for the pieslice recipe; BlockMicroBlock merges materials
    // before running its block behaviors.
    if is_pie(registry, &output) && recipe.name.as_deref() == Some("pieslice") {
        let pie = grid
            .iter()
            .flatten()
            .find(|stack| is_pie(registry, stack))?;
        let mut source = Some(pie.clone());
        return take_pie_slice(&mut source);
    }
    if is_microblock(registry, &output) {
        apply_microblock_output(registry, &mut output, grid);
    }
    apply_omni_rotatable(registry, &mut output, grid);
    Some(output)
}

fn carry_over_freshness(
    registry: &AssetRegistry,
    grid: &[Option<proto::ItemStack>],
    output: &mut proto::ItemStack,
    total_hours: f64,
) {
    let Some((fresh_nat, transition_nat)) = perish_nat_floats(registry, output) else {
        return;
    };
    let mut seed = total_hours.to_bits()
        ^ (output.item_id.unwrap_or(0) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (output.stack_size.unwrap_or(0) as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    if seed == 0 {
        seed = 0x1234_5678_9ABC_DEF0;
    }
    let transition_hours = nat_next(transition_nat, &mut seed);
    let fresh_hours = nat_next(fresh_nat, &mut seed);

    let mut transitioned_relative = 0.0f32;
    let mut spoilage_max = 0.0f32;
    let mut spoilage = 0.0f32;
    let mut quantity = 0i32;
    for stack in grid.iter().flatten() {
        if let Some((fresh, transition, transitioned)) = perish_state(registry, stack) {
            quantity += 1;
            let total = (transition + fresh).max(0.001);
            let val = transitioned / total;
            let spoilage_one = ((transitioned - fresh) / transition.max(0.001)).max(0.0);
            spoilage_max = spoilage_max.max(spoilage_one);
            transitioned_relative += val;
            spoilage += spoilage_one;
        }
    }
    let quantity = quantity.max(1) as f32;
    transitioned_relative /= quantity;
    spoilage /= quantity;
    let transitioned = if spoilage > 0.0 {
        let spoilage = spoilage * 0.6;
        fresh_hours + (transition_hours * spoilage - 2.0).max(0.0)
    } else {
        (transitioned_relative
            * (0.8 + (2.0 + quantity) * spoilage_max)
            * (transition_hours + fresh_hours))
            .max(0.0)
    };

    let mut attributes = stack_attributes(output);
    attributes.retain(|(key, _)| key != "transitionstate");
    attributes.push((
        "transitionstate".to_string(),
        Attr::Tree(vec![
            ("createdTotalHours".to_string(), Attr::Double(total_hours)),
            (
                "lastUpdatedTotalHours".to_string(),
                Attr::Double(total_hours),
            ),
            (
                "freshHours".to_string(),
                Attr::FloatArray(vec![fresh_hours]),
            ),
            (
                "transitionHours".to_string(),
                Attr::FloatArray(vec![transition_hours]),
            ),
            (
                "transitionedHours".to_string(),
                Attr::FloatArray(vec![transitioned]),
            ),
        ]),
    ));
    set_stack_attributes(output, attributes);
}

#[derive(Debug, Clone, Copy)]
struct NatValue {
    avg: i32,
    var: i32,
}

fn perish_nat_floats(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
) -> Option<(NatValue, NatValue)> {
    let item = registry.item(stack.item_id?)?;
    let props = item
        .transitionable_props
        .iter()
        .find(|props| props.r#type.unwrap_or(0) == 0)?;
    Some((
        nat_value(props.fresh_hours.as_ref()),
        nat_value(props.transition_hours.as_ref()),
    ))
}

fn nat_value(nat: Option<&proto::NatFloat>) -> NatValue {
    NatValue {
        avg: nat.and_then(|nat| nat.avg).unwrap_or(0),
        var: nat.and_then(|nat| nat.var).unwrap_or(0),
    }
}

fn nat_next(nat: NatValue, seed: &mut u64) -> f32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    let random = ((*seed >> 11) as f64) / ((1u64 << 53) as f64);
    let average = nat.avg as f32 / 1024.0;
    let variance = nat.var as f32 / 1024.0;
    average + (random as f32 * 2.0 - 1.0) * variance
}

fn perish_state(registry: &AssetRegistry, stack: &proto::ItemStack) -> Option<(f32, f32, f32)> {
    if stack.item_class != Some(1) {
        return None;
    }
    let (fresh_nat, transition_nat) = perish_nat_floats(registry, stack)?;
    let mut fresh = fresh_nat.avg as f32 / 1024.0;
    let mut transition = transition_nat.avg as f32 / 1024.0;
    let mut transitioned = 0.0;
    if let Some(data) = stack.attributes.as_deref() {
        if let Ok((tree, _)) = treeattr::decode(data) {
            if let Some((_, Attr::Tree(state))) =
                tree.iter().find(|(key, _)| key == "transitionstate")
            {
                fresh = float_array_first(state, "freshHours").unwrap_or(fresh);
                transition = float_array_first(state, "transitionHours").unwrap_or(transition);
                transitioned =
                    float_array_first(state, "transitionedHours").unwrap_or(transitioned);
            }
        }
    }
    Some((fresh, transition, transitioned))
}

fn float_array_first(tree: &Tree, key: &str) -> Option<f32> {
    tree.iter().find_map(|(existing, value)| {
        (existing == key).then(|| match value {
            Attr::FloatArray(values) => values.first().copied(),
            _ => None,
        })?
    })
}

fn apply_omni_rotatable(
    registry: &AssetRegistry,
    output: &mut proto::ItemStack,
    grid: &[Option<proto::ItemStack>],
) {
    let Some(input) = grid.iter().flatten().next() else {
        return;
    };
    if !has_behavior(registry, input, "OmniRotatable")
        || !has_behavior(registry, output, "OmniRotatable")
    {
        return;
    }
    let current = stack_int(input, "slabPlaceMode").unwrap_or(0);
    let next = (current + 1) % 3;
    if next == 0 {
        remove_stack_attr(output, "slabPlaceMode");
    } else {
        set_stack_int(output, "slabPlaceMode", next);
    }
}

fn apply_microblock_output(
    registry: &AssetRegistry,
    output: &mut proto::ItemStack,
    grid: &[Option<proto::ItemStack>],
) {
    let mut mat_ids: Vec<i32> = Vec::new();
    let mut mat_quantities: Vec<i32> = Vec::new();
    let mut first = false;
    for stack in grid.iter().flatten() {
        if !first {
            first = true;
            output.attributes = stack.attributes.clone();
        }
        let quantities = stack_int_array(stack, "availMaterialQuantities").unwrap_or_default();
        if let Some(materials) = stack_int_array(stack, "materials") {
            for (index, id) in materials.iter().enumerate() {
                if !mat_ids.contains(id) {
                    mat_ids.push(*id);
                    if let Some(quantity) = quantities.get(index) {
                        mat_quantities.push(*quantity);
                    }
                }
            }
            continue;
        }
        if let Some(materials) = stack_string_array(stack, "materials") {
            for (index, code) in materials.iter().enumerate() {
                let block_id = registry
                    .block_by_code(code)
                    .or_else(|| registry.block_by_code(code.rsplit(':').next().unwrap_or(code)))
                    .and_then(|block| block.block_id);
                if let Some(block_id) = block_id {
                    if !mat_ids.contains(&block_id) {
                        mat_ids.push(block_id);
                        if let Some(quantity) = quantities.get(index) {
                            mat_quantities.push(*quantity);
                        }
                    }
                }
            }
        }
    }
    set_stack_int_array(output, "materials", &mat_ids);
    set_stack_int_array(output, "availMaterialQuantities", &mat_quantities);
}

fn apply_fishing_bait(
    registry: &AssetRegistry,
    output: &mut proto::ItemStack,
    grid: &[Option<proto::ItemStack>],
) {
    let Some(bait) = grid
        .iter()
        .flatten()
        .find(|stack| collectible_bool_attr(registry, stack, "isFishBait"))
    else {
        return;
    };
    let mut bait = bait.clone();
    bait.stack_size = Some(1);
    set_stack_itemstack(output, "fishingBait", &bait);
}

fn apply_quenchable_buffs(
    recipe: &GridRecipe,
    grid: &[Option<proto::ItemStack>],
    output: &mut proto::ItemStack,
) {
    let enabled = recipe
        .output
        .recipe_attributes
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|value| {
            value
                .get("applyquenchablebuffs")
                .and_then(|value| value.as_bool())
        })
        .unwrap_or(false);
    if !enabled {
        return;
    }
    for stack in grid.iter().flatten() {
        let power = stack_attr_float(stack, "powervalue").unwrap_or(0.0);
        let duration = stack_attr_float(stack, "durationbonus").unwrap_or(0.0);
        if power > 0.0 {
            add_buff(output, "hardened", "attackpower", 1.0 + power);
            add_buff(output, "hardened", "miningspeed", 1.0 + power);
        }
        if duration > 0.0 {
            add_buff(output, "hardened", "maxdurability", 1.0 + duration);
        }
    }
}

pub(crate) fn add_buff(
    output: &mut proto::ItemStack,
    code: &str,
    stat_code: &str,
    multiplier: f32,
) {
    let mut attributes = stack_attributes(output);
    if !attributes.iter().any(|(key, _)| key == "buffs") {
        attributes.push(("buffs".to_string(), Attr::Tree(Vec::new())));
    }
    let Some((_, Attr::Tree(buffs))) = attributes.iter_mut().find(|(key, _)| key == "buffs") else {
        return;
    };
    for (_, value) in buffs.iter_mut() {
        let Attr::Tree(buff) = value else {
            continue;
        };
        let same =
            buff.iter()
                .find(|(key, _)| key == "code")
                .is_some_and(|(_, value)| matches!(value, Attr::Str(value) if value == code))
                && buff.iter().find(|(key, _)| key == "statcode").is_some_and(
                    |(_, value)| matches!(value, Attr::Str(value) if value == stat_code),
                );
        if same {
            if let Some((_, value)) = buff.iter_mut().find(|(key, _)| key == "multiplier") {
                let existing = match value {
                    Attr::Float(value) => *value,
                    Attr::Double(value) => *value as f32,
                    _ => 1.0,
                };
                *value = Attr::Float(existing + (multiplier - 1.0));
            }
            set_stack_attributes(output, attributes);
            return;
        }
    }
    let mut index = 0;
    while buffs.iter().any(|(key, _)| key == &index.to_string()) {
        index += 1;
    }
    buffs.push((
        index.to_string(),
        Attr::Tree(vec![
            ("code".to_string(), Attr::Str(code.to_string())),
            ("statcode".to_string(), Attr::Str(stat_code.to_string())),
            ("durability".to_string(), Attr::Int(0)),
            ("multiplier".to_string(), Attr::Float(multiplier)),
            ("flatchange".to_string(), Attr::Float(0.0)),
        ]),
    ));
    set_stack_attributes(output, attributes);
}

fn stack_attr_float(stack: &proto::ItemStack, key: &str) -> Option<f32> {
    let (tree, _) = treeattr::decode(stack.attributes.as_deref()?).ok()?;
    tree.iter().find_map(|(existing, value)| {
        (existing == key).then(|| match value {
            Attr::Float(value) => Some(*value),
            Attr::Double(value) => Some(*value as f32),
            _ => None,
        })?
    })
}

struct RepairPlan {
    mat_cost: i32,
    new_durability: i32,
}

fn repair_plan(
    _recipe: &GridRecipe,
    recipes: &CraftingRecipes,
    registry: &AssetRegistry,
    grid: &[Option<proto::ItemStack>],
    output: &proto::ItemStack,
) -> Option<RepairPlan> {
    let armor = grid
        .iter()
        .flatten()
        .find(|stack| has_behavior(registry, stack, "Wearable"))?;
    let max = max_durability_for_stack(Some(registry), output);
    if max <= 0 {
        return None;
    }
    let current = remaining_durability(armor, max);
    let orig = original_repair_material_count(recipes, output);
    if orig <= 0 {
        return None;
    }
    let repair_per_item = 2.0 / orig as f32 * max as f32;
    let needed = (max - current) as f32;
    let full_materials = ((needed / repair_per_item).round() as i32).max(1);
    let mut material_counts: std::collections::HashMap<(i32, i32, Option<Vec<u8>>), i32> =
        std::collections::HashMap::new();
    let mut material_types: Vec<&proto::ItemStack> = Vec::new();
    for stack in grid.iter().flatten() {
        if has_behavior(registry, stack, "Wearable") {
            continue;
        }
        let key = (
            stack.item_class.unwrap_or(-1),
            stack.item_id.unwrap_or(0),
            stack.attributes.clone(),
        );
        *material_counts.entry(key).or_insert(0) += stack.stack_size.unwrap_or(0);
        if !material_types
            .iter()
            .any(|existing| stack_satisfies(stack, existing))
        {
            material_types.push(stack);
        }
    }
    let material_type_count = material_types.len() as i32;
    let min_materials = material_counts.values().copied().min().unwrap_or(0);
    let available = full_materials.min(min_materials * material_type_count.max(1));
    let repair_value = available as f32 / orig as f32 * 2.0;
    let mat_cost = full_materials.min(min_materials);
    Some(RepairPlan {
        mat_cost,
        new_durability: ((current as f32 + max as f32 * repair_value) as i32).min(max),
    })
}

fn original_repair_material_count(recipes: &CraftingRecipes, output: &proto::ItemStack) -> i32 {
    let output_class = output.item_class.unwrap_or(-1);
    let output_id = output.item_id.unwrap_or(0);
    for recipe in &recipes.recipes {
        if recipe
            .name
            .as_deref()
            .is_some_and(|name| name.contains("repair"))
        {
            continue;
        }
        let Some(result) = recipe.output.resolved.as_ref() else {
            continue;
        };
        if result.item_class.unwrap_or(-1) != output_class
            || result.item_id.unwrap_or(0) != output_id
        {
            continue;
        }
        let mut count = 0;
        for ingredient in recipe.ingredients.iter().flatten() {
            if let Some(attributes) = ingredient.recipe_attributes.as_deref() {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(attributes) {
                    if let Some(repair) = json.get("repairMat") {
                        count += repair
                            .get("stacksize")
                            .and_then(|value| value.as_i64())
                            .unwrap_or(1) as i32;
                        continue;
                    }
                }
            }
            count += ingredient.quantity;
        }
        if count > 0 {
            return count;
        }
    }
    0
}

fn input_for_ingredient_id<'a>(
    recipe: &GridRecipe,
    registry: &AssetRegistry,
    grid: &'a [Option<proto::ItemStack>],
    id: &str,
) -> Option<&'a proto::ItemStack> {
    let ingredient = recipe
        .ingredients
        .iter()
        .flatten()
        .find(|ingredient| ingredient.id == id)?;
    grid.iter().flatten().find(|stack| {
        ingredient_matches(registry, ingredient, stack, true)
            && matches_for_crafting(registry, recipe, ingredient, stack)
    })
}

fn is_tool_input(recipe: &GridRecipe, registry: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    recipe.ingredients.iter().flatten().any(|ingredient| {
        !ingredient.consume && ingredient_matches(registry, ingredient, stack, true)
    })
}

fn stack_attributes(stack: &proto::ItemStack) -> Tree {
    stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok().map(|(tree, _)| tree))
        .unwrap_or_default()
}

fn set_stack_attributes(stack: &mut proto::ItemStack, attributes: Tree) {
    if attributes.is_empty() {
        stack.attributes = None;
    } else {
        stack.attributes = Some(treeattr::encode(&attributes));
    }
}

fn merge_tree(target: &mut Tree, source: &Tree) {
    for (key, value) in source {
        if let Some((_, existing)) = target.iter_mut().find(|(existing, _)| existing == key) {
            if let Attr::Tree(source_tree) = value {
                if let Attr::Tree(existing_tree) = existing {
                    merge_tree(existing_tree, source_tree);
                    continue;
                }
            }
            *existing = value.clone();
        } else {
            target.push((key.clone(), value.clone()));
        }
    }
}

const IGNORED_STACK_ATTRIBUTES: &[&str] = &[
    "temperature",
    "toolMode",
    "renderVariant",
    "transitionstate",
];

fn attributes_are_ignored_only(attributes: Option<&[u8]>) -> bool {
    let Some(attributes) = attributes else {
        return true;
    };
    let Ok((tree, _)) = treeattr::decode(attributes) else {
        return false;
    };
    tree.iter()
        .all(|(key, _)| IGNORED_STACK_ATTRIBUTES.contains(&key.as_str()))
}

fn attributes_equal(left: Option<&[u8]>, right: Option<&[u8]>, ignored: &[&str]) -> bool {
    let left = left
        .and_then(|data| treeattr::decode(data).ok().map(|(tree, _)| tree))
        .unwrap_or_default();
    let right = right
        .and_then(|data| treeattr::decode(data).ok().map(|(tree, _)| tree))
        .unwrap_or_default();
    tree_equals(&left, &right, ignored)
}

fn tree_equals(left: &Tree, right: &Tree, ignored: &[&str]) -> bool {
    let left: Vec<_> = left
        .iter()
        .filter(|(key, _)| !ignored.contains(&key.as_str()))
        .collect();
    let right: Vec<_> = right
        .iter()
        .filter(|(key, _)| !ignored.contains(&key.as_str()))
        .collect();
    left.len() == right.len()
        && left.iter().all(|(key, value)| {
            right
                .iter()
                .find(|(other, _)| other == key)
                .is_some_and(|(_, other)| attr_equals(value, other, ignored))
        })
}

fn attr_equals(left: &Attr, right: &Attr, ignored: &[&str]) -> bool {
    match (left, right) {
        (Attr::Tree(left), Attr::Tree(right)) => tree_equals(left, right, ignored),
        (Attr::Float(left), Attr::Double(right)) => (*left as f64 - *right).abs() < 1e-5,
        (Attr::Double(left), Attr::Float(right)) => (*left - *right as f64).abs() < 1e-5,
        _ => left == right,
    }
}

fn attributes_subset(ingredient: Option<&[u8]>, input: Option<&[u8]>) -> bool {
    let Some(ingredient) = ingredient else {
        return true;
    };
    let Ok((ingredient, _)) = treeattr::decode(ingredient) else {
        return false;
    };
    let input = input
        .and_then(|data| treeattr::decode(data).ok().map(|(tree, _)| tree))
        .unwrap_or_default();
    tree_subset(&ingredient, &input, IGNORED_STACK_ATTRIBUTES)
}

fn tree_subset(ingredient: &Tree, input: &Tree, ignored: &[&str]) -> bool {
    ingredient.iter().all(|(key, value)| {
        if ignored.contains(&key.as_str()) {
            return true;
        }
        input
            .iter()
            .find(|(existing, _)| existing == key)
            .is_some_and(|(_, input_value)| attr_subset(value, input_value, ignored))
    })
}

fn attr_subset(ingredient: &Attr, input: &Attr, ignored: &[&str]) -> bool {
    match (ingredient, input) {
        (Attr::Tree(ingredient), Attr::Tree(input)) => tree_subset(ingredient, input, ignored),
        (Attr::Float(a), Attr::Double(b)) => (*a as f64 - *b).abs() < 1e-5,
        (Attr::Double(a), Attr::Float(b)) => (*a - *b as f64).abs() < 1e-5,
        _ => ingredient == input,
    }
}

pub(crate) fn max_durability_for_stack(
    registry: Option<&AssetRegistry>,
    stack: &proto::ItemStack,
) -> i32 {
    let base = registry
        .map(|registry| match stack.item_class {
            Some(0) => registry
                .block(stack.item_id.unwrap_or(0))
                .and_then(|block| block.durability),
            _ => registry
                .item(stack.item_id.unwrap_or(0))
                .and_then(|item| item.durability),
        })
        .flatten()
        .unwrap_or(0);
    apply_buff_value(base as f32, stack, "maxdurability") as i32
}

pub(crate) fn remaining_durability(stack: &proto::ItemStack, max: i32) -> i32 {
    let base = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::get_int_attribute(data, "durability"))
        .unwrap_or(max);
    apply_buff_value(base as f32, stack, "durability") as i32
}

pub(crate) fn apply_buff_value(mut value: f32, stack: &proto::ItemStack, stat_code: &str) -> f32 {
    let Some(data) = stack.attributes.as_deref() else {
        return value;
    };
    let Ok((tree, _)) = treeattr::decode(data) else {
        return value;
    };
    let Some((_, Attr::Tree(buffs))) = tree.iter().find(|(key, _)| key == "buffs") else {
        return value;
    };
    for (_, buff_value) in buffs {
        let Attr::Tree(buff) = buff_value else {
            continue;
        };
        let stat =
            buff.iter()
                .find(|(key, _)| key == "statcode")
                .and_then(|(_, value)| match value {
                    Attr::Str(value) => Some(value.as_str()),
                    _ => None,
                });
        if stat != Some(stat_code) {
            continue;
        }
        let multiplier = buff
            .iter()
            .find(|(key, _)| key == "multiplier")
            .and_then(|(_, value)| match value {
                Attr::Float(value) => Some(*value),
                Attr::Double(value) => Some(*value as f32),
                _ => None,
            })
            .unwrap_or(1.0);
        let flat = buff
            .iter()
            .find(|(key, _)| key == "flatchange")
            .and_then(|(_, value)| match value {
                Attr::Float(value) => Some(*value),
                Attr::Double(value) => Some(*value as f32),
                _ => None,
            })
            .unwrap_or(0.0);
        value = value * multiplier + flat;
    }
    value
}

fn damage_buffs(stack: &mut proto::ItemStack) {
    let mut attributes = stack_attributes(stack);
    let Some((_, Attr::Tree(buffs))) = attributes.iter_mut().find(|(key, _)| key == "buffs") else {
        return;
    };
    let mut remove = Vec::new();
    for (index, (_, value)) in buffs.iter_mut().enumerate() {
        let Attr::Tree(buff) = value else {
            continue;
        };
        let Some((_, durability)) = buff.iter_mut().find(|(key, _)| key == "durability") else {
            continue;
        };
        let Attr::Int(durability) = durability else {
            continue;
        };
        if *durability > 0 {
            *durability -= 1;
            if *durability == 0 {
                remove.push(index);
            }
        }
    }
    for index in remove.into_iter().rev() {
        buffs.remove(index);
    }
    set_stack_attributes(stack, attributes);
}

pub(crate) fn set_stack_int(stack: &mut proto::ItemStack, key: &str, value: i32) {
    let mut attributes = stack_attributes(stack);
    treeattr::set_int_path(&mut attributes, key, value);
    set_stack_attributes(stack, attributes);
}

fn set_stack_float(stack: &mut proto::ItemStack, key: &str, value: f32) {
    let mut attributes = stack_attributes(stack);
    treeattr::set_float_path(&mut attributes, key, value);
    set_stack_attributes(stack, attributes);
}

fn collectible_behaviors<'a>(
    registry: &'a AssetRegistry,
    stack: &proto::ItemStack,
) -> Vec<&'a str> {
    let behaviors = match stack.item_class {
        Some(0) => registry
            .block(stack.item_id.unwrap_or(0))
            .map(|block| &block.behaviors),
        _ => registry
            .item(stack.item_id.unwrap_or(0))
            .map(|item| &item.behaviors),
    };
    behaviors
        .map(|behaviors| {
            behaviors
                .iter()
                .filter_map(|behavior| behavior.code.as_deref())
                .collect()
        })
        .unwrap_or_default()
}

fn remove_stack_attr(stack: &mut proto::ItemStack, key: &str) {
    let mut attributes = stack_attributes(stack);
    attributes.retain(|(existing, _)| existing != key);
    set_stack_attributes(stack, attributes);
}

fn collectible_json(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
) -> Option<serde_json::Value> {
    let text = match stack.item_class {
        Some(0) => registry
            .block(stack.item_id?)
            .and_then(|block| block.attributes.as_deref()),
        _ => registry
            .item(stack.item_id?)
            .and_then(|item| item.attributes.as_deref()),
    }?;
    serde_json::from_str(text).ok()
}

fn collectible_code(registry: &AssetRegistry, item_class: i32, id: i32) -> Option<&str> {
    if item_class == 0 {
        registry.block(id).and_then(|block| block.code.as_deref())
    } else {
        registry.item(id).and_then(|item| item.code.as_deref())
    }
}

fn strip_domain(code: &str) -> &str {
    code.split_once(':').map(|(_, path)| path).unwrap_or(code)
}

/// Glob matching with `*` wildcards. A trailing `*` is the common case for
/// vanilla ingredient codes such as `plank-*`.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let pattern = pattern.as_bytes();
    let text = text.as_bytes();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star = None;
    let mut match_after_star = 0usize;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            match_after_star = t;
            p += 1;
        } else if let Some(star_pos) = star {
            p = star_pos + 1;
            match_after_star += 1;
            t = match_after_star;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> AssetRegistry {
        AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
            .or_else(|_| AssetRegistry::load(std::path::Path::new("data/serverassets.frame")))
            .expect("load assets")
    }

    #[test]
    fn parses_all_grid_recipes() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        assert_eq!(recipes.len(), 12995);
    }

    #[test]
    fn parses_all_smithing_recipes() {
        let registry = registry();
        let recipes = SmithingRecipes::from_assets(&registry).unwrap();
        assert_eq!(recipes.all().len(), 290);
        let pickaxe = recipes
            .all()
            .iter()
            .find(|recipe| {
                recipe
                    .name
                    .as_deref()
                    .is_some_and(|name| name.contains("pickaxe"))
            })
            .expect("pickaxe recipe");
        assert!(pickaxe.voxels.iter().filter(|solid| **solid).count() > 0);
        assert!(pickaxe.output.item_id.unwrap_or(0) > 0);
    }

    #[test]
    fn parses_all_cooking_recipes() {
        let registry = registry();
        let recipes = CookingRecipes::from_assets(&registry).unwrap();
        assert_eq!(recipes.all().len(), 28);
        assert!(recipes.all().iter().all(|recipe| !recipe.code.is_empty()));
    }

    #[test]
    fn parses_all_barrel_recipes() {
        let registry = registry();
        let recipes = BarrelRecipes::from_assets(&registry).unwrap();
        assert_eq!(recipes.all().len(), 376);
    }

    #[test]
    fn parses_all_alloy_recipes() {
        let registry = registry();
        let recipes = AlloyRecipes::from_assets(&registry).unwrap();
        assert_eq!(recipes.all().len(), 9);
        assert!(recipes
            .all()
            .iter()
            .any(|recipe| recipe.output.item_id.unwrap_or(0) > 0));
    }

    #[test]
    fn alloy_matching_aggregates_repeated_metal_slots() {
        let registry = registry();
        let ingot = |code: &str| proto::ItemStack {
            item_class: Some(1),
            item_id: registry.item_by_code(code).unwrap().item_id,
            stack_size: Some(1),
            attributes: None,
        };
        let copper = ingot("ingot-copper");
        let tin = ingot("ingot-tin");
        let recipes = AlloyRecipes {
            recipes: vec![AlloyRecipe {
                ingredients: vec![(copper.clone(), 0.6, 0.7), (tin.clone(), 0.3, 0.4)],
                output: ingot("ingot-tinbronze"),
            }],
        };
        let (recipe, total) = recipes
            .matching(&registry, &[copper.clone(), copper, tin])
            .expect("two copper slots and one tin slot should match");
        assert_eq!(recipe.output.item_id, ingot("ingot-tinbronze").item_id);
        assert_eq!(total, 3.0);
    }

    #[test]
    fn parses_all_clay_forming_recipes() {
        let registry = registry();
        let recipes = ClayFormingRecipes::from_assets(&registry).unwrap();
        assert_eq!(recipes.len(), 88);
        let bowl_id = registry
            .block_by_code("bowl-blue-raw")
            .and_then(|block| block.block_id);
        let bowl = recipes
            .all()
            .iter()
            .find(|recipe| recipe.output.item_id == bowl_id && recipe.output.stack_size == Some(1))
            .expect("single bowl clay forming recipe");
        assert_eq!(bowl.pattern.iter().filter(|solid| **solid).count(), 41);
        assert!(bowl.pattern[5 * 256 + 0 * 16 + 5]);
        assert!(bowl.pattern[9 * 256 + 0 * 16 + 9]);
        assert!(!bowl.pattern[4 * 256 + 0 * 16 + 4]);
    }

    #[test]
    fn class_exclusive_recipes_keep_their_trait_requirement() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let required = recipes
            .recipes
            .iter()
            .filter_map(|recipe| recipe.requires_trait.clone())
            .collect::<Vec<_>>();
        assert!(
            !required.is_empty(),
            "vanilla grid recipes should include class-exclusive entries"
        );
        assert!(required.iter().any(|trait_code| !trait_code.is_empty()));
    }

    #[test]
    fn matches_oak_log_to_planks() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let log = registry.block_by_code("log-placed-oak-ud").unwrap();
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(proto::ItemStack {
            item_class: Some(0),
            item_id: log.block_id,
            stack_size: Some(1),
            attributes: None,
        });
        let saw = registry.item_by_code("saw-copper").unwrap();
        grid[1] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: saw.item_id,
            stack_size: Some(1),
            attributes: None,
        });
        let found = recipes.find_match(&registry, &grid);
        assert!(found.is_some(), "no recipe matched a log");
        let output = found.unwrap().output;
        let plank = registry.item_by_code("plank-oak").unwrap();
        assert_eq!(output.item_class, Some(1));
        assert_eq!(output.item_id, plank.item_id);
    }

    #[test]
    fn shapeless_matching_pools_quantities_across_slots() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let saltpeter = registry.item_by_code("saltpeter").unwrap();
        let sulfur = registry.item_by_code("powder-sulfur").unwrap();
        let coal = registry.item_by_code("ore-bituminouscoal").unwrap();
        let output = registry.item_by_code("blastingpowder").unwrap();
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: saltpeter.item_id,
            stack_size: Some(2),
            attributes: None,
        });
        grid[1] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: saltpeter.item_id,
            stack_size: Some(2),
            attributes: None,
        });
        grid[2] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: sulfur.item_id,
            stack_size: Some(2),
            attributes: None,
        });
        grid[3] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: coal.item_id,
            stack_size: Some(1),
            attributes: None,
        });
        let found = recipes
            .find_match(&registry, &grid)
            .expect("blasting powder recipe");
        assert_eq!(found.output.item_id, output.item_id);
        assert_eq!(found.output.stack_size, Some(6));
        for slot in 0..4 {
            assert!(
                found.grid[slot].is_none(),
                "slot {slot} should be fully consumed"
            );
        }
    }

    #[test]
    fn parsed_recipes_keep_tags_tools_and_returned_stacks() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        assert!(recipes.recipes.iter().any(|recipe| {
            recipe
                .ingredients
                .iter()
                .flatten()
                .any(|ingredient| !ingredient.tags.conditions.is_empty())
        }));
        assert!(recipes.recipes.iter().any(|recipe| {
            recipe
                .ingredients
                .iter()
                .flatten()
                .any(|ingredient| !ingredient.consume && ingredient.durability_change < 0)
        }));
        assert!(recipes.recipes.iter().any(|recipe| {
            recipe
                .ingredients
                .iter()
                .flatten()
                .any(|ingredient| ingredient.returned_stack.is_some())
        }));
    }

    fn tree_int(tree: &Tree, key: &str) -> Option<i32> {
        tree.iter().find_map(|(existing, value)| {
            (existing == key).then(|| match value {
                Attr::Int(value) => Some(*value),
                _ => None,
            })?
        })
    }

    fn container_with_content(
        registry: &AssetRegistry,
        container: &str,
        content: &str,
        content_size: i32,
    ) -> proto::ItemStack {
        let block = registry.block_by_code(container).unwrap();
        let item = registry.item_by_code(content).unwrap();
        let attributes = vec![(
            "contents".to_string(),
            Attr::Tree(vec![(
                "0".to_string(),
                Attr::ItemStack(Some(treeattr::ItemStackAttr {
                    class: 1,
                    id: item.item_id.unwrap(),
                    size: content_size,
                    attributes: Vec::new(),
                })),
            )]),
        )];
        proto::ItemStack {
            item_class: Some(0),
            item_id: Some(block.block_id.unwrap()),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&attributes)),
        }
    }

    #[test]
    fn liquid_container_recipes_require_and_consume_content() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let flour = registry.item_by_code("flour-spelt").unwrap();
        let dough = registry.item_by_code("dough-spelt").unwrap();
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(container_with_content(
            &registry,
            "woodbucket",
            "waterportion",
            1000,
        ));
        grid[1] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(flour.item_id.unwrap()),
            stack_size: Some(1),
            attributes: None,
        });
        let found = recipes.find_match(&registry, &grid).expect("dough recipe");
        assert_eq!(found.output.item_id, dough.item_id);
        let dough_attributes = treeattr::decode(found.output.attributes.as_deref().unwrap())
            .unwrap()
            .0;
        let (_, Attr::Tree(freshness)) = dough_attributes
            .iter()
            .find(|(key, _)| key == "transitionstate")
            .expect("dough freshness state")
        else {
            panic!("transitionstate is not a tree");
        };
        assert!(float_array_first(freshness, "freshHours").unwrap_or(0.0) > 0.0);
        assert!(float_array_first(freshness, "transitionedHours").unwrap_or(-1.0) >= 0.0);
        let bucket = found.grid[0].as_ref().expect("bucket remains");
        let content = get_content(&registry, bucket).expect("water remains");
        assert_eq!(content.item_id, Some(water_id(&registry)));
        assert_eq!(content.stack_size, Some(900));

        // An empty bucket must not satisfy the water requirement.
        grid[0] = Some(proto::ItemStack {
            item_class: Some(0),
            item_id: Some(
                registry
                    .block_by_code("woodbucket")
                    .unwrap()
                    .block_id
                    .unwrap(),
            ),
            stack_size: Some(1),
            attributes: None,
        });
        let empty_match = recipes.find_match(&registry, &grid);
        assert!(
            empty_match
                .as_ref()
                .is_none_or(|found| found.output.item_id != dough.item_id),
            "empty container matched the dough recipe"
        );
    }

    fn water_id(registry: &AssetRegistry) -> i32 {
        registry
            .item_by_code("waterportion")
            .unwrap()
            .item_id
            .unwrap()
    }

    #[test]
    fn pieslice_recipe_slices_the_input_pie() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let pie = registry.block_by_code("pie-perfect").unwrap();
        let knife = registry.item_by_code("knife-generic-copper").unwrap();
        let mut pie_attributes = Tree::new();
        treeattr::set_int_path(&mut pie_attributes, "pieSize", 4);
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(proto::ItemStack {
            item_class: Some(0),
            item_id: Some(pie.block_id.unwrap()),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&pie_attributes)),
        });
        grid[1] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(knife.item_id.unwrap()),
            stack_size: Some(1),
            attributes: None,
        });
        let found = recipes
            .find_match(&registry, &grid)
            .expect("pie slice recipe");
        assert_eq!(found.output.item_id, pie.block_id);
        let output_attributes = treeattr::decode(found.output.attributes.as_deref().unwrap())
            .unwrap()
            .0;
        assert_eq!(tree_int(&output_attributes, "pieSize"), Some(1));
        assert!(
            (treeattr::get_float_path(&output_attributes, "quantityServings").unwrap_or(0.0)
                - 0.25)
                .abs()
                < 0.001
        );
        let remaining = found.grid[0].as_ref().expect("pie remains");
        let remaining_attributes = treeattr::decode(remaining.attributes.as_deref().unwrap())
            .unwrap()
            .0;
        assert_eq!(tree_int(&remaining_attributes, "pieSize"), Some(3));
        let knife_after = found.grid[1].as_ref().expect("knife remains");
        let max = knife.durability.unwrap_or(0);
        let remaining_durability = knife_after
            .attributes
            .as_deref()
            .and_then(|data| treeattr::get_int_attribute(data, "durability"))
            .unwrap_or(max);
        assert_eq!(remaining_durability, max - 1);
    }

    #[test]
    fn chiseled_block_combine_merges_materials() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let chiseled = registry.block_by_code("chiseledblock").unwrap();
        let first_material = registry
            .block_by_code("soil-medium-none")
            .unwrap()
            .block_id
            .unwrap();
        let second_material = registry
            .block_by_code("rock-granite")
            .unwrap()
            .block_id
            .unwrap();
        let chisel_stack = |material: i32| {
            let attributes = vec![
                ("materials".to_string(), Attr::IntArray(vec![material])),
                (
                    "availMaterialQuantities".to_string(),
                    Attr::IntArray(vec![100]),
                ),
            ];
            proto::ItemStack {
                item_class: Some(0),
                item_id: Some(chiseled.block_id.unwrap()),
                stack_size: Some(1),
                attributes: Some(treeattr::encode(&attributes)),
            }
        };
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(chisel_stack(first_material));
        grid[1] = Some(chisel_stack(second_material));
        let found = recipes
            .find_match(&registry, &grid)
            .expect("chiseled block combine recipe");
        assert_eq!(found.output.item_id, chiseled.block_id);
        assert_eq!(
            stack_int_array(&found.output, "materials"),
            Some(vec![first_material, second_material])
        );
        assert!(found.grid[0].is_none());
        assert!(found.grid[1].is_none());
    }

    #[test]
    fn fishing_pole_recipes_copy_the_bait_stack() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let pole = registry.item_by_code("fishingpole-simple-wood").unwrap();
        let bait = registry.item_by_code("creature-earthworm").unwrap();
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(pole.item_id.unwrap()),
            stack_size: Some(1),
            attributes: None,
        });
        grid[1] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(bait.item_id.unwrap()),
            stack_size: Some(5),
            attributes: None,
        });
        let found = recipes
            .find_match(&registry, &grid)
            .expect("fishing pole bait recipe");
        assert_eq!(found.output.item_id, pole.item_id);
        let attributes = treeattr::decode(found.output.attributes.as_deref().unwrap())
            .unwrap()
            .0;
        let (_, Attr::ItemStack(Some(bait_stack))) = attributes
            .iter()
            .find(|(key, _)| key == "fishingBait")
            .expect("fishingBait attribute")
        else {
            panic!("fishingBait is not an item stack");
        };
        assert_eq!(bait_stack.id, bait.item_id.unwrap());
        assert_eq!(bait_stack.size, 1);
        assert!(found.grid[0].is_none());
        assert_eq!(
            found.grid[1].as_ref().and_then(|stack| stack.stack_size),
            Some(4)
        );
    }

    #[test]
    fn sampled_recipes_match_their_own_grid() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let mut attempted = 0usize;
        let mut failures = Vec::new();
        for (index, recipe) in recipes.recipes.iter().enumerate() {
            if index % 23 != 0 {
                continue;
            }
            if recipe.name.as_deref().is_some_and(|name| {
                name.contains("pieslice") || name.contains("chiseledblockcombine")
            }) {
                continue;
            }
            if recipe.attributes.is_some()
                || recipe
                    .ingredients
                    .iter()
                    .flatten()
                    .any(|ingredient| ingredient.recipe_attributes.is_some())
            {
                continue;
            }
            let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
            let mut skip = false;
            let grid_width = if recipe.shapeless {
                3
            } else {
                recipe.width.max(1) as usize
            };
            for (slot, ingredient) in recipe.ingredients.iter().enumerate() {
                let Some(ingredient) = ingredient else {
                    continue;
                };
                let grid_slot = if recipe.shapeless {
                    slot
                } else {
                    (slot % grid_width) + (slot / grid_width) * 3
                };
                if grid_slot >= 9 {
                    skip = true;
                    break;
                }
                let Some(stack) = sample_ingredient(&registry, ingredient) else {
                    skip = true;
                    break;
                };
                grid[grid_slot] = Some(stack);
            }
            if skip {
                continue;
            }
            attempted += 1;
            if recipes.find_match(&registry, &grid).is_none() {
                failures.push(recipe.name.clone());
            }
        }
        assert_eq!(
            failures.len(),
            0,
            "some of {attempted} sampled recipes did not match: {:?}",
            failures.iter().take(20).collect::<Vec<_>>()
        );
    }

    fn sample_ingredient(
        registry: &AssetRegistry,
        ingredient: &Ingredient,
    ) -> Option<proto::ItemStack> {
        if let Some(resolved) = &ingredient.resolved {
            let mut stack = resolved.clone();
            stack.stack_size = Some(ingredient.quantity.max(1));
            if !ingredient.consume && ingredient.durability_change < 0 {
                set_stack_int(&mut stack, "durability", 1_000_000);
            }
            return Some(stack);
        }
        if ingredient.item_class == 0 {
            for block in &registry.assets.blocks {
                let stack = proto::ItemStack {
                    item_class: Some(0),
                    item_id: block.block_id,
                    stack_size: Some(ingredient.quantity.max(1)),
                    attributes: None,
                };
                if ingredient_matches(registry, ingredient, &stack, true) {
                    let mut stack = stack;
                    if !ingredient.consume && ingredient.durability_change < 0 {
                        set_stack_int(&mut stack, "durability", 1_000_000);
                    }
                    return Some(stack);
                }
            }
        } else {
            for item in &registry.assets.items {
                let stack = proto::ItemStack {
                    item_class: Some(1),
                    item_id: item.item_id,
                    stack_size: Some(ingredient.quantity.max(1)),
                    attributes: None,
                };
                if ingredient_matches(registry, ingredient, &stack, true) {
                    let mut stack = stack;
                    if !ingredient.consume && ingredient.durability_change < 0 {
                        set_stack_int(&mut stack, "durability", 1_000_000);
                    }
                    return Some(stack);
                }
            }
        }
        None
    }

    #[test]
    fn recipe_level_liquid_props_consume_container_content() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let bandage = registry.item_by_code("bandage-clean").unwrap();
        let output = registry.item_by_code("bandage-alcoholed").unwrap();
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(container_with_content(
            &registry,
            "woodbucket",
            "alcoholportion",
            1000,
        ));
        grid[1] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(bandage.item_id.unwrap()),
            stack_size: Some(1),
            attributes: None,
        });
        let found = recipes
            .find_match(&registry, &grid)
            .expect("bandage recipe");
        assert_eq!(found.output.item_id, output.item_id);
        let bucket = found.grid[0].as_ref().expect("bucket remains");
        let content = get_content(&registry, bucket).expect("alcohol remains");
        assert_eq!(content.item_class, Some(1));
        assert_eq!(content.stack_size, Some(980));
    }

    #[test]
    fn quenchable_buffs_are_copied_to_the_output() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let head = registry.item_by_code("hammerhead-copper").unwrap();
        let stick = registry.item_by_code("stick").unwrap();
        let hammer = registry.item_by_code("hammer-copper").unwrap();
        let mut head_attributes = Tree::new();
        treeattr::set_float_path(&mut head_attributes, "powervalue", 0.5);
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(head.item_id.unwrap()),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&head_attributes)),
        });
        grid[3] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(stick.item_id.unwrap()),
            stack_size: Some(1),
            attributes: None,
        });
        let found = recipes.find_match(&registry, &grid).expect("hammer recipe");
        assert_eq!(found.output.item_id, hammer.item_id);
        let attributes = treeattr::decode(found.output.attributes.as_deref().unwrap())
            .unwrap()
            .0;
        let (_, Attr::Tree(buffs)) = attributes
            .iter()
            .find(|(key, _)| key == "buffs")
            .expect("buffs")
        else {
            panic!("buffs is not a tree");
        };
        let mut stats = Vec::new();
        for (_, value) in buffs {
            let Attr::Tree(buff) = value else {
                continue;
            };
            let stat = buff
                .iter()
                .find(|(key, _)| key == "statcode")
                .and_then(|(_, value)| match value {
                    Attr::Str(value) => Some(value.clone()),
                    _ => None,
                })
                .unwrap();
            let multiplier = buff
                .iter()
                .find(|(key, _)| key == "multiplier")
                .and_then(|(_, value)| match value {
                    Attr::Float(value) => Some(*value),
                    _ => None,
                })
                .unwrap();
            stats.push((stat, multiplier));
        }
        assert!(stats
            .iter()
            .any(|(stat, multiplier)| stat == "attackpower" && (*multiplier - 1.5).abs() < 0.001));
        assert!(stats
            .iter()
            .any(|(stat, multiplier)| stat == "miningspeed" && (*multiplier - 1.5).abs() < 0.001));
    }

    #[test]
    fn wearable_repair_restores_durability_and_consumes_materials() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let armor = registry.item_by_code("armor-head-chain-iron").unwrap();
        let chain = registry.item_by_code("metalchain-iron").unwrap();
        let mut armor_attributes = Tree::new();
        treeattr::set_int_path(&mut armor_attributes, "durability", 400);
        treeattr::set_float_path(&mut armor_attributes, "condition", 0.5);
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(armor.item_id.unwrap()),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&armor_attributes)),
        });
        grid[1] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(chain.item_id.unwrap()),
            stack_size: Some(5),
            attributes: None,
        });
        let found = recipes.find_match(&registry, &grid).expect("repair recipe");
        assert_eq!(found.output.item_id, armor.item_id);
        let output_attributes = treeattr::decode(found.output.attributes.as_deref().unwrap())
            .unwrap()
            .0;
        assert_eq!(
            treeattr::get_int_attribute(&treeattr::encode(&output_attributes), "durability"),
            Some(800)
        );
        assert!(found.grid[0].is_none());
        assert_eq!(
            found.grid[1].as_ref().and_then(|stack| stack.stack_size),
            Some(4)
        );
    }

    #[test]
    fn returned_stack_is_produced_and_the_tool_is_used() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let hide = registry.item_by_code("hide-pelt-huge").unwrap();
        let knife = registry.item_by_code("knife-generic-copper").unwrap();
        let cloth = registry.item_by_code("cloth-red").unwrap();
        let small_hide = registry.item_by_code("hide-pelt-small").unwrap();
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(hide.item_id.unwrap()),
            stack_size: Some(1),
            attributes: None,
        });
        grid[1] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(knife.item_id.unwrap()),
            stack_size: Some(1),
            attributes: None,
        });
        grid[2] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(cloth.item_id.unwrap()),
            stack_size: Some(1),
            attributes: None,
        });
        let found = recipes
            .find_match(&registry, &grid)
            .expect("clothes recipe");
        assert_eq!(found.returned.len(), 1);
        assert_eq!(found.returned[0].item_id, small_hide.item_id);
        assert!(found.grid[0].is_none());
        assert!(found.grid[2].is_none());
        assert_eq!(
            found.grid[1]
                .as_ref()
                .and_then(|stack| stack.attributes.as_deref())
                .and_then(|data| treeattr::get_int_attribute(data, "durability")),
            Some(knife.durability.unwrap_or(0) - 1)
        );
    }

    #[test]
    fn nugget_recipe_uses_the_ore_metal_units() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let hammer = registry.item_by_code("hammer-copper").unwrap();
        let ore = registry
            .item_by_code("ore-medium-nativecopper-granite")
            .unwrap();
        let nugget = registry.item_by_code("nugget-nativecopper").unwrap();
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(hammer.item_id.unwrap()),
            stack_size: Some(1),
            attributes: None,
        });
        grid[3] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(ore.item_id.unwrap()),
            stack_size: Some(1),
            attributes: None,
        });
        let found = recipes.find_match(&registry, &grid).expect("nugget recipe");
        assert_eq!(found.output.item_id, nugget.item_id);
        assert_eq!(found.output.stack_size, Some(4));
    }

    #[test]
    fn tools_break_when_their_last_durability_is_used() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let log = registry.block_by_code("log-placed-oak-ud").unwrap();
        let saw = registry.item_by_code("saw-copper").unwrap();
        let mut saw_attributes = Tree::new();
        treeattr::set_int_path(&mut saw_attributes, "durability", 1);
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(proto::ItemStack {
            item_class: Some(0),
            item_id: Some(log.block_id.unwrap()),
            stack_size: Some(1),
            attributes: None,
        });
        grid[1] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(saw.item_id.unwrap()),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&saw_attributes)),
        });
        let found = recipes.find_match(&registry, &grid).expect("planks recipe");
        assert!(found.grid[0].is_none());
        assert!(found.grid[1].is_none(), "the saw should break");
    }

    #[test]
    fn exact_ingredients_match_an_attribute_subset() {
        let registry = registry();
        let mut attributes = Tree::new();
        treeattr::set_int_path(&mut attributes, "type", 2);
        let resolved = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(1),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&attributes)),
        };
        let ingredient = Ingredient {
            matching_type: 0,
            item_class: 1,
            code: None,
            quantity: 1,
            resolved: Some(resolved),
            consume: true,
            durability_change: 0,
            allowed_variants: None,
            skip_variants: None,
            returned_stack: None,
            recipe_attributes: None,
            id: "A".to_string(),
            tags: TagCondition::default(),
        };
        let mut input_attributes = attributes.clone();
        treeattr::set_int_path(&mut input_attributes, "durability", 50);
        let input = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(1),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&input_attributes)),
        };
        assert!(ingredient_matches(&registry, &ingredient, &input, true));
        let mut other_attributes = attributes;
        treeattr::set_int_path(&mut other_attributes, "type", 3);
        let other = proto::ItemStack {
            attributes: Some(treeattr::encode(&other_attributes)),
            ..input
        };
        assert!(!ingredient_matches(&registry, &ingredient, &other, true));
    }

    #[test]
    fn output_generation_copies_ingredient_attributes() {
        let registry = registry();
        let output = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(1803),
            stack_size: Some(4),
            attributes: None,
        };
        let resolved = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(1803),
            stack_size: Some(1),
            attributes: None,
        };
        let ingredient = Ingredient {
            matching_type: 0,
            item_class: 1,
            code: None,
            quantity: 1,
            resolved: Some(resolved),
            consume: true,
            durability_change: 0,
            allowed_variants: None,
            skip_variants: None,
            returned_stack: None,
            recipe_attributes: None,
            id: "A".to_string(),
            tags: TagCondition::default(),
        };
        let recipe = GridRecipe {
            width: 1,
            height: 1,
            shapeless: true,
            ingredients: vec![Some(ingredient)],
            output: Ingredient {
                matching_type: 0,
                item_class: 1,
                code: None,
                quantity: 4,
                resolved: Some(output),
                consume: true,
                durability_change: 0,
                allowed_variants: None,
                skip_variants: None,
                returned_stack: None,
                recipe_attributes: None,
                id: String::new(),
                tags: TagCondition::default(),
            },
            name: Some("test copy attributes".to_string()),
            requires_trait: None,
            average_durability: false,
            copy_attributes_from: Some("A".to_string()),
            merge_attributes_from: Vec::new(),
            attributes: None,
        };
        let mut input_attributes = Tree::new();
        treeattr::set_float_path(&mut input_attributes, "condition", 0.42);
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        grid[0] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(1803),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&input_attributes)),
        });
        let output = generate_output(&recipe, &CraftingRecipes::default(), &registry, &grid, 0.0)
            .expect("generated output");
        let attributes = output.attributes.as_deref().expect("copied attributes");
        let (tree, _) = treeattr::decode(attributes).unwrap();
        let condition = treeattr::get_float_path(&tree, "condition").unwrap_or(0.0);
        assert!((condition - 0.42).abs() < 0.001);
    }

    #[test]
    fn shaped_planks_block_recipe() {
        let registry = registry();
        let recipes = CraftingRecipes::from_assets(&registry).unwrap();
        let plank = registry.item_by_code("plank-oak").unwrap();
        let mut grid: Vec<Option<proto::ItemStack>> = vec![None; 9];
        for slot in [1usize, 2, 4, 5] {
            grid[slot] = Some(proto::ItemStack {
                item_class: Some(1),
                item_id: plank.item_id,
                stack_size: Some(1),
                attributes: None,
            });
        }
        let found = recipes.find_match(&registry, &grid).expect("planks recipe");
        let output = found.output;
        assert_eq!(output.item_class, Some(0));
        assert_eq!(
            output.item_id,
            registry.block_by_code("planks-oak-ud").unwrap().block_id
        );
    }

    #[test]
    fn wildcard_matching() {
        assert!(wildcard_match("plank-*", "plank-oak"));
        assert!(wildcard_match("*", "anything"));
        assert!(!wildcard_match("plank-oak", "plank-birch"));
    }
}
