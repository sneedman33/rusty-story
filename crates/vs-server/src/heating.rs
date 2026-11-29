//! Item temperature and smelting helpers.
//!
//! Vanilla stores temperature in the stack's `temperature` tree attribute. The
//! value cools based on in-game hours; firepits, ovens, smithing and quenching
//! all use the same attribute so a hot work item can move between stations.

use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::binary::BinaryReader;
use crate::treeattr::{self, Attr};

pub const DEFAULT_TEMPERATURE: f32 = 20.0;
const DEFAULT_COOLDOWN: f32 = 120.0;

pub fn stack_temperature(stack: &proto::ItemStack, total_hours: f64) -> f32 {
    let Some(attributes) = stack.attributes.as_deref() else {
        return DEFAULT_TEMPERATURE;
    };
    let Ok((tree, _)) = treeattr::decode(attributes) else {
        return DEFAULT_TEMPERATURE;
    };
    let Some((_, Attr::Tree(temperature))) = tree.iter().find(|(key, _)| key == "temperature")
    else {
        return DEFAULT_TEMPERATURE;
    };
    let mut value =
        treeattr::get_float_path(temperature, "temperature").unwrap_or(DEFAULT_TEMPERATURE);
    let last_update = treeattr::get_float_path(temperature, "temperatureLastUpdate")
        .map(f64::from)
        .or_else(|| {
            temperature
                .iter()
                .find_map(|(key, value)| match (key.as_str(), value) {
                    ("temperatureLastUpdate", Attr::Double(value)) => Some(*value),
                    _ => None,
                })
        })
        .unwrap_or(total_hours);
    let hours = (total_hours - last_update).max(0.0) as f32;
    if hours > 0.0 && value > 0.0 {
        let cooldown = treeattr::get_float_path(temperature, "cooldownSpeed")
            .unwrap_or(DEFAULT_COOLDOWN)
            * (1.0f32).max(value / 200.0);
        value = (value - hours * cooldown).max(0.0);
    }
    value
}

pub fn set_stack_temperature(
    stack: &mut proto::ItemStack,
    temperature: f32,
    total_hours: f64,
    delay_cooldown: bool,
) {
    set_stack_temperature_with_cooldown(
        stack,
        temperature,
        total_hours,
        delay_cooldown,
        DEFAULT_COOLDOWN,
    );
}

/// Vanilla `CollectibleObject.SetTemperature` plus the `cooldownSpeed` that
/// molds write (`300f` for freshly poured metal).
pub fn set_stack_temperature_with_cooldown(
    stack: &mut proto::ItemStack,
    temperature: f32,
    total_hours: f64,
    delay_cooldown: bool,
    cooldown_speed: f32,
) {
    let mut tree = stack
        .attributes
        .as_deref()
        .and_then(|attributes| treeattr::decode(attributes).ok())
        .map(|(tree, _)| tree)
        .unwrap_or_default();
    let update = total_hours + if delay_cooldown { 0.5 } else { 0.0 };
    let entry = vec![
        ("temperature".to_string(), Attr::Float(temperature.max(0.0))),
        ("temperatureLastUpdate".to_string(), Attr::Double(update)),
        ("cooldownSpeed".to_string(), Attr::Float(cooldown_speed)),
    ];
    if let Some((_, value)) = tree.iter_mut().find(|(key, _)| key == "temperature") {
        *value = Attr::Tree(entry);
    } else {
        tree.push(("temperature".to_string(), Attr::Tree(entry)));
    }
    stack.attributes = Some(treeattr::encode(&tree));
}

pub fn combustible<'a>(
    assets: &'a AssetRegistry,
    stack: &proto::ItemStack,
) -> Option<&'a proto::CombustibleProperties> {
    let id = stack.item_id.unwrap_or(0);
    if id <= 0 {
        return None;
    }
    match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(id)
            .and_then(|block| block.combustible_props.as_ref()),
        _ => assets
            .item(id)
            .and_then(|item| item.combustible_props.as_ref()),
    }
}

pub fn melting_point(assets: &AssetRegistry, stack: &proto::ItemStack) -> f32 {
    combustible(assets, stack)
        .and_then(|props| props.melting_point)
        .unwrap_or(0)
        .max(0) as f32
}

/// The game serializes combustible float properties as fixed-point int32
/// values scaled by 64 (`meltingDuration: 30` arrives as 1920). Convert back
/// to seconds here so every simulation uses the JSON/gameplay value.
const COMBUSTIBLE_FIXED_POINT: f32 = 64.0;

pub fn melting_duration(assets: &AssetRegistry, stack: &proto::ItemStack) -> f32 {
    combustible(assets, stack)
        .and_then(|props| props.melting_duration)
        .map(|value| value as f32 / COMBUSTIBLE_FIXED_POINT)
        .unwrap_or(0.0)
        .max(1.0)
}

pub fn burn_duration(assets: &AssetRegistry, stack: &proto::ItemStack) -> f32 {
    combustible(assets, stack)
        .and_then(|props| props.burn_duration)
        .map(|value| value as f32 / COMBUSTIBLE_FIXED_POINT)
        .unwrap_or(0.0)
        .max(1.0)
}

pub fn smelted_stack(
    registry: &AssetRegistry,
    stack: &proto::ItemStack,
) -> Option<proto::ItemStack> {
    let props = combustible(registry, stack)?;
    let data = props.smelted_stack.as_deref()?;
    let mut reader = BinaryReader::new(data);
    crate::crafting::parse_json_item_stack_public(&mut reader, registry).ok()?
}

pub fn can_smelt_in_open_fire(registry: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    let props = match combustible(registry, stack) {
        Some(props) => props,
        None => return false,
    };
    props.melting_point.unwrap_or(0) > 0
        && props.requires_container.unwrap_or(0) == 0
        && props.smelted_stack.is_some()
}

pub fn smelt_ratio(registry: &AssetRegistry, stack: &proto::ItemStack) -> i32 {
    combustible(registry, stack)
        .and_then(|props| props.smelted_ratio)
        .unwrap_or(1)
        .max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vs_assets::AssetRegistry;

    fn registry() -> AssetRegistry {
        AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
            .or_else(|_| AssetRegistry::load(std::path::Path::new("data/serverassets.frame")))
            .expect("asset registry")
    }

    fn stack(registry: &AssetRegistry, code: &str) -> proto::ItemStack {
        let item = registry.item_by_code(code).expect("item");
        proto::ItemStack {
            item_class: Some(1),
            item_id: item.item_id,
            stack_size: Some(1),
            attributes: None,
        }
    }

    #[test]
    fn temperature_is_stored_and_cools_over_game_hours() {
        let mut stack = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(1),
            stack_size: Some(1),
            attributes: None,
        };
        set_stack_temperature(&mut stack, 900.0, 10.0, false);
        assert!((stack_temperature(&stack, 10.0) - 900.0).abs() < 0.1);
        assert!(stack_temperature(&stack, 11.0) < 900.0);
    }

    #[test]
    fn ingots_resolve_to_their_smelted_stack() {
        let registry = registry();
        let ingot = stack(&registry, "ingot-copper");
        assert!(can_smelt_in_open_fire(&registry, &ingot) == false);
        let smelted = smelted_stack(&registry, &ingot).expect("copper smelted stack");
        assert_eq!(smelted.item_id, ingot.item_id);
        assert_eq!(melting_duration(&registry, &ingot) > 0.0, true);
        assert_eq!(melting_point(&registry, &ingot) > 0.0, true);
    }
}
