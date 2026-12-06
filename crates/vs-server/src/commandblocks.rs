//! Server-side command blocks, tickers and conditional blocks.
//!
//! The creative client owns the editor dialogs; the server receives the
//! serialized `BlockEntityCommandPacket`/`EditTickerPacket` on block-entity
//! packet 12 and executes the stored command list with block privileges.

use vs_proto as proto;

use crate::extra;
use crate::session::ServerState;
use crate::treeattr::{Attr, Tree};
use crate::world::PlayerHandle;

pub const CLASSES: &[&str] = &["Commands", "GuiConfigurableCommands", "Conditional", "Ticker"];

fn tree_set(tree: &mut Tree, key: &str, value: Attr) {
    extra::tree_set(tree, key, value);
}

fn tree_string(tree: &Tree, key: &str) -> Option<String> {
    extra::tree_string(tree, key)
}

fn tree_bool(tree: &Tree, key: &str) -> Option<bool> {
    extra::tree_bool(tree, key)
}

fn tree_int(tree: &Tree, key: &str) -> Option<i32> {
    extra::tree_int(tree, key)
}

fn station_tree(state: &ServerState, pos: (i32, i32, i32)) -> Tree {
    state
        .stations
        .station(pos)
        .map(|station| extra::stored_tree(&station.data()))
        .unwrap_or_default()
}

fn queue(state: &ServerState, pos: (i32, i32, i32), commands: &str) {
    if commands.trim().is_empty() {
        return;
    }
    let mut queue = state
        .pending_block_commands
        .lock()
        .expect("block command queue");
    for line in commands.lines() {
        let line = line.trim().trim_start_matches('/').trim();
        if line.is_empty() || line.starts_with("wait ") {
            continue;
        }
        queue.push((line.to_string(), pos));
    }
}

pub fn interact(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    classname: &str,
) -> bool {
    if player.shift_key() {
        // The client opens its editor dialog locally and later sends packet 12.
        return true;
    }
    let tree = station_tree(state, pos);
    match classname {
        "Ticker" => false,
        "Conditional" => {
            evaluate_conditional(state, pos, &tree);
            true
        }
        _ => {
            let commands = tree_string(&tree, "commands").unwrap_or_default();
            queue(state, pos, &commands);
            true
        }
    }
}

pub fn step(state: &ServerState, pos: (i32, i32, i32), classname: &str) -> bool {
    if classname != "Ticker" {
        return false;
    }
    let tree = station_tree(state, pos);
    if !tree_bool(&tree, "active").unwrap_or(false) {
        return false;
    }
    let interval = tree_int(&tree, "tickIntervalMs").unwrap_or(500).max(50);
    let hours = state.world.total_seconds() as f64 / 3600.0;
    let last = extra::tree_double(&tree, "lastTickHours").unwrap_or(0.0);
    if last > 0.0 && hours - last < interval as f64 / 3_600_000.0 {
        return false;
    }
    extra::update_tree_silent(state, pos, |tree| {
        tree_set(tree, "lastTickHours", Attr::Double(hours));
    });
    let facing = extra::variant_state(state, pos);
    let mut faces = vec![(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0)];
    if matches!(facing.as_str(), "north" | "east" | "south" | "west") {
        faces.rotate_left(match facing.as_str() {
            "east" => 1,
            "south" => 2,
            "west" => 3,
            _ => 0,
        });
    }
    for (dx, dy, dz) in faces {
        let target = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
        let Some(station) = state.stations.station(target) else {
            continue;
        };
        let neighbor = station.data().entity_class.clone();
        if matches!(neighbor.as_str(), "Commands" | "GuiConfigurableCommands" | "Conditional") {
            let tree = extra::stored_tree(&station.data());
            if neighbor == "Conditional" {
                evaluate_conditional(state, target, &tree);
            } else {
                let commands = tree_string(&tree, "commands").unwrap_or_default();
                queue(state, target, &commands);
            }
        }
    }
    true
}

fn evaluate_conditional(state: &ServerState, pos: (i32, i32, i32), tree: &Tree) {
    let commands = tree_string(tree, "commands").unwrap_or_default();
    let Some(condition) = commands.lines().next() else {
        return;
    };
    let mut parts = condition.split_whitespace();
    if parts.next() != Some("isBlock") {
        return;
    }
    let Some(expected) = parts.next() else {
        return;
    };
    let facing = extra::variant_state(state, pos);
    let (dx, dz) = match facing.as_str() {
        "north" => (0, -1),
        "east" => (1, 0),
        "south" => (0, 1),
        "west" => (-1, 0),
        _ => (1, 0),
    };
    let target = (pos.0 + dx, pos.1, pos.2 + dz);
    let left = (pos.0 + dz, pos.1, pos.2 - dx);
    let id = crate::blocks::effective_block_id(state, target);
    let code = state
        .assets
        .as_deref()
        .and_then(|assets| assets.block(id))
        .and_then(|block| block.code.clone())
        .unwrap_or_else(|| "air".to_string());
    let matched = code == expected
        || code.rsplit(':').next() == Some(expected)
        || code.starts_with(expected.trim_end_matches('*'));
    let activate = if matched { target } else { left };
    let Some(station) = state.stations.station(activate) else {
        return;
    };
    let class = station.data().entity_class.clone();
    let tree = extra::stored_tree(&station.data());
    if matches!(class.as_str(), "Commands" | "GuiConfigurableCommands" | "Conditional") {
        let commands = tree_string(&tree, "commands").unwrap_or_default();
        queue(state, activate, &commands);
    }
}

pub fn on_placed(state: &ServerState, pos: (i32, i32, i32), classname: &str) {
    match classname {
        "Ticker" => {
            extra::update_tree(state, pos, |tree| {
                if tree_int(tree, "tickIntervalMs").is_none() {
                    tree_set(tree, "tickIntervalMs", Attr::Int(500));
                }
                if tree_bool(tree, "active").is_none() {
                    tree_set(tree, "active", Attr::Bool(false));
                }
            });
        }
        "GuiConfigurableCommands" => {
            let run = extra::block_attributes(state, pos)
                .get("runOnInitialize")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if run {
                let commands = station_tree(state, pos)
                    .iter()
                    .find_map(|(key, value)| {
                        if key == "commands" {
                            if let Attr::Str(value) = value {
                                return Some(value.clone());
                            }
                        }
                        None
                    })
                    .unwrap_or_default();
                queue(state, pos, &commands);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Packet 12
// ---------------------------------------------------------------------------

fn read_varint(data: &[u8], off: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *data.get(*off)?;
        *off += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

fn decode_command_packet(data: &[u8]) -> Option<(String, bool)> {
    let mut commands = String::new();
    let mut silent = false;
    let mut off = 0;
    while off < data.len() {
        let key = read_varint(data, &mut off)?;
        match (key >> 3, key & 7) {
            (1, 2) => {
                let length = read_varint(data, &mut off)? as usize;
                let value = data.get(off..off + length)?;
                off += length;
                commands = String::from_utf8_lossy(value).to_string();
            }
            (2, 0) => silent = read_varint(data, &mut off)? != 0,
            (_, 0) => {
                read_varint(data, &mut off)?;
            }
            (_, 2) => {
                let length = read_varint(data, &mut off)? as usize;
                off = off.checked_add(length)?;
            }
            _ => return None,
        }
    }
    Some((commands, silent))
}

fn decode_ticker_packet(data: &[u8]) -> Option<(String, bool)> {
    let mut interval = String::new();
    let mut active = false;
    let mut off = 0;
    while off < data.len() {
        let key = read_varint(data, &mut off)?;
        match (key >> 3, key & 7) {
            (1, 2) => {
                let length = read_varint(data, &mut off)? as usize;
                let value = data.get(off..off + length)?;
                off += length;
                interval = String::from_utf8_lossy(value).to_string();
            }
            (2, 0) => active = read_varint(data, &mut off)? != 0,
            (_, 0) => {
                read_varint(data, &mut off)?;
            }
            (_, 2) => {
                let length = read_varint(data, &mut off)? as usize;
                off = off.checked_add(length)?;
            }
            _ => return None,
        }
    }
    Some((interval, active))
}

pub fn handle_block_entity_packet(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    packet_id: i32,
    data: Option<&[u8]>,
) -> bool {
    if packet_id != 12 {
        return false;
    }
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let classname = station.data().entity_class.clone();
    if !CLASSES.contains(&classname.as_str()) {
        return false;
    }
    if player.game_mode() != 2 {
        return true;
    }
    let Some(data) = data else {
        return true;
    };
    if classname == "Ticker" {
        let Some((interval, active)) = decode_ticker_packet(data) else {
            return true;
        };
        let interval = interval.parse::<i32>().unwrap_or(500).clamp(50, 3_600_000);
        extra::update_tree(state, pos, |tree| {
            tree_set(tree, "tickIntervalMs", Attr::Int(interval));
            tree_set(tree, "active", Attr::Bool(active));
        });
    } else {
        let Some((commands, silent)) = decode_command_packet(data) else {
            return true;
        };
        extra::update_tree(state, pos, |tree| {
            tree_set(tree, "commands", Attr::Str(commands));
            tree_set(tree, "silent", Attr::Bool(silent));
            tree_set(
                tree,
                "callingPrivileges",
                Attr::StringArray(vec!["*".to_string()]),
            );
        });
    }
    extra::broadcast(state, pos);
    true
}

#[allow(dead_code)]
fn _unused(_: proto::Server) {}
