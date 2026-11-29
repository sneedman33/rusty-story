//! Vanilla `CollectibleBehaviorQuenchable` metalworking state.
//!
//! Tool heads keep `metalworkingstate`, `quenchIteration`, `temperIteration`,
//! `powervalue`, `durationbonus`, `shatterchance` and the last in-range
//! timestamps. Heating to 815-1050 C marks an item as quenchable; cooling it
//! quickly in a liquid applies a quench bonus (power or, with clay cover,
//! durability) and adds 5% shatter chance. Tempering at 550-700 C after a
//! quench lowers shatter chance and power. Items that remain in the quench
//! range too long before settling shatter.

use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::crafting;
use crate::heating;
use crate::session::ServerState;
use crate::treeattr::{self, Attr, Tree};

const QUENCH_MIN_TEMP: f32 = 815.0;
const QUENCH_MAX_TEMP: f32 = 1050.0;
const TEMPER_MIN_TEMP: f32 = 550.0;
const TEMPER_MAX_TEMP: f32 = 700.0;
const SETTLED_TEMPERATURE: f32 = 200.0;
const BREAK_CHANCE_PER_QUENCH: f32 = 0.05;
const TEMPER_SHATTER_MULTIPLIER: f32 = 0.8;
const TEMPER_POWER_MULTIPLIER: f32 = 0.92;
const QUENCH_SETTLE_HOURS: f64 = 0.25;
const TEMPER_SETTLE_HOURS: f64 = 1.0;

fn tree(stack: &proto::ItemStack) -> Tree {
    stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok())
        .map(|(tree, _)| tree)
        .unwrap_or_default()
}

fn write_tree(stack: &mut proto::ItemStack, tree: &Tree) {
    stack.attributes = Some(treeattr::encode(tree));
}

fn get_float(tree: &Tree, key: &str) -> Option<f32> {
    for (name, value) in tree {
        if name != key {
            continue;
        }
        return match value {
            Attr::Float(value) => Some(*value),
            Attr::Double(value) => Some(*value as f32),
            Attr::Int(value) => Some(*value as f32),
            _ => None,
        };
    }
    None
}

fn set_float(tree: &mut Tree, key: &str, value: f32) {
    if let Some((_, current)) = tree.iter_mut().find(|(name, _)| name == key) {
        *current = Attr::Float(value);
    } else {
        tree.push((key.to_string(), Attr::Float(value)));
    }
}

fn get_int(tree: &Tree, key: &str) -> i32 {
    for (name, value) in tree {
        if name == key {
            if let Attr::Int(value) = value {
                return *value;
            }
        }
    }
    0
}

fn set_int(tree: &mut Tree, key: &str, value: i32) {
    if let Some((_, current)) = tree.iter_mut().find(|(name, _)| name == key) {
        *current = Attr::Int(value);
    } else {
        tree.push((key.to_string(), Attr::Int(value)));
    }
}

fn get_bool(tree: &Tree, key: &str) -> bool {
    for (name, value) in tree {
        if name == key {
            return matches!(value, Attr::Bool(true) | Attr::Int(1));
        }
    }
    false
}

fn set_bool(tree: &mut Tree, key: &str, value: bool) {
    if let Some((_, current)) = tree.iter_mut().find(|(name, _)| name == key) {
        *current = Attr::Bool(value);
    } else {
        tree.push((key.to_string(), Attr::Bool(value)));
    }
}

fn remove_key(tree: &mut Tree, key: &str) {
    tree.retain(|(name, _)| name != key);
}

fn get_double(tree: &Tree, key: &str, default: f64) -> f64 {
    for (name, value) in tree {
        if name != key {
            continue;
        }
        return match value {
            Attr::Double(value) => *value,
            Attr::Float(value) => f64::from(*value),
            Attr::Long(value) => *value as f64,
            _ => default,
        };
    }
    default
}

fn set_double(tree: &mut Tree, key: &str, value: f64) {
    if let Some((_, current)) = tree.iter_mut().find(|(name, _)| name == key) {
        *current = Attr::Double(value);
    } else {
        tree.push((key.to_string(), Attr::Double(value)));
    }
}

fn get_string(tree: &Tree, key: &str, default: &str) -> String {
    for (name, value) in tree {
        if name == key {
            if let Attr::Str(value) = value {
                return value.clone();
            }
        }
    }
    default.to_string()
}

fn set_string(tree: &mut Tree, key: &str, value: &str) {
    if let Some((_, current)) = tree.iter_mut().find(|(name, _)| name == key) {
        *current = Attr::Str(value.to_string());
    } else {
        tree.push((key.to_string(), Attr::Str(value.to_string())));
    }
}

/// Vanilla reads `worldproperties/block/metal.json`; only iron, meteoric iron,
/// stainless steel and steel define quench/temper ranges. Quenchable items of
/// other metals keep the behavior inert.
fn quenchable_metal(assets: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    if stack.item_class != Some(1) {
        return false;
    }
    let Some(item) = assets.item(stack.item_id.unwrap_or(0)) else {
        return false;
    };
    if !item
        .behaviors
        .iter()
        .any(|behavior| behavior.code.as_deref() == Some("Quenchable"))
    {
        return false;
    }
    let Some(code) = item.code.as_deref() else {
        return false;
    };
    let lower = code.to_ascii_lowercase();
    lower.contains("-stainlesssteel")
        || lower.contains("-meteoriciron")
        || lower.contains("-iron")
        || lower.ends_with("-steel")
        || lower.contains("-steel-")
}

fn set_state(tree: &mut Tree, state: &str, hours: f64) {
    if get_string(tree, "metalworkingstate", "settled") != state {
        set_string(tree, "metalworkingstate", state);
        set_double(tree, "statechangetotalhours", hours);
    }
}

fn get_state(tree: &Tree) -> String {
    get_string(tree, "metalworkingstate", "settled")
}

fn in_quench_range(temperature: f32) -> bool {
    temperature > QUENCH_MIN_TEMP && temperature < QUENCH_MAX_TEMP
}

fn in_temper_range(temperature: f32) -> bool {
    temperature > TEMPER_MIN_TEMP && temperature < TEMPER_MAX_TEMP
}

/// Update the vanilla quenchable state after a temperature change.
///
/// `refresh_timestamps` mirrors vanilla `SetTemperature` being called on every
/// tick of the active liquid quench. The inventory sweep passes false so it
/// only reacts to state transitions and settlement.
pub fn on_temperature_set(
    assets: &AssetRegistry,
    stack: &mut proto::ItemStack,
    temperature: f32,
    hours: f64,
    refresh_timestamps: bool,
) -> bool {
    if !quenchable_metal(assets, stack) {
        return false;
    }
    let mut tree = tree(stack);
    let before = tree.clone();
    if in_quench_range(temperature) && refresh_timestamps {
        set_double(&mut tree, "lastinquenchrangetotalhours", hours);
    }
    if in_temper_range(temperature) && refresh_timestamps {
        set_double(&mut tree, "lastintemperrangetotalhours", hours);
    }
    let current = get_state(&tree);
    if current == "overheat" {
        if temperature < SETTLED_TEMPERATURE {
            set_state(&mut tree, "settled", hours);
        }
        write_tree(stack, &tree);
        return tree != before;
    }
    if temperature > QUENCH_MAX_TEMP {
        set_state(&mut tree, "overheat", hours);
    } else if temperature > QUENCH_MIN_TEMP {
        if current != "quench" && current != "overheat" {
            set_double(&mut tree, "lastinquenchrangetotalhours", hours);
        }
        set_state(&mut tree, "quench", hours);
    } else if temperature > TEMPER_MIN_TEMP {
        if temperature > TEMPER_MAX_TEMP && current == "temper" {
            set_state(&mut tree, "settled", hours);
        }
        if current == "settled" {
            set_double(&mut tree, "lastintemperrangetotalhours", hours);
            set_state(&mut tree, "temper", hours);
        }
    }
    if current != "settled" && temperature <= SETTLED_TEMPERATURE {
        if current == "quench" {
            let last = get_double(&tree, "lastinquenchrangetotalhours", -999.0);
            if hours - last < QUENCH_SETTLE_HOURS {
                apply_quenched(assets, stack, &mut tree);
            }
        }
        if current == "temper" {
            let last = get_double(&tree, "lastintemperrangetotalhours", -999.0);
            if hours - last > TEMPER_SETTLE_HOURS {
                apply_tempered(stack, &mut tree);
            }
        }
        set_state(&mut tree, "settled", hours);
        remove_key(&mut tree, "willbreak");
    }
    write_tree(stack, &tree);
    tree != before
}

fn apply_quenched(assets: &AssetRegistry, stack: &mut proto::ItemStack, tree: &mut Tree) {
    let clay_covered = get_bool(tree, "clayCovered");
    let quench_iteration = get_int(tree, "quenchIteration");
    let shatter = get_float(tree, "shatterchance").unwrap_or(BREAK_CHANCE_PER_QUENCH);
    set_float(tree, "shatterchance", shatter + BREAK_CHANCE_PER_QUENCH);
    let iteration_scale = 1.0 + quench_iteration as f32 * 0.2;
    let durability_ratio = if clay_covered {
        let max = crafting::max_durability_for_stack(Some(assets), stack);
        (max > 0).then(|| {
            crafting::remaining_durability(stack, max) as f32 / max as f32
        })
    } else {
        None
    };
    let mut update_durability = false;
    if clay_covered {
        let duration = get_float(tree, "durationbonus").unwrap_or(0.0) + 0.2 / iteration_scale;
        set_float(tree, "durationbonus", duration);
        write_tree(stack, tree);
        crafting::add_buff(stack, "hardened", "maxdurability", 1.0 + duration);
        update_durability = true;
    } else {
        let power = get_float(tree, "powervalue").unwrap_or(0.0) + 0.1 / iteration_scale;
        set_float(tree, "powervalue", power);
        write_tree(stack, tree);
        crafting::add_buff(stack, "hardened", "attackpower", 1.0 + power);
        crafting::add_buff(stack, "hardened", "miningspeed", 1.0 + power);
    }
    // `add_buff` refreshed the stack attributes; continue on that tree so the
    // buff list is not overwritten by the stale copy.
    *tree = self::tree(stack);
    set_int(tree, "quenchIteration", quench_iteration + 1);
    set_bool(tree, "clayCovered", false);
    write_tree(stack, tree);
    if update_durability {
        let new_max = crafting::max_durability_for_stack(Some(assets), stack);
        if let Some(ratio) = durability_ratio {
            set_int(tree, "durability", (ratio * new_max as f32).round() as i32);
            write_tree(stack, tree);
        }
    }
}

fn apply_tempered(stack: &mut proto::ItemStack, tree: &mut Tree) {
    let temper_iteration = get_int(tree, "temperIteration");
    let quench_iteration = get_int(tree, "quenchIteration");
    if temper_iteration >= quench_iteration {
        return;
    }
    let effectiveness = 1.0 / (1.0 + temper_iteration as f32 * 0.05);
    let shatter = get_float(tree, "shatterchance").unwrap_or(BREAK_CHANCE_PER_QUENCH);
    let shatter = shatter * (1.0 + (TEMPER_SHATTER_MULTIPLIER - 1.0) * effectiveness);
    set_float(tree, "shatterchance", shatter);
    let power = get_float(tree, "powervalue").unwrap_or(0.0);
    let power = power * (1.0 + (TEMPER_POWER_MULTIPLIER - 1.0) * effectiveness);
    set_float(tree, "powervalue", power);
    set_int(tree, "temperIteration", temper_iteration + 1);
    write_tree(stack, tree);
    if power != 0.0 {
        crafting::add_buff(stack, "hardened", "attackpower", 1.0 + power);
        crafting::add_buff(stack, "hardened", "miningspeed", 1.0 + power);
    }
}

/// `CollectibleBehaviorQuenchable.IsGettingCooled`: the first drop inside a
/// liquid rolls the shatter chance; a flagged item breaks at the settled
/// temperature or with a 5% chance per server tick.
pub fn on_cooling(
    stack: &mut proto::ItemStack,
    previous: f32,
    next: f32,
    mut random: impl FnMut() -> f64,
) -> bool {
    let mut tree = tree(stack);
    let state = get_state(&tree);
    if !matches!(state.as_str(), "quench" | "overheat") || next >= previous - 2.0 {
        return false;
    }
    if !tree.iter().any(|(name, _)| name == "willbreak") {
        let shatter = get_float(&tree, "shatterchance").unwrap_or(BREAK_CHANCE_PER_QUENCH);
        set_bool(&mut tree, "willbreak", random() < f64::from(shatter));
    }
    if get_bool(&tree, "willbreak") && (next <= SETTLED_TEMPERATURE || random() < 0.05) {
        return true;
    }
    write_tree(stack, &tree);
    false
}

/// Apply quench/temper state to a stack that is cooling in an inventory.
fn tick_stack(assets: &AssetRegistry, stack: &mut proto::ItemStack, hours: f64) -> bool {
    if !quenchable_metal(assets, stack) {
        return false;
    }
    let temperature = heating::stack_temperature(stack, hours);
    if temperature <= SETTLED_TEMPERATURE && get_state(&tree(stack)) == "settled" {
        return false;
    }
    on_temperature_set(assets, stack, temperature, hours, false)
}

/// Sweep all online player inventories once per second. Vanilla runs the
/// quenchable behavior from `AfterGetTemperature`; this covers passive cooling
/// while the item is carried.
pub fn tick(state: &ServerState) {
    let Some(assets) = state.assets.as_deref() else {
        return;
    };
    let hours = state.world.total_seconds() as f64 / 3600.0;
    for player in state.world.players() {
        let mut changed = false;
        player.with_inventory(|inventory| {
            for slots in [
                &mut inventory.hotbar[..],
                &mut inventory.backpack[..],
                &mut inventory.character[..],
            ] {
                for stack in slots.iter_mut().flatten() {
                    if tick_stack(assets, stack, hours) {
                        changed = true;
                    }
                }
            }
        });
        if changed {
            crate::session::persist_inventory(state, &player);
            for kind in ["hotbar", "backpack", "character"] {
                crate::session::queue_inventory_kind(state, &player, kind);
            }
        }
    }
}
