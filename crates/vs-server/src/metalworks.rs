//! Steelmaking and distillation block entities: beehive kiln, boiler,
//! condenser and bellows.
//!
//! The server owns item temperatures, firing progress and the liquid streams;
//! the client renders from the same vanilla block-entity tree.

use std::sync::Arc;

use vs_proto as proto;

use crate::extra;
use crate::treeattr::{Attr, Tree};
use crate::session::ServerState;
use crate::world::PlayerHandle;
use crate::stations::{StationData, StationKind};

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn tree_set(tree: &mut Tree, key: &str, value: Attr) {
    extra::tree_set(tree, key, value);
}

fn station_data(state: &ServerState, pos: (i32, i32, i32)) -> Option<Arc<crate::stations::Station>> {
    state.stations.station(pos)
}

fn persist_player(state: &ServerState, player: &PlayerHandle) {
    crate::session::persist_inventory(state, player);
    crate::session::queue_inventory_kind(state, player, "hotbar");
}

#[allow(dead_code)]
fn mark_changed(state: &ServerState, pos: (i32, i32, i32), data: &mut StationData, tree: &Tree) {
    data.extra = crate::treeattr::encode(tree);
    data.dirty = true;
    let _ = state;
    let _ = pos;
}

fn broadcast(state: &ServerState, pos: (i32, i32, i32)) {
    extra::broadcast(state, pos);
}

fn block_code(state: &ServerState, pos: (i32, i32, i32)) -> String {
    extra::block_code(state, pos)
}

fn variant_side(state: &ServerState, pos: (i32, i32, i32)) -> i32 {
    match extra::variant_state(state, pos).as_str() {
        "north" => 0,
        "east" => 1,
        "south" => 2,
        "west" => 3,
        _ => 4,
    }
}

fn facing_offset(face: i32) -> (i32, i32, i32) {
    match face {
        0 => (0, 0, -1),
        1 => (1, 0, 0),
        2 => (0, 0, 1),
        3 => (-1, 0, 0),
        4 => (0, 1, 0),
        _ => (0, -1, 0),
    }
}

fn facing_name(face: i32) -> &'static str {
    ["north", "east", "south", "west", "up", "down"][face.clamp(0, 5) as usize]
}

fn facing_from_name(name: &str) -> i32 {
    match name {
        "north" => 0,
        "east" => 1,
        "south" => 2,
        "west" => 3,
        "up" => 4,
        "down" => 5,
        _ => 0,
    }
}

fn variant_matches(pattern: &str, code: &str) -> bool {
    fn glob(pattern: &str, code: &str) -> bool {
        let mut pattern = pattern;
        let mut code = code;
        // Handle the common leading/trailing wildcard forms and a few
        // interior wildcards. Vanilla asset patterns are simple enough.
        loop {
            let Some(star) = pattern.find('*') else {
                return pattern == code;
            };
            let prefix = &pattern[..star];
            if !code.starts_with(prefix) {
                return false;
            }
            pattern = &pattern[star + 1..];
            code = &code[prefix.len()..];
            if pattern.is_empty() {
                return true;
            }
            // Find the next literal chunk after the wildcard.
            let next_star = pattern.find('*').unwrap_or(pattern.len());
            let literal = &pattern[..next_star];
            if literal.is_empty() {
                continue;
            }
            let Some(index) = code.find(literal) else {
                return false;
            };
            code = &code[index + literal.len()..];
            pattern = &pattern[next_star..];
        }
    }
    let pattern = pattern.replace(".*", "*");
    if let Some(inner) = pattern
        .strip_prefix("@(")
        .and_then(|value| value.strip_suffix(')'))
    {
        return inner.split('|').any(|alternative| glob(alternative, code));
    }
    glob(&pattern, code)
}

fn resolved_attributes(
    state: &ServerState,
    stack: &proto::ItemStack,
) -> Option<serde_json::Value> {
    let assets = state.assets.as_deref()?;
    let raw = match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.attributes.as_deref())?,
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.attributes.as_deref())?,
    };
    let mut value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let code = extra::held_item_code(state, stack)?;
    if let Some(by_type) = value
        .get("attributesByType")
        .and_then(serde_json::Value::as_object)
        .cloned()
    {
        let mut selected = None;
        for (pattern, candidate) in &by_type {
            if variant_matches(pattern, &code) {
                selected = Some(candidate.clone());
                break;
            }
        }
        if let Some(selected) = selected {
            value = selected;
        }
    }
    Some(value)
}

fn json_stack(state: &ServerState, value: &serde_json::Value) -> Option<proto::ItemStack> {
    let code = value.get("code")?.as_str()?;
    let item_class = match value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("item")
    {
        "block" => 0,
        _ => 1,
    };
    let id = extra::item_id_for_code(state, code, item_class)?;
    let size = value
        .get("stacksize")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(1)
        .max(1) as i32;
    Some(proto::ItemStack {
        item_class: Some(item_class),
        item_id: Some(id),
        stack_size: Some(size),
        attributes: None,
    })
}

fn stack_code(state: &ServerState, stack: &proto::ItemStack) -> String {
    extra::held_item_code(state, stack).unwrap_or_default()
}

fn is_firewood(state: &ServerState, stack: &proto::ItemStack) -> bool {
    stack_code(state, stack).starts_with("firewood")
}

fn is_drygrass(state: &ServerState, stack: &proto::ItemStack) -> bool {
    stack_code(state, stack).starts_with("drygrass")
}

fn is_igniter(state: &ServerState, player: &PlayerHandle) -> bool {
    player
        .inventory()
        .active_stack()
        .and_then(|stack| extra::held_item_code(state, stack))
        .is_some_and(|code| {
            code.contains("firestarter")
                || code.contains("torch")
                || code.contains("match")
                || code.contains("lighter")
        })
}

fn set_item_temperature(stack: &mut proto::ItemStack, temperature: f32, hours: f64) {
    crate::heating::set_stack_temperature(stack, temperature.max(0.0), hours, false);
}

fn item_temperature(state: &ServerState, stack: &proto::ItemStack, hours: f64) -> f32 {
    let _ = state;
    crate::heating::stack_temperature(stack, hours)
}

// ---------------------------------------------------------------------------
// Bellows
// ---------------------------------------------------------------------------

/// `BlockEntityBellows.Interact`: pump air into the forge in front.
pub fn interact_bellows(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let side = variant_side(state, pos);
    if side > 3 {
        return false;
    }
    let (dx, dy, dz) = facing_offset(side);
    let target = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
    let Some(station) = station_data(state, target) else {
        return true;
    };
    let mut data = station.data();
    if data.kind != StationKind::Forge || !data.forge_burning {
        return true;
    }
    data.forge_extra_oxygen = (data.forge_extra_oxygen + 0.2).min(0.6428572);
    data.dirty = true;
    drop(data);
    broadcast(state, target);
    true
}

// ---------------------------------------------------------------------------
// Boiler
// ---------------------------------------------------------------------------

fn boiler_init(tree: &mut Tree) {
    if extra::tree_int(tree, "firepitConstructionStage").is_none() {
        tree_set(tree, "firepitConstructionStage", Attr::Int(0));
    }
    if extra::tree_float(tree, "fuelHours").is_none() {
        tree_set(tree, "fuelHours", Attr::Float(0.0));
    }
    if extra::tree_double(tree, "lastTickTotalHours").is_none() {
        tree_set(tree, "lastTickTotalHours", Attr::Double(0.0));
    }
}

fn boiler_stage(tree: &Tree) -> i32 {
    extra::tree_int(tree, "firepitConstructionStage").unwrap_or(0)
}

fn boiler_burning(tree: &Tree) -> bool {
    boiler_stage(tree) == 6 && extra::tree_float(tree, "fuelHours").unwrap_or(0.0) > 0.0
}

fn distillation_props(
    state: &ServerState,
    stack: &proto::ItemStack,
) -> Option<(f64, proto::ItemStack)> {
    let attributes = resolved_attributes(state, stack)?;
    let by_type = attributes
        .get("distillationPropsbytype")
        .and_then(serde_json::Value::as_object)
        .cloned();
    let value = if let Some(by_type) = by_type {
        let code = stack_code(state, stack);
        by_type
            .iter()
            .find(|(pattern, _)| variant_matches(pattern, &code))
            .map(|(_, value)| value.clone())
    } else {
        attributes.get("distillationProps").cloned()
    }?;
    let ratio = value
        .get("ratio")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0);
    let distilled = json_stack(state, value.get("distilledStack")?)?;
    (ratio > 0.0).then_some((ratio, distilled))
}

fn receive_distillate(
    state: &ServerState,
    condenser_pos: (i32, i32, i32),
    source: &mut Option<proto::ItemStack>,
    distilled: &proto::ItemStack,
    ratio: f64,
) -> bool {
    let Some(station) = station_data(state, condenser_pos) else {
        return false;
    };
    let mut data = station.data();
    if data.kind != StationKind::Extra || data.entity_class != "Condenser" {
        return false;
    }
    if data.inventory.len() < 2 {
        data.inventory.resize(2, None);
    }
    let Some(bucket) = data.inventory[1].clone() else {
        return false;
    };
    let Some(bucket_code) = extra::held_item_code(state, &bucket) else {
        return false;
    };
    if !(bucket_code.contains("bucket")
        || bucket_code.contains("jug")
        || bucket_code.contains("claypot")
        || bucket_code.contains("bowl"))
    {
        return false;
    }
    let existing = crate::session::stack_liquid_content(&bucket);
    let mut content = if let Some(existing) = existing {
        if existing.item_class != distilled.item_class || existing.item_id != distilled.item_id {
            return false;
        }
        existing
    } else {
        let mut value = distilled.clone();
        value.stack_size = Some(0);
        value
    };
    let current = content.stack_size.unwrap_or(0);
    content.stack_size = Some(current + 1);
    let mut bucket = bucket;
    crate::session::set_stack_liquid_content(&mut bucket, Some(content));
    data.inventory[1] = Some(bucket);
    data.dirty = true;
    let _ = ratio;
    drop(data);
    // Vanilla consumes 1/ratio input items per distillate portion.
    if let Some(stack) = source.as_mut() {
        let take = (1.0 / ratio).ceil().max(1.0) as i32;
        let left = stack.stack_size.unwrap_or(0) - take;
        if left > 0 {
            stack.stack_size = Some(left);
        } else {
            *source = None;
        }
    }
    broadcast(state, condenser_pos);
    true
}

pub fn interact_boiler(state: &ServerState, player: &PlayerHandle, pos: (i32, i32, i32)) -> bool {
    let Some(station) = station_data(state, pos) else {
        return false;
    };
    let mut data = station.data();
    if data.kind != StationKind::Extra || data.entity_class != "Boiler" {
        return false;
    }
    let mut tree = extra::decode_tree(&data.extra);
    boiler_init(&mut tree);
    let stage = boiler_stage(&tree);
    let mut fuel = extra::tree_float(&tree, "fuelHours").unwrap_or(0.0);
    let held = player.inventory().active_stack().cloned();
    let had_held = held.is_some();
    let mut handled = false;
    if let Some(held) = held.clone() {
        if is_drygrass(state, &held) && stage == 0 {
            tree_set(&mut tree, "firepitConstructionStage", Attr::Int(1));
            let _ = extra::take_active(player, 1);
            handled = true;
        } else if is_firewood(state, &held) && (1..=4).contains(&stage) {
            tree_set(
                &mut tree,
                "firepitConstructionStage",
                Attr::Int(stage + 1),
            );
            fuel = (fuel + 2.0).max(2.0);
            tree_set(&mut tree, "fuelHours", Attr::Float(fuel));
            let _ = extra::take_active(player, 1);
            handled = true;
        } else if is_firewood(state, &held) && stage >= 5 && fuel <= 6.0 {
            tree_set(&mut tree, "firepitConstructionStage", Attr::Int(5));
            fuel = (fuel + 2.0).max(2.0);
            tree_set(&mut tree, "fuelHours", Attr::Float(fuel));
            let _ = extra::take_active(player, 1);
            handled = true;
        } else if is_igniter(state, player) && stage == 5 {
            tree_set(&mut tree, "firepitConstructionStage", Attr::Int(6));
            tree_set(
                &mut tree,
                "lastTickTotalHours",
                Attr::Double(state.world.total_seconds() as f64 / 3600.0),
            );
            handled = true;
        } else {
            // Liquid container input; the boiler holds one liquid stack.
            let content = crate::session::stack_liquid_content(&held);
            let has_content = content.is_some();
            let liquid = content.unwrap_or_else(|| held.clone());
            let liquid_code = stack_code(state, &liquid);
            let is_liquid = resolved_attributes(state, &liquid)
                .and_then(|value| value.get("waterTightContainerProps").cloned())
                .is_some()
                || liquid_code.contains("portion");
            if is_liquid && data.inventory.first().is_none_or(Option::is_none) {
                data.inventory[0] = Some(liquid);
                if has_content {
                    let _ = extra::take_active(player, 1);
                }
                handled = true;
            }
        }
    }
    if !handled && !had_held {
        if let Some(stack) = data.inventory.first_mut().and_then(Option::take) {
            extra::give_or_drop(state, player, stack, pos);
            handled = true;
        }
    }
    if handled {
        data.extra = crate::treeattr::encode(&tree);
        data.dirty = true;
    }
    drop(data);
    if handled {
        persist_player(state, player);
        broadcast(state, pos);
    }
    handled
}

pub fn step_boiler(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let Some(station) = station_data(state, pos) else {
        return false;
    };
    let mut data = station.data();
    if data.kind != StationKind::Extra || data.entity_class != "Boiler" {
        return false;
    }
    let mut tree = extra::decode_tree(&data.extra);
    boiler_init(&mut tree);
    let hours = state.world.total_seconds() as f64 / 3600.0;
    let mut stage = boiler_stage(&tree);
    let mut fuel = extra::tree_float(&tree, "fuelHours").unwrap_or(0.0);
    let mut last_tick = extra::tree_double(&tree, "lastTickTotalHours").unwrap_or(hours);
    let mut changed = false;
    let mut burning = stage == 6 && fuel > 0.0;
    if stage == 6 && !burning {
        stage = 7;
        tree_set(&mut tree, "firepitConstructionStage", Attr::Int(stage));
        changed = true;
    }
    if burning {
        let dt = (hours - last_tick).max(0.0) * 3600.0;
        let dt = dt.min(0.5) as f32;
        fuel = (fuel - dt / 3600.0).max(0.0);
        tree_set(&mut tree, "fuelHours", Attr::Float(fuel));
        if let Some(stack) = data.inventory.get_mut(0).and_then(Option::as_mut) {
            let mut temperature = item_temperature(state, stack, hours);
            if temperature < 100.0 {
                temperature = (temperature + dt * 2.0).min(100.0);
                set_item_temperature(stack, temperature, hours);
            }
        }
        changed = true;
    }
    let input = data.inventory.first().and_then(Option::clone);
    if let Some(mut input) = input {
        let temperature = item_temperature(state, &input, hours);
        if temperature >= 75.0 {
            if let Some((ratio, distilled)) = distillation_props(state, &input) {
                let mut accum = extra::tree_float(&tree, "distillationAccum").unwrap_or(0.0);
                let dt = (hours - last_tick).max(0.0) * 3600.0;
                accum += dt as f32 * ratio as f32;
                let side = variant_side(state, pos);
                while accum >= 0.2 {
                    let mut found = false;
                    for face in [0, 1, 2, 3] {
                        if face == side {
                            continue;
                        }
                        let (dx, _, dz) = facing_offset(face);
                        let target = (pos.0 + dx, pos.1, pos.2 + dz);
                        let mut source = Some(input.clone());
                        if receive_distillate(state, target, &mut source, &distilled, ratio) {
                            input = source.unwrap_or_else(|| {
                                let mut empty = input.clone();
                                empty.stack_size = Some(0);
                                empty
                            });
                            if input.stack_size.unwrap_or(0) <= 0 {
                                input.stack_size = Some(0);
                            }
                            found = true;
                            break;
                        }
                    }
                    if !found {
                        break;
                    }
                    accum -= 0.2;
                }
                tree_set(&mut tree, "distillationAccum", Attr::Float(accum));
                if input.stack_size.unwrap_or(0) <= 0 {
                    data.inventory[0] = None;
                } else {
                    data.inventory[0] = Some(input);
                }
                changed = true;
            }
        }
    }
    if changed {
        tree_set(&mut tree, "lastTickTotalHours", Attr::Double(hours));
        data.extra = crate::treeattr::encode(&tree);
        data.dirty = true;
    }
    drop(data);
    if changed {
        broadcast(state, pos);
    }
    changed
}

// ---------------------------------------------------------------------------
// Condenser
// ---------------------------------------------------------------------------

pub fn interact_condenser(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    selection_box: Option<i32>,
) -> bool {
    let Some(station) = station_data(state, pos) else {
        return false;
    };
    let mut data = station.data();
    if data.kind != StationKind::Extra || data.entity_class != "Condenser" {
        return false;
    }
    if data.inventory.len() < 2 {
        data.inventory.resize(2, None);
    }
    let section = selection_box.unwrap_or(0);
    if section >= 2 {
        return false;
    }
    let held = player.inventory().active_stack().cloned();
    let mut handled = false;
    if held.is_none() {
        if let Some(bucket) = data.inventory[1].take() {
            extra::give_or_drop(state, player, bucket, pos);
            handled = true;
        }
    } else if let Some(held) = held {
        if data.inventory[1].is_none() {
            let code = stack_code(state, &held);
            if code.contains("bucket") || code.contains("jug") || code.contains("claypot") {
                data.inventory[1] = Some(held);
                let _ = extra::take_active(player, 1);
                handled = true;
            }
        }
    }
    if handled {
        data.dirty = true;
    }
    drop(data);
    if handled {
        persist_player(state, player);
        broadcast(state, pos);
    }
    handled
}

pub fn step_condenser(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let Some(station) = station_data(state, pos) else {
        return false;
    };
    let data = station.data();
    if data.kind != StationKind::Extra || data.entity_class != "Condenser" {
        return false;
    }
    let _ = state;
    let _ = pos;
    false
}

// ---------------------------------------------------------------------------
// Beehive kiln
// ---------------------------------------------------------------------------

fn kiln_orientation(state: &ServerState, pos: (i32, i32, i32), tree: &Tree) -> i32 {
    if let Some(name) = extra::tree_string(tree, "orientation") {
        return facing_from_name(&name);
    }
    if let Some(door) = state.world.door_state(pos) {
        return match door.rot.rem_euclid(360) {
            0 => 0,
            90 => 3,
            180 => 2,
            _ => 1,
        };
    }
    // Fall back to the door's placement facing. The kiln extends away from
    // the player who placed the door.
    match extra::variant_state(state, pos).as_str() {
        "north" => 0,
        "east" => 1,
        "south" => 2,
        "west" => 3,
        _ => 0,
    }
}

fn rotate_offset(orientation: i32, x: i32, z: i32) -> (i32, i32) {
    match orientation {
        0 => (x, z),
        1 => (-z, x),
        2 => (-x, -z),
        3 => (z, -x),
        _ => (x, z),
    }
}

/// Parse the vanilla `multiblockStructure.offsets` table and pattern map
/// from the door block's attributes.
fn kiln_offsets(state: &ServerState, pos: (i32, i32, i32)) -> Vec<(i32, i32, i32, String)> {
    let attributes = extra::block_attributes(state, pos);
    let Some(structure) = attributes.get("multiblockStructure") else {
        return Vec::new();
    };
    let Some(offsets) = structure.get("offsets").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    let Some(patterns) = structure
        .get("blockNumbers")
        .and_then(serde_json::Value::as_object)
    else {
        return Vec::new();
    };
    let mut by_weight = std::collections::HashMap::new();
    for (pattern, weight) in patterns {
        by_weight
            .entry(weight.as_u64().unwrap_or(0) as usize)
            .or_insert_with(|| pattern.clone());
    }
    let mut result = Vec::new();
    for value in offsets {
        let x = value.get("x").and_then(serde_json::Value::as_i64).unwrap_or(0) as i32;
        let y = value.get("y").and_then(serde_json::Value::as_i64).unwrap_or(0) as i32;
        let z = value.get("z").and_then(serde_json::Value::as_i64).unwrap_or(0) as i32;
        let w = value.get("w").and_then(serde_json::Value::as_i64).unwrap_or(0) as usize;
        if let Some(pattern) = by_weight.get(&w) {
            result.push((x, y, z, pattern.clone()));
        }
    }
    result
}

fn kiln_door_open(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    if let Some(door) = state.world.door_state(pos) {
        return door.opened;
    }
    let code = block_code(state, pos);
    code.contains("-opened") || code.contains("opened")
}

fn kiln_structure_complete(
    state: &ServerState,
    pos: (i32, i32, i32),
    orientation: i32,
    offsets: &[(i32, i32, i32, String)],
) -> bool {
    let Some(assets) = state.assets.as_deref() else {
        return false;
    };
    for (x, y, z, pattern) in offsets {
        let (rx, rz) = rotate_offset(orientation, *x, *z);
        let target = (pos.0 + rx, pos.1 + y, pos.2 + rz);
        let id = crate::blocks::effective_block_id(state, target);
        let code = assets
            .block(id)
            .and_then(|block| block.code.as_deref())
            .unwrap_or("air");
        if !variant_matches(pattern, code) {
            return false;
        }
    }
    true
}

fn kiln_heat_sources(state: &ServerState, pos: (i32, i32, i32), orientation: i32) -> usize {
    let (dx, _, dz) = facing_offset(orientation);
    let center = (pos.0 + dx * 2, pos.1, pos.2 + dz * 2);
    let mut burning = 0;
    for x in -1..=1 {
        for z in -1..=1 {
            let (rx, rz) = rotate_offset(orientation, x, z);
            let target = (center.0 + rx, center.1 - 1, center.2 + rz);
            if let Some(station) = station_data(state, target) {
                let data = station.data();
                if matches!(data.kind, StationKind::CoalPile | StationKind::GroundStorage)
                    && data.gs_burning
                {
                    burning += 1;
                }
            }
        }
    }
    burning
}

fn kiln_update_storage(
    state: &ServerState,
    pos: (i32, i32, i32),
    orientation: i32,
    hours_received: f64,
    door_open: usize,
) -> bool {
    let (dx, _, dz) = facing_offset(orientation);
    let center = (pos.0 + dx * 2, pos.1, pos.2 + dz * 2);
    let hours = state.world.total_seconds() as f64 / 3600.0;
    let mut changed = false;
    for x in -1..=1 {
        for z in -1..=1 {
            let (rx, rz) = rotate_offset(orientation, x, z);
            for dy in 1..=3 {
                let target = (center.0 + rx, center.1 + dy, center.2 + rz);
                let Some(station) = station_data(state, target) else {
                    continue;
                };
                let mut data = station.data();
                if data.kind != StationKind::GroundStorage {
                    continue;
                }
                let mut storage_changed = false;
                let mut force_props = false;
                for slot in data.inventory.iter_mut() {
                    let Some(stack) = slot.as_mut() else {
                        continue;
                    };
                    let attrs = resolved_attributes(state, stack);
                    let has_kiln_attr = attrs
                        .as_ref()
                        .and_then(|value| value.get("beehivekiln"))
                        .is_some();
                    let smelted = crate::heating::smelted_stack(
                        state.assets.as_deref().unwrap(),
                        stack,
                    );
                    if !has_kiln_attr
                        && smelted.is_none()
                        && !crate::heating::can_smelt_in_open_fire(
                            state.assets.as_deref().unwrap(),
                            stack,
                        )
                    {
                        continue;
                    }
                    let old_temp = item_temperature(state, stack, hours);
                    let new_temp = (old_temp + hours_received as f32 * 500.0).min(1200.0);
                    if new_temp > old_temp {
                        set_item_temperature(stack, new_temp, hours);
                        storage_changed = true;
                    }
                    if new_temp < 950.0 {
                        continue;
                    }
                    let mut item_hours = crate::session::stack_float_attribute(
                        stack,
                        "hoursHeatReceived",
                    );
                    item_hours += hours_received as f32;
                    crate::session::set_stack_float_attribute(
                        stack,
                        "hoursHeatReceived",
                        item_hours,
                    );
                    storage_changed = true;
                    if item_hours < 9.0 {
                        continue;
                    }
                    let mut fired = attrs
                        .as_ref()
                        .and_then(|value| value.get("beehivekiln"))
                        .and_then(|value| value.get(door_open.to_string()))
                        .and_then(|value| json_stack(state, value));
                    if fired.is_none() {
                        fired = smelted;
                    }
                    let Some(mut fired) = fired else {
                        continue;
                    };
                    let ratio = crate::heating::smelt_ratio(
                        state.assets.as_deref().unwrap(),
                        stack,
                    )
                    .max(1);
                    let count = (stack.stack_size.unwrap_or(1) / ratio).max(1);
                    fired.stack_size = Some(count);
                    set_item_temperature(&mut fired, new_temp, hours);
                    *slot = Some(fired);
                    force_props = true;
                    storage_changed = true;
                }
                if storage_changed {
                    data.force_storage_props = force_props;
                    data.dirty = true;
                    changed = true;
                }
                drop(data);
                if storage_changed {
                    broadcast(state, target);
                }
            }
        }
    }
    changed
}

fn kiln_damage_structure(
    state: &ServerState,
    pos: (i32, i32, i32),
    orientation: i32,
    offsets: &[(i32, i32, i32, String)],
) -> bool {
    let Some(assets) = state.assets.as_deref() else {
        return false;
    };
    let hours = state.world.total_seconds() as f64;
    let mut changed = false;
    for (x, y, z, pattern) in offsets {
        let (rx, rz) = rotate_offset(orientation, *x, *z);
        let target = (pos.0 + rx, pos.1 + y, pos.2 + rz);
        let id = crate::blocks::effective_block_id(state, target);
        let Some(block) = assets.block(id) else {
            continue;
        };
        let Some(code) = block.code.as_deref() else {
            continue;
        };
        if !variant_matches(pattern, code) {
            continue;
        }
        let resistance = extra::block_attributes(state, target)
            .get("heatResistance")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(1.0) as f32;
        let hash = ((target.0 as u64).wrapping_mul(0x9e3779b97f4a7c15)
            ^ (target.1 as u64).rotate_left(21)
            ^ (target.2 as u64).rotate_left(42)
            ^ (hours as u64).rotate_left(7))
            .wrapping_mul(0x100000001b3);
        let roll = ((hash >> 11) as f64) / ((1u64 << 53) as f64) as f64;
        if roll <= f64::from(resistance) {
            continue;
        }
        let mut parts: Vec<&str> = code.split('-').collect();
        if let Some(index) = parts.iter().position(|part| *part == "good") {
            parts[index] = "damaged";
            if let Some(next) = extra::block_id_by_code(state, &parts.join("-")) {
                state.world.set_block(target, next);
                state.world.broadcast_block_edit(target, next, None);
                changed = true;
            }
        }
    }
    changed
}

pub fn interact_kiln(state: &ServerState, player: &PlayerHandle, pos: (i32, i32, i32)) -> bool {
    if !player.ctrl_key() {
        return false;
    }
    let tree = station_data(state, pos)
        .map(|station| extra::stored_tree(&station.data()))
        .unwrap_or_default();
    let orientation = kiln_orientation(state, pos, &tree);
    let offsets = kiln_offsets(state, pos);
    if !kiln_structure_complete(state, pos, orientation, &offsets) {
        let _ = state;
        return true;
    }
    true
}

pub fn step_kiln(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let Some(station) = station_data(state, pos) else {
        return false;
    };
    let mut data = station.data();
    if data.kind != StationKind::Extra || data.entity_class != "BeeHiveKiln" {
        return false;
    }
    let mut tree = extra::decode_tree(&data.extra);
    let hours = state.world.total_seconds() as f64 / 3600.0;
    let last = extra::tree_double(&tree, "totalHoursLastUpdate").unwrap_or(hours);
    if hours - last < 3.0 / 3600.0 {
        return false;
    }
    let orientation = kiln_orientation(state, pos, &tree);
    let offsets = kiln_offsets(state, pos);
    let complete = kiln_structure_complete(state, pos, orientation, &offsets);
    let door_open = kiln_door_open(state, pos);
    let heat_sources = if complete && !door_open {
        kiln_heat_sources(state, pos, orientation)
    } else {
        0
    };
    let receives_heat = heat_sources > 0;
    let hours_passed = (hours - last).clamp(0.0, 3.0 / 3600.0);
    let mut total = extra::tree_double(&tree, "totalHoursHeatReceived").unwrap_or(0.0);
    if receives_heat {
        total += hours_passed;
        let door_open_count = if door_open { 1 } else { 0 };
        kiln_update_storage(
            state,
            pos,
            orientation,
            hours_passed,
            door_open_count,
        );
    }
    if total >= 168.0 {
        total = 0.0;
        kiln_damage_structure(state, pos, orientation, &offsets);
    }
    let old_complete = extra::tree_bool(&tree, "structureComplete").unwrap_or(false);
    let old_heat = extra::tree_bool(&tree, "receivesHeat").unwrap_or(false);
    tree_set(&mut tree, "structureComplete", Attr::Bool(complete));
    tree_set(&mut tree, "receivesHeat", Attr::Bool(receives_heat));
    tree_set(&mut tree, "totalHoursHeatReceived", Attr::Double(total));
    tree_set(&mut tree, "totalHoursLastUpdate", Attr::Double(hours));
    tree_set(
        &mut tree,
        "orientation",
        Attr::Str(facing_name(orientation).to_string()),
    );
    data.extra = crate::treeattr::encode(&tree);
    data.dirty = true;
    drop(data);
    if old_complete != complete || old_heat != receives_heat || receives_heat || complete {
        broadcast(state, pos);
    }
    true
}

/// Called from the block placement path to initialise kiln orientation.
pub fn on_kiln_placed(state: &ServerState, pos: (i32, i32, i32), yaw: f32) {
    let orientation = if let Some(door) = state.world.door_state(pos) {
        match door.rot.rem_euclid(360) {
            0 => 0,
            90 => 3,
            180 => 2,
            _ => 1,
        }
    } else {
        match crate::blocks::horizontal_facing(yaw) {
        "north" => 0,
        "east" => 1,
        "south" => 2,
        "west" => 3,
        _ => 0,
        }
    };
    extra::update_tree(state, pos, |tree| {
        tree_set(tree, "orientation", Attr::Str(facing_name(orientation).to_string()));
        tree_set(
            tree,
            "totalHoursLastUpdate",
            Attr::Double(state.world.total_seconds() as f64 / 3600.0),
        );
    });
}
