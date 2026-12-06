//! Server simulation for vanilla block entities that are not crafting
//! stations.
//!
//! Vanilla stores most of these as a `BlockEntity` tree in the chunk. The
//! network tree is the authoritative client view, so this module keeps the
//! original tree bytes when a save is adopted and edits only the keys the
//! simulation owns. The live state lives in `StationData` (one entry per
//! position), which already handles persistence, chunk streaming and
//! block-entity broadcasts.

use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::session::ServerState;
use crate::world::PlayerHandle;
use crate::stations::{StationData, StationKind};
use crate::treeattr::{self, Attr, ItemStackAttr, Tree};

/// Vanilla entity classes handled by this module. Order is not significant.
pub const CLASSES: &[&str] = &[
    // Plant growth
    "BerryBush",
    "WildFruitingBush",
    "BerryBushFarmland",
    "DynamicTreeBranch",
    "DynamicTreeFoliage",
    // Animal interaction
    "Beehive",
    "Trough",
    "HenBox",
    // Item piles
    "IngotPile",
    "PlatePile",
    "PlankPile",
    "FirewoodPile",
    "PeatPile",
    // Display / storage
    "MoldRack",
    "ScrollRack",
    "AntlerMount",
    "Tapestry",
    "PlantContainer",
    "OmokTable",
    // Processing
    "FruitPress",
    "BeeHiveKiln",
    "Boiler",
    "Condenser",
    "Bellows",
    "MechPoweredBellows",
    // Machines
    "BaseReturnTeleporter",
    "CorpseReturnTeleporter",
    "RiftWard",
    "Teleporter",
    "Resonator",
    "TobiasTeleporter",
    "Bomb",
    "LightningRod",
    "LocustNest",
    "Transient",
    "Mycelium",
    // Lighting / decoration
    "TorchHolder",
    "Lantern",
];

pub fn is_extra_class(classname: &str) -> bool {
    CLASSES.contains(&classname)
}

/// Number of inventory slots used by a class. Zero means the block entity
/// has no item inventory.
pub fn slot_count(classname: &str) -> usize {
    match classname {
        "IngotPile" | "PlatePile" | "PlankPile" | "FirewoodPile" | "PeatPile" => 1,
        "MoldRack" => 5,
        "ScrollRack" => 12,
        "AntlerMount" | "PlantContainer" => 1,
        "Trough" => 4,
        "FruitPress" => 2,
        "BeeHiveKiln" => 2,
        "Boiler" | "Condenser" => 1,
        "LocustNest" => 1,
        _ => 0,
    }
}

fn default_tree(classname: &str, pos: (i32, i32, i32), block_code: &str) -> Tree {
    let mut tree: Tree = vec![
        ("posx".to_string(), Attr::Int(pos.0)),
        ("posy".to_string(), Attr::Int(pos.1)),
        ("posz".to_string(), Attr::Int(pos.2)),
        ("blockCode".to_string(), Attr::Str(block_code.to_string())),
    ];
    // Values vanilla writes in `Initialize` / `OnBlockPlaced`.
    match classname {
        "Trough" => {
            tree.push(("contentCode".to_string(), Attr::Str(String::new())));
        }
        "Beehive" => {
            let wild = !block_code.starts_with("skep-");
            tree.push(("isWildHive".to_string(), Attr::Int(i32::from(wild))));
            tree.push(("harvestable".to_string(), Attr::Int(0)));
            tree.push(("hiveHealth".to_string(), Attr::Int(1)));
        }
        "BerryBush" => {
            tree.push(("transitionHoursLeft".to_string(), Attr::Double(-1.0)));
            tree.push(("lastCheckAtTotalDays".to_string(), Attr::Double(0.0)));
            tree.push(("pruned".to_string(), Attr::Bool(false)));
            tree.push(("roomness".to_string(), Attr::Int(0)));
            tree.push(("lastPrunedTotalDays".to_string(), Attr::Double(0.0)));
        }
        "WildFruitingBush" => {
            tree.push(("transitionHoursLeft".to_string(), Attr::Double(0.0)));
            tree.push(("growthstate".to_string(), Attr::Int(1)));
        }
        "FruitPress" => {
            tree.push(("pressed".to_string(), Attr::Bool(false)));
            tree.push(("progress".to_string(), Attr::Double(0.0)));
        }
        "BeeHiveKiln" | "Boiler" | "Condenser" => {
            tree.push(("burning".to_string(), Attr::Bool(false)));
            tree.push(("temperature".to_string(), Attr::Float(0.0)));
        }
        _ => {}
    }
    tree
}

fn tree_get<'a>(tree: &'a Tree, key: &str) -> Option<&'a Attr> {
    tree.iter().find_map(|(name, value)| (name == key).then_some(value))
}

fn tree_set(tree: &mut Tree, key: &str, value: Attr) {
    if let Some((_, current)) = tree.iter_mut().find(|(name, _)| name == key) {
        *current = value;
    } else {
        tree.push((key.to_string(), value));
    }
}

pub(crate) fn tree_int(tree: &Tree, key: &str) -> Option<i32> {
    match tree_get(tree, key)? {
        Attr::Int(value) => Some(*value),
        Attr::Long(value) => Some(*value as i32),
        Attr::Float(value) => Some(*value as i32),
        Attr::Double(value) => Some(*value as i32),
        _ => None,
    }
}

fn tree_float(tree: &Tree, key: &str) -> Option<f32> {
    match tree_get(tree, key)? {
        Attr::Float(value) => Some(*value),
        Attr::Double(value) => Some(*value as f32),
        Attr::Int(value) => Some(*value as f32),
        _ => None,
    }
}

fn tree_double(tree: &Tree, key: &str) -> Option<f64> {
    match tree_get(tree, key)? {
        Attr::Double(value) => Some(*value),
        Attr::Float(value) => Some(*value as f64),
        Attr::Int(value) => Some(*value as f64),
        Attr::Long(value) => Some(*value as f64),
        _ => None,
    }
}

fn tree_bool(tree: &Tree, key: &str) -> Option<bool> {
    match tree_get(tree, key)? {
        Attr::Bool(value) => Some(*value),
        Attr::Int(value) => Some(*value != 0),
        _ => None,
    }
}

fn tree_string(tree: &Tree, key: &str) -> Option<String> {
    match tree_get(tree, key)? {
        Attr::Str(value) => Some(value.clone()),
        _ => None,
    }
}

fn decode_tree(data: &[u8]) -> Tree {
    if data.is_empty() {
        return Vec::new();
    }
    treeattr::decode(data).map(|(tree, _)| tree).unwrap_or_default()
}

pub fn stored_tree(data: &StationData) -> Tree {
    decode_tree(&data.extra)
}

pub fn configure_new(data: &mut StationData, classname: &str, block_code: &str) {
    let pos = (0, 0, 0);
    data.inventory.resize(slot_count(classname), None);
    data.extra = treeattr::encode(&default_tree(classname, pos, block_code));
}

pub fn configure_adopted(
    data: &mut StationData,
    classname: &str,
    block_code: &str,
    tree: &Tree,
) {
    let slots = slot_count(classname).max(root_inventory_slot_count(tree).unwrap_or(0));
    data.inventory = read_inventory(classname, tree, slots);
    let mut tree = tree.clone();
    tree_set(&mut tree, "blockCode", Attr::Str(block_code.to_string()));
    data.extra = treeattr::encode(&tree);
}

fn root_inventory_slot_count(tree: &Tree) -> Option<usize> {
    tree_int(tree, "qslots")
        .or_else(|| {
            tree.iter().find_map(|(key, value)| {
                if key == "inventory" {
                    if let Attr::Tree(inventory) = value {
                        return tree_int(inventory, "qslots");
                    }
                }
                None
            })
        })
        .map(|slots| slots.max(0) as usize)
}

fn tree_inventory(inventory_tree: &Tree, slots: usize) -> Vec<Option<proto::ItemStack>> {
    let mut result = vec![None; slots];
    let Some(slots_tree) = inventory_tree.iter().find_map(|(key, value)| {
        if key == "slots" {
            if let Attr::Tree(slots_tree) = value {
                return Some(slots_tree);
            }
        }
        None
    }) else {
        return result;
    };
    for (key, value) in slots_tree {
        let Ok(index) = key.parse::<usize>() else {
            continue;
        };
        if index >= result.len() {
            continue;
        }
        if let Attr::ItemStack(Some(stack)) = value {
            result[index] = Some(stack.to_proto());
        }
    }
    result
}

fn read_inventory(
    classname: &str,
    tree: &Tree,
    slots: usize,
) -> Vec<Option<proto::ItemStack>> {
    let nested = matches!(
        classname,
        "IngotPile" | "PlatePile" | "PlankPile" | "FirewoodPile" | "PeatPile"
    );
    if nested {
        if let Some(Attr::Tree(inventory)) = tree_get(tree, "inventory") {
            return tree_inventory(inventory, slots);
        }
        return vec![None; slots];
    }
    tree_inventory(tree, slots)
}

pub fn inventory_tree(inventory: &[Option<proto::ItemStack>]) -> Tree {
    let mut slots = Vec::new();
    for (index, stack) in inventory.iter().enumerate() {
        if let Some(stack) = stack {
            slots.push((
                index.to_string(),
                Attr::ItemStack(Some(ItemStackAttr::from_proto(stack))),
            ));
        }
    }
    vec![
        ("qslots".to_string(), Attr::Int(inventory.len() as i32)),
        ("slots".to_string(), Attr::Tree(slots)),
    ]
}

/// Build the network tree. `StationData::extra` is the source of truth; the
/// inventory array is merged into the key vanilla uses for this class.
pub fn block_entity(
    pos: (i32, i32, i32),
    data: &StationData,
    block_code: &str,
) -> Option<proto::BlockEntity> {
    let mut tree = decode_tree(&data.extra);
    tree_set(&mut tree, "posx", Attr::Int(pos.0));
    tree_set(&mut tree, "posy", Attr::Int(pos.1));
    tree_set(&mut tree, "posz", Attr::Int(pos.2));
    tree_set(&mut tree, "blockCode", Attr::Str(block_code.to_string()));
    let nested = matches!(
        data.entity_class.as_str(),
        "IngotPile" | "PlatePile" | "PlankPile" | "FirewoodPile" | "PeatPile"
    );
    if nested {
        tree_set(
            &mut tree,
            "inventory",
            Attr::Tree(inventory_tree(&data.inventory)),
        );
    } else if !data.inventory.is_empty() {
        for entry in inventory_tree(&data.inventory) {
            tree_set(&mut tree, &entry.0, entry.1);
        }
    }
    Some(proto::BlockEntity {
        classname: Some(data.entity_class.clone()),
        pos_x: Some(pos.0),
        pos_y: Some(pos.1),
        pos_z: Some(pos.2),
        data: Some(treeattr::encode(&tree)),
    })
}

pub fn update_tree(
    state: &ServerState,
    pos: (i32, i32, i32),
    f: impl FnOnce(&mut Tree),
) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let mut data = station.data();
    let mut tree = decode_tree(&data.extra);
    f(&mut tree);
    data.extra = treeattr::encode(&tree);
    data.dirty = true;
    true
}

/// Same as [`update_tree`] but does not queue a block-entity broadcast.
/// Time counters that the client does not render use this to avoid 10 Hz
/// network traffic.
pub fn update_tree_silent(
    state: &ServerState,
    pos: (i32, i32, i32),
    f: impl FnOnce(&mut Tree),
) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let mut data = station.data();
    let mut tree = decode_tree(&data.extra);
    f(&mut tree);
    data.extra = treeattr::encode(&tree);
    true
}

fn block_code(state: &ServerState, pos: (i32, i32, i32)) -> String {
    state
        .assets
        .as_deref()
        .and_then(|assets| assets.block(crate::blocks::effective_block_id(state, pos)))
        .and_then(|block| block.code.clone())
        .unwrap_or_default()
}

fn block_id_by_code(state: &ServerState, code: &str) -> Option<i32> {
    state
        .assets
        .as_deref()
        .and_then(|assets| assets.block_by_code(code))
        .and_then(|block| block.block_id)
        .filter(|id| *id > 0)
}

/// Exchange the block while keeping (and re-sending) the block entity, like
/// `IBlockAccessor.ExchangeBlock` for plant growth stages.
pub fn exchange_block(state: &ServerState, pos: (i32, i32, i32), new_id: i32) {
    state.world.exchange_block(pos, new_id);
    state.world.broadcast_block_edit(pos, new_id, None);
    if let Some(station) = state.stations.station(pos) {
        let code = block_code(state, pos);
        let data = station.data();
        if let Some(entity) = block_entity(pos, &data, &code) {
            drop(data);
            let frame: std::sync::Arc<[u8]> = crate::packets::frame(
                &crate::packets::block_entities(vec![entity]),
                state.config.compress_packets(),
            )
            .into();
            state.world.broadcast_around(
                crate::world::Position {
                    x: pos.0 as f64 + 0.5,
                    y: pos.1 as f64 + 0.5,
                    z: pos.2 as f64 + 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                64.0,
                frame,
                None,
            );
        }
    }
}

fn block_variant(state: &ServerState, pos: (i32, i32, i32), key: &str, value: &str) -> Option<i32> {
    let code = block_code(state, pos);
    let parts: Vec<&str> = code.split('-').collect();
    for index in (0..parts.len()).rev() {
        if parts[index] == value {
            continue;
        }
        let mut candidate = parts.clone();
        candidate[index] = value;
        if let Some(id) = block_id_by_code(state, &candidate.join("-")) {
            return Some(id);
        }
    }
    None
}

fn take_active(player: &PlayerHandle, amount: i32) -> Option<proto::ItemStack> {
    player.with_inventory(|inventory| {
        let stack = inventory.active_stack().cloned()?;
        let take = amount.min(stack.stack_size.unwrap_or(0));
        if take <= 0 {
            return None;
        }
        inventory.consume_active(take);
        let mut taken = stack;
        taken.stack_size = Some(take);
        Some(taken)
    })
}

fn give_or_drop(state: &ServerState, player: &PlayerHandle, stack: proto::ItemStack, pos: (i32, i32, i32)) {
    if !crate::session::give_station_stack(state, player, stack.clone()) {
        crate::session::spawn_station_drop(state, stack, pos, true);
    }
    crate::session::persist_inventory(state, player);
    crate::session::queue_inventory_kind(state, player, "hotbar");
}

fn broadcast(state: &ServerState, pos: (i32, i32, i32)) {
    crate::session::broadcast_station(state, pos, None);
}

// ---------------------------------------------------------------------------
// Item piles (`BlockEntityItemPile`)
// ---------------------------------------------------------------------------

fn pile_props(classname: &str) -> (i32, i32, i32) {
    match classname {
        "IngotPile" => (64, 1, 4),
        "PlatePile" => (16, 1, 4),
        "PlankPile" => (48, 1, 4),
        "FirewoodPile" => (32, 2, 8),
        "PeatPile" => (32, 1, 4),
        _ => (1, 1, 1),
    }
}

fn pile_block_for_item(state: &ServerState, stack: &proto::ItemStack) -> Option<(&'static str, i32)> {
    let assets = state.assets.as_deref()?;
    let class = match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.blockclass.clone()),
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.item_class.clone()),
    }?;
    let code = match class.as_str() {
        "ItemIngot" => "ingotpile",
        "ItemMetalPlate" => "platepile",
        "ItemPlank" => "plankpile",
        "ItemFirewood" => "firewoodpile",
        "ItemPeat" => "peatpile",
        _ => return None,
    };
    Some((code, block_id_by_code(state, code)?))
}

fn can_support_pile(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let below = (pos.0, pos.1 - 1, pos.2);
    let id = crate::blocks::effective_block_id(state, below);
    if id == 0 {
        return false;
    }
    let assets = state.assets.as_deref();
    let is_pile = assets
        .and_then(|assets| assets.block(id))
        .and_then(|block| block.entity_class.as_deref())
        .is_some_and(|class| matches!(
            class,
            "IngotPile" | "PlatePile" | "PlankPile" | "FirewoodPile" | "PeatPile"
        ));
    is_pile
        || assets
            .map(|assets| crate::worldsim::side_solid(assets, id, 4))
            .unwrap_or(false)
}

fn place_pile(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    face: Option<i32>,
    classname: &str,
    pile_code: &str,
    pile_id: i32,
) -> bool {
    let placing_pos = if crate::blocks::effective_block_id(state, pos) == 0 {
        pos
    } else {
        let face = face.unwrap_or(4).clamp(0, 5);
        let offset = [(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0), (0, 1, 0), (0, -1, 0)]
            [face as usize];
        (pos.0 + offset.0, pos.1 + offset.1, pos.2 + offset.2)
    };
    if !can_support_pile(state, placing_pos) {
        return false;
    }
    let (max, take, bulk) = pile_props(classname);
    let creative = player.game_mode() == 2;
    let amount = if creative {
        1
    } else if player.ctrl_key() {
        bulk
    } else {
        take
    };
    let stack = if creative {
        player
            .inventory()
            .active_stack()
            .cloned()
            .map(|mut stack| {
                stack.stack_size = Some(1);
                stack
            })
    } else {
        take_active(player, amount)
    };
    let Some(mut stack) = stack else {
        return false;
    };
    stack.stack_size = Some(stack.stack_size.unwrap_or(1).min(max));
    state.world.set_block(placing_pos, pile_id);
    state.world.broadcast_block_edit(placing_pos, pile_id, None);
    crate::session::ensure_station_for_block(state, placing_pos);
    state.stations.with_station_data(placing_pos, |data| {
        data.entity_class = classname.to_string();
        data.inventory = vec![Some(stack.clone())];
        data.dirty = true;
    });
    let code = block_code(state, placing_pos);
    let _ = code;
    crate::extra::update_tree(state, placing_pos, |tree| {
        tree_set(tree, "blockCode", Attr::Str(pile_code.to_string()));
    });
    broadcast(state, placing_pos);
    if !creative {
        crate::session::persist_inventory(state, player);
        crate::session::queue_inventory_kind(state, player, "hotbar");
    }
    true
}

fn interact_pile(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    classname: &str,
) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let (inventory, code) = {
        let data = station.data();
        (data.inventory.clone(), block_code(state, pos))
    };
    let (max, take, bulk) = pile_props(classname);
    let held = player.inventory().active_stack().cloned();
    let own = inventory.first().and_then(Option::as_ref).cloned();
    let shift = player.shift_key();
    let count = if player.ctrl_key() { bulk } else { take };
    let same = match (&held, &own) {
        (Some(held), Some(own)) => {
            held.item_class == own.item_class && held.item_id == own.item_id
        }
        (Some(_), None) => true,
        _ => false,
    };
    if shift && same {
        if let Some(mut held) = held {
            if own.as_ref().map(|stack| stack.stack_size.unwrap_or(0)).unwrap_or(0) >= max {
                // A full pile adds another pile above when the cell is
                // replaceable (`BlockEntityItemPile.OnPlayerInteract`).
                let above = (pos.0, pos.1 + 1, pos.2);
                let above_id = crate::blocks::effective_block_id(state, above);
                let replacable = state
                    .assets
                    .as_deref()
                    .and_then(|assets| assets.block(above_id))
                    .and_then(|block| block.replacable)
                    .unwrap_or(if above_id == 0 { 9999 } else { 0 });
                if replacable >= 6000 {
                    if let Some(pile_id) = block_id_by_code(state, &code) {
                        let (classname, _) = pile_class_for_block(state, pos);
                        return place_pile(
                            state,
                            player,
                            above,
                            Some(4),
                            &classname,
                            &code,
                            pile_id,
                        );
                    }
                }
                return false;
            }
            let space = max - own.as_ref().map(|stack| stack.stack_size.unwrap_or(0)).unwrap_or(0);
            let amount = count.min(held.stack_size.unwrap_or(0)).min(space.max(0));
            if amount <= 0 {
                return false;
            }
            held.stack_size = Some(amount);
            state.stations.with_station_data(pos, |data| {
                if let Some(Some(pile)) = data.inventory.first_mut() {
                    pile.stack_size = Some(pile.stack_size.unwrap_or(0) + amount);
                } else {
                    data.inventory[0] = Some(held.clone());
                }
                data.dirty = true;
            });
            if player.game_mode() != 2 {
                let _ = take_active(player, amount);
                crate::session::persist_inventory(state, player);
                crate::session::queue_inventory_kind(state, player, "hotbar");
            }
            broadcast(state, pos);
            return true;
        }
        return false;
    }
    // Take one/bulk portion.
    let Some(pile) = inventory.first().and_then(Option::as_ref).cloned() else {
        return false;
    };
    let amount = count.min(pile.stack_size.unwrap_or(0));
    if amount <= 0 {
        return false;
    }
    let mut taken = pile.clone();
    taken.stack_size = Some(amount);
    let remaining = pile.stack_size.unwrap_or(0) - amount;
    state.stations.with_station_data(pos, |data| {
        if remaining <= 0 {
            data.inventory[0] = None;
        } else if let Some(Some(pile)) = data.inventory.first_mut() {
            pile.stack_size = Some(remaining);
        }
        data.dirty = true;
    });
    give_or_drop(state, player, taken, pos);
    if remaining <= 0 {
        state.stations.remove(pos);
        state.world.set_block(pos, 0);
        state.world.broadcast_block_edit(pos, 0, None);
    } else {
        broadcast(state, pos);
    }
    true
}

fn pile_class_for_block(state: &ServerState, pos: (i32, i32, i32)) -> (String, String) {
    let Some(assets) = state.assets.as_deref() else {
        return (String::new(), String::new());
    };
    let id = crate::blocks::effective_block_id(state, pos);
    let block = assets.block(id);
    (
        block
            .and_then(|block| block.entity_class.clone())
            .unwrap_or_default(),
        block.and_then(|block| block.code.clone()).unwrap_or_default(),
    )
}

// ---------------------------------------------------------------------------
// Display racks and plant containers
// ---------------------------------------------------------------------------

fn item_has_attribute(state: &ServerState, stack: &proto::ItemStack, key: &str) -> bool {
    state
        .assets
        .as_deref()
        .and_then(|assets| crate::food::collectible_attributes(assets, stack))
        .and_then(|attrs| attrs.get(key).and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

fn interact_display(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    classname: &str,
    selection_box: Option<i32>,
    hit: Option<(f64, f64, f64)>,
) -> bool {
    let slots = slot_count(classname);
    let attribute = match classname {
        "MoldRack" => "moldrackable",
        "ScrollRack" => "scrollrackable",
        "AntlerMount" => "antlerMountable",
        "Tapestry" => "tapestryable",
        _ => "rackable",
    };
    let held = player.inventory().active_stack().cloned();
    let held_ok = held
        .as_ref()
        .is_some_and(|stack| item_has_attribute(state, stack, attribute));
    let index = selection_box
        .unwrap_or(0)
        .clamp(0, slots.saturating_sub(1) as i32) as usize;
    let inventory = state
        .stations
        .station(pos)
        .map(|station| station.data().inventory.clone())
        .unwrap_or_default();
    if !held_ok {
        let Some(stack) = inventory.get(index).and_then(Option::clone) else {
            return false;
        };
        let mut one = stack;
        one.stack_size = Some(1);
        state.stations.with_station_data(pos, |data| {
            if let Some(slot) = data.inventory.get_mut(index) {
                let remaining = slot
                    .as_ref()
                    .map(|stack| stack.stack_size.unwrap_or(1) - 1)
                    .unwrap_or(0);
                *slot = if remaining > 0 {
                    slot.clone().map(|mut stack| {
                        stack.stack_size = Some(remaining);
                        stack
                    })
                } else {
                    None
                };
            }
            data.dirty = true;
        });
        give_or_drop(state, player, one, pos);
        broadcast(state, pos);
        return true;
    }
    let Some(held) = held else {
        return false;
    };
    // Mold racks start at the selected slot and wrap to the first free slot.
    let target = if classname == "MoldRack" {
        (0..slots)
            .map(|offset| (index + offset) % slots)
            .find(|slot| inventory.get(*slot).is_none_or(Option::is_none))
    } else {
        (inventory.get(index).is_none_or(Option::is_none)).then_some(index)
    };
    let Some(target) = target else {
        return false;
    };
    let mut one = held;
    one.stack_size = Some(1);
    state.stations.with_station_data(pos, |data| {
        if target < data.inventory.len() {
            data.inventory[target] = Some(one.clone());
            data.dirty = true;
        }
    });
    if player.game_mode() != 2 {
        let _ = take_active(player, 1);
        crate::session::persist_inventory(state, player);
        crate::session::queue_inventory_kind(state, player, "hotbar");
    }
    let _ = hit;
    broadcast(state, pos);
    true
}

fn interact_plant_container(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
) -> bool {
    let held = player.inventory().active_stack().cloned();
    let Some(held) = held else {
        return false;
    };
    let empty = state
        .stations
        .station(pos)
        .and_then(|station| station.data().inventory.first().cloned().flatten())
        .is_none();
    if !empty {
        return false;
    }
    // `BlockEntityPlantContainer.GetProps` reads
    // `plantContainable[<block size>Container]` from the held collectible.
    let size = block_attributes(state, pos)
        .get("plantContainerSize")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("small")
        .to_string();
    let allowed = state
        .assets
        .as_deref()
        .and_then(|assets| crate::food::collectible_attributes(assets, &held))
        .and_then(|value| value.get("plantContainable").cloned())
        .and_then(|value| value.get(format!("{size}Container")).cloned())
        .is_some();
    if !allowed {
        return false;
    }
    let mut one = held;
    one.stack_size = Some(1);
    state.stations.with_station_data(pos, |data| {
        data.inventory = vec![Some(one.clone())];
        data.dirty = true;
    });
    if player.game_mode() != 2 {
        let _ = take_active(player, 1);
        crate::session::persist_inventory(state, player);
        crate::session::queue_inventory_kind(state, player, "hotbar");
    }
    broadcast(state, pos);
    true
}

// ---------------------------------------------------------------------------
// Trough
// ---------------------------------------------------------------------------

fn interact_trough(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
) -> bool {
    let held = player.inventory().active_stack().cloned();
    let Some(held) = held else {
        return false;
    };
    if held.item_id.unwrap_or(0) <= 0 {
        return false;
    }
    let Some((per_level, capacity)) = trough_content_config(state, pos, &held) else {
        return false;
    };
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let (inventory, content) = {
        let data = station.data();
        (
            data.inventory.clone(),
            tree_string(&stored_tree(&data), "contentCode").unwrap_or_default(),
        )
    };
    let held_count = held.stack_size.unwrap_or(0);
    if held_count < per_level {
        return false;
    }
    let same = inventory
        .first()
        .and_then(Option::as_ref)
        .is_some_and(|stack| {
            stack.item_class == held.item_class && stack.item_id == held.item_id
        });
    if inventory.first().is_some_and(Option::is_some) && !same {
        return false;
    }
    let own = inventory
        .first()
        .and_then(Option::as_ref)
        .and_then(|stack| stack.stack_size)
        .unwrap_or(0);
    if own + per_level > capacity {
        return false;
    }
    let code = held_item_code(state, &held).unwrap_or_default();
    state.stations.with_station_data(pos, |data| {
        if let Some(Some(stack)) = data.inventory.first_mut() {
            stack.stack_size = Some(stack.stack_size.unwrap_or(0) + per_level);
        } else {
            let mut one = held.clone();
            one.stack_size = Some(per_level);
            data.inventory[0] = Some(one);
        }
        if data.inventory.len() < 4 {
            data.inventory.resize(4, None);
        }
        data.dirty = true;
    });
    update_tree(state, pos, |tree| {
        if tree_string(tree, "contentCode")
            .as_deref()
            .unwrap_or_default()
            .is_empty()
        {
            tree_set(tree, "contentCode", Attr::Str(code));
        }
    });
    if player.game_mode() != 2 {
        let _ = take_active(player, per_level);
        crate::session::persist_inventory(state, player);
        crate::session::queue_inventory_kind(state, player, "hotbar");
    }
    let _ = content;
    broadcast(state, pos);
    true
}

fn held_item_code(state: &ServerState, stack: &proto::ItemStack) -> Option<String> {
    let assets = state.assets.as_deref()?;
    match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.code.clone()),
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.code.clone()),
    }
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

/// Interact with an extra block entity. Returns true when the interaction was
/// consumed (including a failed-but-handled attempt).
pub fn interact(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    hit: Option<(f64, f64, f64)>,
    selection_box: Option<i32>,
) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let classname = station.data().entity_class.clone();
    match classname.as_str() {
        "IngotPile" | "PlatePile" | "PlankPile" | "FirewoodPile" | "PeatPile" => {
            interact_pile(state, player, pos, &classname)
        }
        "MoldRack" | "ScrollRack" | "AntlerMount" => {
            interact_display(state, player, pos, &classname, selection_box, hit)
        }
        "PlantContainer" => interact_plant_container(state, player, pos),
        "Trough" => interact_trough(state, player, pos),
        "FruitPress" => interact_fruit_press(state, player, pos, selection_box),
        _ => interact_other(state, player, pos, &classname, hit, selection_box),
    }
}

fn interact_other(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    classname: &str,
    _hit: Option<(f64, f64, f64)>,
    _selection_box: Option<i32>,
) -> bool {
    match classname {
        "BerryBush" | "WildFruitingBush" => interact_growth(state, player, pos, classname),
        "Beehive" => interact_beehive(state, player, pos, classname),
        "Bomb" => interact_bomb(state, player, pos),
        "BaseReturnTeleporter" => interact_base_return(state, player, pos),
        "Lantern" => interact_lantern(state, player, pos),
        _ => false,
    }
}

/// Per-tick simulation for extra block entities. Called from the 10 Hz
/// station task; `changed` contains positions whose tree was modified.
pub fn step(state: &ServerState, _dt: f32) -> Vec<(i32, i32, i32)> {
    let positions = state.stations.all_positions();
    let mut changed = Vec::new();
    let mut transient_actions = Vec::new();
    let mut bombs = Vec::new();
    for pos in positions {
        let Some(station) = state.stations.station(pos) else {
            continue;
        };
        let classname = {
            let data = station.data();
            if data.kind != StationKind::Extra {
                continue;
            }
            data.entity_class.clone()
        };
        let did_change = match classname.as_str() {
            "BerryBush" | "WildFruitingBush" => advance_growth(state, pos, &classname),
            "Beehive" => step_beehive(state, pos),
            "Transient" => step_transient(state, pos, &mut transient_actions),
            "Bomb" => step_bomb(state, pos, &mut bombs),
            "FruitPress" => step_fruit_press(state, pos),
            "BaseReturnTeleporter" => step_base_return(state, pos),
            _ => false,
        };
        if did_change {
            changed.push(pos);
        }
    }
    for pos in bombs {
        explode(state, pos);
    }
    for action in transient_actions {
        let block_id = if action.code == "air" {
            0
        } else {
            let Some(block_id) = block_id_by_code(state, &action.code) else {
                continue;
            };
            block_id
        };
        state.stations.remove(action.pos);
        state.world.set_block(action.pos, block_id);
        state.world.broadcast_block_edit(action.pos, block_id, None);
        if block_id != 0 {
            let _ = crate::session::ensure_station_for_block(state, action.pos);
        }
        changed.push(action.pos);
    }
    changed
}

/// Hook used by the block place path: a held pileable item creates a pile
/// instead of placing a normal block.
pub fn try_place_pile(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    face: Option<i32>,
) -> bool {
    let Some(held) = player.inventory().active_stack().cloned() else {
        return false;
    };
    let Some((pile_code, pile_id)) = pile_block_for_item(state, &held) else {
        return false;
    };
    let classname = match pile_code {
        "ingotpile" => "IngotPile",
        "platepile" => "PlatePile",
        "plankpile" => "PlankPile",
        "firewoodpile" => "FirewoodPile",
        "peatpile" => "PeatPile",
        _ => return false,
    };
    place_pile(state, player, pos, face, classname, pile_code, pile_id)
}

// ---------------------------------------------------------------------------
// Berry bushes and fruiting bushes
// ---------------------------------------------------------------------------

fn block_attributes(state: &ServerState, pos: (i32, i32, i32)) -> serde_json::Value {
    let Some(assets) = state.assets.as_deref() else {
        return serde_json::Value::Null;
    };
    let id = crate::blocks::effective_block_id(state, pos);
    assets
        .block(id)
        .and_then(|block| block.attributes.as_deref())
        .and_then(|attributes| serde_json::from_str(attributes).ok())
        .unwrap_or(serde_json::Value::Null)
}

fn block_behavior_attributes(
    state: &ServerState,
    pos: (i32, i32, i32),
    behavior: &str,
) -> serde_json::Value {
    let Some(assets) = state.assets.as_deref() else {
        return serde_json::Value::Null;
    };
    let id = crate::blocks::effective_block_id(state, pos);
    assets
        .block(id)
        .and_then(|block| {
            block
                .behaviors
                .iter()
                .find(|candidate| candidate.code.as_deref() == Some(behavior))
        })
        .and_then(|behavior| behavior.attributes.as_deref())
        .and_then(|attributes| serde_json::from_str(attributes).ok())
        .unwrap_or(serde_json::Value::Null)
}

fn variant_parts(state: &ServerState, pos: (i32, i32, i32)) -> Vec<String> {
    block_code(state, pos)
        .split('-')
        .map(str::to_string)
        .collect()
}

fn variant_type(state: &ServerState, pos: (i32, i32, i32)) -> String {
    let parts = variant_parts(state, pos);
    parts
        .get(parts.len().saturating_sub(2))
        .cloned()
        .unwrap_or_default()
}

fn variant_state(state: &ServerState, pos: (i32, i32, i32)) -> String {
    variant_parts(state, pos).last().cloned().unwrap_or_default()
}

fn replace_template(code: &str, type_name: &str, state_name: &str) -> String {
    code.replace("{type}", type_name)
        .replace("{state}", state_name)
}

fn block_id_with_last_part(
    state: &ServerState,
    pos: (i32, i32, i32),
    value: &str,
) -> Option<i32> {
    let mut parts = variant_parts(state, pos);
    *parts.last_mut()? = value.to_string();
    block_id_by_code(state, &parts.join("-"))
}

fn item_id_for_code(state: &ServerState, code: &str, item_class: i32) -> Option<i32> {
    let assets = state.assets.as_deref()?;
    let short = code.rsplit(':').next().unwrap_or(code);
    if item_class == 0 {
        assets
            .block_by_code(code)
            .or_else(|| assets.block_by_code(short))
            .and_then(|block| block.block_id)
    } else {
        assets
            .item_by_code(code)
            .or_else(|| assets.item_by_code(short))
            .and_then(|item| item.item_id)
    }
}

fn json_drop(
    state: &ServerState,
    value: &serde_json::Value,
    pos: (i32, i32, i32),
) -> Option<proto::ItemStack> {
    let code = replace_template(
        value.get("code")?.as_str()?,
        &variant_type(state, pos),
        &variant_state(state, pos),
    );
    let quantity = value
        .get("quantity")
        .and_then(|quantity| quantity.get("avg"))
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(1.0);
    let item_class = match value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("item")
    {
        "block" => 0,
        _ => 1,
    };
    let id = item_id_for_code(state, &code, item_class)?;
    let count = quantity.round().max(1.0) as i32;
    Some(proto::ItemStack {
        item_class: Some(item_class),
        item_id: Some(id),
        stack_size: Some(count),
        attributes: None,
    })
}

fn harvest_drops(
    state: &ServerState,
    pos: (i32, i32, i32),
    classname: &str,
) -> (Vec<proto::ItemStack>, Option<i32>) {
    let mut drops = Vec::new();
    let mut next_block = None;
    if classname == "BerryBush" {
        let properties = block_behavior_attributes(state, pos, "Harvestable");
        if let Some(stack) = properties.get("harvestedStack").and_then(|value| json_drop(state, value, pos)) {
            drops.push(stack);
        }
        if let Some(code) = properties.get("harvestedBlockCode").and_then(serde_json::Value::as_str) {
            let code = replace_template(code, &variant_type(state, pos), &variant_state(state, pos));
            next_block = block_id_by_code(state, &code);
        }
    } else {
        let attributes = block_attributes(state, pos);
        let type_name = variant_type(state, pos);
        let stacks = attributes
            .get("harvestedStacksByType")
            .and_then(|value| value.get(format!("*{type_name}*")))
            .or_else(|| attributes.get("harvestedStacks"))
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        for value in stacks {
            if let Some(stack) = json_drop(state, &value, pos) {
                drops.push(stack);
            }
        }
    }
    (drops, next_block)
}

fn growth_stage_hours(
    state: &ServerState,
    pos: (i32, i32, i32),
    classname: &str,
    stage: i32,
) -> f64 {
    let months = if classname == "WildFruitingBush" {
        let attributes = block_attributes(state, pos);
        let key = match stage {
            0 => "youngStageMonths",
            2 => "floweringStageMonths",
            3 => "ripeningStageMonths",
            4 => "ripeStageMonths",
            _ => "emptyStageMonths",
        };
        attributes
            .get("growthProperties")
            .and_then(|value| value.get(key))
            .and_then(|value| value.get("avg"))
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.98)
    } else {
        0.98
    };
    // Default calendar: 9 days per month, 24 hours per day.
    (months * 9.0 * 24.0).max(1.0)
}

fn temperature_at(state: &ServerState, pos: (i32, i32, i32)) -> f32 {
    let position = crate::world::Position {
        x: pos.0 as f64 + 0.5,
        y: pos.1 as f64 + 0.5,
        z: pos.2 as f64 + 0.5,
        yaw: 0.0,
        pitch: 0.0,
    };
    let (worldgen, _) = crate::survival::climate_at(state, position);
    crate::survival::effective_temperature(
        worldgen,
        state.world.total_seconds(),
        state.config.harsh_winters,
    )
}

fn reset_growth_state(
    state: &ServerState,
    pos: (i32, i32, i32),
    classname: &str,
    stage: i32,
) -> bool {
    let hours = growth_stage_hours(state, pos, classname, stage);
    update_tree(state, pos, |tree| {
        tree_set(tree, "transitionHoursLeft", Attr::Double(hours));
        tree_set(tree, "growthState", Attr::Int(stage));
    })
}

fn advance_growth(state: &ServerState, pos: (i32, i32, i32), classname: &str) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let tree = stored_tree(&station.data());
    let temperature = temperature_at(state, pos);
    let attributes = block_attributes(state, pos);
    let growth = attributes.get("growthProperties");
    let get = |key: &str, default: f32| {
        growth
            .and_then(|value| value.get(key))
            .and_then(serde_json::Value::as_f64)
            .map(|value| value as f32)
            .unwrap_or(default)
    };
    let pause_below = get("pauseGrowthBelowTemperature", -999.0);
    let pause_above = get("pauseGrowthAboveTemperature", 999.0);
    let reset_below = get("resetGrowthBelowTemperature", -999.0);
    let reset_above = get("resetGrowthAboveTemperature", 999.0);
    let dormant_below = get("goDormantBelowTemperature", -999.0);
    let dormant_above = get("leaveDormantAboveTemperature", 999.0);
    if temperature < reset_below || temperature > reset_above {
        if classname == "WildFruitingBush" {
            update_tree(state, pos, |tree| {
                tree_set(tree, "growthState", Attr::Int(1));
            });
        } else if variant_state(state, pos) != "empty" {
            if let Some(next) = block_id_with_last_part(state, pos, "empty") {
                exchange_block(state, pos, next);
            }
        }
        reset_growth_state(state, pos, classname, 1);
        return true;
    }
    let mut stage = tree_int(&tree, "growthState").unwrap_or(1);
    if classname == "BerryBush" {
        stage = match variant_state(state, pos).as_str() {
            "flowering" => 2,
            "ripe" => 4,
            _ => 1,
        };
    }
    if classname == "WildFruitingBush" {
        if (stage == 5 || stage == 1) && temperature < dormant_below {
            stage = 5;
        } else if stage == 5 && temperature > dormant_above {
            stage = 1;
        }
    }
    if temperature < pause_below || temperature > pause_above {
        if stage != 4 {
            update_tree_silent(state, pos, |tree| {
                tree_set(tree, "growthState", Attr::Int(stage));
            });
        }
        return false;
    }
    let mut hours = tree_double(&tree, "transitionHoursLeft").unwrap_or(-1.0);
    if hours < 0.0 {
        hours = growth_stage_hours(state, pos, classname, stage.clamp(0, 5));
    }
    hours -= 0.1 / 3600.0;
    if hours > 0.0 {
        update_tree_silent(state, pos, |tree| {
            tree_set(tree, "transitionHoursLeft", Attr::Double(hours));
            tree_set(tree, "growthState", Attr::Int(stage));
        });
        return false;
    }
    match classname {
        "BerryBush" => {
            let next_state = match variant_state(state, pos).as_str() {
                "empty" => "flowering",
                "flowering" => "ripe",
                _ => "empty",
            };
            if let Some(next) = block_id_with_last_part(state, pos, next_state) {
                exchange_block(state, pos, next);
            }
            let next_stage = match next_state {
                "flowering" => 2,
                "ripe" => 4,
                _ => 1,
            };
            reset_growth_state(state, pos, classname, next_stage);
        }
        _ => {
            let next = if stage == 5 {
                1
            } else {
                (stage % 4) + 1
            };
            reset_growth_state(state, pos, classname, next);
            broadcast(state, pos);
        }
    }
    true
}

fn interact_growth(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    classname: &str,
) -> bool {
    let data_stage = state
        .stations
        .station(pos)
        .map(|station| {
            let data = station.data();
            if classname == "BerryBush" {
                variant_state(state, pos)
            } else {
                tree_int(&decode_tree(&data.extra), "growthState")
                    .unwrap_or(1)
                    .to_string()
            }
        })
        .unwrap_or_default();
    let ripe = if classname == "BerryBush" {
        data_stage == "ripe"
    } else {
        data_stage == "4"
    };
    if !ripe {
        // Legacy `BlockBerryBush.OnBlockInteractStart`: shears prune the mesh.
        if classname == "BerryBush" && crate::session::held_tool(state, player) == Some(7) {
            update_tree(state, pos, |tree| {
                tree_set(tree, "pruned", Attr::Bool(true));
                tree_set(
                    tree,
                    "lastPrunedTotalDays",
                    Attr::Double(state.world.total_seconds() as f64 / 86400.0),
                );
            });
            broadcast(state, pos);
            return true;
        }
        return false;
    }
    let (drops, next_block) = harvest_drops(state, pos, classname);
    for stack in drops {
        give_or_drop(state, player, stack, pos);
    }
    if let Some(next) = next_block {
        exchange_block(state, pos, next);
    }
    update_tree(state, pos, |tree| {
        tree_set(tree, "growthState", Attr::Int(1));
        tree_set(
            tree,
            "transitionHoursLeft",
            Attr::Double(growth_stage_hours(state, pos, classname, 1)),
        );
    });
    state.stations.with_station_data(pos, |data| data.dirty = true);
    broadcast(state, pos);
    true
}

// ---------------------------------------------------------------------------
// Beehives and skeps
// ---------------------------------------------------------------------------

fn step_beehive(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let tree = stored_tree(&station.data());
    let hours = state.world.total_seconds() as f64 / 3600.0;
    let temperature = temperature_at(state, pos);
    let wild = tree_int(&tree, "isWildHive").unwrap_or(0) != 0;
    let mut harvestable = tree_int(&tree, "harvestable").unwrap_or(0) != 0;
    let mut ready_at = tree_double(&tree, "harvestableAtTotalHours").unwrap_or(0.0);
    let last_check = tree_double(&tree, "lastCheckedAtTotalHours").unwrap_or(hours);
    let elapsed = (hours - last_check).max(0.0);
    if ready_at <= 0.0 {
        ready_at = hours + 12.0 * (3.0 + (pos.0.rem_euclid(8) as f64) / 8.0);
    }
    if temperature <= 0.0 {
        ready_at += elapsed;
    }
    if temperature <= -10.0 {
        ready_at = hours + 12.0 * (3.0 + (pos.2.rem_euclid(8) as f64) / 8.0);
    }
    let became_harvestable = !wild && !harvestable && hours > ready_at;
    if became_harvestable {
        harvestable = true;
    }
    update_tree_silent(state, pos, |tree| {
        tree_set(tree, "harvestable", Attr::Int(i32::from(harvestable)));
        tree_set(tree, "harvestableAtTotalHours", Attr::Double(ready_at));
        tree_set(tree, "lastCheckedAtTotalHours", Attr::Double(hours));
    });
    if became_harvestable {
        broadcast(state, pos);
    }
    became_harvestable
}

fn interact_beehive(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    classname: &str,
) -> bool {
    if classname != "Beehive" {
        return false;
    }
    let code = block_code(state, pos);
    if !code.starts_with("skep-") {
        return false;
    }
    let held = player.inventory().active_stack().cloned();
    let held_honeycomb = held
        .as_ref()
        .and_then(|stack| held_item_code(state, stack))
        .is_some_and(|code| code.starts_with("honeycomb"));
    if player.game_mode() == 2 && held_honeycomb {
        update_tree(state, pos, |tree| {
            tree_set(tree, "harvestable", Attr::Int(1));
        });
        broadcast(state, pos);
        return true;
    }
    let harvestable = state
        .stations
        .station(pos)
        .map(|station| tree_int(&stored_tree(&station.data()), "harvestable").unwrap_or(0) != 0)
        .unwrap_or(false);
    let material = code
        .split('-')
        .nth(1)
        .unwrap_or("reed");
    let pickup = format!("skep-{material}-populated-east");
    let pickup = if code.contains("-empty-") {
        format!("skep-{material}-empty-east")
    } else {
        pickup
    };
    let Some(block_id) = block_id_by_code(state, &pickup) else {
        return false;
    };
    let mut stack = proto::ItemStack {
        item_class: Some(0),
        item_id: Some(block_id),
        stack_size: Some(1),
        attributes: None,
    };
    if harvestable {
        let mut tree = Tree::new();
        tree.push(("harvestable".to_string(), Attr::Bool(true)));
        stack.attributes = Some(treeattr::encode(&tree));
    }
    // `BlockSkep.OnBlockInteractStart` gives the block item first; only pick
    // the skep up when the player has room.
    if !crate::session::give_station_stack(state, player, stack) {
        return false;
    }
    crate::session::persist_inventory(state, player);
    crate::session::queue_inventory_kind(state, player, "hotbar");
    state.stations.remove(pos);
    state.world.set_block(pos, 0);
    state.world.broadcast_block_edit(pos, 0, None);
    true
}

/// Break drops that differ from the block JSON. Skeps without harvestable
/// honey only return the empty skep item, never the honeycomb drops.
pub fn block_break_drops(
    state: &ServerState,
    pos: (i32, i32, i32),
) -> Option<Vec<proto::ItemStack>> {
    let code = block_code(state, pos);
    if code.starts_with("skep-") {
        let station = state.stations.station(pos);
        let harvestable = station
            .as_ref()
            .map(|station| tree_int(&stored_tree(&station.data()), "harvestable").unwrap_or(0) != 0)
            .unwrap_or(false);
        if !harvestable {
            let material = code.split('-').nth(1).unwrap_or("reed");
            let pickup = format!("skep-{material}-empty-east");
            let block_id = block_id_by_code(state, &pickup)?;
            return Some(vec![proto::ItemStack {
                item_class: Some(0),
                item_id: Some(block_id),
                stack_size: Some(1),
                attributes: None,
            }]);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Trough contents
// ---------------------------------------------------------------------------

fn trough_content_config(
    state: &ServerState,
    pos: (i32, i32, i32),
    held: &proto::ItemStack,
) -> Option<(i32, i32)> {
    let attributes = block_attributes(state, pos);
    let configs = attributes
        .get("contentConfig")
        .or_else(|| attributes.get("contentConfigs"))?
        .as_array()?;
    let held_code = held_item_code(state, held)?;
    let short = held_code.rsplit(':').next().unwrap_or(&held_code);
    for config in configs {
        let content = config.get("content")?;
        let code = content.get("code")?.as_str()?;
        let short_content = code.rsplit(':').next().unwrap_or(code);
        let prefix = short_content.trim_end_matches('*');
        if short_content != short && !short.starts_with(prefix) {
            continue;
        }
        let quantity = config
            .get("quantityPerFillLevel")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(1)
            .max(1) as i32;
        let levels = config
            .get("maxFillLevels")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(4)
            .max(1) as i32;
        return Some((quantity, quantity * levels));
    }
    None
}

// ---------------------------------------------------------------------------
// Transient blocks
// ---------------------------------------------------------------------------

fn step_transient(
    state: &ServerState,
    pos: (i32, i32, i32),
    actions: &mut Vec<TransientAction>,
) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let tree = stored_tree(&station.data());
    let attributes = block_attributes(state, pos);
    let Some(props) = attributes.get("transientProps") else {
        return false;
    };
    let temperature = temperature_at(state, pos);
    let mut left = tree_double(&tree, "transitionHoursLeft").unwrap_or(-1.0);
    if left < 0.0 {
        left = props
            .get("inGameHours")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(48.0);
    }
    let condition = props
        .get("condition")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Time");
    if condition == "Temperature" {
        let below = props
            .get("whenBelowTemperature")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(-999.0) as f32;
        let above = props
            .get("whenAboveTemperature")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(999.0) as f32;
        if temperature < below || temperature > above {
            if let Some(code) = props.get("convertTo").and_then(serde_json::Value::as_str) {
                actions.push(TransientAction {
                    pos,
                    code: code.to_string(),
                });
            }
            return true;
        }
    } else {
        let stop_below = props
            .get("stopBelowTemperature")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(-999.0) as f32;
        let reset_below = props
            .get("resetBelowTemperature")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(-999.0) as f32;
        left -= 0.1 / 3600.0;
        if temperature < stop_below {
            left += 0.1 / 3600.0;
        }
        if temperature < reset_below {
            left = props
                .get("inGameHours")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(48.0);
        }
    }
    if left <= 0.0 {
        if let Some(code) = props.get("convertTo").and_then(serde_json::Value::as_str) {
            actions.push(TransientAction {
                pos,
                code: code.to_string(),
            });
        }
        return true;
    }
    update_tree_silent(state, pos, |tree| {
        tree_set(tree, "transitionHoursLeft", Attr::Double(left));
    });
    false
}

struct TransientAction {
    pos: (i32, i32, i32),
    code: String,
}

// ---------------------------------------------------------------------------
// Bomb
// ---------------------------------------------------------------------------

fn held_igniter(state: &ServerState, player: &PlayerHandle) -> bool {
    player
        .inventory()
        .active_stack()
        .and_then(|stack| held_item_code(state, stack))
        .is_some_and(|code| {
            code.contains("firestarter")
                || code.contains("torch")
                || code.contains("match")
                || code.contains("lighter")
        })
}

fn interact_bomb(state: &ServerState, player: &PlayerHandle, pos: (i32, i32, i32)) -> bool {
    if !held_igniter(state, player) {
        return false;
    }
    let lit = state
        .stations
        .station(pos)
        .map(|station| tree_bool(&stored_tree(&station.data()), "lit").unwrap_or(false))
        .unwrap_or(false);
    if lit {
        return true;
    }
    state.stations.with_station_data(pos, |data| {
        let mut tree = decode_tree(&data.extra);
        tree_set(&mut tree, "lit", Attr::Bool(true));
        tree_set(&mut tree, "remainingSeconds", Attr::Float(4.0));
        tree_set(&mut tree, "ignitedByPlayerUid", Attr::Str(player.uid.clone()));
        data.extra = treeattr::encode(&tree);
        data.dirty = true;
    });
    broadcast(state, pos);
    true
}

fn step_bomb(
    state: &ServerState,
    pos: (i32, i32, i32),
    actions: &mut Vec<(i32, i32, i32)>,
) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let tree = stored_tree(&station.data());
    if !tree_bool(&tree, "lit").unwrap_or(false) {
        return false;
    }
    let mut remaining = tree_float(&tree, "remainingSeconds").unwrap_or(0.0);
    remaining -= 0.1;
    if remaining <= 0.0 {
        actions.push(pos);
        return true;
    }
    update_tree_silent(state, pos, |tree| {
        tree_set(tree, "remainingSeconds", Attr::Float(remaining));
    });
    false
}

/// Vanilla `CreateExplosion`: destroy blocks in the blast sphere, drop their
/// contents, and injure entities inside the larger injury radius.
fn explode(state: &ServerState, pos: (i32, i32, i32)) {
    let attributes = block_attributes(state, pos);
    let radius = attributes
        .get("blastRadius")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(4.0) as i32;
    let injure_radius = attributes
        .get("injureRadius")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(8.0);
    let Some(assets) = state.assets.as_deref() else {
        return;
    };
    state.stations.remove(pos);
    state.world.set_block(pos, 0);
    state.world.broadcast_block_edit(pos, 0, None);
    let radius_sq = (radius * radius) as f64;
    for dx in -radius..=radius {
        for dy in -radius..=radius {
            for dz in -radius..=radius {
                if f64::from(dx * dx + dy * dy + dz * dz) > radius_sq {
                    continue;
                }
                let target = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                let id = crate::blocks::effective_block_id(state, target);
                if id <= 0 {
                    continue;
                }
                let Some(block) = assets.block(id) else {
                    continue;
                };
                let resistance = block.resistance.unwrap_or(0);
                if resistance > 999 {
                    continue;
                }
                if block
                    .code
                    .as_deref()
                    .is_some_and(|code| code.starts_with("meta-") || code.contains("bedrock"))
                {
                    continue;
                }
                if state.config.item_drops {
                    for stack in crate::session::block_drop_stacks(state, id) {
                        crate::session::spawn_station_drop(state, stack, target, true);
                    }
                }
                crate::blocks::break_all_decors(state, target);
                state.stations.remove(target);
                state.world.set_block(target, 0);
                state.world.broadcast_block_edit(target, 0, None);
            }
        }
    }
    let center = crate::world::Position {
        x: pos.0 as f64 + 0.5,
        y: pos.1 as f64 + 0.5,
        z: pos.2 as f64 + 0.5,
        yaw: 0.0,
        pitch: 0.0,
    };
    for player in state.world.players() {
        if !player.alive.load(std::sync::atomic::Ordering::Acquire) {
            continue;
        }
        let p = player.position();
        let dx = p.x - center.x;
        let dy = p.y - center.y;
        let dz = p.z - center.z;
        let distance = (dx * dx + dy * dy + dz * dz).sqrt();
        if distance > injure_radius {
            continue;
        }
        let damage = (1.0 - distance / injure_radius) as f32 * 20.0;
        if damage > 0.0 {
            crate::session::apply_environmental_damage(state, &player, "an explosion", damage);
        }
    }
    let ir = injure_radius.ceil() as i32;
    for dx in -ir..=ir {
        for dy in -ir..=ir {
            for dz in -ir..=ir {
                let target = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                let distance = (f64::from(dx * dx + dy * dy + dz * dz)).sqrt();
                if distance <= injure_radius {
                    let damage = ((1.0 - distance / injure_radius) * 20.0) as f32;
                    if damage > 0.0 {
                        state.mobs.damage_in_cuboid(target, damage);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Torch holders and lanterns
// ---------------------------------------------------------------------------

fn block_code_with_part(
    state: &ServerState,
    pos: (i32, i32, i32),
    from: &str,
    to: &str,
) -> Option<i32> {
    let code = block_code(state, pos);
    let mut parts: Vec<&str> = code.split('-').collect();
    let index = parts.iter().position(|part| *part == from)?;
    parts[index] = to;
    block_id_by_code(state, &parts.join("-"))
}

fn interact_torch_holder(state: &ServerState, player: &PlayerHandle, pos: (i32, i32, i32)) -> bool {
    let code = block_code(state, pos);
    if !code.contains("torchholder") {
        return false;
    }
    let empty = code.contains("-empty");
    if empty {
        let held = player
            .inventory()
            .active_stack()
            .and_then(|stack| held_item_code(state, stack))
            .unwrap_or_default();
        if held != "torch-basic-lit-up" {
            return false;
        }
        let Some(filled) = block_code_with_part(state, pos, "empty", "filled") else {
            return false;
        };
        if player.game_mode() != 2 {
            let _ = take_active(player, 1);
            crate::session::persist_inventory(state, player);
            crate::session::queue_inventory_kind(state, player, "hotbar");
        }
        state.world.exchange_block(pos, filled);
        state.world.broadcast_block_edit(pos, filled, None);
        return true;
    }
    let Some(torch) = block_id_by_code(state, "torch-basic-lit-up") else {
        return false;
    };
    let stack = proto::ItemStack {
        item_class: Some(0),
        item_id: Some(torch),
        stack_size: Some(1),
        attributes: None,
    };
    if !crate::session::give_station_stack(state, player, stack) {
        return false;
    }
    crate::session::persist_inventory(state, player);
    crate::session::queue_inventory_kind(state, player, "hotbar");
    if let Some(empty) = block_code_with_part(state, pos, "filled", "empty") {
        state.world.exchange_block(pos, empty);
        state.world.broadcast_block_edit(pos, empty, None);
    }
    true
}

fn interact_lantern(state: &ServerState, player: &PlayerHandle, pos: (i32, i32, i32)) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let held = player.inventory().active_stack().cloned();
    let Some(held) = held else {
        return false;
    };
    let code = held_item_code(state, &held).unwrap_or_default();
    let short = code.rsplit(':').next().unwrap_or(&code);
    if short.starts_with("glass-") && short.contains('-') {
        let color = short
            .split('-')
            .nth(1)
            .unwrap_or("quartz");
        let old_glass = {
            let data = station.data();
            tree_string(&stored_tree(&data), "glass").unwrap_or_else(|| "quartz".to_string())
        };
        if old_glass != color {
            if old_glass != "quartz" && player.game_mode() != 2 {
                if let Some(glass_id) = block_id_by_code(state, &format!("glass-{old_glass}")) {
                    give_or_drop(
                        state,
                        player,
                        proto::ItemStack {
                            item_class: Some(0),
                            item_id: Some(glass_id),
                            stack_size: Some(1),
                            attributes: None,
                        },
                        pos,
                    );
                }
            }
            if player.game_mode() != 2 && color != "quartz" {
                let _ = take_active(player, 1);
                crate::session::persist_inventory(state, player);
                crate::session::queue_inventory_kind(state, player, "hotbar");
            }
            update_tree(state, pos, |tree| {
                tree_set(tree, "glass", Attr::Str(color.to_string()));
            });
            broadcast(state, pos);
        }
        return true;
    }
    if short.starts_with("metalplate-") || short.contains("metalsheet") {
        let lining = {
            let data = station.data();
            tree_string(&stored_tree(&data), "lining").unwrap_or_else(|| "plain".to_string())
        };
        if lining == "plain" {
            let metal = short.rsplit('-').next().unwrap_or("gold").to_string();
            update_tree(state, pos, |tree| {
                tree_set(tree, "lining", Attr::Str(metal));
            });
            if player.game_mode() != 2 {
                let _ = take_active(player, 1);
                crate::session::persist_inventory(state, player);
                crate::session::queue_inventory_kind(state, player, "hotbar");
            }
            broadcast(state, pos);
            return true;
        }
    }
    false
}

/// Block interactions that do not need a simulated block entity.
pub fn try_block_special(state: &ServerState, player: &PlayerHandle, pos: (i32, i32, i32)) -> bool {
    if interact_torch_holder(state, player, pos) {
        return true;
    }
    let class = state
        .stations
        .station(pos)
        .map(|station| station.data().entity_class.clone())
        .unwrap_or_default();
    class == "Lantern" && interact_lantern(state, player, pos)
}

/// Called after a player places a block and its block entity was created.
pub fn on_placed(
    state: &ServerState,
    pos: (i32, i32, i32),
    held: Option<&proto::ItemStack>,
) {
    let Some(station) = state.stations.station(pos) else {
        return;
    };
    let classname = station.data().entity_class.clone();
    match classname.as_str() {
        "Tapestry" => {
            let Some((kind, preserve_type, preserve)) = held.and_then(|stack| {
                let tree = treeattr::decode(stack.attributes.as_deref()?).ok()?.0;
                Some((
                    tree_string(&tree, "type")?,
                    tree_bool(&tree, "preserveType").unwrap_or(false),
                    tree_bool(&tree, "preserve").unwrap_or(false),
                ))
            }) else {
                return;
            };
            update_tree(state, pos, |tree| {
                tree_set(tree, "type", Attr::Str(kind));
                tree_set(tree, "preserveType", Attr::Bool(preserve_type));
                tree_set(tree, "preserve", Attr::Bool(preserve));
            });
        }
        "Beehive" => {
            let harvestable = held
                .and_then(|stack| {
                    let tree = treeattr::decode(stack.attributes.as_deref()?).ok()?.0;
                    tree_bool(&tree, "harvestable")
                })
                .unwrap_or(false);
            update_tree(state, pos, |tree| {
                tree_set(tree, "harvestable", Attr::Int(i32::from(harvestable)));
            });
        }
        "Lantern" => {
            let attrs = held.and_then(|stack| {
                let tree = treeattr::decode(stack.attributes.as_deref()?).ok()?.0;
                Some(tree)
            });
            if let Some(attrs) = attrs {
                update_tree(state, pos, |tree| {
                    for key in ["material", "lining", "glass"] {
                        if let Some(value) = tree_string(&attrs, key) {
                            tree_set(tree, key, Attr::Str(value));
                        }
                    }
                });
            }
        }
        _ => {}
    }
    broadcast(state, pos);
}

// ---------------------------------------------------------------------------
// Fruit press
// ---------------------------------------------------------------------------

fn juice_props(
    state: &ServerState,
    stack: &proto::ItemStack,
) -> Option<(f64, String, String)> {
    let attributes = state
        .assets
        .as_deref()
        .and_then(|assets| crate::food::collectible_attributes(assets, stack))?;
    let value = attributes
        .get("juiceableProperties")
        .or_else(|| {
            attributes
                .get("juiceablePropertiesByType")
                .and_then(|value| value.get("*").or_else(|| Some(value.as_object()?.values().next()?)))
        })?;
    let litres = value
        .get("litresPerItem")
        .and_then(serde_json::Value::as_f64)?;
    let pressed = value
        .get("pressedStack")
        .and_then(|value| value.get("code"))
        .and_then(serde_json::Value::as_str)?
        .to_string();
    let liquid = value
        .get("liquidStack")
        .and_then(|value| value.get("code"))
        .and_then(serde_json::Value::as_str)?
        .to_string();
    let fruit = held_item_code(state, stack)
        .and_then(|code| code.rsplit('-').next().map(str::to_string))
        .unwrap_or_default();
    let replace = |code: &str| {
        code.replace("{fruit}", &fruit)
            .replace("{type}", &fruit)
    };
    Some((litres, replace(&pressed), replace(&liquid)))
}

fn set_mash_litres(stack: &mut proto::ItemStack, left: f64, transferred: f64) {
    let mut tree = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok())
        .map(|(tree, _)| tree)
        .unwrap_or_default();
    tree_set(&mut tree, "juiceableLitresLeft", Attr::Double(left));
    tree_set(
        &mut tree,
        "juiceableLitresTransfered",
        Attr::Double(transferred),
    );
    stack.attributes = Some(treeattr::encode(&tree));
}

fn mash_litres(stack: &proto::ItemStack) -> (f64, f64) {
    let tree = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok())
        .map(|(tree, _)| tree)
        .unwrap_or_default();
    (
        tree_double(&tree, "juiceableLitresLeft").unwrap_or(0.0),
        tree_double(&tree, "juiceableLitresTransfered").unwrap_or(0.0),
    )
}

fn interact_fruit_press(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    section: Option<i32>,
) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let section = section.unwrap_or(0);
    let inventory = station.data().inventory.clone();
    let held = player.inventory().active_stack().cloned();
    if section == 0 {
        if held.is_none() {
            let Some(bucket) = inventory.get(1).and_then(Option::clone) else {
                return false;
            };
            state.stations.set_inventory_slot(pos, 1, None);
            give_or_drop(state, player, bucket, pos);
            broadcast(state, pos);
            return true;
        }
        let Some(held) = held else {
            return false;
        };
        let code = held_item_code(state, &held).unwrap_or_default();
        let liquid_container = code.contains("bucket")
            || code.contains("jug")
            || code.contains("claypot")
            || code.contains("bowl");
        if liquid_container && inventory.get(1).is_none_or(Option::is_none) {
            let mut one = held;
            one.stack_size = Some(1);
            state.stations.set_inventory_slot(pos, 1, Some(one));
            if player.game_mode() != 2 {
                let _ = take_active(player, 1);
                crate::session::persist_inventory(state, player);
                crate::session::queue_inventory_kind(state, player, "hotbar");
            }
            broadcast(state, pos);
            return true;
        }
        return false;
    }
    if section == 1 {
        if let Some(held) = held {
            if let Some((litres, pressed_code, liquid_code)) = juice_props(state, &held) {
                let Some(pressed_id) = item_id_for_code(state, &pressed_code, 1) else {
                    return false;
                };
                let mut mash = proto::ItemStack {
                    item_class: Some(1),
                    item_id: Some(pressed_id),
                    stack_size: Some(1),
                    attributes: None,
                };
                let amount = held.stack_size.unwrap_or(0).min(if player.shift_key() { 1 } else { 4 });
                if amount <= 0 {
                    return false;
                }
                let existing = inventory.get(0).and_then(Option::clone);
                if let Some(existing) = existing {
                    if existing.item_id != Some(pressed_id) {
                        return false;
                    }
                    let (left, transferred) = mash_litres(&existing);
                    set_mash_litres(&mut mash, left + litres * f64::from(amount), transferred);
                } else {
                    set_mash_litres(&mut mash, litres * f64::from(amount), 0.0);
                }
                state.stations.set_inventory_slot(pos, 0, Some(mash));
                update_tree(state, pos, |tree| {
                    tree_set(tree, "juiceLiquidCode", Attr::Str(liquid_code));
                });
                if player.game_mode() != 2 {
                    let _ = take_active(player, amount);
                    crate::session::persist_inventory(state, player);
                    crate::session::queue_inventory_kind(state, player, "hotbar");
                }
                broadcast(state, pos);
                return true;
            }
        }
        if let Some(mash) = inventory.get(0).and_then(Option::clone) {
            state.stations.set_inventory_slot(pos, 0, None);
            give_or_drop(state, player, mash, pos);
            broadcast(state, pos);
            return true;
        }
        return false;
    }
    // Screw: start pressing when there is mash and a bucket.
    let Some(mash) = inventory.get(0).and_then(Option::clone) else {
        return false;
    };
    let (left, _) = mash_litres(&mash);
    if left <= 0.0 {
        return false;
    }
    update_tree(state, pos, |tree| {
        tree_set(tree, "pressed", Attr::Bool(true));
        tree_set(tree, "progress", Attr::Double(0.0));
        tree_set(tree, "squeezeRel", Attr::Double(0.0));
    });
    broadcast(state, pos);
    true
}

fn step_fruit_press(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let (tree, mut inventory) = {
        let data = station.data();
        (stored_tree(&data), data.inventory.clone())
    };
    if !tree_bool(&tree, "pressed").unwrap_or(false) {
        return false;
    }
    let Some(mash) = inventory.get(0).and_then(Option::clone) else {
        update_tree(state, pos, |tree| {
            tree_set(tree, "pressed", Attr::Bool(false));
        });
        return true;
    };
    let (left, transferred) = mash_litres(&mash);
    if left <= 0.0 {
        update_tree(state, pos, |tree| {
            tree_set(tree, "pressed", Attr::Bool(false));
        });
        return true;
    }
    let Some(bucket) = inventory.get(1).and_then(Option::clone) else {
        return false;
    };
    let Some(liquid_code) = tree_string(&tree, "juiceLiquidCode") else {
        return false;
    };
    let Some(liquid_id) = item_id_for_code(state, &liquid_code, 1) else {
        return false;
    };
    let transfer = left.min(0.05);
    let new_left = left - transfer;
    let new_transferred = transferred + transfer;
    let mut mash = mash;
    set_mash_litres(&mut mash, new_left, new_transferred);
    let content = proto::ItemStack {
        item_class: Some(1),
        item_id: Some(liquid_id),
        stack_size: Some((new_transferred / 0.1).floor().max(1.0) as i32),
        attributes: None,
    };
    let mut bucket = bucket;
    crate::session::set_stack_liquid_content(&mut bucket, Some(content));
    inventory[0] = Some(mash);
    inventory[1] = Some(bucket);
    state.stations.with_station_data(pos, |data| {
        data.inventory = inventory;
        data.dirty = true;
    });
    update_tree(state, pos, |tree| {
        tree_set(tree, "progress", Attr::Double(0.5));
        tree_set(tree, "squeezeRel", Attr::Double(0.5));
        if new_left <= 0.0 {
            tree_set(tree, "pressed", Attr::Bool(false));
            tree_set(tree, "squeezeRel", Attr::Double(1.0));
        }
    });
    true
}

// ---------------------------------------------------------------------------
// Entry points (continued)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Base return teleporter
// ---------------------------------------------------------------------------

fn interact_base_return(state: &ServerState, player: &PlayerHandle, pos: (i32, i32, i32)) -> bool {
    let _ = player;
    let activated = state
        .stations
        .station(pos)
        .map(|station| tree_bool(&stored_tree(&station.data()), "activated").unwrap_or(false))
        .unwrap_or(false);
    update_tree(state, pos, |tree| {
        tree_set(tree, "activated", Attr::Bool(!activated));
        if activated {
            tree_set(tree, "spinup", Attr::Double(0.0));
        }
    });
    broadcast(state, pos);
    true
}

fn step_base_return(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let Some(station) = state.stations.station(pos) else {
        return false;
    };
    let tree = stored_tree(&station.data());
    if !tree_bool(&tree, "activated").unwrap_or(false) {
        return false;
    }
    let mut spinup = tree_double(&tree, "spinup").unwrap_or(0.0);
    spinup += 0.1;
    if spinup <= 5.0 {
        update_tree_silent(state, pos, |tree| {
            tree_set(tree, "spinup", Attr::Double(spinup));
        });
        return false;
    }
    let center = crate::world::Position {
        x: pos.0 as f64 + 0.5,
        y: pos.1 as f64 + 0.5,
        z: pos.2 as f64 + 0.5,
        yaw: 0.0,
        pitch: 0.0,
    };
    let mut nearest: Option<(f64, std::sync::Arc<PlayerHandle>)> = None;
    for player in state.world.players() {
        let p = player.position();
        let distance = ((p.x - center.x).powi(2)
            + (p.y - center.y).powi(2)
            + (p.z - center.z).powi(2))
        .sqrt();
        if distance < 5.0 && nearest.as_ref().is_none_or(|(best, _)| distance < *best) {
            nearest = Some((distance, std::sync::Arc::clone(&player)));
        }
    }
    if let Some((_, player)) = nearest {
        if let Some(spawn) = state.world.player_spawn(&player.uid) {
            crate::session::teleport_player(state, &player, spawn);
        }
    }
    if let Some(next) = block_id_by_code(state, "basereturnteleporter-fried") {
        state.stations.remove(pos);
        state.world.set_block(pos, next);
        state.world.broadcast_block_edit(pos, next, None);
        let _ = crate::session::ensure_station_for_block(state, pos);
    }
    true
}
