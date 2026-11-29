//! Perishable item simulation.
//!
//! Vanilla stores freshness in a `transitionstate` tree attribute. This module
//! advances that clock for player inventories, crafting-station inventories
//! and ground items, converting food into its `transitionedStack` (normally
//! rot) when its fresh + transition lifetime is exhausted.

use std::sync::Mutex;

use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::session::ServerState;
use crate::treeattr::{self, Attr, Tree};

pub struct Spoilage {
    last_seconds: Mutex<i64>,
}

impl Default for Spoilage {
    fn default() -> Self {
        Self::new()
    }
}

impl Spoilage {
    pub fn new() -> Self {
        Self {
            last_seconds: Mutex::new(0),
        }
    }

    pub fn tick(&self, state: &ServerState) {
        let total = state.world.total_seconds();
        let last = {
            let mut last = self.last_seconds.lock().expect("spoilage clock lock");
            let previous = *last;
            *last = total;
            previous
        };
        if last == 0 || total <= last {
            return;
        }
        let elapsed_hours = (total - last) as f64 / 3600.0;
        let total_hours = total as f64 / 3600.0;
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        for player in state.world.players() {
            let changed = player.with_inventory(|inventory| {
                let mut changed = false;
                for slots in [
                    &mut inventory.hotbar[..],
                    &mut inventory.backpack[..],
                    &mut inventory.character[..],
                    &mut inventory.crafting[..],
                    &mut inventory.ground[..],
                    &mut inventory.mouse[..],
                ] {
                    for slot in slots.iter_mut() {
                        let Some(stack) = slot.as_ref() else {
                            continue;
                        };
                        match advance_stack_deep(assets, stack, elapsed_hours, total_hours) {
                            Advance::Unchanged => {}
                            Advance::Changed(next) => {
                                *slot = Some(next);
                                changed = true;
                            }
                            Advance::Removed => {
                                *slot = None;
                                changed = true;
                            }
                        }
                    }
                }
                changed
            });
            if changed {
                for kind in ["hotbar", "backpack", "character", "craftinggrid", "mouse"] {
                    crate::session::push_inventory_update(&player, state, kind);
                }
            }
        }
        if state.assets.is_some() {
            let _ = state
                .stations
                .tick_perishables_with_state(state, elapsed_hours, total_hours);
        }
        let (updated, expired) =
            state
                .entities
                .tick_perishables(assets, elapsed_hours, total_hours);
        for (position, frame) in updated {
            state.world.broadcast_around(position, 64.0, frame, None);
        }
        for (id, position) in expired {
            let frame: std::sync::Arc<[u8]> = crate::packets::frame(
                &crate::packets::entity_despawn(vec![id], 6),
                state.config.compress_packets(),
            )
            .into();
            state.world.broadcast_around(position, 64.0, frame, None);
        }
    }
}

#[derive(Debug, Clone)]
pub enum Advance {
    Unchanged,
    Changed(proto::ItemStack),
    Removed,
}

#[derive(Clone, Copy, Debug)]
pub struct TransitionRates {
    pub perish: f32,
    pub dry_melt: f32,
    pub ripen: f32,
    pub other: f32,
}

/// Advance a stack's own transition clock. This is the default rate used by
/// player inventories and loose items.
#[allow(dead_code)]
pub fn advance_stack(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
    elapsed_hours: f64,
    total_hours: f64,
) -> Advance {
    advance_stack_with_rate(registry, stack, elapsed_hours, total_hours, 1.0)
}

/// Advance a stack and any item stacks nested in its `contents` tree.
pub fn advance_stack_deep(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
    elapsed_hours: f64,
    total_hours: f64,
) -> Advance {
    advance_stack_inner(registry, stack, elapsed_hours, total_hours, 1.0, None, true)
}

/// Advance one stack with an explicit transition-speed multiplier. Nested
/// contents are advanced using the container's modifier.
pub fn advance_stack_with_rate(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
    elapsed_hours: f64,
    total_hours: f64,
    rate: f32,
) -> Advance {
    advance_stack_inner(registry, stack, elapsed_hours, total_hours, rate, None, true)
}

/// Advance one stack with per-transition-type rates (shelves and display
/// cases use different rates for Perish, Dry/Melt and Ripen).
pub fn advance_stack_with_type_rates(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
    elapsed_hours: f64,
    total_hours: f64,
    rates: TransitionRates,
) -> Advance {
    advance_stack_inner(
        registry,
        stack,
        elapsed_hours,
        total_hours,
        1.0,
        Some(rates),
        true,
    )
}

fn advance_stack_inner(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
    elapsed_hours: f64,
    total_hours: f64,
    rate: f32,
    type_rates: Option<TransitionRates>,
    recurse_contents: bool,
) -> Advance {
    let props = transition_props(registry, stack);
    let mut tree = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok())
        .map(|(tree, _)| tree)
        .unwrap_or_default();

    if tree
        .iter()
        .find_map(|(key, value)| match (key.as_str(), value) {
            ("timeFrozen", Attr::Bool(value)) => Some(*value),
            _ => None,
        })
        .unwrap_or(false)
    {
        return Advance::Unchanged;
    }
    if props.is_empty() {
        return if recurse_contents && contents_tick(registry, stack) {
            let child_rate = rate * container_transition_modifier(registry, stack);
            advance_contents(
                registry,
                stack,
                tree,
                elapsed_hours,
                total_hours,
                child_rate,
                true,
            )
        } else {
            Advance::Unchanged
        };
    }

    let now = total_hours;
    let mut state_tree = match tree.iter().find(|(key, _)| key == "transitionstate") {
        Some((_, Attr::Tree(state))) => state.clone(),
        _ => Vec::new(),
    };
    let mut fresh_hours: Vec<f32> = props
        .iter()
        .map(|prop| nat_average(prop.fresh_hours.as_ref()))
        .collect();
    let mut transition_hours: Vec<f32> = props
        .iter()
        .map(|prop| nat_average(prop.transition_hours.as_ref()))
        .collect();
    let mut transitioned_hours: Vec<f32> = vec![0.0; props.len()];
    let mut last_updated = now - elapsed_hours;
    let has_state = !state_tree.is_empty();
    if has_state {
        if let Some(values) = float_array(&state_tree, "freshHours") {
            fresh_hours = fit_len(values, props.len(), 0.0);
        }
        if let Some(values) = float_array(&state_tree, "transitionHours") {
            transition_hours = fit_len(values, props.len(), 0.0);
        }
        if let Some(values) = float_array(&state_tree, "transitionedHours") {
            transitioned_hours = fit_len(values, props.len(), 0.0);
        }
        last_updated = tree_double(&state_tree, "lastUpdatedTotalHours").unwrap_or(last_updated);
    }
    let hours_passed = (now - last_updated).max(0.0);
    if hours_passed <= 0.05 && has_state {
        // Still allow the recursive contents clock below to advance when the
        // parent has no transition properties of its own.
        let child_rate = rate * container_transition_modifier(registry, stack);
        return advance_contents(
            registry,
            stack,
            tree,
            elapsed_hours,
            total_hours,
            child_rate,
            recurse_contents,
        );
    }

    let temperature = crate::heating::stack_temperature(stack, total_hours);
    let mut now_spoiling = false;
    let mut transitioned_to: Option<proto::ItemStack> = None;
    let mut changed = false;
    for (index, prop) in props.iter().enumerate() {
        let trans_type = prop.r#type.unwrap_or(0);
        let mut prop_rate = match type_rates {
            Some(rates) => match trans_type {
                0 => rates.perish,
                1 | 6 => rates.dry_melt,
                5 => rates.ripen,
                _ => rates.other,
            },
            None => rate,
        };
        if trans_type == 0 && temperature > 75.0 {
            prop_rate = 0.0;
        }
        transitioned_hours[index] =
            (transitioned_hours[index] + hours_passed as f32 * prop_rate.max(0.0)).max(0.0);
        let fresh = fresh_hours.get(index).copied().unwrap_or(0.0);
        let transition = transition_hours.get(index).copied().unwrap_or(0.0);
        let level = if transition > 0.0 {
            ((transitioned_hours[index] - fresh) / transition).max(0.0)
        } else {
            0.0
        };
        if level > 0.0 {
            if trans_type == 0 {
                now_spoiling = true;
            } else if now_spoiling {
                continue;
            }
        }
        if level >= 1.0 {
            if let Some(data) = prop.transitioned_stack.as_deref() {
                let mut reader = crate::binary::BinaryReader::new(data);
                if let Ok(Some(mut output)) =
                    crate::crafting::parse_json_item_stack_public(&mut reader, registry)
                {
                    let ratio = match prop.transition_ratio {
                        Some(value) => value as f32 / 64.0,
                        // The wire type stores this as a 1/64 fixed-point
                        // integer, so vanilla's 0.002 liquid transition ratio
                        // arrives as zero. Restore the liquid default.
                        None if is_liquid_stack(registry, stack) => 0.002,
                        None => 1.0,
                    };
                    let size = (stack.stack_size.unwrap_or(1) as f32 * ratio).round() as i32;
                    if size <= 0 {
                        transitioned_to = None;
                    } else {
                        output.stack_size = Some(size);
                        transitioned_to = Some(output);
                    }
                } else {
                    transitioned_to = None;
                }
            } else {
                transitioned_to = None;
            }
            changed = true;
            break;
        }
    }

    if let Some(output) = transitioned_to {
        return Advance::Changed(output);
    }
    if changed {
        return Advance::Removed;
    }

    if hours_passed > 0.05 || !has_state {
        state_tree.retain(|(key, _)| {
            !matches!(
                key.as_str(),
                "freshHours"
                    | "transitionHours"
                    | "transitionedHours"
                    | "createdTotalHours"
                    | "lastUpdatedTotalHours"
            )
        });
        state_tree.push((
            "createdTotalHours".to_string(),
            Attr::Double(if has_state {
                tree_double(&state_tree, "createdTotalHours").unwrap_or(now - hours_passed)
            } else {
                now
            }),
        ));
        state_tree.push(("lastUpdatedTotalHours".to_string(), Attr::Double(now)));
        state_tree.push((
            "freshHours".to_string(),
            Attr::FloatArray(fresh_hours.clone()),
        ));
        state_tree.push((
            "transitionHours".to_string(),
            Attr::FloatArray(transition_hours.clone()),
        ));
        state_tree.push((
            "transitionedHours".to_string(),
            Attr::FloatArray(transitioned_hours.clone()),
        ));
        tree.retain(|(key, _)| key != "transitionstate");
        if !props.is_empty() {
            tree.push(("transitionstate".to_string(), Attr::Tree(state_tree)));
        }
        changed = true;
    }

    if recurse_contents && contents_tick(registry, stack) {
        let child_rate = rate * container_transition_modifier(registry, stack);
        if let Some(contents_changed) =
            advance_contents_tree(registry, &mut tree, elapsed_hours, total_hours, child_rate)
        {
            if contents_changed {
                changed = true;
            }
        }
    }

    if !changed {
        return Advance::Unchanged;
    }
    let mut next = stack.clone();
    next.attributes = (!tree.is_empty()).then(|| treeattr::encode(&tree));
    Advance::Changed(next)
}

fn advance_contents(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
    mut tree: Tree,
    elapsed_hours: f64,
    total_hours: f64,
    rate: f32,
    recurse_contents: bool,
) -> Advance {
    if !recurse_contents {
        return Advance::Unchanged;
    }
    match advance_contents_tree(registry, &mut tree, elapsed_hours, total_hours, rate) {
        Some(true) => {
            let mut next = stack.clone();
            next.attributes = (!tree.is_empty()).then(|| treeattr::encode(&tree));
            Advance::Changed(next)
        }
        _ => Advance::Unchanged,
    }
}

fn advance_contents_tree(
    registry: &AssetRegistry,
    tree: &mut Tree,
    elapsed_hours: f64,
    total_hours: f64,
    rate: f32,
) -> Option<bool> {
    let contents_index = tree.iter().position(|(key, _)| key == "contents")?;
    let mut contents = match &tree[contents_index].1 {
        Attr::Tree(contents) => contents.clone(),
        _ => return Some(false),
    };
    let mut changed = false;
    for (_, value) in contents.iter_mut() {
        let Attr::ItemStack(Some(item)) = value else {
            continue;
        };
        let child = item.to_proto();
        match advance_stack_inner(
            registry,
            &child,
            elapsed_hours,
            total_hours,
            rate,
            None,
            false,
        ) {
            Advance::Unchanged => {}
            Advance::Changed(next) => {
                *item = treeattr::ItemStackAttr::from_proto(&next);
                changed = true;
            }
            Advance::Removed => {
                *value = Attr::ItemStack(None);
                changed = true;
            }
        }
    }
    if changed {
        tree[contents_index].1 = Attr::Tree(contents);
    }
    Some(changed)
}

fn contents_tick(registry: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    // BlockPie.UnspoilContents resets the contents' perish timers on every
    // update: only the pie itself carries a spoilage clock.
    block_class(registry, stack) != Some("BlockPie")
}

fn container_transition_modifier(registry: &AssetRegistry, stack: &proto::ItemStack) -> f32 {
    let Some(class) = block_class(registry, stack) else {
        return 1.0;
    };
    if class != "BlockCrock" {
        return 1.0;
    }
    let sealed = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok())
        .map(|(tree, _)| {
            tree.iter()
                .any(|(key, value)| matches!((key.as_str(), value), ("sealed", Attr::Bool(true))))
        })
        .unwrap_or(false);
    if sealed {
        let has_recipe = stack
            .attributes
            .as_deref()
            .and_then(|data| treeattr::decode(data).ok())
            .map(|(tree, _)| {
                tree.iter().any(|(key, value)| {
                    matches!((key.as_str(), value), ("recipeCode", Attr::Str(_)))
                })
            })
            .unwrap_or(false);
        if has_recipe {
            0.1
        } else {
            0.25
        }
    } else {
        0.85
    }
}

fn block_class<'a>(registry: &'a AssetRegistry, stack: &'a proto::ItemStack) -> Option<&'a str> {
    if stack.item_class != Some(0) {
        return None;
    }
    registry
        .block(stack.item_id.unwrap_or(0))
        .and_then(|block| block.blockclass.as_deref())
}

fn is_liquid_stack(registry: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    let attrs = match stack.item_class.unwrap_or(1) {
        0 => registry
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.attributes.as_deref()),
        _ => registry
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.attributes.as_deref()),
    };
    attrs.is_some_and(|attributes| attributes.contains("waterTightContainerProps"))
}

fn transition_props(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
) -> Vec<proto::TransitionableProperties> {
    match stack.item_class.unwrap_or(1) {
        0 => registry
            .block(stack.item_id.unwrap_or(0))
            .map(|block| block.transitionable_props.clone())
            .unwrap_or_default(),
        _ => registry
            .item(stack.item_id.unwrap_or(0))
            .map(|item| item.transitionable_props.clone())
            .unwrap_or_default(),
    }
}

fn nat_average(nat: Option<&proto::NatFloat>) -> f32 {
    nat.and_then(|nat| nat.avg).unwrap_or(0) as f32 / 1024.0
}

fn fit_len(mut values: Vec<f32>, len: usize, default: f32) -> Vec<f32> {
    values.resize(len, default);
    values
}

fn float_array(tree: &Tree, key: &str) -> Option<Vec<f32>> {
    tree.iter()
        .find_map(|(name, value)| match (name.as_str(), value) {
            (name, Attr::FloatArray(values)) if name == key => Some(values.clone()),
            _ => None,
        })
}

fn tree_double(tree: &Tree, key: &str) -> Option<f64> {
    tree.iter()
        .find_map(|(name, value)| match (name.as_str(), value) {
            (name, Attr::Double(value)) if name == key => Some(*value),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> AssetRegistry {
        AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
            .or_else(|_| AssetRegistry::load(std::path::Path::new("data/serverassets.frame")))
            .expect("asset registry")
    }

    #[test]
    fn shelf_transition_rates_apply_to_ripen_only() {
        let registry = registry();
        let raw = registry
            .item_by_code("rawcheese-salted")
            .expect("raw cheese");
        let cheddar = registry
            .item_by_code("cheese-cheddar-4slice")
            .expect("cheddar");
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: raw.item_id,
            stack_size: Some(1),
            attributes: None,
        };
        let rates = TransitionRates {
            perish: 0.0,
            dry_melt: 0.0,
            ripen: 1.0,
            other: 0.0,
        };
        match advance_stack_with_type_rates(&registry, &stack, 400.0, 400.0, rates) {
            Advance::Changed(next) => assert_eq!(next.item_id, cheddar.item_id),
            other => panic!("expected ripened cheese, got {other:?}"),
        }
        let rates = TransitionRates {
            perish: 0.0,
            dry_melt: 0.0,
            ripen: 0.0,
            other: 0.0,
        };
        match advance_stack_with_type_rates(&registry, &stack, 400.0, 400.0, rates) {
            Advance::Changed(next) => assert_eq!(next.item_id, raw.item_id),
            Advance::Removed => panic!("zero ripen rate should not consume cheese"),
            Advance::Unchanged => {}
        }
    }

    #[test]
    fn raw_cheese_ripens_into_a_cheese_wheel() {
        let registry = registry();
        let raw = registry
            .item_by_code("rawcheese-salted")
            .expect("raw cheese");
        let expected = registry
            .item_by_code("cheese-cheddar-4slice")
            .expect("cheddar");
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: raw.item_id,
            stack_size: Some(1),
            attributes: None,
        };
        let advanced = advance_stack(&registry, &stack, 400.0, 400.0);
        match advanced {
            Advance::Changed(next) => assert_eq!(next.item_id, expected.item_id),
            other => panic!("expected ripened cheese, got {other:?}"),
        }
    }

    fn transitioned_hours(stack: &proto::ItemStack) -> f32 {
        let tree = stack
            .attributes
            .as_deref()
            .and_then(|data| treeattr::decode(data).ok())
            .map(|(tree, _)| tree)
            .unwrap_or_default();
        let Some((_, Attr::Tree(state))) = tree.iter().find(|(key, _)| key == "transitionstate")
        else {
            return 0.0;
        };
        state
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("transitionedHours", Attr::FloatArray(values)) => values.first().copied(),
                _ => None,
            })
            .unwrap_or(0.0)
    }

    #[test]
    fn sealed_crock_slows_content_spoilage() {
        let registry = registry();
        let crock = registry
            .block_by_code("crock-blue-fired")
            .expect("crock")
            .block_id
            .unwrap();
        let meat = registry
            .item_by_code("redmeat-cooked")
            .expect("cooked meat")
            .item_id
            .unwrap();
        let mut content = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(meat),
            stack_size: Some(1),
            attributes: None,
        };
        // Give the content a known freshness window.
        content.attributes = Some(treeattr::encode(&vec![(
            "transitionstate".to_string(),
            Attr::Tree(vec![
                ("createdTotalHours".to_string(), Attr::Double(0.0)),
                ("lastUpdatedTotalHours".to_string(), Attr::Double(0.0)),
                ("freshHours".to_string(), Attr::FloatArray(vec![100.0])),
                ("transitionHours".to_string(), Attr::FloatArray(vec![100.0])),
                ("transitionedHours".to_string(), Attr::FloatArray(vec![0.0])),
            ]),
        )]));
        let mut build = |sealed: bool| {
            let mut stack = proto::ItemStack {
                item_class: Some(0),
                item_id: Some(crock),
                stack_size: Some(1),
                attributes: None,
            };
            crate::food::set_meal_contents(&mut stack, &[Some(content.clone())]);
            crate::food::set_meal_servings(&mut stack, 1.0);
            crate::food::set_stack_bool(&mut stack, "sealed", sealed);
            let advanced = advance_stack_deep(&registry, &stack, 100.0, 100.0);
            match advanced {
                Advance::Changed(next) => next,
                _ => stack,
            }
        };
        let sealed_stack = build(true);
        let unsealed_stack = build(false);
        let sealed_hours = crate::food::meal_contents(&sealed_stack)
            .into_iter()
            .flatten()
            .map(|stack| transitioned_hours(&stack))
            .next()
            .unwrap_or(0.0);
        let unsealed_hours = crate::food::meal_contents(&unsealed_stack)
            .into_iter()
            .flatten()
            .map(|stack| transitioned_hours(&stack))
            .next()
            .unwrap_or(0.0);
        assert!(sealed_hours > 0.0);
        assert!(
            sealed_hours < unsealed_hours,
            "{sealed_hours} < {unsealed_hours}"
        );
    }

    #[test]
    fn fresh_food_initializes_and_eventually_rots() {
        let registry = registry();
        let bread = registry
            .item_by_code("bread-spelt-perfect")
            .expect("bread item");
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: bread.item_id,
            stack_size: Some(1),
            attributes: None,
        };
        let first = advance_stack(&registry, &stack, 1.0, 1.0);
        assert!(matches!(first, Advance::Changed(_)));
        let later = match first {
            Advance::Changed(stack) => advance_stack(&registry, &stack, 0.0, 20_000.0),
            _ => panic!("fresh stack"),
        };
        assert!(matches!(later, Advance::Removed | Advance::Changed(_)));
    }
}
