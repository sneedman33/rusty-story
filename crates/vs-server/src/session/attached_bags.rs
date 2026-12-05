//! Containers attached to entities (boat chests and crates, saddlebags):
//! vanilla `CollectibleBehaviorHeldBag`, `CollectibleBehaviorBoatableCrate`,
//! `CollectibleBehaviorBoatableGenericTypedContainer` and the
//! `AttachedContainerWorkspace` that exposes the bag contents as the
//! `mountedbaginv-{slot}-{entityId}` inventory.

use super::*;

pub(super) const BAG_INVENTORY_PREFIX: &str = "mountedbaginv-";
/// `CollectibleBehaviorHeldBag.PacketIdBitShift`.
const PACKET_ID_BIT_SHIFT: i32 = 11;
/// `AttachedContainerWorkspace.EntityClientPacketId.OpenAttachedInventory`.
const OPEN_ATTACHED_INVENTORY: i32 = 1001;
/// `GlobalConstants.DefaultBuildSound`.
const DEFAULT_BUILD_SOUND: &str = "sounds/player/build";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BagKind {
    Held,
    Crate,
    TypedContainer,
}

/// The `IHeldBag` collectible behaviour of a stack, if any.
pub(super) fn bag_kind(state: &ServerState, stack: &proto::ItemStack) -> Option<BagKind> {
    let assets = state.assets.as_deref()?;
    let id = stack.item_id?;
    let behaviors = match stack.item_class {
        Some(0) => &assets.block(id)?.behaviors,
        _ => &assets.item(id)?.behaviors,
    };
    behaviors.iter().find_map(|behavior| {
        match behavior.code.as_deref()?.trim_start_matches("game:") {
            "HeldBag" | "GroundStoredHeldBag" => Some(BagKind::Held),
            "BoatableCrate" => Some(BagKind::Crate),
            "BoatableGenericTypedContainer" => Some(BagKind::TypedContainer),
            _ => None,
        }
    })
}

fn static_json(state: &ServerState, stack: &proto::ItemStack) -> Option<serde_json::Value> {
    item_static_attributes(state, stack).and_then(|text| serde_json::from_str(text).ok())
}

fn stack_has_attribute(stack: &proto::ItemStack, key: &str) -> bool {
    decode_stack_attributes(stack)
        .map(|tree| tree.iter().any(|(existing, _)| existing == key))
        .unwrap_or(false)
}

/// `IHeldBag.GetQuantitySlots`.
pub(super) fn bag_quantity_slots(state: &ServerState, stack: &proto::ItemStack) -> usize {
    let Some(kind) = bag_kind(state, stack) else {
        return 0;
    };
    let json = static_json(state, stack).unwrap_or(serde_json::Value::Null);
    let count = match kind {
        BagKind::Held => json
            .get("backpack")
            .and_then(|backpack| backpack.get("quantitySlots"))
            .and_then(serde_json::Value::as_i64),
        BagKind::Crate => {
            let is_crate = stack.item_class == Some(0)
                && state
                    .assets
                    .as_deref()
                    .and_then(|assets| assets.block(stack.item_id.unwrap_or(0)))
                    .is_some_and(|block| block.blockclass.as_deref() == Some("BlockCrate"));
            if !is_crate {
                return 0;
            }
            let type_name = stack_string_attribute(stack, "type").or_else(|| {
                json.get("defaultType")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            });
            type_name.and_then(|type_name| {
                json.get("properties")
                    .and_then(|props| crate::stations::typed_property(props, &type_name))
                    .and_then(|props| props.get("quantitySlots"))
                    .and_then(serde_json::Value::as_i64)
            })
        }
        BagKind::TypedContainer => {
            if stack_has_attribute(stack, "animalSerialized") {
                return 0;
            }
            let type_name = stack_string_attribute(stack, "type").or_else(|| {
                json.get("defaultType")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            });
            type_name.and_then(|type_name| {
                json.get("quantitySlots")
                    .and_then(|slots| slots.get(&type_name))
                    .and_then(serde_json::Value::as_i64)
            })
        }
    };
    count.unwrap_or(0).max(0) as usize
}

/// `BagInventory` contents of one attached bag stack.
pub(super) fn bag_contents(state: &ServerState, bag: &proto::ItemStack) -> Vec<Option<proto::ItemStack>> {
    let mut out = vec![None; bag_quantity_slots(state, bag)];
    let Ok(tree) = decode_stack_attributes(bag) else {
        return out;
    };
    let Some((_, treeattr::Attr::Tree(backpack))) = tree.iter().find(|(key, _)| key == "backpack")
    else {
        return out;
    };
    let Some((_, treeattr::Attr::Tree(slots))) = backpack.iter().find(|(key, _)| key == "slots")
    else {
        return out;
    };
    for (key, value) in slots {
        let Some(index) = key
            .strip_prefix("slot-")
            .and_then(|index| index.parse::<usize>().ok())
        else {
            continue;
        };
        if let (Some(slot), treeattr::Attr::ItemStack(Some(stack))) = (out.get_mut(index), value) {
            if stack.id != 0 && stack.size > 0 {
                *slot = Some(item_stack_from_attr(stack));
            }
        }
    }
    out
}

/// `BagInventory.SaveSlotIntoBag` for every slot.
pub(super) fn store_bag_contents(bag: &mut proto::ItemStack, contents: &[Option<proto::ItemStack>]) {
    let mut tree = decode_stack_attributes(bag).unwrap_or_default();
    let backpack = ensure_tree_child(&mut tree, "backpack");
    let slots = ensure_tree_child(backpack, "slots");
    for (index, stack) in contents.iter().enumerate() {
        let key = format!("slot-{index}");
        let value = treeattr::Attr::ItemStack(
            normalize_stack(stack.clone()).map(|stack| item_stack_attr_from_proto(&stack)),
        );
        match slots.iter_mut().find(|(existing, _)| *existing == key) {
            Some(entry) => entry.1 = value,
            None => slots.push((key, value)),
        }
    }
    bag.attributes = Some(treeattr::encode(&tree));
}

pub(super) fn bag_inventory_id(slot: usize, entity_id: i64) -> String {
    format!("{BAG_INVENTORY_PREFIX}{slot}-{entity_id}")
}

pub(super) fn parse_bag_inventory_id(id: &str) -> Option<(usize, i64)> {
    let (slot, entity) = id.strip_prefix(BAG_INVENTORY_PREFIX)?.split_once('-')?;
    Some((slot.parse().ok()?, entity.parse().ok()?))
}

fn attached_stack(state: &ServerState, entity_id: i64, slot: usize) -> Option<proto::ItemStack> {
    if state.generic.position(entity_id).is_some() {
        state.generic.wearable_at(entity_id, slot)
    } else {
        state.mobs.wearable_at(entity_id, slot)
    }
}

fn store_attached_stack(
    state: &ServerState,
    entity_id: i64,
    slot: usize,
    stack: Option<proto::ItemStack>,
) -> bool {
    if state.generic.position(entity_id).is_some() {
        state.generic.set_wearable_at(entity_id, slot, stack)
    } else {
        state.mobs.set_wearable_at(entity_id, slot, stack)
    }
}

/// The wearable slot a clicked selection box refers to.
pub(super) fn slot_for_selection(state: &ServerState, entity_id: i64, selection: i32) -> Option<usize> {
    if state.generic.position(entity_id).is_some() {
        state.generic.boat_wearable_slot_for_selection(entity_id, selection)
    } else {
        state.mobs.wearable_slot_for_selection(entity_id, selection)
    }
}

/// `Entity.IsInInteractionRangeOf`: eye to selection box within
/// `PickingRange + 0.25`.
fn in_pick_range(state: &ServerState, player: &PlayerHandle, entity_id: i64) -> bool {
    let (position, hitbox) = if let Some(position) = state.generic.position(entity_id) {
        (position, state.generic.hitbox(entity_id))
    } else if let Some(position) = state.mobs.position(entity_id) {
        (position, state.mobs.hitbox(entity_id))
    } else {
        return false;
    };
    let (length, height) = hitbox.unwrap_or((1.0, 1.0));
    let half = length / 2.0;
    let from = player.position();
    let eye_y = from.y + crate::projectiles::PLAYER_EYE_HEIGHT;
    let dx = from.x - from.x.clamp(position.x - half, position.x + half);
    let dy = eye_y - eye_y.clamp(position.y, position.y + height);
    let dz = from.z - from.z.clamp(position.z - half, position.z + half);
    let range = f64::from(player.picking_range()) / 64.0 + 0.25;
    dx * dx + dy * dy + dz * dz <= range * range
}

impl ServerState {
    pub(super) fn set_attached_bag_open(&self, client_id: i32, entity_id: i64, slot: usize, open: bool) {
        let mut bags = self.open_attached_bags.lock().expect("open attached bags lock");
        let entries = bags.entry(client_id).or_default();
        if open {
            if !entries.contains(&(entity_id, slot)) {
                entries.push((entity_id, slot));
            }
        } else {
            entries.retain(|entry| *entry != (entity_id, slot));
        }
        if entries.is_empty() {
            bags.remove(&client_id);
        }
    }

    pub(super) fn attached_bag_is_open(&self, client_id: i32, entity_id: i64, slot: usize) -> bool {
        self.open_attached_bags
            .lock()
            .expect("open attached bags lock")
            .get(&client_id)
            .is_some_and(|entries| entries.contains(&(entity_id, slot)))
    }

    pub(super) fn open_attached_bags_of(&self, client_id: i32) -> Vec<(i64, usize)> {
        self.open_attached_bags
            .lock()
            .expect("open attached bags lock")
            .get(&client_id)
            .cloned()
            .unwrap_or_default()
    }

    pub(super) fn forget_open_attached_bags(&self, client_id: i32) {
        self.open_attached_bags
            .lock()
            .expect("open attached bags lock")
            .remove(&client_id);
    }

    fn attached_bag_openers(&self, entity_id: i64, slot: usize) -> Vec<i32> {
        self.open_attached_bags
            .lock()
            .expect("open attached bags lock")
            .iter()
            .filter(|(_, entries)| entries.contains(&(entity_id, slot)))
            .map(|(client_id, _)| *client_id)
            .collect()
    }

    /// `AttachedContainerWorkspace.OnDespawn` / `OnDetached`: every player
    /// forgets the inventory. `slot = None` closes all bags of the entity.
    pub(super) fn close_attached_bags(&self, entity_id: i64, slot: Option<usize>) {
        let mut bags = self.open_attached_bags.lock().expect("open attached bags lock");
        for entries in bags.values_mut() {
            entries.retain(|(entity, index)| {
                *entity != entity_id || slot.is_some_and(|slot| slot != *index)
            });
        }
        bags.retain(|_, entries| !entries.is_empty());
    }
}

fn read_bag_slot(state: &ServerState, entity_id: i64, slot: usize, index: usize) -> Option<Option<proto::ItemStack>> {
    let bag = attached_stack(state, entity_id, slot)?;
    bag_contents(state, &bag).get(index).cloned()
}

fn write_bag_slot(
    state: &ServerState,
    entity_id: i64,
    slot: usize,
    index: usize,
    stack: Option<proto::ItemStack>,
) -> bool {
    let Some(mut bag) = attached_stack(state, entity_id, slot) else {
        return false;
    };
    let mut contents = bag_contents(state, &bag);
    let Some(entry) = contents.get_mut(index) else {
        return false;
    };
    *entry = normalize_stack(stack);
    store_bag_contents(&mut bag, &contents);
    store_attached_stack(state, entity_id, slot, Some(bag))
}

/// `ItemSlotBagContent.CanHold`: the bag's storage flags and
/// `ItemSlotSurvival`'s "no full bags" rule.
fn bag_slot_can_hold(state: &ServerState, bag: &proto::ItemStack, stack: &proto::ItemStack) -> bool {
    item_storage_flags(state, stack) & bag_storage_flags(state, bag) != 0 && held_bag_is_empty(stack)
}

/// One side of an inventory operation touching an attached bag.
#[derive(Debug, Clone)]
enum SlotRef {
    Bag { entity_id: i64, slot: usize, index: usize },
    Player { kind: String, index: i32 },
}

impl SlotRef {
    fn read(&self, state: &ServerState, player: &PlayerHandle) -> Option<proto::ItemStack> {
        match self {
            SlotRef::Bag { entity_id, slot, index } => {
                read_bag_slot(state, *entity_id, *slot, *index).flatten()
            }
            SlotRef::Player { kind, index } => player
                .with_inventory(|inventory| slot_stack(state, inventory, kind, *index)),
        }
    }

    fn write(&self, state: &ServerState, player: &PlayerHandle, stack: Option<proto::ItemStack>) {
        match self {
            SlotRef::Bag { entity_id, slot, index } => {
                write_bag_slot(state, *entity_id, *slot, *index, stack);
            }
            SlotRef::Player { kind, index } => player.with_inventory(|inventory| {
                set_slot(state, inventory, kind, *index, normalize_stack(stack));
            }),
        }
    }

    fn can_hold(&self, state: &ServerState, player: &PlayerHandle, stack: &proto::ItemStack) -> bool {
        match self {
            SlotRef::Bag { entity_id, slot, .. } => attached_stack(state, *entity_id, *slot)
                .is_some_and(|bag| bag_slot_can_hold(state, &bag, stack)),
            SlotRef::Player { kind, index } => {
                let inventory = player.inventory();
                slot_exists(state, &inventory, kind, *index)
                    && slot_accepts_stack(state, &inventory, kind, *index, stack)
            }
        }
    }

    fn max_stack(&self, state: &ServerState, stack: &proto::ItemStack) -> i32 {
        match self {
            SlotRef::Bag { .. } => max_stack_size(state, stack),
            SlotRef::Player { kind, index } => slot_max_stack(state, kind, *index, stack),
        }
    }
}

/// Resolve an inventory id that a player may act on: one of their own
/// inventories or an attached bag they have open.
fn resolve_slot(state: &ServerState, player: &PlayerHandle, id: Option<&str>, index: i32) -> Option<SlotRef> {
    let id = id?;
    if let Some((slot, entity_id)) = parse_bag_inventory_id(id) {
        if !state.attached_bag_is_open(player.client_id, entity_id, slot) {
            return None;
        }
        let index = usize::try_from(index).ok()?;
        read_bag_slot(state, entity_id, slot, index)?;
        return Some(SlotRef::Bag { entity_id, slot, index });
    }
    let kind = inventory_kind(Some(id), &player.uid)?;
    if matches!(kind, "creative" | "ground") {
        return None;
    }
    Some(SlotRef::Player { kind: kind.to_string(), index })
}

/// `ItemSlot.TryPutInto(sink, quantity)`: move up to `quantity` from
/// `source` into `sink`. Returns the moved amount.
fn try_put_into(
    state: &ServerState,
    player: &PlayerHandle,
    source: &SlotRef,
    sink: &SlotRef,
    quantity: i32,
) -> i32 {
    let Some(mut from) = source.read(state, player) else {
        return 0;
    };
    let size = from.stack_size.unwrap_or(0);
    let quantity = quantity.min(size);
    if quantity <= 0 || !sink.can_hold(state, player, &from) {
        return 0;
    }
    let moved = match sink.read(state, player) {
        None => {
            let moved = quantity.min(sink.max_stack(state, &from));
            let mut placed = from.clone();
            placed.stack_size = Some(moved);
            sink.write(state, player, Some(placed));
            moved
        }
        Some(mut existing) if same_stack(&existing, &from) => {
            let room = (sink.max_stack(state, &existing) - existing.stack_size.unwrap_or(0)).max(0);
            let moved = room.min(quantity);
            if moved > 0 {
                existing.stack_size = Some(existing.stack_size.unwrap_or(0) + moved);
                sink.write(state, player, Some(existing));
            }
            moved
        }
        Some(_) => 0,
    };
    if moved > 0 {
        from.stack_size = Some(size - moved);
        source.write(state, player, normalize_stack(Some(from)));
    }
    moved
}

/// `ItemSlot.TryFlipWith`.
fn try_flip(state: &ServerState, player: &PlayerHandle, a: &SlotRef, b: &SlotRef) -> bool {
    let a_stack = a.read(state, player);
    let b_stack = b.read(state, player);
    let fits = |slot: &SlotRef, stack: &Option<proto::ItemStack>| {
        stack.as_ref().is_none_or(|stack| {
            slot.can_hold(state, player, stack)
                && stack.stack_size.unwrap_or(0) <= slot.max_stack(state, stack)
        })
    };
    if !fits(a, &b_stack) || !fits(b, &a_stack) {
        return false;
    }
    a.write(state, player, b_stack);
    b.write(state, player, a_stack);
    true
}

fn mouse_ref() -> SlotRef {
    SlotRef::Player { kind: "mouse".to_string(), index: 0 }
}

/// `ItemSlot.ActivateSlot` on a bag slot, with the mouse slot as source.
fn activate_bag_slot(state: &ServerState, player: &PlayerHandle, target: &SlotRef, activate: &proto::ActivateInventorySlot) {
    let mouse = mouse_ref();
    if activate.modifiers.unwrap_or(0) & 2 != 0 {
        // `InventoryBase.ActivateSlot` shift-click: `TryTransferAway` into
        // the player's own inventories.
        if let Some(stack) = target.read(state, player) {
            let leftover = player.with_inventory(|inventory| add_to_inventory(state, inventory, stack));
            target.write(state, player, leftover);
        }
        return;
    }
    let mouse_stack = mouse.read(state, player);
    let target_stack = target.read(state, player);
    match activate.mouse_button.unwrap_or(0) {
        // Middle click: creative copy at max stack size.
        1 => {
            if player.game_mode() == 2 {
                if let Some(mut stack) = target_stack {
                    stack.stack_size = Some(max_stack_size(state, &stack));
                    mouse.write(state, player, Some(stack));
                }
            }
        }
        // Right click.
        2 => match (mouse_stack, target_stack) {
            (Some(_), None) => {
                try_put_into(state, player, &mouse, target, 1);
            }
            (None, Some(existing)) => {
                let half = (existing.stack_size.unwrap_or(0) + 1) / 2;
                try_put_into(state, player, target, &mouse, half);
            }
            (Some(_), Some(_)) => {
                if try_put_into(state, player, &mouse, target, 1) == 0 {
                    try_flip(state, player, target, &mouse);
                }
            }
            (None, None) => {}
        },
        // Mouse wheel.
        13 => {
            if activate.dir.unwrap_or(0) > 0 {
                try_put_into(state, player, &mouse, target, 1);
            } else {
                try_put_into(state, player, target, &mouse, 1);
            }
        }
        // Left click.
        _ => match (mouse_stack, target_stack) {
            (Some(held), None) => {
                try_put_into(state, player, &mouse, target, held.stack_size.unwrap_or(0));
            }
            (None, Some(existing)) => {
                try_put_into(state, player, target, &mouse, existing.stack_size.unwrap_or(0));
            }
            (Some(held), Some(existing)) => {
                let mergeable = same_stack(&held, &existing)
                    && existing.stack_size.unwrap_or(0) < target.max_stack(state, &existing);
                if mergeable {
                    try_put_into(state, player, &mouse, target, held.stack_size.unwrap_or(0));
                } else {
                    try_flip(state, player, target, &mouse);
                }
            }
            (None, None) => {}
        },
    }
}

fn bag_slot_snapshot(state: &ServerState, entity_id: i64, slot: usize) -> Vec<Option<proto::ItemStack>> {
    attached_stack(state, entity_id, slot)
        .map(|bag| bag_contents(state, &bag))
        .unwrap_or_default()
}

/// Send `Packet_InventoryUpdate` for every changed bag slot to every player
/// with the bag open (vanilla tracks dirty slots of opened inventories).
fn notify_bag_changes(state: &ServerState, entity_id: i64, slot: usize, before: &[Option<proto::ItemStack>]) {
    let after = bag_slot_snapshot(state, entity_id, slot);
    let inventory_id = bag_inventory_id(slot, entity_id);
    for client_id in state.attached_bag_openers(entity_id, slot) {
        let Some(player) = state.world.player(client_id) else {
            continue;
        };
        for (index, stack) in after.iter().enumerate() {
            if before.get(index) == Some(stack) {
                continue;
            }
            let update = proto::InventoryUpdate {
                client_id: Some(client_id),
                inventory_id: Some(inventory_id.clone()),
                slot_id: Some(index as i32),
                item_stack: Some(stack.clone().unwrap_or_else(empty_proto_stack)),
            };
            let frame: Arc<[u8]> = packets::frame(
                &packets::inventory_update(update),
                state.config.compress_packets(),
            )
            .into();
            player.outbound.push(Outbound::Frame(frame));
        }
    }
}

/// Run an inventory operation that may touch any open attached bag, then
/// sync every changed bag and the player's own inventories.
fn with_bag_sync(state: &ServerState, player: &PlayerHandle, op: impl FnOnce()) {
    let bags = state.open_attached_bags_of(player.client_id);
    let before: Vec<_> = bags
        .iter()
        .map(|(entity_id, slot)| bag_slot_snapshot(state, *entity_id, *slot))
        .collect();
    op();
    for ((entity_id, slot), before) in bags.iter().zip(before) {
        notify_bag_changes(state, *entity_id, *slot, &before);
    }
    for kind in ["mouse", "hotbar", "backpack"] {
        queue_inventory_kind(state, player, kind);
    }
    persist_inventory(state, player);
}

fn handle_bag_client_packet(state: &ServerState, player: &PlayerHandle, client: &proto::Client) -> bool {
    if let Some(activate) = client.activate_inventory_slot.as_ref() {
        let Some(target @ SlotRef::Bag { .. }) = resolve_slot(
            state,
            player,
            activate.target_inventory_id.as_deref(),
            activate.target_slot.unwrap_or(0),
        ) else {
            return false;
        };
        with_bag_sync(state, player, || activate_bag_slot(state, player, &target, activate));
        return true;
    }
    if let Some(move_stack) = client.move_itemstack.as_ref() {
        let source = resolve_slot(
            state,
            player,
            move_stack.source_inventory_id.as_deref(),
            move_stack.source_slot.unwrap_or(0),
        );
        let target = resolve_slot(
            state,
            player,
            move_stack.target_inventory_id.as_deref(),
            move_stack.target_slot.unwrap_or(0),
        );
        let (Some(source), Some(target)) = (source, target) else {
            return false;
        };
        if !matches!(source, SlotRef::Bag { .. }) && !matches!(target, SlotRef::Bag { .. }) {
            return false;
        }
        with_bag_sync(state, player, || {
            let quantity = match move_stack.quantity.unwrap_or(0) {
                quantity if quantity > 0 => quantity,
                _ => source
                    .read(state, player)
                    .and_then(|stack| stack.stack_size)
                    .unwrap_or(0),
            };
            try_put_into(state, player, &source, &target, quantity);
        });
        return true;
    }
    if let Some(flip) = client.flipitemstacks.as_ref() {
        let source = resolve_slot(
            state,
            player,
            flip.source_inventory_id.as_deref(),
            flip.source_slot.unwrap_or(0),
        );
        let target = resolve_slot(
            state,
            player,
            flip.target_inventory_id.as_deref(),
            flip.target_slot.unwrap_or(0),
        );
        let (Some(source), Some(target)) = (source, target) else {
            return false;
        };
        if !matches!(source, SlotRef::Bag { .. }) && !matches!(target, SlotRef::Bag { .. }) {
            return false;
        }
        with_bag_sync(state, player, || {
            try_flip(state, player, &source, &target);
        });
        return true;
    }
    false
}

/// True when a top-level inventory packet names an attached bag inventory.
pub(super) fn client_packet_targets_bag(client: &proto::Client) -> bool {
    let ids = [
        client
            .activate_inventory_slot
            .as_ref()
            .and_then(|packet| packet.target_inventory_id.as_deref()),
        client
            .move_itemstack
            .as_ref()
            .and_then(|packet| packet.source_inventory_id.as_deref()),
        client
            .move_itemstack
            .as_ref()
            .and_then(|packet| packet.target_inventory_id.as_deref()),
        client
            .flipitemstacks
            .as_ref()
            .and_then(|packet| packet.source_inventory_id.as_deref()),
        client
            .flipitemstacks
            .as_ref()
            .and_then(|packet| packet.target_inventory_id.as_deref()),
    ];
    ids.into_iter()
        .flatten()
        .any(|id| id.starts_with(BAG_INVENTORY_PREFIX))
}

/// Top-level inventory packet (7/8/9) naming a `mountedbaginv-` inventory.
/// Invalid or closed bags are ignored and the player resynced.
pub(super) fn handle_top_level_bag_packet(state: &ServerState, player: &PlayerHandle, client: &proto::Client) {
    if !handle_bag_client_packet(state, player, client) {
        for kind in ["mouse", "hotbar", "backpack"] {
            queue_inventory_kind(state, player, kind);
        }
    }
}

/// `CollectibleBehaviorHeldBag.OnReceivedClientPacket`, reached through
/// `EntityBehaviorAttachable`. Returns true when the packet addressed an
/// attached bag.
pub(super) fn handle_attached_bag_packet(
    state: &ServerState,
    player: &PlayerHandle,
    entity_id: i64,
    packet_id: i32,
    data: Option<&[u8]>,
) -> bool {
    let slot = (packet_id >> PACKET_ID_BIT_SHIFT) as usize;
    let inner = packet_id & 2047;
    if inner != OPEN_ATTACHED_INVENTORY && inner >= 1000 {
        return false;
    }
    let Some(bag) = attached_stack(state, entity_id, slot) else {
        return false;
    };
    if bag_kind(state, &bag).is_none() {
        return false;
    }
    if !in_pick_range(state, player, entity_id) {
        return true;
    }
    if inner == OPEN_ATTACHED_INVENTORY {
        // `AttachedContainerWorkspace.OnInteract` server side: `TryLoadInv`
        // then `OpenInventory`; the client already has the contents through
        // the `wearablesInv` watched attribute.
        if bag_quantity_slots(state, &bag) > 0 {
            state.set_attached_bag_open(player.client_id, entity_id, slot, true);
        }
        return true;
    }
    if !state.attached_bag_is_open(player.client_id, entity_id, slot) {
        return true;
    }
    let Some(data) = data else {
        return true;
    };
    match decode_padded::<proto::Client>(data) {
        Ok(client) => {
            if !handle_bag_client_packet(state, player, &client) {
                for kind in ["mouse", "hotbar", "backpack"] {
                    queue_inventory_kind(state, player, kind);
                }
            }
        }
        Err(err) => debug!(
            "client {} attached bag packet {inner} for entity {entity_id}: {err:#}",
            player.client_id
        ),
    }
    true
}

/// Shift-click from the player's inventory: `TryTransferAway` offers the
/// stack to every open bag first. Returns the leftover.
pub(super) fn insert_into_open_bags(
    state: &ServerState,
    player: &PlayerHandle,
    mut stack: proto::ItemStack,
) -> Option<proto::ItemStack> {
    for (entity_id, slot) in state.open_attached_bags_of(player.client_id).into_iter().rev() {
        let Some(mut bag) = attached_stack(state, entity_id, slot) else {
            continue;
        };
        if !bag_slot_can_hold(state, &bag, &stack) {
            continue;
        }
        let before = bag_contents(state, &bag);
        let mut contents = before.clone();
        let max = max_stack_size(state, &stack);
        // `GetBestSuitedSlot`: merge targets first, then empty slots.
        for merge in [true, false] {
            for entry in contents.iter_mut() {
                let size = stack.stack_size.unwrap_or(0);
                if size <= 0 {
                    break;
                }
                match entry {
                    Some(existing) if merge && same_stack(existing, &stack) => {
                        let room = (max - existing.stack_size.unwrap_or(0)).max(0);
                        let moved = room.min(size);
                        existing.stack_size = Some(existing.stack_size.unwrap_or(0) + moved);
                        stack.stack_size = Some(size - moved);
                    }
                    None if !merge => {
                        let moved = size.min(max);
                        let mut placed = stack.clone();
                        placed.stack_size = Some(moved);
                        *entry = Some(placed);
                        stack.stack_size = Some(size - moved);
                    }
                    _ => {}
                }
            }
        }
        if contents != before {
            store_bag_contents(&mut bag, &contents);
            store_attached_stack(state, entity_id, slot, Some(bag));
            notify_bag_changes(state, entity_id, slot, &before);
        }
        if stack.stack_size.unwrap_or(0) <= 0 {
            return None;
        }
    }
    Some(stack)
}

/// Outcome of `IAttachedInteractions.OnInteract` for the attachable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BagInteract {
    /// No bag at the clicked slot (or a pass-through); continue normally.
    PassThrough,
    /// `EnumHandling.PreventDefault`: stop the attachable handling here.
    Handled,
}

/// `CollectibleBehaviorHeldBag.OnInteract` / `BoatableCrate.OnInteract`
/// for a right click on an attached container.
pub(super) fn interact_attached_bag(
    state: &ServerState,
    player: &PlayerHandle,
    entity_id: i64,
    selection: i32,
) -> BagInteract {
    let Some(slot) = slot_for_selection(state, entity_id, selection) else {
        return BagInteract::PassThrough;
    };
    let Some(bag) = attached_stack(state, entity_id, slot) else {
        return BagInteract::PassThrough;
    };
    match bag_kind(state, &bag) {
        None => BagInteract::PassThrough,
        Some(BagKind::Crate) => {
            crate_interact(state, player, entity_id, slot, bag);
            BagInteract::PassThrough
        }
        Some(BagKind::Held | BagKind::TypedContainer) => {
            if player.ctrl_key() {
                return BagInteract::PassThrough;
            }
            // The client opens the dialog and sends 1001; the server stops
            // the creature's AI tasks (no-op for boats).
            BagInteract::Handled
        }
    }
}

fn play_build_sound(state: &ServerState, player: &PlayerHandle, stack: &proto::ItemStack) {
    let sound = (stack.item_class == Some(0))
        .then(|| {
            state
                .assets
                .as_deref()
                .and_then(|assets| assets.block(stack.item_id.unwrap_or(0)))
                .and_then(|block| block.sounds.as_ref())
                .and_then(|sounds| sounds.place.as_ref())
                .and_then(|place| place.location.clone())
        })
        .flatten()
        .unwrap_or_else(|| DEFAULT_BUILD_SOUND.to_string());
    // `PlaySoundAt(sound, byPlayer.Entity, byPlayer)`: the acting client
    // plays its own copy.
    play_sound_at_player(state, player, &sound, 1.0, 32.0, 1.0, true);
}

/// `CollectibleBehaviorBoatableCrate.OnInteract`.
fn crate_interact(
    state: &ServerState,
    player: &PlayerHandle,
    entity_id: i64,
    slot: usize,
    mut bag: proto::ItemStack,
) {
    if player.move_key(6) {
        return;
    }
    if bag_quantity_slots(state, &bag) == 0 {
        return;
    }
    let put = player.shift_key();
    let bulk = player.ctrl_key();
    let before = bag_contents(state, &bag);
    let mut contents = before.clone();
    let own = contents.iter().position(Option::is_some);
    let mut changed_player = false;
    if !put {
        if let Some(own) = own {
            let mut existing = contents[own].take().expect("first non-empty slot");
            let size = existing.stack_size.unwrap_or(0);
            let taken_size = if bulk { size } else { 1 };
            let mut taken = existing.clone();
            taken.stack_size = Some(taken_size);
            if size > taken_size {
                existing.stack_size = Some(size - taken_size);
                contents[own] = Some(existing);
            }
            let leftover = player.with_inventory(|inventory| add_to_inventory(state, inventory, taken.clone()));
            match leftover {
                Some(rest) => {
                    let given = taken_size - rest.stack_size.unwrap_or(0);
                    if given > 0 {
                        play_build_sound(state, player, &taken);
                    }
                    // `SpawnItemEntity(stack, Pos + (0.5, 1.5, 0.5))`.
                    let p = player.position();
                    let position = Position {
                        x: p.x + 0.5,
                        y: p.y + 1.5,
                        z: p.z + 0.5,
                        yaw: 0.0,
                        pitch: 0.0,
                    };
                    let outcome = state
                        .entities
                        .spawn_item_unmerged(rest, position, (0.0, 0.0, 0.0));
                    if let Some(frame) = outcome.spawn_frame {
                        state
                            .world
                            .broadcast_around(outcome.position, 64.0, frame, None);
                    }
                }
                None => play_build_sound(state, player, &taken),
            }
            changed_player = true;
        }
    }
    let hotbar = player.inventory().active_stack().cloned();
    if put {
        if let Some(mut held) = hotbar.filter(|stack| stack.stack_size.unwrap_or(0) > 0) {
            let quantity = if bulk { held.stack_size.unwrap_or(0) } else { 1 };
            let max = max_stack_size(state, &held);
            let can_hold = bag_slot_can_hold(state, &bag, &held);
            if own.is_none() {
                if can_hold {
                    let moved = quantity.min(max);
                    let mut placed = held.clone();
                    placed.stack_size = Some(moved);
                    contents[0] = Some(placed.clone());
                    held.stack_size = Some(held.stack_size.unwrap_or(0) - moved);
                    play_build_sound(state, player, &placed);
                }
            } else if same_stack(&held, contents[own.expect("checked")].as_ref().expect("non-empty"))
                && can_hold
            {
                let mut skip = vec![false; contents.len()];
                while held.stack_size.unwrap_or(0) > 0 && skip.iter().any(|skip| !skip) {
                    // `GetBestSuitedSlot`: merge slots weigh 3, empty slots 1,
                    // first best wins.
                    let best = contents
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| !skip[*index])
                        .filter(|(_, entry)| match entry {
                            Some(existing) => {
                                same_stack(existing, &held)
                                    && existing.stack_size.unwrap_or(0) < max
                            }
                            None => true,
                        })
                        .max_by_key(|(index, entry)| (entry.is_some(), std::cmp::Reverse(*index)))
                        .map(|(index, _)| index);
                    let Some(index) = best else {
                        break;
                    };
                    let size = held.stack_size.unwrap_or(0);
                    let wanted = quantity.min(size);
                    let moved = match &mut contents[index] {
                        Some(existing) => {
                            let moved = (max - existing.stack_size.unwrap_or(0)).min(wanted);
                            existing.stack_size = Some(existing.stack_size.unwrap_or(0) + moved);
                            moved
                        }
                        entry @ None => {
                            let moved = wanted.min(max);
                            let mut placed = held.clone();
                            placed.stack_size = Some(moved);
                            *entry = Some(placed);
                            moved
                        }
                    };
                    if moved > 0 {
                        held.stack_size = Some(size - moved);
                        play_build_sound(state, player, contents[index].as_ref().expect("filled"));
                        if !bulk {
                            break;
                        }
                    }
                    skip[index] = true;
                }
            }
            if held.stack_size != player.inventory().active_stack().and_then(|s| s.stack_size) {
                player.with_inventory(|inventory| {
                    let slot = inventory.active_slot;
                    set_slot(state, inventory, "hotbar", slot, normalize_stack(Some(held)));
                });
                changed_player = true;
            }
        }
    }
    if contents != before {
        store_bag_contents(&mut bag, &contents);
        store_attached_stack(state, entity_id, slot, Some(bag));
        notify_bag_changes(state, entity_id, slot, &before);
    }
    if changed_player {
        persist_inventory(state, player);
        queue_inventory_kind(state, player, "hotbar");
        queue_inventory_kind(state, player, "backpack");
    }
}

/// `IAttachedListener.OnTryDetach`: a held bag only comes off empty.
pub(super) fn can_detach(state: &ServerState, entity_id: i64, slot: usize) -> bool {
    attached_stack(state, entity_id, slot).is_none_or(|stack| {
        bag_kind(state, &stack).is_none() || held_bag_is_empty(&stack)
    })
}
