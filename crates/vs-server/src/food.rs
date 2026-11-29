//! Food, meal containers and liquid drinking.
//!
//! Vanilla stores meal contents as nested item stacks in the container item's
//! `contents` tree and tracks `recipeCode`/`quantityServings`. This module
//! keeps those attributes authoritative and ports the nutrition/spoilage
//! calculations used by `BlockMeal`, `BlockCookedContainer` and
//! `CollectibleObject.tryEatStop`.

use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::crafting::{CookingRecipe, CookingRecipeIngredient};
use crate::session::{self, ServerState};
use crate::survival::HeldItemUse;
use crate::treeattr::{self, Attr, Tree};
use crate::world::PlayerHandle;

#[derive(Debug, Clone, Default)]
pub struct Nutrition {
    pub category: i32,
    pub satiety: f32,
    pub loss_delay: f32,
    pub health: f32,
    pub intoxication: f32,
    pub psychedelic: f32,
    pub eaten_stack: Option<proto::ItemStack>,
}

impl Nutrition {
    fn from_proto(props: &proto::NutritionProperties) -> Self {
        Self {
            category: props.food_category.unwrap_or(5),
            satiety: props.satiety.unwrap_or(0) as f32 / 64.0,
            loss_delay: props.saturation_loss_delay.unwrap_or(640) as f32 / 64.0,
            health: props.health.unwrap_or(0) as f32 / 64.0,
            intoxication: props.intoxication.unwrap_or(0) as f32 / 64.0,
            psychedelic: props.psychedelic.unwrap_or(0) as f32 / 64.0,
            eaten_stack: None,
        }
    }

    fn scale(&mut self, multiplier: f32) {
        self.satiety *= multiplier;
        self.health *= multiplier;
        self.intoxication *= multiplier;
        self.psychedelic *= multiplier;
    }
}

pub fn stack_tree(stack: &proto::ItemStack) -> Tree {
    stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok())
        .map(|(tree, _)| tree)
        .unwrap_or_default()
}

pub fn set_stack_tree(stack: &mut proto::ItemStack, tree: Tree) {
    stack.attributes = (!tree.is_empty()).then(|| treeattr::encode(&tree));
}

pub fn tree_string(tree: &Tree, key: &str) -> Option<String> {
    tree.iter()
        .find_map(|(name, value)| match (name.as_str(), value) {
            (name, Attr::Str(value)) if name == key => Some(value.clone()),
            _ => None,
        })
}

pub fn tree_float(tree: &Tree, key: &str) -> Option<f32> {
    tree.iter()
        .find_map(|(name, value)| match (name.as_str(), value) {
            (name, Attr::Float(value)) if name == key => Some(*value),
            (name, Attr::Double(value)) if name == key => Some(*value as f32),
            _ => None,
        })
}

fn set_tree_string(tree: &mut Tree, key: &str, value: &str) {
    if let Some((_, attr)) = tree.iter_mut().find(|(name, _)| name == key) {
        *attr = Attr::Str(value.to_string());
    } else {
        tree.push((key.to_string(), Attr::Str(value.to_string())));
    }
}

fn set_tree_float(tree: &mut Tree, key: &str, value: f32) {
    if let Some((_, attr)) = tree.iter_mut().find(|(name, _)| name == key) {
        *attr = Attr::Float(value);
    } else {
        tree.push((key.to_string(), Attr::Float(value)));
    }
}

fn remove_tree_key(tree: &mut Tree, key: &str) {
    tree.retain(|(name, _)| name != key);
}

pub fn collectible_attributes(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
) -> Option<serde_json::Value> {
    let raw = match stack.item_class.unwrap_or(1) {
        0 => registry
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.attributes.as_deref())?,
        _ => registry
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.attributes.as_deref())?,
    };
    serde_json::from_str(raw).ok()
}

pub fn nutrition(state: &ServerState, stack: &proto::ItemStack) -> Option<Nutrition> {
    let registry = state.assets.as_deref()?;
    let props = match stack.item_class.unwrap_or(1) {
        0 => registry
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.nutrition_props.clone()),
        _ => registry
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.nutrition_props.clone()),
    }?;
    let mut result = Nutrition::from_proto(&props);
    result.eaten_stack = props
        .eaten_stack
        .as_deref()
        .and_then(|data| parse_item_stack(registry, data));
    Some(result)
}

fn parse_item_stack(registry: &AssetRegistry, data: &[u8]) -> Option<proto::ItemStack> {
    let mut reader = crate::binary::BinaryReader::new(data);
    crate::crafting::parse_json_item_stack_public(&mut reader, registry)
        .ok()
        .flatten()
}

fn nutrition_from_json(value: &serde_json::Value, registry: &AssetRegistry) -> Option<Nutrition> {
    let category = match value
        .get("foodcategory")
        .or_else(|| value.get("foodCategory"))
    {
        Some(serde_json::Value::Number(number)) => number.as_i64().unwrap_or(5) as i32,
        Some(serde_json::Value::String(name)) => match name.to_ascii_lowercase().as_str() {
            "fruit" => 0,
            "vegetable" => 1,
            "protein" => 2,
            "grain" => 3,
            "dairy" => 4,
            _ => 5,
        },
        _ => 5,
    };
    let number = |key: &str, fallback: f32| {
        value
            .get(key)
            .and_then(|value| value.as_f64())
            .map(|value| value as f32)
            .unwrap_or(fallback)
    };
    Some(Nutrition {
        category,
        satiety: number("satiety", 0.0),
        loss_delay: number("saturationLossDelay", 10.0),
        health: number("health", 0.0),
        intoxication: number("intoxication", 0.0),
        psychedelic: number("psychedelic", 0.0),
        eaten_stack: value
            .get("eatenStack")
            .and_then(|value| json_item_stack(registry, value)),
    })
}

fn json_item_stack(
    registry: &AssetRegistry,
    value: &serde_json::Value,
) -> Option<proto::ItemStack> {
    let item_class = match value
        .get("type")
        .and_then(|value| value.as_str())
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        Some("block") => 0,
        _ => 1,
    };
    let code = value
        .get("code")
        .and_then(|value| value.as_str())?
        .rsplit(':')
        .next()
        .unwrap_or_default();
    let stack_size = value
        .get("quantity")
        .or_else(|| value.get("stacksize"))
        .and_then(|value| value.as_i64())
        .unwrap_or(1)
        .max(1) as i32;
    let id = if item_class == 0 {
        registry.block_by_code(code)?.block_id?
    } else {
        registry.item_by_code(code)?.item_id?
    };
    Some(proto::ItemStack {
        item_class: Some(item_class),
        item_id: Some(id),
        stack_size: Some(stack_size),
        attributes: None,
    })
}

fn content_liquid_props(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
) -> Option<(f32, serde_json::Value)> {
    let value = collectible_attributes(registry, stack)?;
    let props = value.get("waterTightContainerProps")?;
    let items_per_litre = props
        .get("itemsPerLitre")
        .and_then(|value| value.as_f64())
        .unwrap_or(1.0) as f32;
    Some((items_per_litre.max(0.0001), props.clone()))
}

pub fn liquid_content(stack: &proto::ItemStack) -> Option<proto::ItemStack> {
    let tree = stack_tree(stack);
    let (_, Attr::Tree(contents)) = tree.iter().find(|(key, _)| key == "contents")? else {
        return None;
    };
    contents.iter().find_map(|(key, value)| {
        if let Attr::ItemStack(Some(content)) = value {
            (key.parse::<usize>().ok() == Some(0)).then(|| content.to_proto())
        } else {
            None
        }
    })
}

pub fn set_liquid_content(stack: &mut proto::ItemStack, content: Option<proto::ItemStack>) {
    let mut tree = stack_tree(stack);
    remove_tree_key(&mut tree, "contents");
    if let Some(content) = content {
        let content = treeattr::ItemStackAttr::from_proto(&content);
        tree.push((
            "contents".to_string(),
            Attr::Tree(vec![("0".to_string(), Attr::ItemStack(Some(content)))]),
        ));
    }
    set_stack_tree(stack, tree);
}

pub fn can_drink_from(state: &ServerState, stack: &proto::ItemStack) -> bool {
    let Some(registry) = state.assets.as_deref() else {
        return false;
    };
    collectible_attributes(registry, stack)
        .and_then(|value| value.get("canDrinkFrom").and_then(|value| value.as_bool()))
        .unwrap_or(false)
}

#[allow(dead_code)]
pub fn is_liquid_container(state: &ServerState, stack: &proto::ItemStack) -> bool {
    let Some(registry) = state.assets.as_deref() else {
        return false;
    };
    let Some(value) = collectible_attributes(registry, stack) else {
        return false;
    };
    value.get("canDrinkFrom").and_then(|value| value.as_bool()) == Some(true)
        || value
            .get("liquidContainerProps")
            .and_then(|props| props.get("capacityLitres"))
            .is_some()
}

pub fn drinkable_nutrition(
    state: &ServerState,
    container: &proto::ItemStack,
) -> Option<(Nutrition, f32, f32)> {
    let registry = state.assets.as_deref()?;
    let content = liquid_content(container)?;
    let (items_per_litre, props) = content_liquid_props(registry, &content)?;
    let mut result = if let Some(value) = props.get("nutritionPropsPerLitre") {
        nutrition_from_json(value, registry)?
    } else {
        let mut base = direct_nutrition(registry, &content)?;
        base.satiety *= items_per_litre;
        base.health *= items_per_litre;
        base.intoxication *= items_per_litre;
        base.psychedelic *= items_per_litre;
        base
    };
    let spoil = spoil_level_registry(registry, &content);
    result.satiety *= (1.0 - spoil).max(0.0);
    result.health *= (1.0 - spoil).max(0.0);
    let container_attrs = collectible_attributes(registry, container)?;
    let portion = container_attrs
        .get("drinkPortionSize")
        .and_then(|value| value.as_i64())
        .map(|value| value as f32)
        .or_else(|| {
            container_attrs
                .get("liquidContainerProps")
                .and_then(|props| props.get("drinkPortionSize"))
                .and_then(|value| value.as_f64())
                .map(|value| value as f32)
        })
        .unwrap_or(1.0)
        .max(0.0);
    Some((result, portion, items_per_litre))
}

fn direct_nutrition(registry: &AssetRegistry, stack: &proto::ItemStack) -> Option<Nutrition> {
    let props = match stack.item_class.unwrap_or(1) {
        0 => registry
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.nutrition_props.clone()),
        _ => registry
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.nutrition_props.clone()),
    }?;
    let mut result = Nutrition::from_proto(&props);
    result.eaten_stack = props
        .eaten_stack
        .as_deref()
        .and_then(|data| parse_item_stack(registry, data));
    Some(result)
}

pub fn meal_recipe_code(stack: &proto::ItemStack) -> Option<String> {
    tree_string(&stack_tree(stack), "recipeCode")
}

pub fn meal_servings(stack: &proto::ItemStack) -> f32 {
    tree_float(&stack_tree(stack), "quantityServings").unwrap_or(0.0)
}

pub fn stack_bool(stack: &proto::ItemStack, key: &str) -> Option<bool> {
    stack_tree(stack)
        .iter()
        .find_map(|(name, value)| match (name.as_str(), value) {
            (name, Attr::Bool(value)) if name == key => Some(*value),
            _ => None,
        })
}

pub fn is_pie(state: &ServerState, stack: &proto::ItemStack) -> bool {
    state
        .assets
        .as_deref()
        .and_then(|registry| block_class(registry, stack))
        == Some("BlockPie")
}

pub fn pie_size(stack: &proto::ItemStack) -> i32 {
    tree_number(&stack_tree(stack), "pieSize")
        .map(|value| value as i32)
        .unwrap_or(0)
}

fn tree_number(tree: &Tree, key: &str) -> Option<f64> {
    tree.iter()
        .find_map(|(name, value)| match (name.as_str(), value) {
            (name, Attr::Int(value)) if name == key => Some(*value as f64),
            (name, Attr::Float(value)) if name == key => Some(*value as f64),
            (name, Attr::Double(value)) if name == key => Some(*value),
            _ => None,
        })
}

pub fn pie_top_crust_type(stack: &proto::ItemStack) -> Option<String> {
    tree_string(&stack_tree(stack), "topCrustType")
}

pub fn pie_bake_level(stack: &proto::ItemStack) -> i32 {
    tree_number(&stack_tree(stack), "bakeLevel")
        .map(|value| value as i32)
        .unwrap_or(0)
}

pub fn pie_state<'a>(registry: &'a AssetRegistry, stack: &proto::ItemStack) -> Option<&'a str> {
    let code = stack_code(registry, stack)?;
    let state = code.rsplit('-').next()?;
    matches!(state, "raw" | "partbaked" | "perfect" | "charred").then_some(state)
}

pub fn pie_nutrition_mul(state: &ServerState, stack: &proto::ItemStack) -> f32 {
    state
        .assets
        .as_deref()
        .and_then(|registry| collectible_attributes(registry, stack))
        .and_then(|value| value.get("nutritionMul").and_then(|value| value.as_f64()))
        .unwrap_or(1.0) as f32
}

pub fn set_pie_slice(
    stack: &mut proto::ItemStack,
    size: i32,
    servings: Option<f32>,
    bakeable: bool,
) {
    let mut tree = stack_tree(stack);
    set_tree_float(&mut tree, "pieSize", size as f32);
    if let Some(servings) = servings {
        set_tree_float(&mut tree, "quantityServings", servings);
    }
    set_tree_bool(&mut tree, "bakeable", bakeable);
    set_stack_tree(stack, tree);
}

/// Port of `BlockPie.TakeSlice`. The returned stack is the slice, and the
/// caller replaces/removes the original pie stack when the returned value is
/// `None` or when the original has no slices left.
pub fn take_pie_slice(pie: &mut Option<proto::ItemStack>) -> Option<proto::ItemStack> {
    let source = pie.as_ref()?.clone();
    let size = pie_size(&source);
    let servings = tree_float(&stack_tree(&source), "quantityServings");
    let mut slice = source.clone();
    if size <= 1 {
        if servings.is_none() {
            set_meal_servings(&mut slice, 0.25);
        }
        *pie = None;
    } else {
        if let Some(mut source) = pie.take() {
            let mut tree = stack_tree(&source);
            set_tree_float(&mut tree, "pieSize", (size - 1) as f32);
            if let Some(servings) = servings {
                set_tree_float(&mut tree, "quantityServings", servings - 0.25);
            }
            set_stack_tree(&mut source, tree);
            *pie = Some(source);
        }
        let mut tree = stack_tree(&slice);
        set_tree_float(&mut tree, "pieSize", 1.0);
        set_tree_float(&mut tree, "quantityServings", 0.25);
        set_stack_tree(&mut slice, tree);
    }
    let mut tree = stack_tree(&slice);
    set_tree_bool(&mut tree, "bakeable", false);
    set_stack_tree(&mut slice, tree);
    Some(slice)
}

pub fn set_stack_bool(stack: &mut proto::ItemStack, key: &str, value: bool) {
    let mut tree = stack_tree(stack);
    set_tree_bool(&mut tree, key, value);
    set_stack_tree(stack, tree);
}

pub fn set_stack_str(stack: &mut proto::ItemStack, key: &str, value: &str) {
    let mut tree = stack_tree(stack);
    set_tree_string(&mut tree, key, value);
    set_stack_tree(stack, tree);
}

fn set_tree_bool(tree: &mut Tree, key: &str, value: bool) {
    if let Some((_, attr)) = tree.iter_mut().find(|(name, _)| name == key) {
        *attr = Attr::Bool(value);
    } else {
        tree.push((key.to_string(), Attr::Bool(value)));
    }
}

pub fn set_meal_servings(stack: &mut proto::ItemStack, servings: f32) {
    let mut tree = stack_tree(stack);
    if servings <= 0.0 {
        remove_tree_key(&mut tree, "recipeCode");
        remove_tree_key(&mut tree, "quantityServings");
        remove_tree_key(&mut tree, "contents");
    } else {
        set_tree_float(&mut tree, "quantityServings", servings);
    }
    set_stack_tree(stack, tree);
}

pub fn meal_contents(stack: &proto::ItemStack) -> Vec<Option<proto::ItemStack>> {
    let tree = stack_tree(stack);
    let Some((_, Attr::Tree(contents))) = tree.iter().find(|(key, _)| key == "contents") else {
        return Vec::new();
    };
    let mut out: Vec<(usize, proto::ItemStack)> = Vec::new();
    for (key, value) in contents {
        if let (Ok(index), Attr::ItemStack(Some(content))) = (key.parse::<usize>(), value) {
            out.push((index, content.to_proto()));
        }
    }
    let len = out
        .iter()
        .map(|(index, _)| *index)
        .max()
        .map(|index| index + 1)
        .unwrap_or(0);
    let mut result = vec![None; len];
    for (index, content) in out {
        result[index] = Some(content);
    }
    result
}

pub fn set_meal_contents(stack: &mut proto::ItemStack, contents: &[Option<proto::ItemStack>]) {
    let mut tree = stack_tree(stack);
    remove_tree_key(&mut tree, "contents");
    if contents.iter().any(Option::is_some) {
        let slots = contents
            .iter()
            .enumerate()
            .map(|(index, content)| {
                (
                    index.to_string(),
                    Attr::ItemStack(content.as_ref().map(treeattr::ItemStackAttr::from_proto)),
                )
            })
            .collect();
        tree.push(("contents".to_string(), Attr::Tree(slots)));
    }
    set_stack_tree(stack, tree);
}

pub fn set_meal_recipe_code(stack: &mut proto::ItemStack, code: Option<&str>) {
    let mut tree = stack_tree(stack);
    if let Some(code) = code {
        set_tree_string(&mut tree, "recipeCode", code);
    } else {
        remove_tree_key(&mut tree, "recipeCode");
    }
    set_stack_tree(stack, tree);
}

pub fn is_meal_item(state: &ServerState, stack: &proto::ItemStack) -> bool {
    let Some(registry) = state.assets.as_deref() else {
        return false;
    };
    let Some(class) = block_class(registry, stack) else {
        return false;
    };
    class == "BlockMeal" || class == "BlockPie"
}

pub fn is_meal_container(state: &ServerState, stack: &proto::ItemStack) -> bool {
    let Some(registry) = state.assets.as_deref() else {
        return false;
    };
    collectible_attributes(registry, stack)
        .and_then(|value| value.get("mealContainer").and_then(|value| value.as_bool()))
        .unwrap_or(false)
        || matches!(
            block_class(registry, stack),
            Some("BlockMeal" | "BlockCrock" | "BlockCookedContainer")
        )
}

pub fn serving_capacity(state: &ServerState, stack: &proto::ItemStack) -> f32 {
    let Some(registry) = state.assets.as_deref() else {
        return 1.0;
    };
    collectible_attributes(registry, stack)
        .and_then(|value| {
            value
                .get("servingCapacity")
                .and_then(|value| value.as_f64())
        })
        .unwrap_or(1.0) as f32
}

pub fn meal_block_code(state: &ServerState, stack: &proto::ItemStack) -> Option<String> {
    let registry = state.assets.as_deref()?;
    collectible_attributes(registry, stack).and_then(|value| {
        value
            .get("mealBlockCode")
            .and_then(|value| value.as_str())
            .map(str::to_string)
    })
}

pub fn eaten_block_code(state: &ServerState, stack: &proto::ItemStack) -> Option<String> {
    let registry = state.assets.as_deref()?;
    let value = collectible_attributes(registry, stack)?;
    value
        .get("eatenBlock")
        .or_else(|| value.get("emptiedBlockCode"))
        .and_then(|value| value.as_str())
        .map(str::to_string)
}

pub fn block_class<'a>(
    registry: &'a AssetRegistry,
    stack: &'a proto::ItemStack,
) -> Option<&'a str> {
    if stack.item_class != Some(0) {
        return None;
    }
    registry
        .block(stack.item_id.unwrap_or(0))
        .and_then(|block| block.blockclass.as_deref())
}

fn spoil_level_registry(registry: &AssetRegistry, stack: &proto::ItemStack) -> f32 {
    let props = match stack.item_class.unwrap_or(1) {
        0 => registry
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| {
                block
                    .transitionable_props
                    .iter()
                    .find(|props| props.r#type.unwrap_or(0) == 0)
            }),
        _ => registry.item(stack.item_id.unwrap_or(0)).and_then(|item| {
            item.transitionable_props
                .iter()
                .find(|props| props.r#type.unwrap_or(0) == 0)
        }),
    };
    let Some(props) = props else {
        return 0.0;
    };
    let mut fresh = props
        .fresh_hours
        .as_ref()
        .and_then(|nat| nat.avg)
        .unwrap_or(0) as f32
        / 1024.0;
    let mut transition = props
        .transition_hours
        .as_ref()
        .and_then(|nat| nat.avg)
        .unwrap_or(0) as f32
        / 1024.0;
    let mut transitioned = 0.0f32;
    let tree = stack_tree(stack);
    if let Some((_, Attr::Tree(state))) = tree.iter().find(|(key, _)| key == "transitionstate") {
        fresh = float_array_first(state, "freshHours").unwrap_or(fresh);
        transition = float_array_first(state, "transitionHours").unwrap_or(transition);
        transitioned = float_array_first(state, "transitionedHours").unwrap_or(0.0);
    }
    if fresh + transition <= 0.0 {
        0.0
    } else {
        (transitioned / (fresh + transition)).clamp(0.0, 1.0)
    }
}

#[allow(dead_code)]
pub fn spoil_level(state: &ServerState, stack: &proto::ItemStack) -> f32 {
    let Some(registry) = state.assets.as_deref() else {
        return 0.0;
    };
    spoil_level_registry(registry, stack)
}

fn float_array_first(tree: &Tree, key: &str) -> Option<f32> {
    tree.iter().find_map(|(existing, value)| {
        (existing == key).then(|| match value {
            Attr::FloatArray(values) => values.first().copied(),
            _ => None,
        })?
    })
}

fn ingredient_nutrition(
    _state: &ServerState,
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
) -> Option<Nutrition> {
    let attrs = collectible_attributes(registry, stack);
    let liquid = content_liquid_props(registry, stack);
    let mut result = if let Some((items_per_litre, props)) = &liquid {
        if let Some(value) = props.get("nutritionPropsPerLitreWhenInMeal") {
            let mut result = nutrition_from_json(value, registry)?;
            let litres = stack.stack_size.unwrap_or(0) as f32 / items_per_litre.max(0.0001);
            result.scale(litres);
            Some(result)
        } else {
            props
                .get("nutritionPropsPerLitre")
                .and_then(|value| nutrition_from_json(value, registry))
                .map(|mut result| {
                    let litres = stack.stack_size.unwrap_or(0) as f32 / items_per_litre.max(0.0001);
                    result.satiety *= 1.3;
                    result.scale(litres);
                    result
                })
        }
    } else {
        None
    };
    if result.is_none() {
        result = attrs
            .as_ref()
            .and_then(|attrs| attrs.get("nutritionPropsWhenInMeal"))
            .and_then(|value| nutrition_from_json(value, registry));
    }
    if result.is_none() {
        let cooked = attrs
            .as_ref()
            .and_then(|attrs| attrs.get("combustibleProps"))
            .and_then(|props| props.get("smeltedStack"));
        let cooked_stack = cooked.and_then(|value| json_item_stack(registry, value));
        result = cooked_stack
            .as_ref()
            .and_then(|stack| direct_nutrition(registry, stack))
            .or_else(|| direct_nutrition(registry, stack))
            .map(|mut result| {
                result.satiety *= 1.3;
                result
            });
    }
    result
}

fn matching_ingredient<'a>(
    registry: &AssetRegistry,
    ingredient: &'a CookingRecipeIngredient,
    stack: &proto::ItemStack,
) -> Option<&'a crate::crafting::CookingRecipeStack> {
    let actual_code = stack_code(registry, stack)?;
    ingredient.valid_stacks.iter().find(|candidate| {
        wildcard_match(&candidate.code, actual_code)
            || candidate
                .stack
                .as_ref()
                .is_some_and(|expected| expected.item_id == stack.item_id)
    })
}

fn stack_code<'a>(registry: &'a AssetRegistry, stack: &proto::ItemStack) -> Option<&'a str> {
    match stack.item_class.unwrap_or(1) {
        0 => registry
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.code.as_deref()),
        _ => registry
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.code.as_deref()),
    }
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    crate::mobs::wildcard_match_public(pattern, value)
}

/// Port of `CollectibleObject.CarryOverFreshness` using a cooking recipe's
/// `perishableProps` rather than the output collectible's own transition
/// properties.
pub fn carry_over_cooking_freshness(
    registry: &AssetRegistry,
    inputs: &[Option<proto::ItemStack>],
    outputs: &mut [Option<proto::ItemStack>],
    perishable: &crate::crafting::CookingPerishable,
    total_hours: f64,
) {
    carry_over_freshness_values(
        registry,
        inputs,
        outputs,
        perishable.fresh_hours,
        perishable.transition_hours,
        total_hours,
    );
}

/// Port of `CollectibleObject.CarryOverFreshness` for an item's own
/// `TransitionableProperties` (used by oven baking and crafting).
pub fn carry_over_perishable(
    registry: &AssetRegistry,
    inputs: &[Option<proto::ItemStack>],
    outputs: &mut [Option<proto::ItemStack>],
    perishable: &proto::TransitionableProperties,
    total_hours: f64,
) {
    let fresh = perishable
        .fresh_hours
        .as_ref()
        .and_then(|nat| nat.avg)
        .unwrap_or(0) as f32
        / 1024.0;
    let transition = perishable
        .transition_hours
        .as_ref()
        .and_then(|nat| nat.avg)
        .unwrap_or(0) as f32
        / 1024.0;
    carry_over_freshness_values(registry, inputs, outputs, fresh, transition, total_hours);
}

fn carry_over_freshness_values(
    registry: &AssetRegistry,
    inputs: &[Option<proto::ItemStack>],
    outputs: &mut [Option<proto::ItemStack>],
    fresh_hours: f32,
    transition_hours: f32,
    total_hours: f64,
) {
    let mut transitioned_relative = 0.0f32;
    let mut spoilage_max = 0.0f32;
    let mut spoilage = 0.0f32;
    let mut quantity = 0i32;
    for stack in inputs.iter().flatten() {
        let Some((fresh, transition, transitioned)) = perish_state_parts(registry, stack) else {
            continue;
        };
        quantity += 1;
        let total = (transition + fresh).max(0.001);
        transitioned_relative += transitioned / total;
        spoilage_max = spoilage_max.max(((transitioned - fresh) / transition.max(0.001)).max(0.0));
        spoilage += ((transitioned - fresh) / transition.max(0.001)).max(0.0);
    }
    let quantity = quantity.max(1) as f32;
    transitioned_relative /= quantity;
    spoilage /= quantity;
    let fresh_hours = fresh_hours.max(0.0);
    let transition_hours = transition_hours.max(0.0);
    let transitioned = if spoilage > 0.0 {
        let spoilage = spoilage * 0.6;
        fresh_hours + (transition_hours * spoilage - 2.0).max(0.0)
    } else {
        (transitioned_relative
            * (0.8 + (2.0 + quantity) * spoilage_max)
            * (transition_hours + fresh_hours))
            .max(0.0)
    };
    for stack in outputs.iter_mut().flatten() {
        let mut tree = stack_tree(stack);
        remove_tree_key(&mut tree, "transitionstate");
        tree.push((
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
        set_stack_tree(stack, tree);
    }
}

fn perish_state_parts(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
) -> Option<(f32, f32, f32)> {
    let props = match stack.item_class.unwrap_or(1) {
        0 => registry
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| {
                block
                    .transitionable_props
                    .iter()
                    .find(|props| props.r#type.unwrap_or(0) == 0)
            }),
        _ => registry.item(stack.item_id.unwrap_or(0)).and_then(|item| {
            item.transitionable_props
                .iter()
                .find(|props| props.r#type.unwrap_or(0) == 0)
        }),
    };
    let Some(props) = props else {
        return None;
    };
    let mut fresh = props
        .fresh_hours
        .as_ref()
        .and_then(|nat| nat.avg)
        .unwrap_or(0) as f32
        / 1024.0;
    let mut transition = props
        .transition_hours
        .as_ref()
        .and_then(|nat| nat.avg)
        .unwrap_or(0) as f32
        / 1024.0;
    let mut transitioned = 0.0f32;
    let tree = stack_tree(stack);
    if let Some((_, Attr::Tree(state))) = tree.iter().find(|(key, _)| key == "transitionstate") {
        fresh = float_array_first(state, "freshHours").unwrap_or(fresh);
        transition = float_array_first(state, "transitionHours").unwrap_or(transition);
        transitioned = float_array_first(state, "transitionedHours").unwrap_or(0.0);
    }
    Some((fresh, transition, transitioned))
}

/// Nutrition represented by one serving of a meal. For recipe meals the
/// contents are already divided by the serving count, matching vanilla's
/// `BlockMeal.GetContentNutritionProperties`.
pub fn meal_nutrition(state: &ServerState, meal_stack: &proto::ItemStack) -> Vec<Nutrition> {
    let registry = state.assets.as_deref();
    let is_pie = is_pie(state, meal_stack);
    let recipe_code = if is_pie {
        None
    } else {
        meal_recipe_code(meal_stack)
    };
    let contents = meal_contents(meal_stack);
    let mut props = if is_pie {
        meal_nutrition_parts_inner(state, None, &contents, false)
    } else {
        meal_nutrition_parts(state, recipe_code.as_deref(), &contents)
    };
    if is_pie {
        let spoil = meal_stack
            .attributes
            .as_deref()
            .and_then(|_| registry.map(|registry| spoil_level_registry(registry, meal_stack)))
            .unwrap_or(0.0);
        let mul = pie_nutrition_mul(state, meal_stack) * (1.0 - spoil).max(0.0);
        for prop in &mut props {
            prop.satiety *= mul;
            prop.health *= mul;
        }
    }
    props
}

pub fn meal_nutrition_parts(
    state: &ServerState,
    recipe_code: Option<&str>,
    contents: &[Option<proto::ItemStack>],
) -> Vec<Nutrition> {
    meal_nutrition_parts_inner(state, recipe_code, contents, true)
}

fn meal_nutrition_parts_inner(
    state: &ServerState,
    recipe_code: Option<&str>,
    contents: &[Option<proto::ItemStack>],
    apply_content_spoil: bool,
) -> Vec<Nutrition> {
    let Some(registry) = state.assets.as_deref() else {
        return Vec::new();
    };
    let recipe: Option<CookingRecipe> =
        recipe_code.and_then(|code| state.stations.cooking.by_code(code).cloned());
    let mut ingredients = recipe
        .as_ref()
        .map(|recipe| recipe.ingredients.clone())
        .unwrap_or_default();
    let mut result = Vec::new();
    for content in contents.iter().flatten() {
        let mut multiplier = content.stack_size.unwrap_or(1).max(1) as f32;
        let mut nutri_stack = content.clone();
        nutri_stack.stack_size = Some(1);
        if recipe.is_some() {
            let (items_per_litre, _) =
                content_liquid_props(registry, content).unwrap_or((1.0, serde_json::Value::Null));
            let mut matched = false;
            for ingredient in ingredients.iter_mut() {
                if ingredient.max_quantity <= 0 {
                    continue;
                }
                let Some(matching) = matching_ingredient(registry, ingredient, content) else {
                    continue;
                };
                let portion = matching
                    .stack
                    .as_ref()
                    .and_then(|stack| stack.stack_size)
                    .unwrap_or(1)
                    .max(1);
                multiplier = matching
                    .stack
                    .as_ref()
                    .and_then(|stack| stack.stack_size)
                    .unwrap_or(1)
                    .max(1) as f32;
                if content_liquid_props(registry, content).is_some() {
                    let litres = ingredient.portion_size_litres.max(0.0001);
                    multiplier = ((content.stack_size.unwrap_or(1).max(1) as f32 / portion as f32)
                        / items_per_litre.max(0.0001)
                        / litres)
                        .max(0.0);
                    nutri_stack.stack_size =
                        Some((items_per_litre * litres).round().max(1.0) as i32);
                }
                ingredient.max_quantity -= 1;
                matched = true;
                break;
            }
            if !matched {
                multiplier = 1.0;
            }
        }
        if let Some(mut props) = ingredient_nutrition(state, registry, &nutri_stack) {
            let spoil =
                if !apply_content_spoil || stack_bool(&content, "timeFrozen").unwrap_or(false) {
                    0.0
                } else {
                    spoil_level_registry(registry, content)
                };
            props.satiety *= (1.0 - spoil).max(0.0) * multiplier;
            props.health *= (1.0 - spoil).max(0.0) * multiplier;
            props.intoxication *= multiplier;
            props.psychedelic *= multiplier;
            result.push(props);
        }
    }
    result
}

pub fn apply_nutrition_props(
    state: &ServerState,
    player: &PlayerHandle,
    props: &Nutrition,
    satiety_multiplier: f32,
    loss_delay: f32,
) {
    let satiety = props.satiety * satiety_multiplier;
    player.with_survival(|survival| {
        survival.apply_nutrition(props.category, satiety, loss_delay);
        survival.intoxication =
            (survival.intoxication + props.intoxication * satiety_multiplier).min(1.1);
        survival.psychedelic =
            (survival.psychedelic + props.psychedelic * satiety_multiplier).min(2.0);
    });
    let _ = state;
}

/// Apply a plain-food health change. Vanilla delays it over the collectible's
/// `eatHealthEffectDurationSec`/`eatHealthEffectTicks`; meals apply the change
/// immediately in `BlockMeal.Consume`.
pub fn apply_food_health_effect(
    state: &ServerState,
    player: &PlayerHandle,
    health: f32,
    duration: f32,
    ticks: i32,
) {
    if health == 0.0 {
        return;
    }
    if duration > 0.0 {
        crate::survival::add_active_effect(player, health, ticks.max(1), duration);
    } else if health > 0.0 {
        player.heal(health);
    } else {
        session::apply_environmental_damage(state, player, "food poisoning", -health);
    }
}

/// Finish a held-food interaction. Handles plain foods, liquid containers and
/// bowl/cooked-container meals.
pub fn finish_food_use(
    state: &ServerState,
    player: &PlayerHandle,
    record: &HeldItemUse,
    elapsed_seconds: f32,
) -> bool {
    // Vanilla `CollectibleObject.tryEatStop` requires `secondsUsed >= 0.95`.
    // The client stops its own held-item use once `tryEatStep` sees more than
    // one second, so the StopHeldItemUse packet normally arrives at ~1.0s.
    // A larger threshold rejects every normal eat and the client immediately
    // starts a second use, which is why food appeared uneatable.
    if elapsed_seconds < 0.95
        || player.shift_key()
        || !(0..12).contains(&record.slot)
        || !player.alive.load(std::sync::atomic::Ordering::Acquire)
    {
        return false;
    }
    let stack = player.with_inventory(|inventory| {
        inventory
            .hotbar
            .get(record.slot as usize)
            .and_then(Option::as_ref)
            .filter(|stack| {
                stack.item_class == Some(record.item_class) && stack.item_id == Some(record.item_id)
            })
            .cloned()
    });
    let Some(stack) = stack else {
        return false;
    };
    let Some(registry) = state.assets.as_deref() else {
        return false;
    };

    if can_drink_from(state, &stack) && liquid_content(&stack).is_some() {
        return drink(state, player, record.slot, stack, registry);
    }

    if is_meal_item(state, &stack) && !meal_contents(&stack).is_empty() {
        if is_pie(state, &stack) {
            let raw = state
                .assets
                .as_deref()
                .and_then(|registry| pie_state(registry, &stack))
                == Some("raw");
            if raw || pie_size(&stack) != 1 {
                return false;
            }
        }
        return eat_meal(state, player, record.slot, stack);
    }

    let Some(props) = direct_nutrition(registry, &stack) else {
        return false;
    };
    let spoil = spoil_level_registry(registry, &stack);
    let sat_mul = (1.0 - spoil).max(0.0);
    let health_mul = sat_mul;
    let mut effect = props.clone();
    effect.satiety *= sat_mul;
    effect.health *= health_mul;
    if effect.satiety <= 0.0 && effect.health == 0.0 && effect.intoxication <= 0.0 {
        // Vanilla still allows eating completely rotten food; keep the
        // consume/returned-stack behavior rather than rejecting it.
    }
    apply_nutrition_props(state, player, &effect, 1.0, effect.loss_delay);
    let (duration, ticks) = collectible_attributes(registry, &stack)
        .map(|attrs| {
            (
                attrs
                    .get("eatHealthEffectDurationSec")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0) as f32,
                attrs
                    .get("eatHealthEffectTicks")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(1) as i32,
            )
        })
        .unwrap_or((0.0, 1));
    apply_food_health_effect(state, player, effect.health, duration, ticks);

    let returned = effect.eaten_stack.clone();
    let mut extra = None;
    player.with_inventory(|inventory| {
        let slot = inventory.hotbar.get_mut(record.slot as usize);
        let Some(slot) = slot else {
            return;
        };
        let Some(current) = slot.as_mut() else {
            return;
        };
        let size = current.stack_size.unwrap_or(0);
        if size <= 1 {
            *slot = returned.clone();
        } else {
            current.stack_size = Some(size - 1);
            extra = returned.clone();
        }
    });
    if let Some(stack) = extra {
        session::give_station_stack(state, player, stack);
    }
    true
}

fn drink(
    state: &ServerState,
    player: &PlayerHandle,
    slot: i32,
    mut container: proto::ItemStack,
    registry: &AssetRegistry,
) -> bool {
    let Some(content) = liquid_content(&container) else {
        return false;
    };
    let Some((items_per_litre, _)) = content_liquid_props(registry, &content) else {
        return false;
    };
    let Some((mut props, portion, _)) = drinkable_nutrition(state, &container) else {
        return false;
    };
    let available = content.stack_size.unwrap_or(0);
    let requested = ((portion * items_per_litre).ceil() as i32).max(1);
    let drank = requested.min(available);
    if drank <= 0 {
        return false;
    }
    let litres = drank as f32 / items_per_litre;
    props.scale(litres);
    apply_nutrition_props(state, player, &props, 1.0, 10.0);
    apply_food_health_effect(state, player, props.health, 0.0, 1);
    let left = available - drank;
    set_liquid_content(
        &mut container,
        (left > 0).then(|| {
            let mut content = content;
            content.stack_size = Some(left);
            content
        }),
    );
    player.with_inventory(|inventory| {
        if let Some(target) = inventory.hotbar.get_mut(slot as usize) {
            *target = Some(container.clone());
        }
    });
    true
}

fn eat_meal(
    state: &ServerState,
    player: &PlayerHandle,
    slot: i32,
    mut meal: proto::ItemStack,
) -> bool {
    let contents = meal_contents(&meal);
    if contents.is_empty() {
        return false;
    }
    let props = meal_nutrition(state, &meal);
    if props.is_empty() {
        return false;
    }
    let mut meal_sat = 0.0;
    for prop in &props {
        meal_sat += prop.satiety;
    }
    let satiable =
        player.with_survival(|survival| (survival.max_saturation - survival.saturation).max(0.0));
    let servings_left = meal_servings(&meal);
    let servings_needed = (satiable / meal_sat.max(1.0)).clamp(0.0, 1.0);
    let servings_to_eat = servings_left.min(servings_needed);
    let total_hours = state.world.total_seconds() as f64 / 3600.0;
    let meal_temp = crate::heating::stack_temperature(&meal, total_hours);
    let mut total_health = 0.0f32;
    let mut total_intox = 0.0f32;
    let mut total_psyche = 0.0f32;
    player.with_survival(|survival| {
        for prop in &props {
            let sat = servings_to_eat * prop.satiety;
            let loss_delay = (servings_to_eat * 3.0).min(1.3) * 10.0 + sat / 70.0 * 60.0;
            survival.apply_nutrition(prop.category, sat, loss_delay);
            total_health += servings_to_eat * prop.health;
            total_intox += servings_to_eat * prop.intoxication;
            total_psyche += servings_to_eat * prop.psychedelic;
        }
        survival.intoxication = (survival.intoxication + total_intox).min(1.1);
        survival.psychedelic = (survival.psychedelic + total_psyche).min(2.0);
        if (meal_temp - survival.body_temp).abs() > 10.0 {
            let intensity = ((meal_temp - survival.body_temp) / 30.0).min(1.0);
            survival.body_temp += (meal_sat * servings_to_eat / 80.0 * intensity).clamp(0.0, 5.0);
        }
    });
    for prop in &props {
        if let Some(eaten) = prop.eaten_stack.as_ref() {
            session::give_station_stack(state, player, eaten.clone());
        }
    }
    if total_health > 0.0 {
        player.heal(total_health);
    } else if total_health < 0.0 {
        session::apply_environmental_damage(state, player, "food poisoning", -total_health);
    }

    let remaining = (servings_left - servings_to_eat).max(0.0);
    if remaining > 0.0 {
        set_meal_servings(&mut meal, remaining);
        player.with_inventory(|inventory| {
            if let Some(target) = inventory.hotbar.get_mut(slot as usize) {
                *target = Some(meal.clone());
            }
        });
        return true;
    }

    if let Some(code) = eaten_block_code(state, &meal) {
        if let Some(block) = state
            .assets
            .as_deref()
            .and_then(|assets| assets.block_by_code(&code))
        {
            let replacement = proto::ItemStack {
                item_class: Some(0),
                item_id: block.block_id,
                stack_size: Some(1),
                attributes: None,
            };
            player.with_inventory(|inventory| {
                if let Some(target) = inventory.hotbar.get_mut(slot as usize) {
                    *target = Some(replacement.clone());
                }
            });
            return true;
        }
    }
    player.with_inventory(|inventory| {
        if let Some(target) = inventory.hotbar.get_mut(slot as usize) {
            *target = None;
        }
    });
    true
}
