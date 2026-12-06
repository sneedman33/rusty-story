//! Hoppers, chutes and Archimedes-screw item transport.
//!
//! ItemFlow blocks share the normal container inventory/GUI; this module only
//! moves stacks between inventories and into the world.

use vs_proto as proto;

use crate::extra;
use crate::session::ServerState;
use crate::stations::{StationData, StationKind};

#[derive(Debug, Clone, Default)]
struct FlowProps {
    pull: Vec<i32>,
    push: Vec<i32>,
    accept: Vec<i32>,
    slots: usize,
    rate: f32,
    check_ms: f32,
}

fn face_index(value: &str) -> Option<i32> {
    match value {
        "north" => Some(0),
        "east" => Some(1),
        "south" => Some(2),
        "west" => Some(3),
        "up" => Some(4),
        "down" => Some(5),
        _ => None,
    }
}

fn typed<'a>(
    value: &'a serde_json::Value,
    key: &str,
    code: &str,
) -> Option<&'a serde_json::Value> {
    let object = value.get(key)?;
    if let Some(map) = object.as_object() {
        if map.contains_key(code) {
            return map.get(code);
        }
        for (pattern, candidate) in map {
            if pattern.contains('*') {
                let prefix = pattern.trim_end_matches('*');
                if code.starts_with(prefix) {
                    return Some(candidate);
                }
            }
        }
        return object.get("*");
    }
    Some(object)
}

fn props(state: &ServerState, pos: (i32, i32, i32)) -> FlowProps {
    let code = extra::block_code(state, pos);
    let value = extra::block_attributes(state, pos);
    let faces = |key: &str| -> Vec<i32> {
        typed(&value, key, &code)
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter_map(face_index)
                    .collect()
            })
            .unwrap_or_default()
    };
    FlowProps {
        pull: faces("pullFaces"),
        push: faces("pushFaces"),
        accept: faces("acceptFromFaces"),
        slots: value
            .get("quantitySlots")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1)
            .max(1) as usize,
        rate: value
            .get("item-flowrate")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(1.0) as f32,
        check_ms: value
            .get("item-checkrateMs")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(200.0) as f32,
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

fn insert_into(inventory: &mut [Option<proto::ItemStack>], stack: &mut proto::ItemStack, max: i32) -> i32 {
    let mut moved = 0;
    for slot in inventory.iter_mut() {
        let Some(current) = slot.as_mut() else {
            let take = stack.stack_size.unwrap_or(0).min(max);
            if take > 0 {
                let mut value = stack.clone();
                value.stack_size = Some(take);
                *slot = Some(value);
                stack.stack_size = Some(stack.stack_size.unwrap_or(0) - take);
                moved += take;
            }
            if stack.stack_size.unwrap_or(0) <= 0 {
                return moved;
            }
            continue;
        };
        if current.item_class != stack.item_class || current.item_id != stack.item_id {
            continue;
        }
        let space = max - current.stack_size.unwrap_or(0);
        if space <= 0 {
            continue;
        }
        let take = space.min(stack.stack_size.unwrap_or(0));
        current.stack_size = Some(current.stack_size.unwrap_or(0) + take);
        stack.stack_size = Some(stack.stack_size.unwrap_or(0) - take);
        moved += take;
        if stack.stack_size.unwrap_or(0) <= 0 {
            return moved;
        }
    }
    moved
}

fn station_inventory(state: &ServerState, pos: (i32, i32, i32)) -> Option<Vec<Option<proto::ItemStack>>> {
    state.stations.station(pos).map(|station| {
        let data = station.data();
        data.inventory.clone()
    })
}

fn write_station_inventory(state: &ServerState, pos: (i32, i32, i32), inventory: Vec<Option<proto::ItemStack>>) {
    state.stations.with_station_data(pos, |data| {
        data.inventory = inventory;
        data.dirty = true;
    });
    extra::broadcast(state, pos);
}

fn replaceable(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let id = crate::blocks::effective_block_id(state, pos);
    if id == 0 {
        return true;
    }
    state
        .assets
        .as_deref()
        .and_then(|assets| assets.block(id))
        .map(|block| block.replacable.unwrap_or(0) >= 6000)
        .unwrap_or(false)
}

fn spit(
    state: &ServerState,
    pos: (i32, i32, i32),
    face: i32,
    stack: proto::ItemStack,
) {
    let (dx, dy, dz) = facing_offset(face);
    let position = crate::world::Position {
        x: pos.0 as f64 + 0.5 + f64::from(dx) * 0.5,
        y: pos.1 as f64 + 0.5 + f64::from(dy) * 0.5,
        z: pos.2 as f64 + 0.5 + f64::from(dz) * 0.5,
        yaw: 0.0,
        pitch: 0.0,
    };
    let motion = (f64::from(dx) / 10.0, f64::from(dy) / 10.0, f64::from(dz) / 10.0);
    let outcome = state.entities.spawn_item_unmerged(stack, position, motion);
    if let Some(frame) = outcome.spawn_frame {
        state.world.broadcast_around(outcome.position, 64.0, frame, None);
    } else if let Some(frame) = outcome.update_frame {
        state.world.broadcast_around(outcome.position, 64.0, frame, None);
    }
}

fn flow_tree(data: &StationData) -> crate::treeattr::Tree {
    extra::decode_tree(&data.extra)
}

fn get_accum(tree: &crate::treeattr::Tree) -> f32 {
    extra::tree_float(tree, "itemFlowAccum").unwrap_or(0.0)
}

pub fn step(state: &ServerState, dt: f32) -> Vec<(i32, i32, i32)> {
    let positions = state.stations.all_positions();
    let mut changed = Vec::new();
    for pos in positions {
        let Some(station) = state.stations.station(pos) else {
            continue;
        };
        let (kind, class, inventory, mut tree) = {
            let data = station.data();
            if data.kind != StationKind::Container || data.entity_class != "ItemFlow" {
                continue;
            }
            (
                data.kind,
                data.entity_class.clone(),
                data.inventory.clone(),
                flow_tree(&data),
            )
        };
        let _ = kind;
        let _ = class;
        let props = props(state, pos);
        let mut accum = get_accum(&tree) + dt * props.rate.max(0.1);
        let interval = (props.check_ms / 1000.0).max(0.05);
        if accum < 1.0 {
            extra::update_tree_silent(state, pos, |tree| {
                extra::tree_set(tree, "itemFlowAccum", crate::treeattr::Attr::Float(accum));
            });
            continue;
        }
        accum = 0.0;
        let mut inventory = inventory;
        let mut moved = false;
        if !props.push.is_empty() && inventory.iter().any(Option::is_some) {
            let face = props.push[0];
            let (dx, dy, dz) = facing_offset(face);
            let target_pos = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
            let mut source_index = inventory.iter().position(Option::is_some).unwrap_or(0);
            let mut stack = inventory[source_index].clone().unwrap_or_default();
            let max = crate::session::max_stack_size(state, &stack);
            if let Some(target) = station_inventory(state, target_pos) {
                let mut target = target;
                let before = stack.stack_size.unwrap_or(0);
                insert_into(&mut target, &mut stack, max);
                if stack.stack_size.unwrap_or(0) < before {
                    write_station_inventory(state, target_pos, target);
                    inventory[source_index] = if stack.stack_size.unwrap_or(0) > 0 {
                        Some(stack)
                    } else {
                        None
                    };
                    moved = true;
                }
            } else if replaceable(state, target_pos) {
                let take = stack.stack_size.unwrap_or(0).min(max);
                let mut spit_stack = stack.clone();
                spit_stack.stack_size = Some(take);
                stack.stack_size = Some(stack.stack_size.unwrap_or(0) - take);
                inventory[source_index] = if stack.stack_size.unwrap_or(0) > 0 {
                    Some(stack)
                } else {
                    None
                };
                spit(state, pos, face, spit_stack);
                moved = true;
            }
            if moved {
                extra::update_tree_silent(state, pos, |tree| {
                    extra::tree_set(tree, "itemFlowAccum", crate::treeattr::Attr::Float(accum));
                });
            }
        }
        if !moved && !props.pull.is_empty() && inventory.iter().all(Option::is_none) {
            let face = props.pull[0];
            let (dx, dy, dz) = facing_offset(face);
            let source_pos = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
            if let Some(source) = station_inventory(state, source_pos) {
                let mut source = source;
                if let Some(index) = source.iter().position(Option::is_some) {
                    let mut stack = source[index].clone().unwrap_or_default();
                    let max = crate::session::max_stack_size(state, &stack);
                    let before = stack.stack_size.unwrap_or(0);
                    insert_into(&mut inventory, &mut stack, max);
                    if stack.stack_size.unwrap_or(0) < before {
                        source[index] = if stack.stack_size.unwrap_or(0) > 0 {
                            Some(stack)
                        } else {
                            None
                        };
                        write_station_inventory(state, source_pos, source);
                        moved = true;
                    }
                }
            }
        }
        if moved {
            state.stations.with_station_data(pos, |data| {
                data.inventory = inventory;
                data.dirty = true;
                data.extra = crate::treeattr::encode(&{
                    let mut tree = flow_tree(data);
                    extra::tree_set(&mut tree, "itemFlowAccum", crate::treeattr::Attr::Float(accum));
                    tree
                });
            });
            changed.push(pos);
        } else {
            extra::update_tree_silent(state, pos, |tree| {
                extra::tree_set(tree, "itemFlowAccum", crate::treeattr::Attr::Float(accum));
            });
        }
    }
    changed
}
