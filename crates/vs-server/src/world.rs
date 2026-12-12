//! Shared world state: connected players, block edits, and world time.
//!
//! Everything here is process-wide so that connections can broadcast to each
//! other without knowing about each other. Sends use the same unbounded
//! per-connection channel as the connection's own writer task.

use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::warn;
use vs_proto as proto;

use crate::outbound::{Outbound, OutboundQueue};
use crate::packets;
use crate::rifts::{RiftState, RiftWeatherState};
use crate::support_beams::{PlacedBeam, SavedSupportBeam};
use crate::survival::SurvivalState;
use crate::treeattr;
use vs_wire::{encode_frame, COMPRESSION_THRESHOLD};

/// Build a read-only chunk layer, sharing one allocation between all
/// sections that hold a single block id (air above ground, empty fluid
/// layers, solid rock). Each section layer is 128 KiB, and most of a
/// generated column is uniform, so this removes the bulk of the
/// `World.generated` footprint without changing the data the server sees.
pub fn shared_layer(cells: &[i32]) -> Arc<[i32]> {
    use std::sync::OnceLock;
    const UNIFORM_LEN: usize = 32 * 32 * 32;
    let Some(&first) = cells.first() else {
        return Arc::from(cells);
    };
    if cells.len() != UNIFORM_LEN || cells.iter().any(|cell| *cell != first) {
        return Arc::from(cells);
    }
    static UNIFORM: OnceLock<Mutex<HashMap<i32, Arc<[i32]>>>> = OnceLock::new();
    let mut uniform = UNIFORM
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    uniform
        .entry(first)
        .or_insert_with(|| Arc::from(cells))
        .clone()
}

/// `shared_layer` for per-block light layers (fully lit sky sections and
/// fully dark underground sections are uniform).
pub fn shared_light_layer(cells: &[u8]) -> Arc<[u8]> {
    use std::sync::OnceLock;
    let Some(&first) = cells.first() else {
        return Arc::from(cells);
    };
    if cells.len() != 32 * 32 * 32 || cells.iter().any(|cell| *cell != first) {
        return Arc::from(cells);
    }
    static UNIFORM: OnceLock<Mutex<HashMap<u8, Arc<[u8]>>>> = OnceLock::new();
    let mut uniform = UNIFORM
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    uniform
        .entry(first)
        .or_insert_with(|| Arc::from(cells))
        .clone()
}

/// Generated block layers kept in memory so the simulation can see terrain
/// that is not present in the official save. Layers are split per 32-block
/// chunk section to match the wire/cache layout.
#[derive(Debug, Clone, Default)]
pub struct GeneratedChunkData {
    pub solid: Vec<Arc<[i32]>>,
    pub fluid: Vec<Arc<[i32]>>,
    pub rain_height: Vec<u16>,
    pub terrain_height: Vec<u16>,
    pub block_entities: HashMap<(i32, i32, i32), Vec<u8>>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct Position {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
}

/// Server-side copy of the player's visible inventory.
///
/// The official client sends only hotbar slot numbers in `SelectedHotbarSlot`,
/// so the server has to track the stacks it receives through inventory
/// interaction packets.
#[derive(Debug, Clone)]
pub struct PlayerInventory {
    pub hotbar: Vec<Option<proto::ItemStack>>,
    pub backpack: Vec<Option<proto::ItemStack>>,
    pub character: Vec<Option<proto::ItemStack>>,
    /// Nine crafting slots followed by the computed output slot.
    pub crafting: Vec<Option<proto::ItemStack>>,
    pub ground: Vec<Option<proto::ItemStack>>,
    pub mouse: Vec<Option<proto::ItemStack>>,
    pub active_slot: i32,
}

pub const HOTBAR_SLOTS: usize = 12;
pub const BACKPACK_SLOTS: usize = 4;
pub const CHARACTER_SLOTS: usize = 15;
pub const CRAFTING_SLOTS: usize = 10;

impl Default for PlayerInventory {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerInventory {
    pub fn new() -> Self {
        Self {
            hotbar: vec![None; HOTBAR_SLOTS],
            backpack: vec![None; BACKPACK_SLOTS],
            character: vec![None; CHARACTER_SLOTS],
            crafting: vec![None; CRAFTING_SLOTS],
            ground: vec![None; 1],
            mouse: vec![None; 1],
            active_slot: 0,
        }
    }

    pub fn active_stack(&self) -> Option<&proto::ItemStack> {
        self.hotbar
            .get(self.active_slot.max(0) as usize)
            .and_then(Option::as_ref)
    }

    pub fn active_stack_mut(&mut self) -> Option<&mut proto::ItemStack> {
        self.hotbar
            .get_mut(self.active_slot.max(0) as usize)
            .and_then(Option::as_mut)
    }

    /// `EnumItemClass.Block` is 0. Negative classes are empty stacks.
    pub fn active_block_id(&self) -> Option<i32> {
        self.active_stack().and_then(|stack| {
            (stack.item_class.unwrap_or(0) == 0 && stack.item_id.unwrap_or(0) > 0)
                .then_some(stack.item_id.unwrap_or(0))
        })
    }

    pub fn set_active_slot(&mut self, slot: i32) {
        if (0..self.hotbar.len() as i32).contains(&slot) {
            self.active_slot = slot;
        }
    }

    pub fn set_hotbar(&mut self, slot: i32, stack: Option<proto::ItemStack>) {
        if (0..self.hotbar.len() as i32).contains(&slot) {
            self.hotbar[slot as usize] = sanitize_stack(stack);
        }
    }

    #[allow(dead_code)]
    pub fn take_hotbar(&mut self, slot: i32) -> Option<proto::ItemStack> {
        if (0..self.hotbar.len() as i32).contains(&slot) {
            self.hotbar[slot as usize].take()
        } else {
            None
        }
    }

    #[allow(dead_code)]
    pub fn swap_hotbar(&mut self, a: i32, b: i32) {
        if (0..self.hotbar.len() as i32).contains(&a) && (0..self.hotbar.len() as i32).contains(&b)
        {
            self.hotbar.swap(a as usize, b as usize);
        }
    }

    #[allow(dead_code)]
    pub fn mouse_take(&mut self) -> Option<proto::ItemStack> {
        self.mouse[0].take()
    }

    pub fn mouse_set(&mut self, stack: Option<proto::ItemStack>) {
        self.mouse[0] = stack;
    }

    pub fn slots(&self, kind: &str) -> Option<&Vec<Option<proto::ItemStack>>> {
        match kind {
            "hotbar" => Some(&self.hotbar),
            "backpack" => Some(&self.backpack),
            "character" => Some(&self.character),
            "craftinggrid" => Some(&self.crafting),
            "ground" => Some(&self.ground),
            "mouse" => Some(&self.mouse),
            _ => None,
        }
    }

    pub fn slots_mut(&mut self, kind: &str) -> Option<&mut Vec<Option<proto::ItemStack>>> {
        match kind {
            "hotbar" => Some(&mut self.hotbar),
            "backpack" => Some(&mut self.backpack),
            "character" => Some(&mut self.character),
            "craftinggrid" => Some(&mut self.crafting),
            "ground" => Some(&mut self.ground),
            "mouse" => Some(&mut self.mouse),
            _ => None,
        }
    }

    pub fn clear_all(&mut self) {
        for slots in [
            &mut self.hotbar[..],
            &mut self.backpack[..],
            &mut self.character[..],
            &mut self.crafting[..],
            &mut self.ground[..],
            &mut self.mouse[..],
        ] {
            for slot in slots.iter_mut() {
                *slot = None;
            }
        }
    }

    /// Remove every stack from the inventories a dead player drops.
    ///
    /// Vanilla drops the main hotbar and the offhand (slot 11). The skill slot
    /// (10) is cleared without dropping: `InventoryPlayerHotbar.DropAll`
    /// nulls it before dropping the remaining slots.
    pub fn drain_droppable(&mut self) -> Vec<proto::ItemStack> {
        let mut drops = Vec::new();
        for (index, slot) in self.hotbar.iter_mut().enumerate() {
            if index == 10 {
                continue;
            }
            if let Some(stack) = slot.take() {
                if stack.stack_size.unwrap_or(0) > 0 {
                    drops.push(stack);
                }
            }
        }
        if let Some(skill) = self.hotbar.get_mut(10) {
            *skill = None;
        }
        for slots in [&mut self.backpack[..], &mut self.character[..]] {
            for slot in slots.iter_mut() {
                if let Some(stack) = slot.take() {
                    if stack.stack_size.unwrap_or(0) > 0 {
                        drops.push(stack);
                    }
                }
            }
        }
        drops
    }

    /// Consume items from the active hotbar stack (survival placement).
    pub fn consume_slot(&mut self, slot: i32, amount: i32) -> bool {
        let slot = slot.max(0) as usize;
        let Some(stack) = self.hotbar.get_mut(slot).and_then(Option::as_mut) else {
            return false;
        };
        let size = stack.stack_size.unwrap_or(0);
        if size < amount {
            return false;
        }
        let left = size - amount;
        if left == 0 {
            self.hotbar[slot] = None;
        } else {
            stack.stack_size = Some(left);
        }
        true
    }

    pub fn consume_active(&mut self, amount: i32) -> bool {
        self.consume_slot(self.active_slot, amount)
    }

    /// Inventory contents for `PlayerData` / `InventoryContents` packets.
    pub fn inventory_contents(
        &self,
        client_id: i32,
        uid: &str,
        include_creative: bool,
    ) -> Vec<proto::InventoryContents> {
        let mut out = Vec::new();
        for (kind, slots) in [
            ("hotbar", &self.hotbar),
            ("backpack", &self.backpack),
            ("character", &self.character),
            ("craftinggrid", &self.crafting),
            ("ground", &self.ground),
            ("mouse", &self.mouse),
        ] {
            out.push(proto::InventoryContents {
                client_id: Some(client_id),
                inventory_class: Some(kind.to_string()),
                inventory_id: Some(format!("{kind}-{uid}")),
                itemstacks: slots
                    .iter()
                    .map(|stack| stack.clone().unwrap_or_else(empty_stack))
                    .collect(),
            });
        }
        if include_creative {
            out.push(proto::InventoryContents {
                client_id: Some(client_id),
                inventory_class: Some("creative".to_string()),
                inventory_id: Some(format!("creative-{uid}")),
                itemstacks: Vec::new(),
            });
        }
        out
    }

    /// Inventories the official server exposes for remote players.
    ///
    /// The `character` inventory is not optional: the client's player body
    /// renderer returns early while it is missing, which leaves only the
    /// nametag visible.
    pub fn visible_inventory_contents(
        &self,
        client_id: i32,
        uid: &str,
    ) -> Vec<proto::InventoryContents> {
        [
            ("hotbar", &self.hotbar),
            ("character", &self.character),
            ("backpack", &self.backpack),
        ]
        .into_iter()
        .map(|(kind, slots)| proto::InventoryContents {
            client_id: Some(client_id),
            inventory_class: Some(kind.to_string()),
            inventory_id: Some(format!("{kind}-{uid}")),
            itemstacks: slots
                .iter()
                .map(|stack| stack.clone().unwrap_or_else(empty_stack))
                .collect(),
        })
        .collect()
    }

    pub fn starting_kit(registry: &vs_assets::AssetRegistry) -> Self {
        let mut inventory = Self::new();
        let mut put = |slot: usize, class: i32, code: &str, size: i32| {
            let id = if class == 0 {
                registry
                    .block_by_code(code)
                    .and_then(|block| block.block_id)
            } else {
                registry.item_by_code(code).and_then(|item| item.item_id)
            };
            if let Some(id) = id {
                inventory.hotbar[slot] = Some(proto::ItemStack {
                    item_class: Some(class),
                    item_id: Some(id),
                    stack_size: Some(size.max(1)),
                    attributes: None,
                });
            }
        };
        put(0, 1, "axe-felling-copper", 1);
        put(1, 1, "pickaxe-copper", 1);
        put(2, 1, "shovel-copper", 1);
        put(3, 1, "knife-generic-copper", 1);
        put(4, 1, "plank-oak", 32);
        put(5, 1, "stick", 32);
        put(6, 0, "log-placed-oak-ud", 8);
        put(7, 1, "bread-rye-perfect", 8);
        put(8, 0, "torch-basic-lit-up", 8);
        put(9, 0, "rock-granite", 32);
        // Equip a real backpack and put the loose tools inside it. Backpack
        // contents live in the bag item's `backpack.slots` attributes; the
        // four backpack inventory slots themselves only hold bag items.
        let contents = [
            (1, "flint", 8),
            (1, "saw-copper", 1),
            (0, "planks-oak-ud", 16),
        ];
        let mut slots = Vec::new();
        for (index, (class, code, size)) in contents.into_iter().enumerate() {
            let id = if class == 0 {
                registry
                    .block_by_code(code)
                    .and_then(|block| block.block_id)
            } else {
                registry.item_by_code(code).and_then(|item| item.item_id)
            };
            let Some(id) = id else {
                continue;
            };
            slots.push((
                format!("slot-{index}"),
                crate::treeattr::Attr::ItemStack(Some(crate::treeattr::ItemStackAttr {
                    class,
                    id,
                    size,
                    attributes: Vec::new(),
                })),
            ));
        }
        if let Some(id) = registry
            .item_by_code("backpack-normal")
            .and_then(|item| item.item_id)
        {
            let attributes = crate::treeattr::encode(&vec![(
                "backpack".to_string(),
                crate::treeattr::Attr::Tree(vec![(
                    "slots".to_string(),
                    crate::treeattr::Attr::Tree(slots),
                )]),
            )]);
            inventory.backpack[0] = Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(id),
                stack_size: Some(1),
                attributes: Some(attributes),
            });
        }
        inventory.active_slot = 0;
        inventory
    }
}

fn empty_stack() -> proto::ItemStack {
    // See session::empty_proto_stack: ItemId == 0 is the empty marker, and
    // avoids prost's 10-byte negative int32 encoding.
    proto::ItemStack {
        item_class: Some(0),
        item_id: Some(0),
        stack_size: Some(0),
        attributes: None,
    }
}

pub(crate) fn sanitize_stack(stack: Option<proto::ItemStack>) -> Option<proto::ItemStack> {
    stack
        .filter(|stack| stack.item_class.unwrap_or(0) >= 0 && stack.item_id.unwrap_or(0) > 0)
        .map(|mut stack| {
            // The game's protobuf writer omits fields equal to 0, so a block
            // stack from the client (ItemClass 0, e.g. a creative pick-block
            // `CreateItemstack`) arrives with no item class. Store it
            // explicitly so block checks like `active_block_id` see a block.
            stack.item_class.get_or_insert(0);
            stack.stack_size.get_or_insert(0);
            stack
        })
}

/// Per-client chunk streaming bookkeeping. TCP and UDP position packets both
/// need to advance the stream, so the state lives on the player rather than in
/// the TCP session task.
#[derive(Default)]
pub struct ChunkStreamState {
    pub sent_map_regions: HashSet<(i32, i32)>,
    pub sent_map_chunks: HashSet<(i32, i32)>,
    pub sent_chunks: HashSet<(i32, i32, i32)>,
    pub last_center: Option<(i32, i32)>,
}

#[derive(Debug, Clone)]
pub struct ActiveEffect {
    /// Positive heals, negative poisons.
    pub amount_per_tick: f32,
    pub ticks_left: i32,
    pub next_tick: Instant,
    pub interval: Duration,
}

pub struct PlayerHandle {
    pub client_id: i32,
    pub entity_id: i64,
    pub name: String,
    pub uid: String,
    /// Shared bounded outbound queue. Cheap to clone and safe to write from
    /// the visibility workers.
    pub outbound: Arc<OutboundQueue>,
    /// Lightweight roster data (no inventories) for the global player list.
    pub roster_frame: RwLock<Arc<[u8]>>,
    /// Full PlayerData reused whenever this player becomes visible.
    pub player_data_frame: RwLock<Arc<[u8]>>,
    pub entity_spawn_frame: RwLock<Option<Arc<[u8]>>>,
    /// Latest watched-attribute update frame. The first frame after install is
    /// a full `EntityAttributes` (id 37); later frames are partial
    /// `EntityAttributeUpdate` (id 38) messages.
    pub attributes_frame: RwLock<Option<Arc<[u8]>>>,
    /// Raw `Entity.ToBytes(forClient)` blob used for both the spawn packet and
    /// full attribute updates.
    attributes_data: RwLock<Option<Vec<u8>>>,
    /// Watched-attribute top-level keys changed since the data was installed.
    /// Partial updates never carry position or head rotation.
    dirty_paths: RwLock<HashSet<String>>,
    /// True when the next update is a full `EntityAttributes` resync rather
    /// than a partial update.
    full_attributes: AtomicBool,
    attributes_version: AtomicU64,
    data_version: AtomicU64,
    entity_type: String,
    simulation_range: i32,
    compress: bool,
    /// Chunks the client currently has loaded. Block edits are routed only to
    /// subscribers of the affected chunk.
    subscribed_chunks: RwLock<HashSet<(i32, i32, i32)>>,
    /// Replay mode loads the same captured area for everyone; treat it as
    /// subscribed to all chunks.
    all_chunks: AtomicBool,
    /// Set once the client has sent ClientPlaying and can receive entity traffic.
    pub ready: AtomicBool,
    pub chunk_stream: tokio::sync::Mutex<ChunkStreamState>,
    /// Newest chunk centre that movement asked to stream. Packed into i64;
    /// `i64::MIN` means no request yet.
    stream_target: AtomicI64,
    /// Set when a stream pass could not send every chunk or map chunk in
    /// range, so a background pass retries it while the player stands still.
    stream_incomplete: AtomicBool,
    /// Last full-contents view sent to the client per inventory kind, used to
    /// send per-slot updates for slots whose stack size changed.
    sent_inventories: Mutex<HashMap<String, Vec<Option<proto::ItemStack>>>>,
    /// Counts rejected stale position versions so the server can periodically
    /// re-send `positionVersionNumber` to a client that missed the join
    /// teleport and would otherwise freeze in place.
    version_resync: AtomicU32,
    /// Last chunk centre that was fully streamed. Packed into i64.
    chunk_center: AtomicI64,
    x: AtomicU64,
    y: AtomicU64,
    z: AtomicU64,
    yaw: AtomicU32,
    pitch: AtomicU32,
    body_yaw: AtomicU32,
    head_yaw: AtomicU32,
    head_pitch: AtomicU32,
    motion_x: AtomicU64,
    motion_y: AtomicU64,
    motion_z: AtomicU64,
    /// Incremented for teleports, respawns and server corrections.
    pub position_version: AtomicI32,

    /// Set after asking the client to move its position updates to TCP.
    position_fallback_requested: AtomicBool,
    /// Whether the client has received an authoritative position for its own
    /// entity. The first one unregisters the client's interpolate-position
    /// renderer, which otherwise lerps the camera back to the spawn rotation.
    initial_pose_sent: AtomicBool,
    pub health: AtomicI32,
    pub max_health: AtomicI32,
    pub deaths: AtomicI32,
    pub alive: AtomicBool,
    /// End of the vanilla `invulnerable` entity activity, started for 500 ms
    /// by `EntityBehaviorHealth`'s `onHurt` listener after a hit above 0.05.
    invulnerable_until: Mutex<Option<std::time::Instant>>,
    /// Lying in a bed (`EntityBehaviorTiredness.IsSleeping`).
    sleeping: AtomicBool,
    /// Entity tag bitmask sent in position packets.
    tags: RwLock<[u64; 4]>,
    /// Role name (`admin`, `moderator`, `survival`, `creative`, `spectator`,
    /// `guest`). Privileges are derived from this in the command layer.
    role: RwLock<String>,
    extra_privileges: RwLock<HashSet<String>>,
    denied_privileges: RwLock<HashSet<String>>,
    game_mode: AtomicI32,
    /// Serialized `PlayerData.MoveSpeed` (64 = 1.0x).
    move_speed: AtomicI32,
    muted: AtomicBool,
    debug: AtomicBool,
    inventory: RwLock<PlayerInventory>,
    view_distance: AtomicI32,
    picking_range: AtomicI32,
    free_move: AtomicBool,
    no_clip: AtomicBool,
    free_move_plane_lock: AtomicI32,
    immersive_fp_mode: AtomicBool,
    render_meta_blocks: AtomicI32,
    item_collect_mode: AtomicI32,
    move_keys: AtomicU64,
    /// Server uptime in milliseconds of the last vanilla `LastActivityTotalMs`
    /// update: `PlayerReady` or a changed movement key.
    last_activity_ms: AtomicU64,
    /// Last measured vanilla `Ping.RoundtripTimeTotalMilliseconds`.
    ping_rtt_ms: AtomicI32,
    /// `ServerSystemKickAfkPlayers.warnedClients` membership.
    afk_warned: AtomicBool,
    /// Custom leave broadcast, used to report AFK kicks like vanilla
    /// `DisconnectPlayer(client, othersKickmessage, hisKickMessage)`.
    leave_message: Mutex<Option<String>>,
    /// Shift modifier bit from the client entity controls.
    shift_key: AtomicBool,
    /// Ctrl modifier bit from the client entity controls.
    ctrl_key: AtomicBool,
    /// Full `EntityControls` bitmask from the last position packet.
    controls: AtomicU32,
    /// `Packet_EntityPosition.MountControls` from the last client packet.
    mount_controls: AtomicI32,
    tool_mode: AtomicI32,
    /// Blended survival stats (walk speed, hunger rate, melee damage...).
    stats: RwLock<HashMap<String, f32>>,
    /// Class/trait-only stats before wearable modifiers.
    class_stats: RwLock<HashMap<String, f32>>,
    /// Extra `EntityStats.Set(category, code, value)` modifiers that are not
    /// class traits or wearables (e.g. the devastation area's `deva` glider
    /// penalty), per category in insertion order.
    extra_stat_mods: RwLock<Vec<(String, String, f32)>>,
    /// Deterministic damage/armor random stream.
    damage_rng: AtomicU64,
    /// Vanilla `damageovertime-activeeffects` healing/poison ticks.
    active_effects: Mutex<Vec<ActiveEffect>>,
    /// Calendar hour at which this player died, for the revivable window.
    death_total_hours: Mutex<Option<f64>>,
    /// Hunger, body temperature, wetness and temporal stability.
    survival: Mutex<SurvivalState>,
}

impl PlayerHandle {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client_id: i32,
        entity_id: i64,
        name: String,
        uid: String,
        outbound: Arc<OutboundQueue>,
        roster_frame: Arc<[u8]>,
        player_data_frame: Arc<[u8]>,
        entity_spawn_frame: Option<Arc<[u8]>>,
        position: Position,
        inventory: PlayerInventory,
        entity_type: String,
        simulation_range: i32,
        compress: bool,
    ) -> Self {
        Self {
            client_id,
            entity_id,
            name,
            uid,
            outbound,
            roster_frame: RwLock::new(roster_frame),
            player_data_frame: RwLock::new(player_data_frame),
            entity_spawn_frame: RwLock::new(entity_spawn_frame),
            attributes_frame: RwLock::new(None),
            attributes_data: RwLock::new(None),
            dirty_paths: RwLock::new(HashSet::new()),
            full_attributes: AtomicBool::new(true),
            attributes_version: AtomicU64::new(0),
            data_version: AtomicU64::new(0),
            entity_type,
            simulation_range,
            compress,
            subscribed_chunks: RwLock::new(HashSet::new()),
            all_chunks: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            chunk_stream: tokio::sync::Mutex::new(ChunkStreamState::default()),
            stream_target: AtomicI64::new(i64::MIN),
            stream_incomplete: AtomicBool::new(false),
            sent_inventories: Mutex::new(HashMap::new()),
            version_resync: AtomicU32::new(0),
            chunk_center: AtomicI64::new(i64::MIN),
            x: AtomicU64::new(position.x.to_bits()),
            y: AtomicU64::new(position.y.to_bits()),
            z: AtomicU64::new(position.z.to_bits()),
            yaw: AtomicU32::new(position.yaw.to_bits()),
            pitch: AtomicU32::new(position.pitch.to_bits()),
            body_yaw: AtomicU32::new(position.yaw.to_bits()),
            head_yaw: AtomicU32::new(position.yaw.to_bits()),
            head_pitch: AtomicU32::new(position.pitch.to_bits()),
            motion_x: AtomicU64::new(0.0f64.to_bits()),
            motion_y: AtomicU64::new(0.0f64.to_bits()),
            motion_z: AtomicU64::new(0.0f64.to_bits()),
            position_version: AtomicI32::new(0),

            position_fallback_requested: AtomicBool::new(false),
            initial_pose_sent: AtomicBool::new(false),
            health: AtomicI32::new(1500),
            max_health: AtomicI32::new(1500),
            deaths: AtomicI32::new(0),
            alive: AtomicBool::new(true),
            invulnerable_until: Mutex::new(None),
            sleeping: AtomicBool::new(false),
            tags: RwLock::new([0; 4]),
            role: RwLock::new("survival".to_string()),
            extra_privileges: RwLock::new(HashSet::new()),
            denied_privileges: RwLock::new(HashSet::new()),
            game_mode: AtomicI32::new(1),
            move_speed: AtomicI32::new(64),
            muted: AtomicBool::new(false),
            debug: AtomicBool::new(false),
            inventory: RwLock::new(inventory),
            view_distance: AtomicI32::new(0),
            picking_range: AtomicI32::new(6_400),
            free_move: AtomicBool::new(false),
            no_clip: AtomicBool::new(false),
            free_move_plane_lock: AtomicI32::new(0),
            immersive_fp_mode: AtomicBool::new(false),
            render_meta_blocks: AtomicI32::new(0),
            item_collect_mode: AtomicI32::new(0),
            move_keys: AtomicU64::new(0),
            last_activity_ms: AtomicU64::new(0),
            ping_rtt_ms: AtomicI32::new(0),
            afk_warned: AtomicBool::new(false),
            leave_message: Mutex::new(None),
            shift_key: AtomicBool::new(false),
            ctrl_key: AtomicBool::new(false),
            controls: AtomicU32::new(0),
            mount_controls: AtomicI32::new(0),
            tool_mode: AtomicI32::new(0),
            stats: RwLock::new(HashMap::new()),
            class_stats: RwLock::new(HashMap::new()),
            extra_stat_mods: RwLock::new(Vec::new()),
            damage_rng: AtomicU64::new((entity_id as u64) ^ 0x9e37_79b9_7f4a_7c15),
            active_effects: Mutex::new(Vec::new()),
            death_total_hours: Mutex::new(None),
            survival: Mutex::new(SurvivalState::default()),
        }
    }

    /// Replace the class/trait stat modifiers used by gameplay code.
    pub fn set_stats(&self, stats: HashMap<String, f32>) {
        *self.class_stats.write().expect("player class stats lock") = stats.clone();
        *self.stats.write().expect("player stats lock") = stats;
    }

    /// Class/trait-only stats, before equipped wearable modifiers.
    pub fn class_stats(&self) -> HashMap<String, f32> {
        self.class_stats
            .read()
            .expect("player class stats lock")
            .clone()
    }

    /// Extra stat modifiers as (category, code, value).
    pub fn extra_stat_mods(&self) -> Vec<(String, String, f32)> {
        self.extra_stat_mods
            .read()
            .expect("player extra stats lock")
            .clone()
    }

    pub fn has_extra_stat_mod(&self, category: &str, code: &str) -> bool {
        self.extra_stat_mods
            .read()
            .expect("player extra stats lock")
            .iter()
            .any(|(cat, key, _)| cat == category && key == code)
    }

    /// `EntityStats.Set` for an extra modifier; callers republish the stats
    /// tree through `survival::refresh_wearable_stats`.
    pub fn set_extra_stat_mod(&self, category: &str, code: &str, value: f32) {
        let mut mods = self
            .extra_stat_mods
            .write()
            .expect("player extra stats lock");
        if let Some(entry) = mods
            .iter_mut()
            .find(|(cat, key, _)| cat == category && key == code)
        {
            entry.2 = value;
        } else {
            mods.push((category.to_string(), code.to_string(), value));
        }
    }

    /// `EntityStats.Remove`.
    pub fn remove_extra_stat_mod(&self, category: &str, code: &str) {
        self.extra_stat_mods
            .write()
            .expect("player extra stats lock")
            .retain(|(cat, key, _)| !(cat == category && key == code));
    }

    /// Replace the fully blended stats, leaving class stats intact.
    pub fn set_effective_stats(&self, stats: HashMap<String, f32>) {
        *self.stats.write().expect("player stats lock") = stats;
    }

    /// Deterministic random value for armor/clothing hit selection and wear.
    pub fn next_damage_random(&self) -> f64 {
        let mut value = self.damage_rng.load(Ordering::Relaxed);
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.damage_rng.store(value, Ordering::Relaxed);
        ((value >> 11) as f64) / ((1u64 << 53) as f64)
    }

    /// Blended stat value. Missing categories default to 1.0, matching the
    /// vanilla `EntityStats.GetBlended` behavior.
    pub fn stat(&self, category: &str) -> f32 {
        self.stats
            .read()
            .expect("player stats lock")
            .get(category)
            .copied()
            .unwrap_or(1.0)
    }

    pub fn survival_state(&self) -> SurvivalState {
        self.survival.lock().expect("player survival lock").clone()
    }

    pub fn set_survival_state(&self, state: SurvivalState) {
        *self.survival.lock().expect("player survival lock") = state;
    }

    pub fn with_survival<R>(&self, mutate: impl FnOnce(&mut SurvivalState) -> R) -> R {
        let mut state = self.survival.lock().expect("player survival lock");
        mutate(&mut state)
    }

    pub fn set_death_total_hours(&self, hours: Option<f64>) {
        *self.death_total_hours.lock().expect("death hours lock") = hours;
    }

    pub fn death_total_hours(&self) -> Option<f64> {
        *self.death_total_hours.lock().expect("death hours lock")
    }

    pub fn revivable_hours_left(&self, now_hours: f64, amount: f64) -> f64 {
        let Some(death) = self.death_total_hours() else {
            return -1.0;
        };
        amount - (now_hours - death)
    }

    /// Add a vanilla damage-over-time effect. Positive amounts heal.
    pub fn add_active_effect(&self, total_amount: f32, ticks: i32, duration_seconds: f32) {
        let ticks = ticks.max(1);
        let amount = total_amount / ticks as f32;
        let interval = Duration::from_secs_f32((duration_seconds.max(0.01)) / ticks as f32);
        self.active_effects
            .lock()
            .expect("active effects lock")
            .push(ActiveEffect {
                amount_per_tick: amount,
                ticks_left: ticks,
                next_tick: Instant::now() + interval,
                interval,
            });
    }

    /// Apply all due effect ticks and return the summed amount.
    pub fn tick_active_effects(&self, now: Instant) -> f32 {
        let mut effects = self.active_effects.lock().expect("active effects lock");
        let mut total = 0.0;
        let mut index = 0;
        while index < effects.len() {
            let effect = &mut effects[index];
            while effect.ticks_left > 0 && now >= effect.next_tick {
                total += effect.amount_per_tick;
                effect.ticks_left -= 1;
                effect.next_tick += effect.interval;
            }
            if effect.ticks_left <= 0 {
                effects.remove(index);
            } else {
                index += 1;
            }
        }
        total
    }

    pub fn pending_effect_total(&self) -> f32 {
        self.active_effects
            .lock()
            .expect("active effects lock")
            .iter()
            .map(|effect| effect.amount_per_tick * effect.ticks_left.max(0) as f32)
            .sum()
    }

    /// Vanilla `damageovertime-activeeffects` bytes for the client.
    pub fn active_effects_bytes(&self) -> Vec<u8> {
        let effects = self.active_effects.lock().expect("active effects lock");
        let mut out = Vec::with_capacity(4 + effects.len() * 33);
        out.extend_from_slice(&(effects.len() as i32).to_le_bytes());
        for effect in effects.iter() {
            out.push(7); // EnumDamageSource.Internal
            out.push(if effect.amount_per_tick >= 0.0 { 6 } else { 7 });
            out.extend_from_slice(&0i32.to_le_bytes());
            out.extend_from_slice(&(effect.amount_per_tick.abs().max(0.001)).to_le_bytes());
            out.extend_from_slice(&(effect.interval.as_nanos() as i64 / 100).to_le_bytes());
            out.extend_from_slice(&0i64.to_le_bytes());
            out.extend_from_slice(&effect.ticks_left.max(0).to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes());
        }
        out
    }

    /// Read current/max health from the entity attribute blob. The captured
    /// player template carries the real vanilla base health; the Rust side
    /// used to ignore it and default to 15.
    /// Read a watched numeric attribute from a nested tree path.
    #[allow(dead_code)]
    pub fn attribute_float(&self, path: &str) -> Option<f32> {
        let data = self
            .attributes_data
            .read()
            .expect("attributes data lock")
            .clone()?;
        let (_, tree, _) = treeattr::split_entity_data(&data)?;
        treeattr::get_float_path(&tree, path)
    }

    /// Read a watched string attribute (for example `characterClass`).
    pub fn attributes_string(&self, path: &str) -> Option<String> {
        let data = self
            .attributes_data
            .read()
            .expect("attributes data lock")
            .clone()?;
        let (_, tree, _) = treeattr::split_entity_data(&data)?;
        treeattr::get_string_path(&tree, path)
    }

    /// `EntityBehaviorExtraSkinnable.AppliedSkinParts` (`skinConfig/appliedParts`).
    pub fn applied_skin_parts(&self) -> Vec<(String, String)> {
        let data = self
            .attributes_data
            .read()
            .expect("attributes data lock")
            .clone();
        let Some((_, tree, _)) = data.as_deref().and_then(treeattr::split_entity_data) else {
            return Vec::new();
        };
        let sub = |tree: &treeattr::Tree, key: &str| -> Option<treeattr::Tree> {
            tree.iter()
                .find(|(k, _)| k == key)
                .and_then(|(_, v)| match v {
                    treeattr::Attr::Tree(inner) => Some(inner.clone()),
                    _ => None,
                })
        };
        let Some(parts) = sub(&tree, "skinConfig").and_then(|t| sub(&t, "appliedParts")) else {
            return Vec::new();
        };
        parts
            .into_iter()
            .filter_map(|(part, value)| match value {
                treeattr::Attr::Str(variant) => Some((part, variant)),
                _ => None,
            })
            .collect()
    }

    pub fn sync_health_from_attributes(&self) {
        let data = self
            .attributes_data
            .read()
            .expect("attributes data lock")
            .clone();
        let Some(data) = data else {
            return;
        };
        let Some((_, tree, _)) = treeattr::split_entity_data(&data) else {
            return;
        };
        if let Some(health) = treeattr::get_float_path(&tree, "health/currenthealth") {
            self.health
                .store((health.max(0.0) * 100.0).round() as i32, Ordering::Relaxed);
        }
        if let Some(max) = treeattr::get_float_path(&tree, "health/maxhealth") {
            self.max_health
                .store((max.max(0.1) * 100.0).round() as i32, Ordering::Relaxed);
        }
    }

    /// Set the base and blended maximum health and publish the health tree.
    pub fn set_max_health(&self, base: f32, max: f32) {
        let max = max.max(0.1);
        let base = base.max(0.1);
        let old_max = self.max_health_value();
        let current = self.health_value();
        let next_current = if current >= old_max {
            max
        } else {
            current.min(max)
        };
        self.max_health
            .store((max * 100.0).round() as i32, Ordering::Relaxed);
        self.health
            .store((next_current * 100.0).round() as i32, Ordering::Relaxed);
        self.update_attributes(|tree| {
            treeattr::set_float_path(tree, "health/basemaxhealth", base);
            treeattr::set_float_path(tree, "health/maxhealth", max);
            treeattr::set_float_path(tree, "health/currenthealth", next_current);
            treeattr::set_float_path(tree, "health/previousHealthValue", next_current);
        });
    }

    /// Heal without exceeding the current maximum.
    pub fn heal(&self, amount: f32) {
        if !self.alive.load(Ordering::Acquire) || amount <= 0.0 {
            return;
        }
        let current = self.health_value();
        let next = (current + amount).min(self.max_health_value());
        self.set_health(next);
    }

    pub fn is_sleeping(&self) -> bool {
        self.sleeping.load(Ordering::Acquire)
    }

    pub fn set_sleeping(&self, sleeping: bool) {
        self.sleeping.store(sleeping, Ordering::Release);
    }

    pub fn position(&self) -> Position {
        Position {
            x: f64::from_bits(self.x.load(Ordering::Relaxed)),
            y: f64::from_bits(self.y.load(Ordering::Relaxed)),
            z: f64::from_bits(self.z.load(Ordering::Relaxed)),
            yaw: f32::from_bits(self.yaw.load(Ordering::Relaxed)),
            pitch: f32::from_bits(self.pitch.load(Ordering::Relaxed)),
        }
    }

    /// `EntityPos.Dimension`: positions are stored as vanilla `InternalY`
    /// (`Y + Dimension * 32768`).
    pub fn dimension(&self) -> i32 {
        crate::dimensions::dimension_of_y(f64::from_bits(self.y.load(Ordering::Relaxed)))
    }

    /// Offset to add to a dimension-less client Y.
    pub fn dimension_offset(&self) -> f64 {
        self.dimension() as f64 * crate::dimensions::DIMENSION_HEIGHT
    }

    /// Store a position. A Y below the first dimension boundary is a
    /// dimension-less `EntityPos.Y` (client packets, `/tp`, `SetPos`) and keeps
    /// the current dimension, like `EntityPos.SetPos`; an internal Y selects
    /// its own dimension.
    pub fn set_position(&self, mut position: Position) {
        if position.y < crate::dimensions::DIMENSION_HEIGHT {
            position.y += self.dimension_offset();
        }
        self.x.store(position.x.to_bits(), Ordering::Relaxed);
        self.y.store(position.y.to_bits(), Ordering::Relaxed);
        self.z.store(position.z.to_bits(), Ordering::Relaxed);
        self.yaw.store(position.yaw.to_bits(), Ordering::Relaxed);
        self.pitch
            .store(position.pitch.to_bits(), Ordering::Relaxed);
        self.body_yaw
            .store(position.yaw.to_bits(), Ordering::Relaxed);
        self.head_yaw
            .store(position.yaw.to_bits(), Ordering::Relaxed);
        self.head_pitch
            .store(position.pitch.to_bits(), Ordering::Relaxed);
    }

    /// `EntityPlayer.ChangeDimension`: move to the same X/Y/Z in another
    /// dimension.
    pub fn change_dimension(&self, dimension: i32) {
        let y = f64::from_bits(self.y.load(Ordering::Relaxed));
        let local = crate::dimensions::local_y(y);
        let internal = local + dimension as f64 * crate::dimensions::DIMENSION_HEIGHT;
        self.y.store(internal.to_bits(), Ordering::Relaxed);
    }

    pub fn set_rotation(
        &self,
        yaw: f32,
        pitch: f32,
        body_yaw: f32,
        head_yaw: f32,
        head_pitch: f32,
        motion: (f64, f64, f64),
    ) {
        self.yaw.store(yaw.to_bits(), Ordering::Relaxed);
        self.pitch.store(pitch.to_bits(), Ordering::Relaxed);
        self.body_yaw.store(body_yaw.to_bits(), Ordering::Relaxed);
        self.head_yaw.store(head_yaw.to_bits(), Ordering::Relaxed);
        self.head_pitch
            .store(head_pitch.to_bits(), Ordering::Relaxed);
        self.motion_x.store(motion.0.to_bits(), Ordering::Relaxed);
        self.motion_y.store(motion.1.to_bits(), Ordering::Relaxed);
        self.motion_z.store(motion.2.to_bits(), Ordering::Relaxed);
    }

    pub fn rotation_and_motion(&self) -> (f32, f32, f32, f32, f32, (f64, f64, f64)) {
        (
            f32::from_bits(self.yaw.load(Ordering::Relaxed)),
            f32::from_bits(self.pitch.load(Ordering::Relaxed)),
            f32::from_bits(self.body_yaw.load(Ordering::Relaxed)),
            f32::from_bits(self.head_yaw.load(Ordering::Relaxed)),
            f32::from_bits(self.head_pitch.load(Ordering::Relaxed)),
            (
                f64::from_bits(self.motion_x.load(Ordering::Relaxed)),
                f64::from_bits(self.motion_y.load(Ordering::Relaxed)),
                f64::from_bits(self.motion_z.load(Ordering::Relaxed)),
            ),
        )
    }

    pub fn tags(&self) -> [u64; 4] {
        *self.tags.read().expect("tags lock")
    }

    pub fn role(&self) -> String {
        self.role.read().expect("role lock").clone()
    }

    pub fn set_role(&self, role: &str) {
        *self.role.write().expect("role lock") = role.to_string();
    }

    pub fn extra_privileges(&self) -> Vec<String> {
        let mut values: Vec<_> = self
            .extra_privileges
            .read()
            .expect("extra privileges lock")
            .iter()
            .cloned()
            .collect();
        values.sort();
        values
    }

    pub fn denied_privileges(&self) -> Vec<String> {
        let mut values: Vec<_> = self
            .denied_privileges
            .read()
            .expect("denied privileges lock")
            .iter()
            .cloned()
            .collect();
        values.sort();
        values
    }

    pub fn set_extra_privileges(&self, privileges: Vec<String>) {
        let mut set = self
            .extra_privileges
            .write()
            .expect("extra privileges lock");
        set.clear();
        set.extend(privileges);
    }

    pub fn set_denied_privileges(&self, privileges: Vec<String>) {
        let mut set = self
            .denied_privileges
            .write()
            .expect("denied privileges lock");
        set.clear();
        set.extend(privileges);
    }

    pub fn game_mode(&self) -> i32 {
        self.game_mode.load(Ordering::Relaxed)
    }

    pub fn set_game_mode(&self, mode: i32) {
        self.game_mode.store(mode, Ordering::Relaxed);
    }

    pub fn move_speed(&self) -> i32 {
        self.move_speed.load(Ordering::Relaxed)
    }

    pub fn set_move_speed(&self, speed: i32) {
        self.move_speed.store(speed.max(1), Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn debug_enabled(&self) -> bool {
        self.debug.load(Ordering::Relaxed)
    }

    pub fn set_debug_enabled(&self, enabled: bool) {
        self.debug.store(enabled, Ordering::Relaxed);
    }

    pub fn view_distance(&self) -> i32 {
        self.view_distance.load(Ordering::Relaxed)
    }

    pub fn set_view_distance(&self, value: i32) {
        self.view_distance.store(value.max(0), Ordering::Relaxed);
    }

    pub fn picking_range(&self) -> i32 {
        self.picking_range.load(Ordering::Relaxed)
    }

    pub fn set_picking_range(&self, value: i32) {
        self.picking_range.store(value.max(1), Ordering::Relaxed);
    }

    pub fn chunk_center(&self) -> Option<(i32, i32)> {
        let packed = self.chunk_center.load(Ordering::Relaxed);
        if packed == i64::MIN {
            None
        } else {
            Some(((packed >> 32) as i32, packed as u32 as i32))
        }
    }

    pub fn set_chunk_center(&self, center: (i32, i32)) {
        let packed = ((center.0 as i64) << 32) | (center.1 as u32 as i64);
        self.chunk_center.store(packed, Ordering::Relaxed);
    }

    pub fn stream_target(&self) -> Option<(i32, i32)> {
        let packed = self.stream_target.load(Ordering::Relaxed);
        if packed == i64::MIN {
            None
        } else {
            Some(((packed >> 32) as i32, packed as u32 as i32))
        }
    }

    pub fn set_stream_target(&self, center: (i32, i32)) {
        let packed = ((center.0 as i64) << 32) | (center.1 as u32 as i64);
        self.stream_target.store(packed, Ordering::Relaxed);
    }

    pub fn set_stream_incomplete(&self, incomplete: bool) {
        self.stream_incomplete.store(incomplete, Ordering::Relaxed);
    }

    /// Record `slots` as the client's view of inventory `kind` and return the
    /// view it replaces.
    pub fn swap_sent_inventory(
        &self,
        kind: &str,
        slots: Vec<Option<proto::ItemStack>>,
    ) -> Option<Vec<Option<proto::ItemStack>>> {
        self.sent_inventories
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(kind.to_string(), slots)
    }

    /// Clear and return the incomplete-stream flag.
    pub fn take_stream_incomplete(&self) -> bool {
        self.stream_incomplete.swap(false, Ordering::Relaxed)
    }

    /// True roughly once per second at a normal 15 Hz movement rate, used to
    /// rate-limit re-sending the position version attribute.
    pub fn should_resend_position_version(&self) -> bool {
        self.version_resync.fetch_add(1, Ordering::Relaxed) % 15 == 0
    }

    pub fn free_move(&self) -> bool {
        self.free_move.load(Ordering::Relaxed)
    }

    pub fn set_free_move(&self, value: bool) {
        self.free_move.store(value, Ordering::Relaxed);
    }

    pub fn no_clip(&self) -> bool {
        self.no_clip.load(Ordering::Relaxed)
    }

    pub fn set_no_clip(&self, value: bool) {
        self.no_clip.store(value, Ordering::Relaxed);
    }

    pub fn free_move_plane_lock(&self) -> i32 {
        self.free_move_plane_lock.load(Ordering::Relaxed)
    }

    pub fn set_free_move_plane_lock(&self, value: i32) {
        self.free_move_plane_lock.store(value, Ordering::Relaxed);
    }

    pub fn immersive_fp_mode(&self) -> bool {
        self.immersive_fp_mode.load(Ordering::Relaxed)
    }

    pub fn set_immersive_fp_mode(&self, value: bool) {
        self.immersive_fp_mode.store(value, Ordering::Relaxed);
    }

    pub fn render_meta_blocks(&self) -> i32 {
        self.render_meta_blocks.load(Ordering::Relaxed)
    }

    pub fn set_render_meta_blocks(&self, value: i32) {
        self.render_meta_blocks.store(value, Ordering::Relaxed);
    }

    pub fn item_collect_mode(&self) -> i32 {
        self.item_collect_mode.load(Ordering::Relaxed)
    }

    pub fn set_item_collect_mode(&self, value: i32) {
        self.item_collect_mode.store(value, Ordering::Relaxed);
    }

    pub fn shift_key(&self) -> bool {
        self.shift_key.load(Ordering::Relaxed)
    }

    pub fn set_shift_key(&self, down: bool) {
        self.shift_key.store(down, Ordering::Relaxed);
    }

    pub fn ctrl_key(&self) -> bool {
        self.ctrl_key.load(Ordering::Relaxed)
    }

    pub fn set_ctrl_key(&self, down: bool) {
        self.ctrl_key.store(down, Ordering::Relaxed);
    }

    pub fn set_controls(&self, controls: u32) {
        self.controls.store(controls, Ordering::Relaxed);
    }

    pub fn set_mount_controls(&self, controls: i32) {
        self.mount_controls.store(controls, Ordering::Relaxed);
    }

    pub fn mount_controls(&self) -> i32 {
        self.mount_controls.load(Ordering::Relaxed)
    }

    pub fn controls(&self) -> u32 {
        self.controls.load(Ordering::Relaxed)
    }

    pub fn set_move_key(&self, key: i32, down: bool) -> bool {
        if !(0..64).contains(&key) {
            return false;
        }
        let bit = 1u64 << key;
        let previous = if down {
            self.move_keys.fetch_or(bit, Ordering::Relaxed)
        } else {
            self.move_keys.fetch_and(!bit, Ordering::Relaxed)
        };
        (previous & bit != 0) != down
    }

    pub fn move_key(&self, key: i32) -> bool {
        (0..64).contains(&key) && self.move_keys.load(Ordering::Relaxed) & (1u64 << key) != 0
    }

    pub fn sneak(&self) -> bool {
        self.move_key(5)
    }

    #[allow(dead_code)]
    pub fn tool_mode(&self) -> i32 {
        self.tool_mode.load(Ordering::Relaxed)
    }

    pub fn set_tool_mode(&self, value: i32) {
        self.tool_mode.store(value.max(0), Ordering::Relaxed);
    }

    pub fn set_tags(&self, tags: [u64; 4]) {
        *self.tags.write().expect("tags lock") = tags;
    }

    pub fn roster_frame(&self) -> Arc<[u8]> {
        Arc::clone(&self.roster_frame.read().expect("roster lock"))
    }

    pub fn player_data_frame(&self) -> Arc<[u8]> {
        Arc::clone(&self.player_data_frame.read().expect("player data lock"))
    }

    pub fn entity_spawn_frame(&self) -> Option<Arc<[u8]>> {
        self.entity_spawn_frame
            .read()
            .expect("entity spawn lock")
            .clone()
    }

    pub fn set_remote_frames(
        &self,
        roster_frame: Option<Arc<[u8]>>,
        player_data_frame: Option<Arc<[u8]>>,
        entity_spawn_frame: Option<Option<Arc<[u8]>>>,
    ) {
        if let Some(frame) = roster_frame {
            *self.roster_frame.write().expect("roster lock") = frame;
        }
        if let Some(frame) = player_data_frame {
            *self.player_data_frame.write().expect("player data lock") = frame;
            self.data_version.fetch_add(1, Ordering::Release);
        }
        if let Some(frame) = entity_spawn_frame {
            *self.entity_spawn_frame.write().expect("entity spawn lock") = frame;
        }
    }

    pub fn data_version(&self) -> u64 {
        self.data_version.load(Ordering::Acquire)
    }

    /// Install the entity sync blob captured from the official server. The
    /// same bytes back both the spawn packet and the first full attribute
    /// update.
    pub fn set_entity_data(&self, data: Option<Vec<u8>>) {
        *self.attributes_data.write().expect("attributes data lock") = data;
        self.dirty_paths.write().expect("dirty paths lock").clear();
        self.full_attributes.store(true, Ordering::Release);
        self.rebuild_attribute_frames();
    }

    /// Mutate the watched-attribute tree and republish the changed attributes.
    ///
    /// Post-spawn updates must use `EntityAttributeUpdate` (id 38). Sending a
    /// full `EntityAttributes` (id 37) message makes the client call
    /// `Entity.FromBytes`, which overwrites its position and camera look
    /// direction with the server's copy and produces constant rubber-banding.
    pub fn attribute_double(&self, path: &str) -> Option<f64> {
        let guard = self.attributes_data.read().expect("attributes data lock");
        let data = guard.as_ref()?;
        let (_, tree, _) = treeattr::split_entity_data(data)?;
        treeattr::get_float_path(&tree, path).map(f64::from)
    }

    pub fn update_attributes(&self, mutate: impl FnOnce(&mut treeattr::Tree)) {
        self.update_attributes_forcing(mutate, &[]);
    }

    /// Like `update_attributes`, but always includes the listed top-level
    /// watched paths in the next partial update even when their value did not
    /// change. Used for attributes the client also simulates locally, so the
    /// server can periodically reassert the authoritative value.
    pub fn update_attributes_forcing(
        &self,
        mutate: impl FnOnce(&mut treeattr::Tree),
        force: &[&str],
    ) {
        let changed = {
            let mut guard = self.attributes_data.write().expect("attributes data lock");
            let Some(data) = guard.as_ref() else {
                return;
            };
            let Some((entity_id, mut tree, suffix)) = treeattr::split_entity_data(data) else {
                return;
            };
            let before = tree.clone();
            mutate(&mut tree);
            let mutated = tree.clone();
            *guard = Some(treeattr::join_entity_data(entity_id, &tree, &suffix));

            let mut changed = HashSet::new();
            for (key, old) in &before {
                match mutated.iter().find(|(name, _)| name == key) {
                    Some((_, new)) if new != old => {
                        changed.insert(key.clone());
                    }
                    None => {
                        changed.insert(key.clone());
                    }
                    _ => {}
                }
            }
            for (key, _) in &mutated {
                if !before.iter().any(|(name, _)| name == key) {
                    changed.insert(key.clone());
                }
            }
            // Head rotation belongs to the client's camera, not to the
            // survival/class attribute feed.
            changed.remove("headYaw");
            changed.remove("headPitch");
            changed
        };
        if changed.is_empty() && force.is_empty() {
            return;
        }
        {
            let mut dirty = self.dirty_paths.write().expect("dirty paths lock");
            dirty.extend(changed);
            for path in force {
                dirty.insert((*path).to_string());
            }
        }
        self.rebuild_attribute_frames();
    }

    fn rebuild_attribute_frames(&self) {
        let data = {
            self.attributes_data
                .read()
                .expect("attributes data lock")
                .clone()
        };
        // Spawn and full-resync blobs still carry the entity position and head
        // rotation, so keep those fields current for observers that receive
        // the full entity for the first time.
        let data = data.map(|data| {
            let position = self.position();
            let (yaw, pitch, _body_yaw, head_yaw, head_pitch, motion) = self.rotation_and_motion();
            let patched = treeattr::set_entity_state(
                &data, position.x, position.y, position.z, yaw, pitch, head_yaw, head_pitch, motion,
            )
            .unwrap_or(data);
            *self.attributes_data.write().expect("attributes data lock") = Some(patched.clone());
            patched
        });
        let full = self.full_attributes.swap(false, Ordering::AcqRel);
        let (spawn_frame, attributes_frame) = match data {
            Some(data) => {
                let entity = proto::Entity {
                    entity_type: Some(self.entity_type.clone()),
                    entity_id: Some(self.entity_id),
                    simulation_range: Some(self.simulation_range),
                    data: Some(data.clone()),
                };
                let spawn =
                    packets::frame(&packets::entity_spawn(vec![entity]), self.compress).into();
                let attributes = if full {
                    self.dirty_paths.write().expect("dirty paths lock").clear();
                    Some(
                        packets::frame(
                            &packets::entity_attributes(self.entity_id, data),
                            self.compress,
                        )
                        .into(),
                    )
                } else {
                    let paths = {
                        let mut paths: Vec<String> = self
                            .dirty_paths
                            .read()
                            .expect("dirty paths lock")
                            .iter()
                            .cloned()
                            .collect();
                        paths.sort();
                        paths
                    };
                    if paths.is_empty() {
                        None
                    } else {
                        let tree = treeattr::split_entity_data(&data).map(|(_, tree, _)| tree);
                        let attributes = paths
                            .into_iter()
                            .map(|path| {
                                let value = tree.as_ref().and_then(|tree| {
                                    tree.iter()
                                        .find(|(name, _)| name == &path)
                                        .map(|(_, value)| treeattr::encode_attribute(value))
                                });
                                (path, value)
                            })
                            .collect();
                        Some(
                            packets::frame(
                                &packets::entity_attribute_update(self.entity_id, attributes),
                                self.compress,
                            )
                            .into(),
                        )
                    }
                };
                (Some(spawn), attributes)
            }
            None => (None, None),
        };
        *self.entity_spawn_frame.write().expect("entity spawn lock") = spawn_frame;
        let has_attributes = attributes_frame.is_some();
        *self
            .attributes_frame
            .write()
            .expect("attributes frame lock") = attributes_frame;
        if has_attributes {
            self.attributes_version.fetch_add(1, Ordering::Release);
        }
    }

    pub fn attributes_frame(&self) -> Option<Arc<[u8]>> {
        self.attributes_frame
            .read()
            .expect("attributes frame lock")
            .clone()
    }

    pub fn attributes_version(&self) -> u64 {
        self.attributes_version.load(Ordering::Acquire)
    }

    /// Set the current health and mark the watched `health` tree dirty.
    #[allow(dead_code)]
    pub fn set_health(&self, current: f32) {
        let current = current.max(0.0);
        self.health
            .store((current * 100.0).round() as i32, Ordering::Relaxed);
        self.update_attributes(|tree| {
            treeattr::set_float_path(tree, "health/currenthealth", current);
            treeattr::set_float_path(tree, "health/previousHealthValue", current);
        });
    }

    /// Mark this client as TCP-only for entity positions. Returns true the
    /// first time the state changes.
    pub fn mark_position_fallback(&self) -> bool {
        !self
            .position_fallback_requested
            .swap(true, Ordering::AcqRel)
    }

    pub fn position_fallback_requested(&self) -> bool {
        self.position_fallback_requested.load(Ordering::Acquire)
    }

    /// False exactly once: send the client an authoritative position for its
    /// own entity. Vanilla does this when spawning the entity; the client's
    /// `EntityBehaviorInterpolatePosition` needs it to remove itself from the
    /// local player, otherwise it continuously lerps the camera back to the
    /// spawn rotation.
    pub fn take_initial_pose(&self) -> bool {
        !self.initial_pose_sent.swap(true, Ordering::AcqRel)
    }

    /// Ask the client to fall back to TCP position updates exactly once.
    /// Used when the UDP idle timeout expires and when an interaction target
    /// proves that the server's last position is stale.
    pub fn request_position_fallback(&self) -> bool {
        if !self.mark_position_fallback() {
            return false;
        }
        let frame: Arc<[u8]> = packets::frame(&packets::request_position_tcp(), false).into();
        self.outbound.push(Outbound::Frame(frame));
        true
    }

    /// Build the vanilla `EntityPosition` payload for this player.
    ///
    /// The official server uses the entity's last received controls and its
    /// current body/head rotation and motion. Keeping this in one place makes
    /// the UDP input echo, TCP fallback and visibility snapshots byte-for-byte
    /// consistent.
    pub fn position_entry_payload(&self, tick: i32, teleport: bool) -> Vec<u8> {
        const SCALE: f64 = 16_384.0;
        const ROT_SCALE: f32 = 1024.0;
        let position = self.position();
        let (_, _, body_yaw, head_yaw, head_pitch, motion) = self.rotation_and_motion();
        let extra = packets::PositionExtra {
            body_yaw: (body_yaw * ROT_SCALE) as i32,
            head_yaw: (head_yaw * ROT_SCALE) as i32,
            head_pitch: (head_pitch * ROT_SCALE) as i32,
            motion_x: (motion.0 * SCALE) as i64,
            motion_y: (motion.1 * SCALE) as i64,
            motion_z: (motion.2 * SCALE) as i64,
            position_version: self.position_version.load(Ordering::Relaxed),
            teleport,
            tags: self.tags(),
            mount_controls: self.mount_controls(),
            ..Default::default()
        };
        packets::position_entry_payload(
            self.entity_id,
            (position.x * SCALE) as i64,
            (position.y * SCALE) as i64,
            (position.z * SCALE) as i64,
            (position.yaw * ROT_SCALE) as i32,
            (position.pitch * ROT_SCALE) as i32,
            tick,
            self.controls() as i32,
            &extra,
        )
    }

    pub fn health_value(&self) -> f32 {
        self.health.load(Ordering::Relaxed) as f32 / 100.0
    }

    pub fn max_health_value(&self) -> f32 {
        self.max_health.load(Ordering::Relaxed) as f32 / 100.0
    }

    /// `Entity.IsActivityRunning("invulnerable")`.
    pub fn invulnerable(&self) -> bool {
        self.invulnerable_until
            .lock()
            .expect("invulnerable lock")
            .is_some_and(|until| std::time::Instant::now() < until)
    }

    /// End the `invulnerable` activity early (tests landing hits in a row).
    #[cfg(test)]
    pub fn clear_invulnerable(&self) {
        *self.invulnerable_until.lock().expect("invulnerable lock") = None;
    }

    /// `EntityBehaviorCollectEntities`: while `invulnerable` runs the player
    /// collects nothing and then waits three more entity ticks.
    pub fn collect_blocked(&self) -> bool {
        self.invulnerable_until
            .lock()
            .expect("invulnerable lock")
            .is_some_and(|until| {
                std::time::Instant::now() < until + std::time::Duration::from_millis(3 * 33)
            })
    }

    /// Apply melee damage. Returns true when the hit landed.
    pub fn receive_damage(&self, amount: f32) -> bool {
        if amount > 0.0 {
            self.set_sleeping(false);
        }
        self.receive_damage_from(amount, None)
    }

    /// `Entity.ReceiveDamage`: health, `onHurtCounter`/`onHurt` (the
    /// client's hurt reaction) and, with `knockback = (kbdir, onHurtDir)`,
    /// the `kbdirX/Y/Z` knockback the client applies to its own player.
    pub fn receive_damage_from(&self, amount: f32, knockback: Option<([f64; 3], f32)>) -> bool {
        if !self.alive.load(Ordering::Acquire) {
            return false;
        }
        let amount = amount.max(0.0);
        let previous = self.health_value();
        let next = (previous - amount).max(0.0);
        self.health
            .store((next * 100.0).round() as i32, Ordering::Relaxed);
        let died = next <= 0.0;
        self.update_attributes(|tree| {
            treeattr::set_float_path(tree, "health/previousHealthValue", previous);
            treeattr::set_float_path(tree, "health/currenthealth", next);
            if amount > 0.0 {
                let counter = treeattr::get_float_path(tree, "onHurtCounter").unwrap_or(0.0) as i32;
                treeattr::set_int_path(tree, "onHurtCounter", counter.wrapping_add(1));
                let (kb, dir) = knockback.unwrap_or(([0.0; 3], -999.0));
                treeattr::set_float_path(tree, "onHurtDir", dir);
                treeattr::set_double_path(tree, "kbdirX", kb[0]);
                treeattr::set_double_path(tree, "kbdirY", kb[1]);
                treeattr::set_double_path(tree, "kbdirZ", kb[2]);
            }
            treeattr::set_float_path(tree, "onHurt", amount);
            if died {
                treeattr::set_int_path(tree, "entityDead", 1);
            }
        });
        // `EntityBehaviorHealth` `onHurt` listener: a counted hit above 0.05
        // starts the 500 ms `invulnerable` activity.
        if amount > 0.05 {
            *self.invulnerable_until.lock().expect("invulnerable lock") =
                Some(std::time::Instant::now() + std::time::Duration::from_millis(500));
        }
        if died {
            self.alive.store(false, Ordering::Release);
            self.deaths.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// Apply a character selection. Missing parts keep their previous value.
    pub fn set_skin(
        &self,
        parts: &[(String, String)],
        character_class: Option<&str>,
        voice_type: Option<&str>,
        voice_pitch: Option<&str>,
    ) {
        self.update_attributes(|tree| {
            for (part, variant) in parts {
                treeattr::set_string_path(
                    tree,
                    &format!("skinConfig/appliedParts/{part}"),
                    variant,
                );
            }
            if let Some(class) = character_class {
                treeattr::set_string_path(tree, "characterClass", class);
            }
            if let Some(voice) = voice_type {
                treeattr::set_string_path(tree, "voicetype", voice);
            }
            if let Some(pitch) = voice_pitch {
                treeattr::set_string_path(tree, "voicepitch", pitch);
            }
        });
    }

    pub fn mark_ready(&self) {
        self.ready.store(true, Ordering::Release);
    }

    /// Vanilla `ConnectedClient.LastActivityTotalMs`: `PlayerReady` and
    /// changed movement keys count as activity. Being active also clears the
    /// AFK warning on the next check.
    pub fn mark_activity(&self, now_ms: u64) {
        self.last_activity_ms.store(now_ms, Ordering::Relaxed);
        self.afk_warned.store(false, Ordering::Relaxed);
    }

    pub fn last_activity_ms(&self) -> u64 {
        self.last_activity_ms.load(Ordering::Relaxed)
    }

    pub fn set_ping_rtt_ms(&self, value: i32) {
        self.ping_rtt_ms.store(value.max(0), Ordering::Relaxed);
    }

    pub fn ping_rtt_ms(&self) -> i32 {
        self.ping_rtt_ms.load(Ordering::Relaxed)
    }

    pub fn afk_warned(&self) -> bool {
        self.afk_warned.load(Ordering::Relaxed)
    }

    pub fn set_afk_warned(&self, warned: bool) {
        self.afk_warned.store(warned, Ordering::Relaxed);
    }

    /// Use a custom "left the game" line on disconnect, matching vanilla's
    /// `DisconnectPlayer(..., othersKickmessage, ...)`.
    pub fn set_leave_message(&self, message: String) {
        *self.leave_message.lock().expect("leave message lock") = Some(message);
    }

    pub fn take_leave_message(&self) -> Option<String> {
        self.leave_message
            .lock()
            .expect("leave message lock")
            .take()
    }

    #[allow(dead_code)]
    pub fn mark_dead(&self, health: i32) {
        self.set_health(health as f32);
        self.alive.store(false, Ordering::Release);
        self.deaths.fetch_add(1, Ordering::Relaxed);
    }

    pub fn revive(&self) {
        self.set_death_total_hours(None);
        let max = self.max_health_value();
        self.health
            .store(self.max_health.load(Ordering::Relaxed), Ordering::Relaxed);
        self.update_attributes(|tree| {
            treeattr::set_int_path(tree, "entityDead", 0);
            treeattr::set_float_path(tree, "health/currenthealth", max);
            treeattr::set_float_path(tree, "health/previousHealthValue", max);
        });
        self.alive.store(true, Ordering::Release);
        self.position_version.fetch_add(1, Ordering::Relaxed);
        let version = self.position_version.load(Ordering::Relaxed);
        self.update_attributes(|tree| {
            treeattr::set_int_path(tree, "positionVersionNumber", version);
        });
    }

    #[allow(dead_code)]
    pub fn damage(&self, amount: f32) -> f32 {
        self.receive_damage(amount);
        self.health_value()
    }

    pub fn set_all_chunks_subscribed(&self) {
        self.all_chunks.store(true, Ordering::Release);
    }

    pub fn subscribe_chunks<I: IntoIterator<Item = (i32, i32, i32)>>(&self, chunks: I) {
        let mut subscribed = self
            .subscribed_chunks
            .write()
            .expect("chunk subscription lock");
        subscribed.extend(chunks);
    }

    pub fn unsubscribe_chunks<I: IntoIterator<Item = (i32, i32, i32)>>(&self, chunks: I) {
        let mut subscribed = self
            .subscribed_chunks
            .write()
            .expect("chunk subscription lock");
        for chunk in chunks {
            subscribed.remove(&chunk);
        }
    }

    pub fn is_subscribed_to_chunk(&self, chunk: (i32, i32, i32)) -> bool {
        self.all_chunks.load(Ordering::Acquire)
            || self
                .subscribed_chunks
                .read()
                .expect("chunk subscription lock")
                .contains(&chunk)
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn inventory(&self) -> PlayerInventory {
        self.inventory
            .read()
            .expect("inventory lock poisoned")
            .clone()
    }

    pub fn with_inventory<R>(&self, f: impl FnOnce(&mut PlayerInventory) -> R) -> R {
        let mut inventory = self.inventory.write().expect("inventory lock poisoned");
        f(&mut inventory)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedBlock {
    x: i32,
    y: i32,
    z: i32,
    id: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReinforcementState {
    #[serde(default)]
    pub strength: i32,
    #[serde(default)]
    pub player_uid: String,
    #[serde(default)]
    pub player_name: String,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub locked_code: Option<String>,
    #[serde(default)]
    pub group_uid: i32,
    #[serde(default)]
    pub group_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedReinforcement {
    x: i32,
    y: i32,
    z: i32,
    #[serde(flatten)]
    state: ReinforcementState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedMicroblock {
    x: i32,
    y: i32,
    z: i32,
    data: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedStack {
    #[serde(default = "default_item_class")]
    item_class: i32,
    #[serde(default)]
    item_id: i32,
    #[serde(default)]
    stack_size: i32,
    #[serde(default)]
    attributes: Option<Vec<u8>>,
}

fn default_item_class() -> i32 {
    -1
}

/// A lock-free "may this chunk have entries" filter in front of a locked
/// per-chunk map. Block lookups are by far the hottest world operation and
/// almost all of them hit chunks without edits; checking a bit here instead
/// of taking the shared lock keeps collision and AI threads from bouncing the
/// lock's cache line. Bits are only ever set (false positives fall through to
/// the map), and are set before the map insert.
static NEXT_WORLD_ID: AtomicU64 = AtomicU64::new(1);

const GENERATED_CACHE_SLOTS: usize = 4;

type GeneratedSlot = Option<(u64, u64, (i32, i32), Arc<GeneratedChunkData>)>;

struct GeneratedColumnCache {
    slots: [GeneratedSlot; GENERATED_CACHE_SLOTS],
    next: usize,
    /// Slot of the most recent hit, checked first.
    last: usize,
}

impl GeneratedColumnCache {
    const fn new() -> Self {
        Self {
            slots: [const { None }; GENERATED_CACHE_SLOTS],
            next: 0,
            last: 0,
        }
    }
}

thread_local! {
    // Const-initialised so each access skips the lazy-init check.
    static GENERATED_COLUMN_CACHE: std::cell::RefCell<GeneratedColumnCache> =
        const { std::cell::RefCell::new(GeneratedColumnCache::new()) };
}

struct ChunkFilter {
    bits: Box<[AtomicU64]>,
}

impl ChunkFilter {
    const BITS: usize = 1 << 16;

    fn new() -> Self {
        Self {
            bits: (0..Self::BITS / 64).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    fn bit(key: (i32, i32, i32)) -> usize {
        let h = (key.0 as u32 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ (key.1 as u32 as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
            ^ (key.2 as u32 as u64).wrapping_mul(0x1656_67B1_9E37_79F9);
        ((h ^ (h >> 29)) as usize) & (Self::BITS - 1)
    }

    fn mark(&self, key: (i32, i32, i32)) {
        let bit = Self::bit(key);
        let word = &self.bits[bit / 64];
        let mask = 1u64 << (bit % 64);
        if word.load(Ordering::Relaxed) & mask == 0 {
            word.fetch_or(mask, Ordering::SeqCst);
        }
    }

    fn may_contain(&self, key: (i32, i32, i32)) -> bool {
        let bit = Self::bit(key);
        self.bits[bit / 64].load(Ordering::SeqCst) & (1u64 << (bit % 64)) != 0
    }
}

fn chunk_key(pos: (i32, i32, i32)) -> (i32, i32, i32) {
    (
        pos.0.div_euclid(32),
        pos.1.div_euclid(32),
        pos.2.div_euclid(32),
    )
}

impl From<&proto::ItemStack> for SavedStack {
    fn from(stack: &proto::ItemStack) -> Self {
        Self {
            item_class: stack.item_class.unwrap_or(-1),
            item_id: stack.item_id.unwrap_or(0),
            stack_size: stack.stack_size.unwrap_or(0),
            attributes: stack.attributes.clone(),
        }
    }
}

impl From<&SavedStack> for proto::ItemStack {
    fn from(stack: &SavedStack) -> Self {
        Self {
            item_class: Some(stack.item_class),
            item_id: Some(stack.item_id),
            stack_size: Some(stack.stack_size),
            attributes: stack.attributes.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClayFormState {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub base_material: proto::ItemStack,
    pub work_item: proto::ItemStack,
    /// 16x16x16 voxels, indexed `x * 256 + y * 16 + z`.
    pub voxels: Vec<bool>,
    pub available_voxels: i32,
    /// Recipe id, or -1 when no recipe is selected.
    pub selected_recipe: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedClayForm {
    x: i32,
    y: i32,
    z: i32,
    base_material: Option<SavedStack>,
    work_item: Option<SavedStack>,
    #[serde(default)]
    voxels: Vec<u8>,
    #[serde(default)]
    available_voxels: i32,
    #[serde(default = "default_clay_recipe")]
    selected_recipe: i32,
}

fn default_clay_recipe() -> i32 {
    -1
}

impl SavedClayForm {
    fn from_state(form: &ClayFormState) -> Self {
        let mut voxels = vec![0u8; 512];
        for (index, solid) in form.voxels.iter().take(4096).enumerate() {
            if *solid {
                voxels[index / 8] |= 1 << (index % 8);
            }
        }
        Self {
            x: form.x,
            y: form.y,
            z: form.z,
            base_material: Some(SavedStack::from(&form.base_material)),
            work_item: Some(SavedStack::from(&form.work_item)),
            voxels,
            available_voxels: form.available_voxels,
            selected_recipe: form.selected_recipe,
        }
    }

    fn to_state(&self) -> Option<ClayFormState> {
        let base_material: proto::ItemStack = self.base_material.as_ref()?.into();
        let work_item: proto::ItemStack = self.work_item.as_ref()?.into();
        let mut voxels = vec![false; 4096];
        for (index, solid) in voxels.iter_mut().enumerate() {
            if let Some(byte) = self.voxels.get(index / 8) {
                *solid = byte & (1 << (index % 8)) != 0;
            }
        }
        Some(ClayFormState {
            x: self.x,
            y: self.y,
            z: self.z,
            base_material,
            work_item,
            voxels,
            available_voxels: self.available_voxels,
            selected_recipe: self.selected_recipe,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct SavedInventory {
    #[serde(default)]
    hotbar: Vec<SavedStack>,
    #[serde(default)]
    backpack: Vec<SavedStack>,
    #[serde(default)]
    character: Vec<SavedStack>,
    #[serde(default)]
    crafting: Vec<SavedStack>,
    #[serde(default)]
    ground: Vec<SavedStack>,
    #[serde(default)]
    mouse: Vec<SavedStack>,
    #[serde(default)]
    active_slot: i32,
}

impl From<&PlayerInventory> for SavedInventory {
    fn from(inventory: &PlayerInventory) -> Self {
        fn save_slots(slots: &[Option<proto::ItemStack>]) -> Vec<SavedStack> {
            slots
                .iter()
                .map(|slot| {
                    slot.as_ref().map(SavedStack::from).unwrap_or(SavedStack {
                        item_class: -1,
                        item_id: 0,
                        stack_size: 0,
                        attributes: None,
                    })
                })
                .collect()
        }
        Self {
            hotbar: save_slots(&inventory.hotbar),
            backpack: save_slots(&inventory.backpack),
            character: save_slots(&inventory.character),
            crafting: save_slots(&inventory.crafting),
            ground: save_slots(&inventory.ground),
            mouse: save_slots(&inventory.mouse),
            active_slot: inventory.active_slot,
        }
    }
}

impl From<SavedInventory> for PlayerInventory {
    fn from(saved: SavedInventory) -> Self {
        fn load_slots(slots: Vec<SavedStack>, capacity: usize) -> Vec<Option<proto::ItemStack>> {
            let mut out: Vec<Option<proto::ItemStack>> = slots
                .iter()
                .map(|stack| {
                    if stack.item_class < 0 || stack.item_id == 0 {
                        None
                    } else {
                        Some(stack.into())
                    }
                })
                .take(capacity)
                .collect();
            out.resize(capacity, None);
            out
        }
        Self {
            hotbar: load_slots(saved.hotbar, HOTBAR_SLOTS),
            backpack: load_slots(saved.backpack, BACKPACK_SLOTS),
            character: load_slots(saved.character, CHARACTER_SLOTS),
            crafting: load_slots(saved.crafting, CRAFTING_SLOTS),
            ground: load_slots(saved.ground, 1),
            mouse: load_slots(saved.mouse, 1),
            active_slot: saved.active_slot,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedCharacter {
    #[serde(default)]
    pub skin_parts: Vec<(String, String)>,
    #[serde(default)]
    pub character_class: Option<String>,
    #[serde(default)]
    pub voice_type: Option<String>,
    #[serde(default)]
    pub voice_pitch: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct CharacterDates {
    /// Unix seconds; 0 when the player has never joined.
    #[serde(default)]
    pub first_join: i64,
    /// Unix seconds of the last confirmed character selection; 0 when none.
    #[serde(default)]
    pub last_selection: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BanEntry {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub uid: String,
    #[serde(default)]
    pub reason: String,
    /// Unix seconds; None means permanent.
    #[serde(default)]
    pub until: Option<i64>,
    #[serde(default)]
    pub by: String,
}

impl BanEntry {
    pub fn expired(&self) -> bool {
        self.until.is_some_and(|until| until <= unix_now_seconds())
    }
}

fn unix_now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DoorState {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    /// Closed-door facing in degrees (0, 90, 180 or 270).
    #[serde(default)]
    pub rot: i32,
    #[serde(default)]
    pub opened: bool,
    #[serde(default = "default_door_width")]
    pub width: i32,
    #[serde(default = "default_door_height")]
    pub height: i32,
    #[serde(default)]
    pub invert_handles: bool,
}

fn default_door_width() -> i32 {
    1
}

fn default_door_height() -> i32 {
    2
}

impl DoorState {
    pub fn new(pos: (i32, i32, i32), rot: i32, width: i32, height: i32) -> Self {
        Self {
            x: pos.0,
            y: pos.1,
            z: pos.2,
            rot,
            opened: false,
            width: width.max(1),
            height: height.max(1),
            invert_handles: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct TrapdoorState {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    #[serde(default)]
    pub opened: bool,
    #[serde(default = "default_trapdoor_face")]
    pub attached_face: i32,
    #[serde(default)]
    pub rot_deg: i32,
}

fn default_trapdoor_face() -> i32 {
    4
}

impl TrapdoorState {
    pub fn new(pos: (i32, i32, i32), attached_face: i32, rot_deg: i32, opened: bool) -> Self {
        Self {
            x: pos.0,
            y: pos.1,
            z: pos.2,
            opened,
            attached_face: attached_face.clamp(0, 5),
            rot_deg: rot_deg.rem_euclid(360),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct SaveData {
    version: u32,
    total_seconds: i64,
    total_seconds_start: i64,
    #[serde(default)]
    blocks: Vec<SavedBlock>,
    /// Fluid-layer edits. Kept separate from `blocks` because vanilla stores
    /// liquids in a second per-chunk layer.
    #[serde(default)]
    liquids: Vec<SavedBlock>,
    #[serde(default)]
    microblocks: Vec<SavedMicroblock>,
    #[serde(default)]
    reinforcements: Vec<SavedReinforcement>,
    /// Chunks whose official-save `reinforcements` moddata was already
    /// imported. This prevents removed reinforcements from reappearing when a
    /// chunk unloads and streams again.
    #[serde(default)]
    reinforcement_chunks: Vec<(i32, i32, i32)>,
    /// Changed decor lists keyed by `"chunkX,chunkY,chunkZ"`.
    #[serde(default)]
    decor_edits: HashMap<String, Vec<(i32, i32)>>,
    /// Block-entity trees placed at runtime by schematic pastes
    /// (`/wgen structures spawn`, `/wgen testvillage`).
    #[serde(default)]
    runtime_block_entities: Vec<((i32, i32, i32), Vec<u8>)>,
    #[serde(default)]
    claims: Vec<crate::claims::Claim>,
    #[serde(default)]
    waypoints: Vec<crate::waypoints::Waypoint>,
    #[serde(default)]
    death_waypointing: HashMap<String, bool>,
    #[serde(default)]
    signs: Vec<SavedSign>,
    #[serde(default)]
    support_beams: Vec<SavedSupportBeam>,
    #[serde(default)]
    rift_weather: Option<RiftWeatherState>,
    #[serde(default)]
    rifts: Vec<RiftState>,
    #[serde(default)]
    doors: Vec<DoorState>,
    #[serde(default)]
    teleporter_locations: Vec<crate::teleporters::TeleporterLocation>,
    #[serde(default)]
    last_deaths: HashMap<String, (i32, i32, i32)>,
    #[serde(default)]
    trapdoors: Vec<TrapdoorState>,
    #[serde(default)]
    covers: Vec<SavedBlock>,
    #[serde(default)]
    clay_forms: Vec<SavedClayForm>,
    #[serde(default)]
    dungeon_regions: HashMap<String, vs_worldgen::dungeons::DungeonRegionState>,
    /// `StoryStructureLocation.SchematicsSpawned` per story location code.
    #[serde(default)]
    story_schematics_spawned: HashMap<String, HashMap<String, i32>>,
    /// Runtime rain-height overrides as (x, z, height).
    #[serde(default)]
    rain_heights: Vec<(i32, i32, i32)>,
    #[serde(default)]
    players: HashMap<String, SavedInventory>,
    #[serde(default)]
    characters: HashMap<String, SavedCharacter>,
    #[serde(default)]
    character_dates: HashMap<String, CharacterDates>,
    #[serde(default)]
    names: HashMap<String, String>,
    #[serde(default)]
    roles: HashMap<String, String>,
    #[serde(default)]
    game_modes: HashMap<String, i32>,
    #[serde(default)]
    move_speeds: HashMap<String, i32>,
    #[serde(default)]
    player_privileges: HashMap<String, Vec<String>>,
    #[serde(default)]
    denied_privileges: HashMap<String, Vec<String>>,
    #[serde(default)]
    bans: HashMap<String, BanEntry>,
    #[serde(default)]
    whitelist: HashSet<String>,
    #[serde(default)]
    whitelist_enabled: bool,
    #[serde(default)]
    muted: HashSet<String>,
    #[serde(default)]
    spawns: HashMap<String, Position>,
    /// Last player position, used to rejoin where the player logged out.
    #[serde(default)]
    positions: HashMap<String, Position>,
    #[serde(default)]
    survival: HashMap<String, SurvivalState>,
    #[serde(default)]
    time_paused: bool,
    #[serde(default)]
    time_scale: Option<i64>,
}

const SAVE_VERSION: u32 = 1;
const DEFAULT_TOTAL_SECONDS: i64 = 3_139_204;
const DEFAULT_TOTAL_SECONDS_START: i64 = 3_139_200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignState {
    #[serde(default)]
    pub text: String,
    #[serde(default = "default_sign_color")]
    pub color: i32,
    #[serde(default = "default_sign_font")]
    pub font_size: f32,
    #[serde(default)]
    pub mesh_angle: f32,
    #[serde(default)]
    pub translateable: bool,
}

fn default_sign_font() -> f32 {
    20.0
}

fn default_sign_color() -> i32 {
    0xFF00_0000u32 as i32
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSign {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    #[serde(flatten)]
    pub state: SignState,
}

pub struct World {
    players: RwLock<HashMap<i32, Arc<PlayerHandle>>>,
    players_by_entity: RwLock<HashMap<i64, Arc<PlayerHandle>>>,
    /// Outbound queues keyed by TCP client id, including connections that have
    /// not finished joining yet. UDP uses this to send `DidReceiveUdp`.
    connections: RwLock<HashMap<i32, Arc<OutboundQueue>>>,
    inventories: RwLock<HashMap<String, PlayerInventory>>,
    characters: RwLock<HashMap<String, SavedCharacter>>,
    /// Vanilla `ServerPlayerData.FirstJoinDate` / `LastCharacterSelectionDate`
    /// in Unix seconds, used by the class-change policy.
    character_dates: RwLock<HashMap<String, CharacterDates>>,
    names: RwLock<HashMap<String, String>>,
    roles: RwLock<HashMap<String, String>>,
    game_modes: RwLock<HashMap<String, i32>>,
    move_speeds: RwLock<HashMap<String, i32>>,
    player_privileges: RwLock<HashMap<String, Vec<String>>>,
    denied_privileges: RwLock<HashMap<String, Vec<String>>>,
    bans: RwLock<HashMap<String, BanEntry>>,
    whitelist: RwLock<HashSet<String>>,
    whitelist_enabled: AtomicBool,
    muted: RwLock<HashSet<String>>,
    spawns: RwLock<HashMap<String, Position>>,
    positions: RwLock<HashMap<String, Position>>,
    survival: RwLock<HashMap<String, SurvivalState>>,
    blocks: RwLock<FxHashMap<(i32, i32, i32), FxHashMap<(i32, i32, i32), i32>>>,
    /// Chunks that may have entries in `blocks`.
    block_chunks: ChunkFilter,
    /// Runtime chiseled/microblock shapes. Entries are adopted lazily from the
    /// save/worldgen tree and persisted only when modified.
    microblocks: RwLock<HashMap<(i32, i32, i32), crate::microblock::MicroblockState>>,
    microblock_dirty: RwLock<HashSet<(i32, i32, i32)>>,
    microblock_checked: RwLock<HashSet<(i32, i32, i32)>>,
    light_dirty: Mutex<FxHashSet<(i32, i32, i32)>>,
    /// Last edit sequence number per chunk column, for caches derived from
    /// block contents (room detection). See `note_column_edit`.
    column_edit_seq: Mutex<FxHashMap<(i32, i32), u64>>,
    /// Set after inserting into `light_dirty`, so light lookups can skip
    /// locking it when nothing changed.
    light_dirty_any: AtomicBool,
    edit_seq: AtomicU64,
    /// Block positions changed since the mechanical manager last reconciled.
    mechanical_dirty: Mutex<HashSet<(i32, i32, i32)>>,
    reinforcements: RwLock<HashMap<(i32, i32, i32), ReinforcementState>>,
    reinforcement_chunks: RwLock<HashSet<(i32, i32, i32)>>,
    /// Fluid-layer edits, independent from solid blocks like the vanilla
    /// `ChunkData` solid and fluid layers. `Some(0)` explicitly clears the
    /// saved fluid at that position.
    liquids: RwLock<FxHashMap<(i32, i32, i32), FxHashMap<(i32, i32, i32), i32>>>,
    /// Chunks that may have entries in `liquids`.
    liquid_chunks: ChunkFilter,
    /// Full decor lists for chunks changed since the official save. Stored
    /// under `"x,y,z"` keys for the world state blob.
    decor_edits: RwLock<HashMap<String, Vec<(i32, i32)>>>,
    /// Raw block-entity trees from runtime schematic pastes. Read through
    /// `official_block_entity_data` like generated-column block entities.
    runtime_block_entities: RwLock<HashMap<(i32, i32, i32), Vec<u8>>>,
    claims: RwLock<Vec<crate::claims::Claim>>,
    /// Vanilla `playerMapMarkers_v2` player map markers.
    waypoints: crate::waypoints::WaypointManager,
    signs: RwLock<HashMap<(i32, i32, i32), SignState>>,
    /// `BEBehaviorSupportBeam` segments keyed by their start block. Entries
    /// are adopted from official chunk trees on first edit and persist in
    /// the writable `.vcdbs` server table.
    support_beams: RwLock<HashMap<(i32, i32, i32), Vec<PlacedBeam>>>,
    /// Positions whose beams were edited or created by this server. Adopted
    /// official beams stay out of this set so they are neither re-saved nor
    /// re-sent with every chunk.
    support_beams_edited: RwLock<HashSet<(i32, i32, i32)>>,
    /// Current vanilla rift-weather activity pattern.
    rift_weather: RwLock<Option<RiftWeatherState>>,
    /// Live temporal rifts. Rifts are server state rendered by the client.
    rifts: RwLock<Vec<RiftState>>,
    doors: RwLock<HashMap<(i32, i32, i32), DoorState>>,
    teleporter_locations: RwLock<HashMap<(i32, i32, i32), crate::teleporters::TeleporterLocation>>,
    last_deaths: RwLock<HashMap<String, (i32, i32, i32)>>,
    trapdoors: RwLock<HashMap<(i32, i32, i32), TrapdoorState>>,
    /// `BlockBehaviorCoverable` wall stacks on axles, keyed by position.
    covers: RwLock<HashMap<(i32, i32, i32), i32>>,
    /// Positions whose two-part anvil has its top half inserted; the extra
    /// block collision box only exists in that state.
    anvil_part_tops: RwLock<HashSet<(i32, i32, i32)>>,
    /// `BlockEntityCoalPile.Layers` per coal pile position; the pile's
    /// collision box height is `layers / 8`.
    coal_pile_layers: RwLock<HashMap<(i32, i32, i32), u8>>,
    clay_forms: Mutex<HashMap<(i32, i32, i32), ClayFormState>>,
    dungeon_regions: RwLock<HashMap<(i32, i32), vs_worldgen::dungeons::DungeonRegionState>>,
    story_schematics_spawned: RwLock<HashMap<String, HashMap<String, i32>>>,
    generated: RwLock<FxHashMap<(i32, i32), Arc<GeneratedChunkData>>>,
    /// Bumped whenever a generated column is replaced or dropped, which
    /// invalidates the per-thread column caches (see `with_generated`).
    generated_epoch: AtomicU64,
    /// `!generated.is_empty()`, readable without the lock.
    any_generated: AtomicBool,
    /// Distinguishes worlds in the per-thread column caches.
    instance_id: u64,
    /// The opened save, set once at startup (lock-free on the hot block
    /// lookup path).
    official: OnceLock<Arc<crate::official::OfficialWorld>>,
    /// `GenMaps` region maps for the flat world.
    flat_maps: RwLock<Option<Arc<crate::flatmaps::FlatRegionMaps>>>,
    /// `ServerSystemRelight`: queued lighting tasks and relit chunk layers.
    pub light_store: crate::relight::LightStore,
    /// Runtime rain-height overrides keyed by world (x, z). These mirror the
    /// vanilla map-chunk `RainHeightMap` after player edits.
    rain_heights: RwLock<HashMap<(i32, i32), u16>>,
    /// `Block.RainPermeable` by block id, populated from the asset registry.
    block_rain_permeable: RwLock<HashMap<i32, bool>>,
    /// `Block.GetSnowLevel` by block id, populated from the asset registry.
    block_snow_level: RwLock<HashMap<i32, f32>>,
    /// Columns whose snow accumulation must be reset after a rain-height edit.
    snow_column_changes: Mutex<Vec<((i32, i32), f32)>>,
    /// When a writable vanilla save exists it is the canonical player store;
    /// the server state blob then keeps only world edits and admin metadata.
    player_json_enabled: AtomicBool,
    total_seconds: AtomicI64,
    total_seconds_start: AtomicI64,
    time_paused: AtomicBool,
    time_scale: AtomicI64,
    next_tick: AtomicI32,
    dirty: AtomicBool,
    save_lock: Mutex<()>,
    /// Directory holding the official save and legacy JSON sidecars.
    dir: PathBuf,
    /// Writable official save (or `vsstate.db` for non-official worlds).
    path: PathBuf,
    /// `--new-world`: never migrate legacy JSON sidecars, even if present.
    fresh: bool,
    compress: bool,
    /// `ModSystemDevastationEffects.DevaLocationPresent`: the devastation
    /// area's `CenterPos` (`DevaLocationPast` is the same in dimension 2).
    deva_location: RwLock<Option<(f64, f64, f64)>>,
    /// `GenDevastationLayer.devastationLocation`: `CenterPos` and
    /// `GenerationRadius`, sent as `DevaLocation` on join.
    deva_story: RwLock<Option<((i32, i32, i32), i32)>>,
    /// `ModSystemDevastationEffects` server hooks are registered
    /// (`loreContent`).
    devastation_effects: std::sync::atomic::AtomicBool,
    /// `ModSystemDevastationEffects.ErelAnnoyed`.
    erel_annoyed: std::sync::atomic::AtomicBool,
}

impl World {
    /// Set by `GenDevastationLayer.initWorldGen` from the story location.
    pub fn set_deva_location(&self, story: Option<((i32, i32, i32), i32)>) {
        *self.deva_location.write().expect("deva location lock") = story.map(|(center, _)| {
            (
                f64::from(center.0),
                f64::from(center.1),
                f64::from(center.2),
            )
        });
        *self.deva_story.write().expect("deva story lock") = story;
    }

    pub fn set_devastation_effects(&self, on: bool) {
        self.devastation_effects
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn set_erel_annoyed(&self, on: bool) {
        self.erel_annoyed
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn erel_annoyed(&self) -> bool {
        self.erel_annoyed.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn devastation_effects(&self) -> bool {
        self.devastation_effects
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The devastation area's centre block and generation radius.
    pub fn deva_story(&self) -> Option<((i32, i32, i32), i32)> {
        *self.deva_story.read().expect("deva story lock")
    }

    /// `DevaLocationPresent` (dimension 0) or `DevaLocationPast`.
    pub fn deva_location(&self, dimension: i32) -> Option<(f64, f64, f64)> {
        self.deva_location
            .read()
            .expect("deva location lock")
            .map(|(x, y, z)| {
                let past = if dimension == 0 {
                    0.0
                } else {
                    crate::dimensions::ALT_WORLD as f64
                };
                (x, y + past * crate::dimensions::DIMENSION_HEIGHT, z)
            })
    }
    /// Load a world directory. Missing state starts a new world at the
    /// captured official time. The writable `.vcdbs` is canonical; a legacy
    /// `world.json` is read once and migrated on the next save.
    pub fn load(dir: &Path, compress: bool) -> Self {
        Self::load_inner(
            dir,
            crate::server_store::path_for_world(dir),
            compress,
            false,
        )
    }

    /// Load a new world with `--new-world`: state uses `vsstate.db` and
    /// legacy `world.json` is neither imported nor removed. Any `.vcdbs` in
    /// the directory is left untouched.
    pub fn load_new(dir: &Path, compress: bool) -> Self {
        Self::load_inner(
            dir,
            crate::server_store::path_for_new_world(dir),
            compress,
            true,
        )
    }

    fn load_inner(dir: &Path, path: PathBuf, compress: bool, fresh: bool) -> Self {
        let world = Self {
            deva_location: RwLock::new(None),
            deva_story: RwLock::new(None),
            devastation_effects: std::sync::atomic::AtomicBool::new(false),
            erel_annoyed: std::sync::atomic::AtomicBool::new(false),
            players: RwLock::new(HashMap::new()),
            players_by_entity: RwLock::new(HashMap::new()),
            connections: RwLock::new(HashMap::new()),
            inventories: RwLock::new(HashMap::new()),
            characters: RwLock::new(HashMap::new()),
            character_dates: RwLock::new(HashMap::new()),
            names: RwLock::new(HashMap::new()),
            roles: RwLock::new(HashMap::new()),
            game_modes: RwLock::new(HashMap::new()),
            move_speeds: RwLock::new(HashMap::new()),
            player_privileges: RwLock::new(HashMap::new()),
            denied_privileges: RwLock::new(HashMap::new()),
            bans: RwLock::new(HashMap::new()),
            whitelist: RwLock::new(HashSet::new()),
            whitelist_enabled: AtomicBool::new(false),
            muted: RwLock::new(HashSet::new()),
            spawns: RwLock::new(HashMap::new()),
            positions: RwLock::new(HashMap::new()),
            survival: RwLock::new(HashMap::new()),
            blocks: RwLock::new(FxHashMap::default()),
            block_chunks: ChunkFilter::new(),
            microblocks: RwLock::new(HashMap::new()),
            microblock_dirty: RwLock::new(HashSet::new()),
            microblock_checked: RwLock::new(HashSet::new()),
            light_dirty: Mutex::new(FxHashSet::default()),
            column_edit_seq: Mutex::new(FxHashMap::default()),
            light_dirty_any: AtomicBool::new(false),
            edit_seq: AtomicU64::new(0),
            mechanical_dirty: Mutex::new(HashSet::new()),
            reinforcements: RwLock::new(HashMap::new()),
            reinforcement_chunks: RwLock::new(HashSet::new()),
            liquids: RwLock::new(FxHashMap::default()),
            liquid_chunks: ChunkFilter::new(),
            decor_edits: RwLock::new(HashMap::new()),
            runtime_block_entities: RwLock::new(HashMap::new()),
            claims: RwLock::new(Vec::new()),
            waypoints: crate::waypoints::WaypointManager::default(),
            signs: RwLock::new(HashMap::new()),
            support_beams: RwLock::new(HashMap::new()),
            support_beams_edited: RwLock::new(HashSet::new()),
            rift_weather: RwLock::new(None),
            rifts: RwLock::new(Vec::new()),
            doors: RwLock::new(HashMap::new()),
            teleporter_locations: RwLock::new(HashMap::new()),
            last_deaths: RwLock::new(HashMap::new()),
            trapdoors: RwLock::new(HashMap::new()),
            covers: RwLock::new(HashMap::new()),
            anvil_part_tops: RwLock::new(HashSet::new()),
            coal_pile_layers: RwLock::new(HashMap::new()),
            clay_forms: Mutex::new(HashMap::new()),
            dungeon_regions: RwLock::new(HashMap::new()),
            story_schematics_spawned: RwLock::new(HashMap::new()),
            generated: RwLock::new(FxHashMap::default()),
            generated_epoch: AtomicU64::new(0),
            any_generated: AtomicBool::new(false),
            instance_id: NEXT_WORLD_ID.fetch_add(1, Ordering::Relaxed),
            official: OnceLock::new(),
            flat_maps: RwLock::new(None),
            light_store: crate::relight::LightStore::default(),
            rain_heights: RwLock::new(HashMap::new()),
            block_rain_permeable: RwLock::new(HashMap::new()),
            block_snow_level: RwLock::new(HashMap::new()),
            snow_column_changes: Mutex::new(Vec::new()),
            player_json_enabled: AtomicBool::new(true),
            total_seconds: AtomicI64::new(DEFAULT_TOTAL_SECONDS),
            total_seconds_start: AtomicI64::new(DEFAULT_TOTAL_SECONDS_START),
            time_paused: AtomicBool::new(false),
            time_scale: AtomicI64::new(0),
            next_tick: AtomicI32::new(1),
            dirty: AtomicBool::new(false),
            save_lock: Mutex::new(()),
            dir: dir.to_path_buf(),
            path,
            fresh,
            compress,
        };
        match world.read_save() {
            Ok(Some(data)) => world.apply_save(data),
            Ok(None) => {}
            Err(err) => warn!("could not read {}: {err:#}", world.path.display()),
        }
        world
    }

    fn apply_save(&self, data: SaveData) {
        let mut blocks = self.blocks.write().expect("blocks lock poisoned");
        for block in data.blocks {
            let pos = (block.x, block.y, block.z);
            self.block_chunks.mark(chunk_key(pos));
            blocks
                .entry(chunk_key(pos))
                .or_default()
                .insert(pos, block.id);
        }
        drop(blocks);
        let mut liquids = self.liquids.write().expect("liquids lock poisoned");
        for block in data.liquids {
            let pos = (block.x, block.y, block.z);
            self.liquid_chunks.mark(chunk_key(pos));
            liquids
                .entry(chunk_key(pos))
                .or_default()
                .insert(pos, block.id);
        }
        drop(liquids);
        {
            let mut microblocks = self.microblocks.write().expect("microblocks lock poisoned");
            let mut dirty = self
                .microblock_dirty
                .write()
                .expect("microblock dirty lock poisoned");
            let mut checked = self
                .microblock_checked
                .write()
                .expect("microblock checked lock poisoned");
            for block in data.microblocks {
                if let Some(state) =
                    crate::microblock::MicroblockState::from_tree_bytes(&block.data, 0)
                {
                    let pos = (block.x, block.y, block.z);
                    microblocks.insert(pos, state);
                    dirty.insert(pos);
                    checked.insert(pos);
                }
            }
        }
        if !data.reinforcements.is_empty() {
            *self
                .reinforcements
                .write()
                .expect("reinforcement lock poisoned") = data
                .reinforcements
                .into_iter()
                .map(|entry| ((entry.x, entry.y, entry.z), entry.state))
                .collect();
        }
        if !data.reinforcement_chunks.is_empty() {
            *self
                .reinforcement_chunks
                .write()
                .expect("reinforcement chunk lock poisoned") =
                data.reinforcement_chunks.into_iter().collect();
        }
        if !data.decor_edits.is_empty() {
            *self.decor_edits.write().expect("decor lock poisoned") = data.decor_edits;
        }
        if !data.runtime_block_entities.is_empty() {
            *self
                .runtime_block_entities
                .write()
                .expect("runtime block entity lock") =
                data.runtime_block_entities.into_iter().collect();
        }
        for (x, z, height) in data.rain_heights {
            self.rain_heights
                .write()
                .expect("rain height lock poisoned")
                .insert((x, z), height.clamp(0, u16::MAX as i32) as u16);
        }
        if !data.claims.is_empty() {
            *self.claims.write().expect("claims lock poisoned") = data.claims;
        }
        self.waypoints.replace(data.waypoints);
        self.waypoints
            .replace_death_settings(data.death_waypointing);
        if !data.signs.is_empty() {
            *self.signs.write().expect("signs lock poisoned") = data
                .signs
                .into_iter()
                .map(|sign| ((sign.x, sign.y, sign.z), sign.state))
                .collect();
        }
        if let Some(weather) = data.rift_weather {
            *self.rift_weather.write().expect("rift weather lock") = Some(weather);
        }
        if !data.rifts.is_empty() {
            *self.rifts.write().expect("rifts lock") = data.rifts;
        }
        if !data.support_beams.is_empty() {
            let mut beams = self
                .support_beams
                .write()
                .expect("support beams lock poisoned");
            let mut edited = self
                .support_beams_edited
                .write()
                .expect("support beams edited lock poisoned");
            for entry in data.support_beams {
                let pos = (entry.x, entry.y, entry.z);
                edited.insert(pos);
                beams.insert(pos, entry.beams);
            }
        }
        {
            let mut covers = self.covers.write().expect("covers lock poisoned");
            for cover in data.covers {
                covers.insert((cover.x, cover.y, cover.z), cover.id);
            }
        }
        let mut doors = self.doors.write().expect("doors lock poisoned");
        for door in data.doors {
            doors.insert((door.x, door.y, door.z), door);
        }
        drop(doors);
        {
            let mut locations = self
                .teleporter_locations
                .write()
                .expect("teleporter location lock");
            for location in data.teleporter_locations {
                if let Some(pos) = location.source_pos() {
                    locations.insert(pos, location);
                }
            }
        }
        if !data.last_deaths.is_empty() {
            *self.last_deaths.write().expect("last death lock") = data.last_deaths;
        }
        let mut trapdoors = self.trapdoors.write().expect("trapdoors lock poisoned");
        for trapdoor in data.trapdoors {
            trapdoors.insert((trapdoor.x, trapdoor.y, trapdoor.z), trapdoor);
        }
        drop(trapdoors);
        {
            let mut regions = self
                .dungeon_regions
                .write()
                .expect("dungeon regions lock poisoned");
            self.story_schematics_spawned
                .write()
                .expect("story schematics lock poisoned")
                .extend(data.story_schematics_spawned);
            for (key, state) in data.dungeon_regions {
                let Some((x, z)) = key.split_once(',') else {
                    continue;
                };
                let (Ok(x), Ok(z)) = (x.parse(), z.parse()) else {
                    continue;
                };
                regions.insert((x, z), state);
            }
        }
        let mut clay_forms = self.clay_forms.lock().expect("clay forms lock poisoned");
        for form in data.clay_forms {
            if let Some(form) = form.to_state() {
                clay_forms.insert((form.x, form.y, form.z), form);
            }
        }
        drop(clay_forms);
        self.total_seconds
            .store(data.total_seconds, Ordering::Relaxed);
        self.total_seconds_start
            .store(data.total_seconds_start, Ordering::Relaxed);
        let mut inventories = self.inventories.write().expect("inventory lock poisoned");
        for (uid, saved) in data.players {
            inventories.insert(uid, saved.into());
        }
        drop(inventories);
        let mut characters = self.characters.write().expect("characters lock poisoned");
        for (uid, saved) in data.characters {
            characters.insert(uid, saved);
        }
        drop(characters);
        *self
            .character_dates
            .write()
            .expect("character dates lock poisoned") = data.character_dates;
        *self.names.write().expect("names lock poisoned") = data.names;
        *self.roles.write().expect("roles lock poisoned") = data.roles;
        *self.game_modes.write().expect("game modes lock poisoned") = data.game_modes;
        *self.move_speeds.write().expect("move speeds lock poisoned") = data.move_speeds;
        *self
            .player_privileges
            .write()
            .expect("player privileges lock poisoned") = data.player_privileges;
        *self
            .denied_privileges
            .write()
            .expect("denied privileges lock poisoned") = data.denied_privileges;
        *self.bans.write().expect("bans lock poisoned") = data.bans;
        *self.whitelist.write().expect("whitelist lock poisoned") = data.whitelist;
        self.whitelist_enabled
            .store(data.whitelist_enabled, Ordering::Relaxed);
        *self.muted.write().expect("muted lock poisoned") = data.muted;
        *self.spawns.write().expect("spawns lock poisoned") = data.spawns;
        *self.positions.write().expect("positions lock poisoned") = data.positions;
        *self.survival.write().expect("survival lock poisoned") = data.survival;
        self.time_paused.store(data.time_paused, Ordering::Relaxed);
        self.time_scale
            .store(data.time_scale.unwrap_or(0), Ordering::Relaxed);
    }

    /// Encode the full runtime world state for native save storage.
    pub(crate) fn encode_save_bytes(&self) -> Result<Vec<u8>> {
        let _guard = self.save_lock.lock().expect("save lock poisoned");
        let data = self.save_data();
        crate::server_store::encode_state(&data)
    }

    /// Restore state previously produced by `encode_save_bytes`.
    pub(crate) fn restore_save_bytes(&self, bytes: &[u8]) -> Result<()> {
        let data: SaveData =
            crate::server_store::decode_state(bytes).context("parse native world state")?;
        self.apply_save(data);
        Ok(())
    }

    fn read_save(&self) -> Result<Option<SaveData>> {
        // The writable `.vcdbs` is canonical. Older builds used a JSON
        // mirror; read that once so an upgrade can migrate it in place.
        match crate::server_store::read(&self.path, crate::server_store::WORLD_KEY) {
            Ok(Some(bytes)) => {
                let data = crate::server_store::decode_state(&bytes)
                    .with_context(|| format!("parse server state in {}", self.path.display()))?;
                return Ok(Some(data));
            }
            Ok(None) => {}
            Err(err) => warn!(
                "could not read server state from {} ({err:#}); checking legacy world.json",
                self.path.display()
            ),
        }
        if self.fresh {
            return Ok(None);
        }
        let legacy = self.dir.join("world.json");
        let bytes = match fs::read(&legacy) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err).with_context(|| format!("read {}", legacy.display())),
        };
        let data = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse {}", legacy.display()))?;
        Ok(Some(data))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn block_count(&self) -> usize {
        self.blocks
            .read()
            .expect("blocks lock poisoned")
            .values()
            .map(HashMap::len)
            .sum()
    }

    /// Drop every runtime override for one chunk column after `/wgen` deleted
    /// its save rows. The column regenerates from scratch on the next visit.
    pub fn forget_column(&self, chunk_x: i32, chunk_z: i32) {
        self.note_column_edit(chunk_x, chunk_z);
        let in_column = |pos: &(i32, i32, i32)| {
            pos.0.div_euclid(32) == chunk_x && pos.2.div_euclid(32) == chunk_z
        };
        self.blocks
            .write()
            .expect("blocks lock poisoned")
            .retain(|key, _| key.0 != chunk_x || key.2 != chunk_z);
        self.liquids
            .write()
            .expect("liquids lock poisoned")
            .retain(|key, _| key.0 != chunk_x || key.2 != chunk_z);
        self.microblocks
            .write()
            .expect("microblocks lock poisoned")
            .retain(|pos, _| !in_column(pos));
        self.microblock_dirty
            .write()
            .expect("microblock dirty lock")
            .retain(|pos| !in_column(pos));
        self.microblock_checked
            .write()
            .expect("microblock checked lock")
            .retain(|pos| !in_column(pos));
        {
            let mut generated = self.generated.write().expect("generated lock poisoned");
            if generated.remove(&(chunk_x, chunk_z)).is_some() {
                self.generated_epoch.fetch_add(1, Ordering::AcqRel);
            }
            self.any_generated
                .store(!generated.is_empty(), Ordering::Release);
        }
        self.reinforcements
            .write()
            .expect("reinforcements lock")
            .retain(|pos, _| !in_column(pos));
        self.signs
            .write()
            .expect("signs lock")
            .retain(|pos, _| !in_column(pos));
        self.support_beams
            .write()
            .expect("support beams lock")
            .retain(|pos, _| !in_column(pos));
        self.doors
            .write()
            .expect("doors lock")
            .retain(|pos, _| !in_column(pos));
        self.trapdoors
            .write()
            .expect("trapdoors lock")
            .retain(|pos, _| !in_column(pos));
        self.covers
            .write()
            .expect("covers lock")
            .retain(|pos, _| !in_column(pos));
        self.reinforcement_chunks
            .write()
            .expect("reinforcement chunks lock")
            .retain(|pos| !in_column(pos));
        self.support_beams_edited
            .write()
            .expect("support beams edited lock")
            .retain(|pos| !in_column(pos));
        self.anvil_part_tops
            .write()
            .expect("anvil part tops lock")
            .retain(|pos| !in_column(pos));
        self.coal_pile_layers
            .write()
            .expect("coal pile layers lock")
            .retain(|pos, _| !in_column(pos));
        self.clay_forms
            .lock()
            .expect("clay forms lock")
            .retain(|pos, _| !in_column(pos));
        self.light_dirty
            .lock()
            .expect("light dirty lock")
            .retain(|pos| !in_column(pos));
        self.mechanical_dirty
            .lock()
            .expect("mechanical dirty lock")
            .retain(|pos| !in_column(pos));
        self.decor_edits
            .write()
            .expect("decor lock poisoned")
            .retain(|key, _| {
                let mut parts = key.split(',');
                let Some(x) = parts.next().and_then(|value| value.parse::<i32>().ok()) else {
                    return true;
                };
                let _ = parts.next();
                let Some(z) = parts.next().and_then(|value| value.parse::<i32>().ok()) else {
                    return true;
                };
                !(x == chunk_x && z == chunk_z)
            });
        self.rain_heights
            .write()
            .expect("rain heights lock")
            .retain(|(x, z), _| x.div_euclid(32) != chunk_x || z.div_euclid(32) != chunk_z);
        self.snow_column_changes
            .lock()
            .expect("snow column lock")
            .retain(|((x, z), _)| x.div_euclid(32) != chunk_x || z.div_euclid(32) != chunk_z);
    }

    /// True when native worldgen has installed at least one chunk column.
    /// A fresh generated world has no block edits yet, but the generated
    /// terrain is still authoritative for collision.
    pub fn has_generated_column(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.generated
            .read()
            .expect("generated chunk lock")
            .contains_key(&(chunk_x, chunk_z))
    }

    pub fn has_generated_columns(&self) -> bool {
        self.any_generated.load(Ordering::Acquire)
    }

    pub fn set_player_json_enabled(&self, enabled: bool) {
        self.player_json_enabled.store(enabled, Ordering::Release);
    }

    pub fn player_json_enabled(&self) -> bool {
        self.player_json_enabled.load(Ordering::Acquire)
    }

    /// Force the next `save_if_dirty` pass to rewrite the world blob.
    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn set_official(&self, official: Arc<crate::official::OfficialWorld>) {
        if self.official.set(official).is_err() {
            tracing::warn!("official world already set; keeping the first one");
        }
    }

    pub fn official(&self) -> Option<Arc<crate::official::OfficialWorld>> {
        self.official.get().cloned()
    }

    pub fn set_flat_maps(&self, maps: Arc<crate::flatmaps::FlatRegionMaps>) {
        *self.flat_maps.write().expect("flat maps lock") = Some(maps);
    }

    pub fn flat_maps(&self) -> Option<Arc<crate::flatmaps::FlatRegionMaps>> {
        self.flat_maps.read().expect("flat maps lock").clone()
    }

    /// Worldgen climate at a position, from the saved map region or, in the
    /// flat world, from its generated `GenMaps` climate map.
    pub fn climate_at(&self, x: i32, y: i32, z: i32) -> Option<crate::official::ClimateSample> {
        if let Some(official) = self.official() {
            return official.climate_at(x, y, z);
        }
        self.flat_maps()?.climate_at(x, y, z)
    }

    /// Forest density (0..1) from the region forest map.
    pub fn forest_at(&self, x: i32, z: i32) -> Option<f32> {
        if let Some(official) = self.official() {
            return official.forest_at(x, z);
        }
        self.flat_maps()?.forest_at(x, z)
    }

    /// Shrub density (0..1) from the region bush map.
    pub fn shrub_at(&self, x: i32, z: i32) -> Option<f32> {
        if let Some(official) = self.official() {
            return official.shrub_at(x, z);
        }
        self.flat_maps()?.shrub_at(x, z)
    }

    /// Install or replace the generated layers for one chunk column.
    pub fn set_generated_column(&self, chunk_x: i32, chunk_z: i32, data: GeneratedChunkData) {
        let mut generated = self.generated.write().expect("generated chunk lock");
        if generated
            .insert((chunk_x, chunk_z), Arc::new(data))
            .is_some()
        {
            self.generated_epoch.fetch_add(1, Ordering::AcqRel);
        }
        self.any_generated.store(true, Ordering::Release);
        drop(generated);
        self.note_column_edit(chunk_x, chunk_z);
    }

    /// Run `f` on a generated column. The hot block lookups go through this:
    /// each thread keeps the last few columns it used, so repeated lookups in
    /// the same area touch no shared lock or reference count. A cached column
    /// is dropped as soon as any column is replaced or removed.
    fn with_generated<R>(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        f: impl FnOnce(&GeneratedChunkData) -> R,
    ) -> Option<R> {
        let epoch = self.generated_epoch.load(Ordering::Acquire);
        let key = (chunk_x, chunk_z);
        let mut f = Some(f);
        // The callbacks only index column data and never re-enter, so they
        // can run while the cache is borrowed (no reference count change).
        let hit = GENERATED_COLUMN_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            let last = cache.last;
            for n in 0..GENERATED_CACHE_SLOTS {
                let i = (last + n) % GENERATED_CACHE_SLOTS;
                if let Some((world, slot_epoch, slot_key, column)) = &cache.slots[i] {
                    if *world == self.instance_id && *slot_key == key {
                        if *slot_epoch == epoch {
                            let f = f.take().expect("generated column callback");
                            let result = f(column);
                            cache.last = i;
                            return Some(result);
                        }
                        cache.slots[i] = None;
                    }
                }
            }
            None
        });
        if hit.is_some() {
            return hit;
        }
        let column = self
            .generated
            .read()
            .expect("generated chunk lock")
            .get(&key)
            .cloned()?;
        let result = (f.take().expect("generated column callback"))(&column);
        GENERATED_COLUMN_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            let next = cache.next;
            cache.slots[next] = Some((self.instance_id, epoch, key, column));
            cache.last = next;
            cache.next = (next + 1) % GENERATED_CACHE_SLOTS;
        });
        Some(result)
    }

    /// Drop generated columns that no active player/entity can reach.
    ///
    /// Each column carries full solid+fluid block arrays (several MiB), so
    /// retaining every chunk a client ever requested dominates server RSS on
    /// large view distances. `centers` are chunk coordinates with a radius in
    /// chunks; entries outside all of them are released.
    pub fn retain_generated_columns(&self, centers: &[(i32, i32, i32)]) -> usize {
        if centers.is_empty() {
            return 0;
        }
        let mut generated = self.generated.write().expect("generated chunk lock");
        let before = generated.len();
        generated.retain(|(x, z), _| {
            centers
                .iter()
                .any(|(cx, cz, radius)| (*x - *cx).abs() <= *radius && (*z - *cz).abs() <= *radius)
        });
        if generated.len() != before {
            self.generated_epoch.fetch_add(1, Ordering::AcqRel);
        }
        self.any_generated
            .store(!generated.is_empty(), Ordering::Release);
        before - generated.len()
    }

    pub fn generated_column(&self, chunk_x: i32, chunk_z: i32) -> Option<Arc<GeneratedChunkData>> {
        self.generated
            .read()
            .expect("generated chunk lock")
            .get(&(chunk_x, chunk_z))
            .cloned()
    }

    fn generated_cell(&self, pos: (i32, i32, i32), fluid: bool) -> Option<i32> {
        let section = pos.1.div_euclid(crate::flatworld::CHUNK_SIZE);
        if section < 0 {
            return None;
        }
        let index = ((pos.1.rem_euclid(32) * 32 + pos.2.rem_euclid(32)) * 32 + pos.0.rem_euclid(32))
            as usize;
        self.with_generated(
            pos.0.div_euclid(crate::flatworld::CHUNK_SIZE),
            pos.2.div_euclid(crate::flatworld::CHUNK_SIZE),
            |column| {
                let layer = if fluid {
                    column.fluid.get(section as usize)
                } else {
                    column.solid.get(section as usize)
                }?;
                layer.get(index).copied()
            },
        )
        .flatten()
    }

    pub fn generated_solid_block(&self, pos: (i32, i32, i32)) -> Option<i32> {
        self.generated_cell(pos, false)
    }

    pub fn generated_fluid_block(&self, pos: (i32, i32, i32)) -> Option<i32> {
        self.generated_cell(pos, true)
    }

    /// Look up a block in the loaded official save, falling back to the
    /// native worldgen column when the save has no chunk. `Some(0)` means air
    /// in a known column; `None` means neither source covers this position.
    pub fn official_block(&self, pos: (i32, i32, i32)) -> Option<i32> {
        self.official
            .get()
            .and_then(|official| official.block_at(pos))
            .or_else(|| {
                let solid = self.generated_solid_block(pos)?;
                if solid != 0 {
                    Some(solid)
                } else {
                    Some(self.generated_fluid_block(pos).unwrap_or(0))
                }
            })
    }

    pub fn official_solid_block(&self, pos: (i32, i32, i32)) -> Option<i32> {
        self.official
            .get()
            .and_then(|official| official.solid_block_at(pos))
            .or_else(|| self.generated_solid_block(pos))
    }

    pub fn official_fluid_block(&self, pos: (i32, i32, i32)) -> Option<i32> {
        self.official
            .get()
            .and_then(|official| official.fluid_block_at(pos))
            .or_else(|| self.generated_fluid_block(pos))
    }

    pub fn official_chunk_blocks(&self, key: (i32, i32, i32)) -> Option<std::sync::Arc<[i32]>> {
        if let Some(blocks) = self
            .official
            .get()
            .and_then(|official| official.chunk_block_ids(key))
        {
            return Some(blocks);
        }
        let column = self.generated_column(key.0, key.2)?;
        if key.1 < 0 {
            return None;
        }
        column.solid.get(key.1 as usize).cloned()
    }

    pub fn official_block_entity_data(&self, pos: (i32, i32, i32)) -> Option<Vec<u8>> {
        if let Some(data) = self
            .runtime_block_entities
            .read()
            .expect("runtime block entity lock")
            .get(&pos)
            .cloned()
        {
            return Some(data);
        }
        if let Some(data) = self
            .official
            .get()
            .and_then(|official| official.block_entity_data_at(pos))
        {
            return Some(data);
        }
        self.generated_column(pos.0.div_euclid(32), pos.2.div_euclid(32))
            .and_then(|column| column.block_entities.get(&pos).cloned())
    }

    /// Store a schematic block-entity tree placed at runtime.
    pub fn set_runtime_block_entity(&self, pos: (i32, i32, i32), data: Vec<u8>) {
        self.runtime_block_entities
            .write()
            .expect("runtime block entity lock")
            .insert(pos, data);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn runtime_block_entities_in_chunks(
        &self,
        chunks: &HashSet<(i32, i32, i32)>,
    ) -> Vec<((i32, i32, i32), Vec<u8>)> {
        self.runtime_block_entities
            .read()
            .expect("runtime block entity lock")
            .iter()
            .filter(|((x, y, z), _)| {
                chunks.contains(&(x.div_euclid(32), y.div_euclid(32), z.div_euclid(32)))
            })
            .map(|(pos, data)| (*pos, data.clone()))
            .collect()
    }

    pub fn all_runtime_block_entities(&self) -> Vec<((i32, i32, i32), Vec<u8>)> {
        self.runtime_block_entities
            .read()
            .expect("runtime block entity lock")
            .iter()
            .map(|(pos, data)| (*pos, data.clone()))
            .collect()
    }

    /// Solid and fluid layers of one 32^3 chunk, indexed `(y * 32 + z) * 32
    /// + x`. Bulk equivalent of `solid_layer`/`fluid_layer` for every cell.
    /// The saved chunk's `ServerChunk` field, including its light layer.
    pub fn official_chunk_field(&self, key: (i32, i32, i32)) -> Option<Arc<[u8]>> {
        self.official
            .get()
            .and_then(|official| official.chunk(key))
            .map(|chunk| Arc::clone(&chunk.field))
    }

    pub fn chunk_layers(&self, key: (i32, i32, i32)) -> (Vec<i32>, Vec<i32>) {
        const CELLS: usize = 32 * 32 * 32;
        let saved = self
            .official
            .get()
            .and_then(|official| official.chunk_block_layers(key));
        let (mut solid, mut fluid) = match saved {
            Some((solid, fluid)) => (solid.to_vec(), fluid.to_vec()),
            None => {
                let column = self.generated_column(key.0, key.2);
                let section = |layers: Option<&Vec<Arc<[i32]>>>| {
                    usize::try_from(key.1)
                        .ok()
                        .and_then(|y| layers?.get(y))
                        .map(|cells| cells.to_vec())
                        .unwrap_or_else(|| vec![0; CELLS])
                };
                (
                    section(column.as_ref().map(|column| &column.solid)),
                    section(column.as_ref().map(|column| &column.fluid)),
                )
            }
        };
        solid.resize(CELLS, 0);
        fluid.resize(CELLS, 0);
        let index = |pos: (i32, i32, i32)| {
            ((pos.1.rem_euclid(32) * 32 + pos.2.rem_euclid(32)) * 32 + pos.0.rem_euclid(32))
                as usize
        };
        for (pos, id) in self.block_edits_in_chunk(key) {
            solid[index(pos)] = id;
        }
        for (pos, id) in self.liquid_edits_in_chunk(key) {
            fluid[index(pos)] = id;
        }
        (solid, fluid)
    }

    /// Solid-layer block id at `pos` (edits, then the save, then generated
    /// terrain), without block-state overlays.
    pub fn solid_layer(&self, pos: (i32, i32, i32)) -> i32 {
        self.solid_block_no_state(pos)
    }

    /// Fluid-layer block id at `pos` (edits, then the save, then generated
    /// terrain).
    pub fn fluid_layer(&self, pos: (i32, i32, i32)) -> i32 {
        self.liquid_edit(pos)
            .or_else(|| self.official_fluid_block(pos))
            .unwrap_or(0)
    }

    /// Rain-height overrides grouped by map chunk as `(in-chunk index, height)`.
    pub fn rain_height_overrides_by_chunk(&self) -> HashMap<(i32, i32), Vec<(usize, u16)>> {
        let mut out: HashMap<(i32, i32), Vec<(usize, u16)>> = HashMap::new();
        for (&(x, z), &height) in self
            .rain_heights
            .read()
            .expect("rain height lock poisoned")
            .iter()
        {
            let cx = x.div_euclid(32);
            let cz = z.div_euclid(32);
            let index = (z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize;
            out.entry((cx, cz)).or_default().push((index, height));
        }
        out
    }

    /// Rain heightmap value, used for sky exposure checks.
    pub fn rain_height_at(&self, x: i32, z: i32) -> Option<i32> {
        if let Some(height) = self
            .rain_heights
            .read()
            .expect("rain height lock poisoned")
            .get(&(x, z))
            .copied()
        {
            return Some(i32::from(height));
        }
        if let Some(height) = self
            .official
            .get()
            .and_then(|official| official.rain_height_at(x, z))
        {
            return Some(height);
        }
        self.with_generated(x.div_euclid(32), z.div_euclid(32), |column| {
            column
                .rain_height
                .get((z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize)
                .copied()
                .map(i32::from)
        })
        .flatten()
    }

    /// Saved sunlight (0..31) from the official chunk light layer. Blocks
    /// edited since load are not relit server-side.
    pub fn saved_sunlight_at(&self, pos: (i32, i32, i32)) -> Option<u8> {
        if let Some(level) = self.light_store.sunlight_at(pos) {
            return Some(level);
        }
        self.official
            .get()
            .and_then(|official| official.sunlight_at(pos))
    }

    /// `MapChunk.WorldGenTerrainHeightMap` from the official save, falling
    /// back to natively generated columns.
    pub fn terrain_height_at(&self, x: i32, z: i32) -> Option<i32> {
        if let Some(height) = self
            .official
            .get()
            .and_then(|official| official.terrain_height_at(x, z))
        {
            return Some(height);
        }
        self.with_generated(x.div_euclid(32), z.div_euclid(32), |column| {
            column
                .terrain_height
                .get((z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize)
                .copied()
                .map(i32::from)
        })
        .flatten()
    }

    pub fn set_time(&self, total_seconds: i64, total_seconds_start: i64) {
        self.total_seconds.store(total_seconds, Ordering::Relaxed);
        self.total_seconds_start
            .store(total_seconds_start, Ordering::Relaxed);
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Return the stored block id, or `default` when neither a Rust edit nor
    /// the official save covers this position.
    pub fn block_at_or(&self, pos: (i32, i32, i32), default: i32) -> i32 {
        let solid_edit = self
            .blocks
            .read()
            .expect("blocks lock poisoned")
            .get(&chunk_key(pos))
            .and_then(|chunk| chunk.get(&pos))
            .copied();
        if let Some(id) = solid_edit {
            if id != 0 {
                return id;
            }
            // An explicit air solid edit hides the saved solid block but not
            // a separate fluid layer, matching `ChunkData.GetBlockId(0)`.
            if let Some(id) = self.liquid_edit(pos) {
                if id != 0 {
                    return id;
                }
            }
            return self.official_fluid_block(pos).unwrap_or(0);
        }
        if let Some(id) = self.official_solid_block(pos) {
            if id != 0 {
                return id;
            }
        }
        if let Some(id) = self.liquid_edit(pos) {
            if id != 0 {
                return id;
            }
        }
        if let Some(id) = self.official_block(pos) {
            return id;
        }
        default
    }

    /// Block id if this position has an explicit edit (including air = 0).
    pub fn edited_block(&self, pos: (i32, i32, i32)) -> Option<i32> {
        if !self.block_chunks.may_contain(chunk_key(pos)) {
            return None;
        }
        self.blocks
            .read()
            .expect("blocks lock poisoned")
            .get(&chunk_key(pos))
            .and_then(|chunk| chunk.get(&pos))
            .copied()
    }

    pub fn dungeon_region(
        &self,
        region_x: i32,
        region_z: i32,
    ) -> Option<vs_worldgen::dungeons::DungeonRegionState> {
        self.dungeon_regions
            .read()
            .expect("dungeon regions lock poisoned")
            .get(&(region_x, region_z))
            .cloned()
    }

    pub fn story_schematics_spawned(&self, code: &str) -> Option<HashMap<String, i32>> {
        self.story_schematics_spawned
            .read()
            .expect("story schematics lock poisoned")
            .get(code)
            .cloned()
    }

    pub fn set_story_schematics_spawned(&self, code: &str, spawned: &HashMap<String, i32>) {
        let mut all = self
            .story_schematics_spawned
            .write()
            .expect("story schematics lock poisoned");
        if all.get(code) == Some(spawned) {
            return;
        }
        all.insert(code.to_string(), spawned.clone());
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn set_dungeon_region(
        &self,
        region_x: i32,
        region_z: i32,
        state: vs_worldgen::dungeons::DungeonRegionState,
    ) {
        self.dungeon_regions
            .write()
            .expect("dungeon regions lock poisoned")
            .insert((region_x, region_z), state);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn all_claims(&self) -> Vec<crate::claims::Claim> {
        self.claims.read().expect("claims lock poisoned").clone()
    }

    pub fn set_claims(&self, claims: Vec<crate::claims::Claim>) {
        *self.claims.write().expect("claims lock poisoned") = claims;
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn add_claim(&self, claim: crate::claims::Claim) -> usize {
        let mut claims = self.claims.write().expect("claims lock poisoned");
        claims.push(claim);
        self.dirty.store(true, Ordering::Relaxed);
        claims.len() - 1
    }

    /// Convert worldgen dungeon claims into server land claims.
    /// Like `ServerWorldMap.Add`, every new claim is broadcast to connected
    /// clients as an `addclaims` entry so their own access checks see it.
    pub fn add_dungeon_claims(&self, claims: &[vs_worldgen::dungeons::DungeonClaim]) -> usize {
        let mut added = 0;
        let mut new_claims = Vec::new();
        for claim in claims {
            if claim.areas.is_empty() {
                continue;
            }
            let areas: Vec<crate::claims::Cuboid> = claim
                .areas
                .iter()
                .map(|area| crate::claims::Cuboid {
                    x1: area.0,
                    y1: area.1,
                    z1: area.2,
                    x2: area.3,
                    y2: area.4,
                    z2: area.5,
                })
                .collect();
            let duplicate = self
                .claims
                .read()
                .expect("claims lock poisoned")
                .iter()
                .any(|existing| {
                    existing.areas == areas
                        && existing.owner_name == claim.owner
                        && existing.protection_level == claim.protection_level
                });
            if duplicate {
                continue;
            }
            let claim = crate::claims::Claim {
                owner_uid: String::new(),
                owner_name: claim.owner.clone(),
                description: claim.description.clone(),
                protection_level: claim.protection_level,
                areas,
                permitted: Default::default(),
                permitted_names: Default::default(),
                permitted_groups: Default::default(),
                allow_use_everyone: claim.allow_use_everyone,
                allow_traverse_everyone: claim.allow_traverse_everyone,
            };
            new_claims.push(proto::LandClaim {
                data: Some(claim.to_net_bytes()),
            });
            self.add_claim(claim);
            added += 1;
        }
        if !new_claims.is_empty() {
            self.broadcast(
                &packets::land_claims(proto::LandClaims {
                    allclaims: Vec::new(),
                    addclaims: new_claims,
                }),
                None,
            );
        }
        added
    }

    pub fn update_claim(&self, index: usize, claim: crate::claims::Claim) -> bool {
        let mut claims = self.claims.write().expect("claims lock poisoned");
        if let Some(slot) = claims.get_mut(index) {
            *slot = claim;
            self.dirty.store(true, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    pub fn remove_claim(&self, index: usize) -> Option<crate::claims::Claim> {
        let mut claims = self.claims.write().expect("claims lock poisoned");
        if index >= claims.len() {
            return None;
        }
        let claim = claims.remove(index);
        self.dirty.store(true, Ordering::Relaxed);
        Some(claim)
    }

    pub fn claims_at(&self, pos: (i32, i32, i32)) -> Vec<crate::claims::Claim> {
        self.claims
            .read()
            .expect("claims lock poisoned")
            .iter()
            .filter(|claim| claim.contains(pos))
            .cloned()
            .collect()
    }

    pub fn sign_at(&self, pos: (i32, i32, i32)) -> Option<SignState> {
        self.signs
            .read()
            .expect("signs lock poisoned")
            .get(&pos)
            .cloned()
    }

    pub fn set_sign(&self, pos: (i32, i32, i32), state: SignState) {
        self.signs
            .write()
            .expect("signs lock poisoned")
            .insert(pos, state);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn signs_in_chunks(
        &self,
        chunks: &HashSet<(i32, i32, i32)>,
    ) -> Vec<((i32, i32, i32), SignState)> {
        self.signs
            .read()
            .expect("signs lock poisoned")
            .iter()
            .filter(|((x, y, z), _)| {
                chunks.contains(&(x.div_euclid(32), y.div_euclid(32), z.div_euclid(32)))
            })
            .map(|(pos, state)| (*pos, state.clone()))
            .collect()
    }

    pub fn all_signs(&self) -> Vec<((i32, i32, i32), SignState)> {
        self.signs
            .read()
            .expect("signs lock poisoned")
            .iter()
            .map(|(pos, state)| (*pos, state.clone()))
            .collect()
    }

    /// Live `BEBehaviorSupportBeam` segments at `pos`. If the position has
    /// not been edited yet, adopt the `beams` blob from the official block
    /// entity tree so new beams append to the saved ones.
    pub fn support_beams_at(&self, pos: (i32, i32, i32)) -> Option<Vec<PlacedBeam>> {
        if let Some(beams) = self
            .support_beams
            .read()
            .expect("support beams lock poisoned")
            .get(&pos)
        {
            return Some(beams.clone());
        }
        let data = self.official_block_entity_data(pos)?;
        let (tree, _) = treeattr::decode(&data).ok()?;
        let bytes = tree.iter().find_map(|(key, value)| {
            if key == "beams" {
                if let treeattr::Attr::ByteArray(bytes) = value {
                    return Some(bytes.as_slice());
                }
            }
            None
        })?;
        let beams = crate::support_beams::decode(bytes)?;
        if beams.is_empty() {
            return None;
        }
        self.support_beams
            .write()
            .expect("support beams lock poisoned")
            .insert(pos, beams.clone());
        Some(beams)
    }

    /// Adopt saved beam segments without dirtying the world blob; a later edit
    /// marks the position through `set_support_beams`.
    pub fn adopt_support_beams(&self, pos: (i32, i32, i32), beams: Vec<PlacedBeam>) {
        if beams.is_empty() {
            return;
        }
        self.support_beams
            .write()
            .expect("support beams lock poisoned")
            .entry(pos)
            .or_insert(beams);
    }

    pub fn set_support_beams(&self, pos: (i32, i32, i32), beams: Vec<PlacedBeam>) {
        // An empty list is meaningful for chiseled blocks: vanilla keeps a
        // block entity with `beams = []` so the client stops drawing the
        // removed segment. Plain support-beam blocks remove the block itself.
        self.support_beams
            .write()
            .expect("support beams lock poisoned")
            .insert(pos, beams);
        self.support_beams_edited
            .write()
            .expect("support beams edited lock poisoned")
            .insert(pos);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn remove_support_beams(&self, pos: (i32, i32, i32)) -> bool {
        let removed = self
            .support_beams
            .write()
            .expect("support beams lock poisoned")
            .remove(&pos)
            .is_some();
        let was_edited = self
            .support_beams_edited
            .write()
            .expect("support beams edited lock poisoned")
            .remove(&pos);
        if removed || was_edited {
            self.dirty.store(true, Ordering::Relaxed);
        }
        removed
    }

    pub fn support_beams_in_chunks(
        &self,
        chunks: &HashSet<(i32, i32, i32)>,
    ) -> Vec<((i32, i32, i32), Vec<PlacedBeam>)> {
        let beams = self
            .support_beams
            .read()
            .expect("support beams lock poisoned");
        let edited = self
            .support_beams_edited
            .read()
            .expect("support beams edited lock poisoned");
        edited
            .iter()
            .filter(|(x, y, z)| {
                chunks.contains(&(x.div_euclid(32), y.div_euclid(32), z.div_euclid(32)))
            })
            .filter_map(|pos| beams.get(pos).map(|beams| (*pos, beams.clone())))
            .collect()
    }

    /// Edited beams only, for the writable `.vcdbs` block-entity writer.
    pub fn support_beams_to_save(&self) -> Vec<((i32, i32, i32), Vec<PlacedBeam>)> {
        let beams = self
            .support_beams
            .read()
            .expect("support beams lock poisoned");
        let edited = self
            .support_beams_edited
            .read()
            .expect("support beams edited lock poisoned");
        edited
            .iter()
            .filter_map(|pos| beams.get(pos).map(|beams| (*pos, beams.clone())))
            .collect()
    }

    pub fn all_support_beams(&self) -> Vec<((i32, i32, i32), Vec<PlacedBeam>)> {
        self.support_beams
            .read()
            .expect("support beams lock poisoned")
            .iter()
            .map(|(pos, beams)| (*pos, beams.clone()))
            .collect()
    }

    pub fn rift_weather(&self) -> Option<RiftWeatherState> {
        self.rift_weather.read().expect("rift weather lock").clone()
    }

    pub fn set_rift_weather(&self, weather: RiftWeatherState) {
        *self.rift_weather.write().expect("rift weather lock") = Some(weather);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn rifts(&self) -> Vec<RiftState> {
        self.rifts.read().expect("rifts lock").clone()
    }

    pub fn waypoints(&self) -> Vec<crate::waypoints::Waypoint> {
        self.waypoints.snapshot()
    }

    pub fn set_waypoints(&self, waypoints: Vec<crate::waypoints::Waypoint>) {
        self.waypoints.replace(waypoints);
    }

    pub fn add_waypoint(&self, waypoint: crate::waypoints::Waypoint) -> usize {
        self.waypoints.add(waypoint)
    }

    pub fn waypoints_owned(&self, uid: &str) -> Vec<crate::waypoints::Waypoint> {
        self.waypoints.own(uid)
    }

    pub fn waypoints_owned_count(&self, uid: &str) -> usize {
        self.waypoints.own(uid).len()
    }

    pub fn modify_waypoint_owned(
        &self,
        uid: &str,
        index: usize,
        mutate: impl FnOnce(&mut crate::waypoints::Waypoint),
    ) -> bool {
        self.waypoints.modify_own(uid, index, mutate)
    }

    pub fn remove_waypoint_owned(
        &self,
        uid: &str,
        index: usize,
    ) -> Option<crate::waypoints::Waypoint> {
        self.waypoints.remove_own(uid, index)
    }

    pub fn remove_waypoints_with_title(&self, uid: &str, title: &str) {
        self.waypoints.remove_owned_title(uid, title);
    }

    pub fn death_waypointing(&self, uid: &str) -> Option<bool> {
        self.waypoints.death_setting(uid)
    }

    pub fn set_death_waypointing(&self, uid: &str, value: bool) {
        self.waypoints.set_death_setting(uid, value);
    }

    pub fn death_waypointing_settings(&self) -> HashMap<String, bool> {
        self.waypoints.death_settings()
    }

    pub fn set_death_waypointing_settings(&self, settings: HashMap<String, bool>) {
        self.waypoints.replace_death_settings(settings);
    }

    pub fn set_rifts(&self, rifts: Vec<RiftState>) {
        *self.rifts.write().expect("rifts lock") = rifts;
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn decor_chunk_key(chunk: (i32, i32, i32)) -> String {
        format!("{},{},{}", chunk.0, chunk.1, chunk.2)
    }

    /// Current decor list for a chunk, falling back to the official save.
    pub fn decor_entries(&self, chunk: (i32, i32, i32)) -> Vec<(i32, i32)> {
        let key = Self::decor_chunk_key(chunk);
        if let Some(entries) = self
            .decor_edits
            .read()
            .expect("decor lock poisoned")
            .get(&key)
            .cloned()
        {
            return entries;
        }
        let official = self.official.get().cloned();
        let Some(official) = official else {
            return Vec::new();
        };
        let Some(chunk) = official.chunk(chunk) else {
            return Vec::new();
        };
        chunk
            .decor_pos
            .iter()
            .copied()
            .zip(chunk.decor_ids.iter().copied())
            .collect()
    }

    pub fn set_decor_entries(&self, chunk: (i32, i32, i32), entries: Vec<(i32, i32)>) {
        self.decor_edits
            .write()
            .expect("decor lock poisoned")
            .insert(Self::decor_chunk_key(chunk), entries);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn all_decor_edits(&self) -> Vec<((i32, i32, i32), Vec<(i32, i32)>)> {
        self.decor_edits
            .read()
            .expect("decor lock poisoned")
            .iter()
            .filter_map(|(key, entries)| {
                let mut parts = key.split(',');
                Some((
                    (
                        parts.next()?.parse().ok()?,
                        parts.next()?.parse().ok()?,
                        parts.next()?.parse().ok()?,
                    ),
                    entries.clone(),
                ))
            })
            .collect()
    }

    pub fn decor_edits_in_chunks(
        &self,
        chunks: &HashSet<(i32, i32, i32)>,
    ) -> Vec<((i32, i32, i32), Vec<(i32, i32)>)> {
        let edits = self.decor_edits.read().expect("decor lock poisoned");
        chunks
            .iter()
            .filter_map(|chunk| {
                edits
                    .get(&Self::decor_chunk_key(*chunk))
                    .map(|entries| (*chunk, entries.clone()))
            })
            .collect()
    }

    pub fn reinforcement_at(&self, pos: (i32, i32, i32)) -> Option<ReinforcementState> {
        self.reinforcements
            .read()
            .expect("reinforcement lock poisoned")
            .get(&pos)
            .cloned()
    }

    pub fn set_reinforcement(&self, pos: (i32, i32, i32), state: ReinforcementState) {
        self.reinforcements
            .write()
            .expect("reinforcement lock poisoned")
            .insert(pos, state);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn remove_reinforcement(&self, pos: (i32, i32, i32)) -> Option<ReinforcementState> {
        let removed = self
            .reinforcements
            .write()
            .expect("reinforcement lock poisoned")
            .remove(&pos);
        if removed.is_some() {
            self.dirty.store(true, Ordering::Relaxed);
        }
        removed
    }

    /// Mark an official chunk as imported; returns true the first time.
    pub fn mark_reinforcement_chunk_imported(&self, key: (i32, i32, i32)) -> bool {
        let inserted = self
            .reinforcement_chunks
            .write()
            .expect("reinforcement chunk lock poisoned")
            .insert(key);
        if inserted {
            self.dirty.store(true, Ordering::Relaxed);
        }
        inserted
    }

    pub fn consume_reinforcement(&self, pos: (i32, i32, i32), amount: i32) {
        let mut reinforcements = self
            .reinforcements
            .write()
            .expect("reinforcement lock poisoned");
        if let Some(state) = reinforcements.get_mut(&pos) {
            state.strength -= amount;
            if state.strength <= 0 && !state.locked {
                reinforcements.remove(&pos);
            }
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// Populate the per-block rain/snow metadata used by runtime heightmap
    /// updates. Called once after the asset registry is available.
    pub fn configure_block_metadata(&self, assets: &vs_assets::AssetRegistry) {
        let mut permeable = HashMap::with_capacity(assets.block_count());
        let mut snow_levels = HashMap::with_capacity(assets.block_count());
        for block in assets.blocks() {
            let id = block.block_id.unwrap_or(0);
            permeable.insert(id, id == 0 || block.rain_permeable.unwrap_or(0) != 0);
            snow_levels.insert(id, crate::snow::snow_level(assets, id));
        }
        *self
            .block_rain_permeable
            .write()
            .expect("rain permeable lock poisoned") = permeable;
        *self
            .block_snow_level
            .write()
            .expect("snow level lock poisoned") = snow_levels;
    }

    fn block_snow_level(&self, id: i32) -> f32 {
        self.block_snow_level
            .read()
            .expect("snow level lock poisoned")
            .get(&id)
            .copied()
            .unwrap_or(0.0)
    }

    fn block_rain_permeable(&self, id: i32) -> bool {
        if id == 0 {
            return true;
        }
        self.block_rain_permeable
            .read()
            .expect("rain permeable lock poisoned")
            .get(&id)
            .copied()
            .unwrap_or(false)
    }

    fn solid_block_no_state(&self, pos: (i32, i32, i32)) -> i32 {
        if let Some(id) = self.edited_block(pos) {
            return id;
        }
        if let Some(id) = self.official_solid_block(pos) {
            return id;
        }
        self.generated_solid_block(pos).unwrap_or(0)
    }

    /// `BlockAccessorBase.UpdateRainHeightMap`: maintain the runtime rain
    /// height after solid/fluid block edits and queue the matching vanilla
    /// snow-accumulation column reset.
    fn update_rain_height(&self, pos: (i32, i32, i32), old_id: i32, new_id: i32, reset_snow: bool) {
        let (x, y, z) = pos;
        if y < 0 || y >= 32_768 {
            return;
        }
        let prev = self.rain_height_at(x, z).unwrap_or(0) as i32;
        let old_permeable = self.block_rain_permeable(old_id);
        let new_permeable = self.block_rain_permeable(new_id);
        let mut now = prev;
        if !new_permeable {
            now = prev.max(y);
        }
        if !old_permeable && new_permeable && prev == y && y > 0 {
            let mut here = y - 1;
            while here > 0 && self.block_rain_permeable(self.solid_block_no_state((x, here, z))) {
                here -= 1;
            }
            now = here;
        }
        if now != prev {
            self.rain_heights
                .write()
                .expect("rain height lock poisoned")
                .insert((x, z), now.clamp(0, u16::MAX as i32) as u16);
        }
        if !reset_snow {
            return;
        }
        // Vanilla always clears the column when the new rain height is not
        // above the old one; raising it stores the new block's snow level.
        let level = if now > prev {
            self.block_snow_level(new_id)
        } else {
            0.0
        };
        self.snow_column_changes
            .lock()
            .expect("snow column lock poisoned")
            .push(((x, z), level));
    }

    pub fn take_snow_column_changes(&self) -> Vec<((i32, i32), f32)> {
        std::mem::take(
            &mut *self
                .snow_column_changes
                .lock()
                .expect("snow column lock poisoned"),
        )
    }

    pub fn set_block(&self, pos: (i32, i32, i32), id: i32) {
        self.set_block_impl(pos, id, true);
    }

    /// Snow-layer edits must not re-queue a snow-column reset for themselves,
    /// matching the vanilla bulk accessor's `UpdateSnowAccumMap = false`.
    pub fn set_block_snow_silent(&self, pos: (i32, i32, i32), id: i32) {
        self.set_block_impl(pos, id, false);
    }

    /// `IBlockAccessor.ExchangeBlock`: swap the block id but keep the block
    /// entity. Used for chiseled-block snow cover variants, whose shape lives
    /// in the microblock state.
    pub fn exchange_block(&self, pos: (i32, i32, i32), id: i32) {
        let micro = self.microblock_at(pos);
        self.set_block_impl(pos, id, false);
        if let Some(micro) = micro {
            self.set_microblock(pos, micro);
        }
    }

    fn set_block_impl(&self, pos: (i32, i32, i32), id: i32, reset_snow: bool) {
        let old_id = self.solid_block_no_state(pos);
        if old_id != id {
            self.runtime_block_entities
                .write()
                .expect("runtime block entity lock")
                .remove(&pos);
        }
        self.block_chunks.mark(chunk_key(pos));
        self.blocks
            .write()
            .expect("blocks lock poisoned")
            .entry(chunk_key(pos))
            .or_default()
            .insert(pos, id);
        if old_id != id {
            self.light_store.enqueue(old_id, id, pos);
        }
        // A block replacement always invalidates a chiseled shape at the
        // position. A microblock placement inserts its own state immediately
        // after this call.
        {
            let mut microblocks = self.microblocks.write().expect("microblocks lock");
            microblocks.remove(&pos);
        }
        self.microblock_dirty
            .write()
            .expect("microblock dirty lock")
            .remove(&pos);
        self.microblock_checked
            .write()
            .expect("microblock checked lock")
            .insert(pos);
        self.light_dirty
            .lock()
            .expect("light dirty lock")
            .insert(chunk_key(pos));
        self.light_dirty_any.store(true, Ordering::Release);
        self.note_block_edit(pos);
        self.mechanical_dirty
            .lock()
            .expect("mechanical dirty lock")
            .insert(pos);
        self.trapdoors
            .write()
            .expect("trapdoors lock poisoned")
            .remove(&pos);
        self.anvil_part_tops
            .write()
            .expect("anvil part tops lock poisoned")
            .remove(&pos);
        self.coal_pile_layers
            .write()
            .expect("coal pile layers lock poisoned")
            .remove(&pos);
        self.support_beams
            .write()
            .expect("support beams lock poisoned")
            .remove(&pos);
        self.support_beams_edited
            .write()
            .expect("support beams edited lock poisoned")
            .remove(&pos);
        self.covers
            .write()
            .expect("covers lock poisoned")
            .remove(&pos);
        self.update_rain_height(pos, old_id, id, reset_snow);
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Drain block positions changed since the last mechanical topology
    /// reconciliation. Mechanical blocks are sparse, so a dirty-position set
    /// is much cheaper than rescanning every loaded chunk.
    pub fn take_mechanical_dirty(&self) -> Vec<(i32, i32, i32)> {
        self.mechanical_dirty
            .lock()
            .expect("mechanical dirty lock")
            .drain()
            .collect()
    }

    /// Chunk solid/fluid layers for the block-light builder. Official and
    /// generated chunks return both layers; flat/replay worlds return `None`.
    pub fn chunk_block_layers(
        &self,
        key: (i32, i32, i32),
    ) -> Option<(std::sync::Arc<[i32]>, std::sync::Arc<[i32]>)> {
        if let Some(layers) = self
            .official
            .get()
            .and_then(|official| official.chunk_block_layers(key))
        {
            return Some(layers);
        }
        let column = self.generated_column(key.0, key.2)?;
        if key.1 < 0 {
            return None;
        }
        Some((
            column.solid.get(key.1 as usize)?.clone(),
            column
                .fluid
                .get(key.1 as usize)
                .cloned()
                .unwrap_or_else(|| std::sync::Arc::from(vec![0i32; 32 * 32 * 32])),
        ))
    }

    /// Record that block contents in a chunk column changed. Caches that
    /// read blocks remember `edit_seq()` before computing and are stale once
    /// any column they read has a newer sequence number.
    pub fn note_column_edit(&self, chunk_x: i32, chunk_z: i32) {
        let seq = self.edit_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.column_edit_seq
            .lock()
            .expect("column edit seq lock")
            .insert((chunk_x, chunk_z), seq);
    }

    fn note_block_edit(&self, pos: (i32, i32, i32)) {
        self.note_column_edit(pos.0.div_euclid(32), pos.2.div_euclid(32));
    }

    /// The current edit sequence number (see `note_column_edit`).
    pub fn edit_seq(&self) -> u64 {
        self.edit_seq.load(Ordering::Acquire)
    }

    /// True when no chunk column in the inclusive chunk range changed after
    /// edit sequence `seq`.
    pub fn columns_unchanged_since(
        &self,
        min_chunk: (i32, i32),
        max_chunk: (i32, i32),
        seq: u64,
    ) -> bool {
        let edits = self.column_edit_seq.lock().expect("column edit seq lock");
        for cx in min_chunk.0..=max_chunk.0 {
            for cz in min_chunk.1..=max_chunk.1 {
                if edits.get(&(cx, cz)).is_some_and(|&edit| edit > seq) {
                    return false;
                }
            }
        }
        true
    }

    pub fn take_light_dirty(&self) -> Vec<(i32, i32, i32)> {
        // Called on every light lookup: avoid the shared mutex when no chunk
        // changed since the last call.
        if !self.light_dirty_any.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        self.light_dirty
            .lock()
            .expect("light dirty lock")
            .drain()
            .collect()
    }

    /// Return the live chiseled/microblock shape at `pos`, adopting an
    /// official or generated block-entity tree on first use.
    pub fn microblock_at(
        &self,
        pos: (i32, i32, i32),
    ) -> Option<crate::microblock::MicroblockState> {
        if let Some(state) = self
            .microblocks
            .read()
            .expect("microblocks lock")
            .get(&pos)
            .cloned()
        {
            return Some(state);
        }
        if self
            .microblock_checked
            .read()
            .expect("microblock checked lock")
            .contains(&pos)
        {
            return None;
        }
        let state = self
            .official_block_entity_data(pos)
            .and_then(|data| crate::microblock::MicroblockState::from_tree_bytes(&data, 0));
        self.microblock_checked
            .write()
            .expect("microblock checked lock")
            .insert(pos);
        if let Some(state) = &state {
            self.microblocks
                .write()
                .expect("microblocks lock")
                .insert(pos, state.clone());
        }
        state
    }

    pub fn set_microblock(&self, pos: (i32, i32, i32), state: crate::microblock::MicroblockState) {
        self.microblocks
            .write()
            .expect("microblocks lock")
            .insert(pos, state);
        self.microblock_dirty
            .write()
            .expect("microblock dirty lock")
            .insert(pos);
        self.microblock_checked
            .write()
            .expect("microblock checked lock")
            .insert(pos);
        self.light_dirty
            .lock()
            .expect("light dirty lock")
            .insert(chunk_key(pos));
        self.light_dirty_any.store(true, Ordering::Release);
        self.note_block_edit(pos);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn with_microblock_mut<R>(
        &self,
        pos: (i32, i32, i32),
        f: impl FnOnce(&mut crate::microblock::MicroblockState) -> R,
    ) -> Option<R> {
        let mut microblocks = self.microblocks.write().expect("microblocks lock");
        let state = microblocks.get_mut(&pos)?;
        let result = f(state);
        drop(microblocks);
        self.microblock_dirty
            .write()
            .expect("microblock dirty lock")
            .insert(pos);
        self.dirty.store(true, Ordering::Relaxed);
        Some(result)
    }

    pub fn dirty_microblocks(&self) -> Vec<((i32, i32, i32), crate::microblock::MicroblockState)> {
        let dirty = self
            .microblock_dirty
            .read()
            .expect("microblock dirty lock")
            .clone();
        let microblocks = self.microblocks.read().expect("microblocks lock");
        dirty
            .into_iter()
            .filter_map(|pos| microblocks.get(&pos).map(|state| (pos, state.clone())))
            .collect()
    }

    pub fn microblock_states_in_chunks(
        &self,
        chunks: &HashSet<(i32, i32, i32)>,
    ) -> Vec<((i32, i32, i32), crate::microblock::MicroblockState)> {
        self.microblocks
            .read()
            .expect("microblocks lock")
            .iter()
            .filter(|((x, y, z), _)| {
                chunks.contains(&(x.div_euclid(32), y.div_euclid(32), z.div_euclid(32)))
            })
            .map(|(pos, state)| (*pos, state.clone()))
            .collect()
    }

    /// Move fluid-layer blocks that older snapshots stored in the solid edit
    /// map into the separate liquid map.
    pub fn migrate_fluid_edits(&self, assets: Option<&vs_assets::AssetRegistry>) {
        let Some(assets) = assets else {
            return;
        };
        let mut blocks = self.blocks.write().expect("blocks lock poisoned");
        let mut liquids = self.liquids.write().expect("liquids lock poisoned");
        for chunk in blocks.values_mut() {
            let mut moved = Vec::new();
            for (pos, id) in chunk.iter() {
                if assets
                    .block(*id)
                    .is_some_and(crate::blocks::is_fluid_layer_block)
                {
                    moved.push((*pos, *id));
                }
            }
            for (pos, id) in moved {
                chunk.remove(&pos);
                self.liquid_chunks.mark(chunk_key(pos));
                liquids
                    .entry(chunk_key(pos))
                    .or_default()
                    .entry(pos)
                    .or_insert(id);
            }
        }
        liquids.retain(|_, chunk| !chunk.is_empty());
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn set_liquid_block(&self, pos: (i32, i32, i32), id: i32) {
        let old_id = self
            .liquid_edit(pos)
            .or_else(|| self.official_fluid_block(pos))
            .or_else(|| self.generated_fluid_block(pos))
            .unwrap_or(0);
        self.liquid_chunks.mark(chunk_key(pos));
        self.liquids
            .write()
            .expect("liquids lock poisoned")
            .entry(chunk_key(pos))
            .or_default()
            .insert(pos, id);
        if old_id != id {
            self.light_store.enqueue(old_id, id, pos);
        }
        self.light_dirty
            .lock()
            .expect("light dirty lock")
            .insert(chunk_key(pos));
        self.light_dirty_any.store(true, Ordering::Release);
        self.note_block_edit(pos);
        // A fluid-layer replacement only affects rain when the solid block at
        // the position lets rain through.
        let solid = self.solid_block_no_state(pos);
        if self.block_rain_permeable(solid) {
            self.update_rain_height(pos, old_id, id, true);
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Fluid-layer edit at `pos`. `Some(0)` means the fluid was explicitly
    /// cleared; `None` means the official save layer is unchanged.
    pub fn liquid_edit(&self, pos: (i32, i32, i32)) -> Option<i32> {
        if !self.liquid_chunks.may_contain(chunk_key(pos)) {
            return None;
        }
        self.liquids
            .read()
            .expect("liquids lock poisoned")
            .get(&chunk_key(pos))
            .and_then(|chunk| chunk.get(&pos))
            .copied()
    }

    pub fn liquid_edits_in_chunk(&self, key: (i32, i32, i32)) -> HashMap<(i32, i32, i32), i32> {
        self.liquids
            .read()
            .expect("liquids lock poisoned")
            .get(&key)
            .map(|m| m.iter().map(|(k, v)| (*k, *v)).collect())
            .unwrap_or_default()
    }

    pub fn liquid_edits_in_chunks(
        &self,
        chunks: &HashSet<(i32, i32, i32)>,
    ) -> Vec<((i32, i32, i32), i32)> {
        self.liquids
            .read()
            .expect("liquids lock poisoned")
            .iter()
            .filter(|(key, _)| chunks.contains(*key))
            .flat_map(|(_, chunk)| chunk.iter().map(|(pos, id)| (*pos, *id)))
            .collect()
    }

    /// Door state for a multiblock door base position.
    pub fn door_state(&self, pos: (i32, i32, i32)) -> Option<DoorState> {
        self.doors
            .read()
            .expect("doors lock poisoned")
            .get(&pos)
            .copied()
    }

    /// Store the orientation/open state of a multiblock door base.
    pub fn set_door_state(&self, state: DoorState) {
        self.doors
            .write()
            .expect("doors lock poisoned")
            .insert((state.x, state.y, state.z), state);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn remove_door_state(&self, pos: (i32, i32, i32)) {
        if self
            .doors
            .write()
            .expect("doors lock poisoned")
            .remove(&pos)
            .is_some()
        {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    pub fn all_door_states(&self) -> Vec<DoorState> {
        self.doors
            .read()
            .expect("doors lock poisoned")
            .values()
            .copied()
            .collect()
    }

    pub fn teleporter_location(
        &self,
        pos: (i32, i32, i32),
    ) -> Option<crate::teleporters::TeleporterLocation> {
        self.teleporter_locations
            .read()
            .expect("teleporter location lock")
            .get(&pos)
            .cloned()
    }

    pub fn all_teleporter_locations(&self) -> Vec<crate::teleporters::TeleporterLocation> {
        let mut locations: Vec<_> = self
            .teleporter_locations
            .read()
            .expect("teleporter location lock")
            .values()
            .cloned()
            .collect();
        locations.sort_by_key(|location| location.source_pos());
        locations
    }

    pub fn set_teleporter_location(
        &self,
        pos: (i32, i32, i32),
        location: crate::teleporters::TeleporterLocation,
    ) {
        self.teleporter_locations
            .write()
            .expect("teleporter location lock")
            .insert(pos, location);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn remove_teleporter_location(&self, pos: (i32, i32, i32)) {
        self.teleporter_locations
            .write()
            .expect("teleporter location lock")
            .remove(&pos);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn set_last_death(&self, uid: &str, pos: (i32, i32, i32)) {
        self.last_deaths
            .write()
            .expect("last death lock")
            .insert(uid.to_string(), pos);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn last_death(&self, uid: &str) -> Option<(i32, i32, i32)> {
        self.last_deaths
            .read()
            .expect("last death lock")
            .get(uid)
            .copied()
    }

    pub fn door_states_in_chunks(&self, chunks: &HashSet<(i32, i32, i32)>) -> Vec<DoorState> {
        if chunks.is_empty() {
            return Vec::new();
        }
        self.doors
            .read()
            .expect("doors lock poisoned")
            .values()
            .filter(|door| chunks.contains(&chunk_key((door.x, door.y, door.z))))
            .copied()
            .collect()
    }

    pub fn set_anvil_part_top(&self, pos: (i32, i32, i32), present: bool) {
        let mut tops = self
            .anvil_part_tops
            .write()
            .expect("anvil part tops lock poisoned");
        if present {
            tops.insert(pos);
        } else {
            tops.remove(&pos);
        }
    }

    /// Caches a coal pile's layer count for collision; 0 forgets it.
    pub fn set_coal_pile_layers(&self, pos: (i32, i32, i32), layers: i32) {
        let mut map = self
            .coal_pile_layers
            .write()
            .expect("coal pile layers lock poisoned");
        if layers <= 0 {
            map.remove(&pos);
        } else {
            map.insert(pos, layers.min(255) as u8);
        }
    }

    pub fn coal_pile_layers(&self, pos: (i32, i32, i32)) -> i32 {
        self.coal_pile_layers
            .read()
            .expect("coal pile layers lock poisoned")
            .get(&pos)
            .map_or(0, |layers| i32::from(*layers))
    }

    pub fn anvil_part_has_top(&self, pos: (i32, i32, i32)) -> bool {
        self.anvil_part_tops
            .read()
            .expect("anvil part tops lock poisoned")
            .contains(&pos)
    }

    pub fn cover_at(&self, pos: (i32, i32, i32)) -> Option<i32> {
        self.covers
            .read()
            .expect("covers lock poisoned")
            .get(&pos)
            .copied()
    }

    pub fn set_cover(&self, pos: (i32, i32, i32), id: i32) {
        self.covers
            .write()
            .expect("covers lock poisoned")
            .insert(pos, id);
        self.note_block_edit(pos);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn remove_cover(&self, pos: (i32, i32, i32)) -> Option<i32> {
        let removed = self
            .covers
            .write()
            .expect("covers lock poisoned")
            .remove(&pos);
        if removed.is_some() {
            self.note_block_edit(pos);
            self.dirty.store(true, Ordering::Relaxed);
        }
        removed
    }

    pub fn trapdoor_state(&self, pos: (i32, i32, i32)) -> Option<TrapdoorState> {
        self.trapdoors
            .read()
            .expect("trapdoors lock poisoned")
            .get(&pos)
            .copied()
    }

    pub fn set_trapdoor_state(&self, state: TrapdoorState) {
        self.trapdoors
            .write()
            .expect("trapdoors lock poisoned")
            .insert((state.x, state.y, state.z), state);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn remove_trapdoor_state(&self, pos: (i32, i32, i32)) {
        if self
            .trapdoors
            .write()
            .expect("trapdoors lock poisoned")
            .remove(&pos)
            .is_some()
        {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    pub fn all_covers(&self) -> Vec<((i32, i32, i32), i32)> {
        self.covers
            .read()
            .expect("covers lock poisoned")
            .iter()
            .map(|(&pos, &id)| (pos, id))
            .collect()
    }

    pub fn all_trapdoor_states(&self) -> Vec<TrapdoorState> {
        self.trapdoors
            .read()
            .expect("trapdoors lock poisoned")
            .values()
            .copied()
            .collect()
    }

    pub fn trapdoor_states_in_chunks(
        &self,
        chunks: &HashSet<(i32, i32, i32)>,
    ) -> Vec<TrapdoorState> {
        if chunks.is_empty() {
            return Vec::new();
        }
        self.trapdoors
            .read()
            .expect("trapdoors lock poisoned")
            .values()
            .filter(|trapdoor| chunks.contains(&chunk_key((trapdoor.x, trapdoor.y, trapdoor.z))))
            .copied()
            .collect()
    }

    pub fn clay_form(&self, pos: (i32, i32, i32)) -> Option<ClayFormState> {
        self.clay_forms
            .lock()
            .expect("clay forms lock poisoned")
            .get(&pos)
            .cloned()
    }

    pub fn set_clay_form(&self, form: ClayFormState) {
        let pos = (form.x, form.y, form.z);
        self.clay_forms
            .lock()
            .expect("clay forms lock poisoned")
            .insert(pos, form);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn remove_clay_form(&self, pos: (i32, i32, i32)) -> bool {
        let removed = self
            .clay_forms
            .lock()
            .expect("clay forms lock poisoned")
            .remove(&pos)
            .is_some();
        if removed {
            self.dirty.store(true, Ordering::Relaxed);
        }
        removed
    }

    pub fn all_clay_forms(&self) -> Vec<ClayFormState> {
        self.clay_forms
            .lock()
            .expect("clay forms lock poisoned")
            .values()
            .cloned()
            .collect()
    }

    pub fn clay_forms_in_chunks(&self, chunks: &HashSet<(i32, i32, i32)>) -> Vec<ClayFormState> {
        if chunks.is_empty() {
            return Vec::new();
        }
        self.clay_forms
            .lock()
            .expect("clay forms lock poisoned")
            .values()
            .filter(|form| chunks.contains(&chunk_key((form.x, form.y, form.z))))
            .cloned()
            .collect()
    }

    /// All persisted edits belonging to the given chunk coordinates.
    ///
    /// Edits are stored per chunk, so this only walks the requested chunks
    /// instead of scanning the whole world for every joining player.
    pub fn blocks_in_chunks(
        &self,
        chunks: &HashSet<(i32, i32, i32)>,
    ) -> Vec<((i32, i32, i32), i32)> {
        if chunks.is_empty() {
            return Vec::new();
        }
        let blocks = self.blocks.read().expect("blocks lock poisoned");
        let mut out = Vec::new();
        for chunk in chunks {
            if let Some(chunk_blocks) = blocks.get(chunk) {
                out.extend(chunk_blocks.iter().map(|(pos, id)| (*pos, *id)));
            }
        }
        out
    }

    pub fn all_blocks(&self) -> Vec<((i32, i32, i32), i32)> {
        let blocks = self.blocks.read().expect("blocks lock poisoned");
        let mut out = Vec::new();
        for chunk_blocks in blocks.values() {
            out.extend(chunk_blocks.iter().map(|(pos, id)| (*pos, *id)));
        }
        out
    }

    pub fn total_seconds(&self) -> i64 {
        self.total_seconds.load(Ordering::Relaxed)
    }

    pub fn total_seconds_start(&self) -> i64 {
        self.total_seconds_start.load(Ordering::Relaxed)
    }

    pub fn advance(&self, seconds: i64) {
        if seconds > 0 {
            self.total_seconds.fetch_add(seconds, Ordering::Relaxed);
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    pub fn next_tick(&self) -> i32 {
        self.next_tick.fetch_add(1, Ordering::Relaxed)
    }

    pub fn survival_state(&self, uid: &str) -> Option<SurvivalState> {
        self.survival
            .read()
            .expect("survival lock poisoned")
            .get(uid)
            .cloned()
    }

    pub fn set_survival_state(&self, uid: &str, state: SurvivalState) {
        self.survival
            .write()
            .expect("survival lock poisoned")
            .insert(uid.to_string(), state);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn character(&self, uid: &str) -> Option<SavedCharacter> {
        self.characters
            .read()
            .expect("characters lock poisoned")
            .get(uid)
            .cloned()
    }

    pub fn set_character(&self, uid: &str, character: SavedCharacter) {
        self.characters
            .write()
            .expect("characters lock poisoned")
            .insert(uid.to_string(), character);
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Vanilla `ServerPlayerData.FirstJoinDate` / `LastCharacterSelectionDate`.
    pub fn character_dates(&self, uid: &str) -> Option<CharacterDates> {
        self.character_dates
            .read()
            .expect("character dates lock poisoned")
            .get(uid)
            .copied()
    }

    /// Record the first join timestamp once and return the stored dates.
    pub fn touch_character_dates(&self, uid: &str, now: i64) -> CharacterDates {
        let mut dates = self
            .character_dates
            .write()
            .expect("character dates lock poisoned");
        let entry = dates.entry(uid.to_string()).or_default();
        if entry.first_join == 0 {
            entry.first_join = now;
        }
        *entry
    }

    pub fn set_last_character_selection(&self, uid: &str, now: i64) {
        let mut dates = self
            .character_dates
            .write()
            .expect("character dates lock poisoned");
        let entry = dates.entry(uid.to_string()).or_default();
        if entry.first_join == 0 {
            entry.first_join = now;
        }
        entry.last_selection = now;
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn player_name(&self, uid: &str) -> Option<String> {
        self.names
            .read()
            .expect("names lock poisoned")
            .get(uid)
            .cloned()
    }

    pub fn set_player_name(&self, uid: &str, name: &str) {
        if name.is_empty() {
            return;
        }
        let mut names = self.names.write().expect("names lock poisoned");
        if names.get(uid).map(String::as_str) == Some(name) {
            return;
        }
        names.insert(uid.to_string(), name.to_string());
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn clear_character(&self, uid: &str) {
        if self
            .characters
            .write()
            .expect("characters lock poisoned")
            .remove(uid)
            .is_some()
        {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    pub fn role(&self, uid: &str) -> Option<String> {
        self.roles
            .read()
            .expect("roles lock poisoned")
            .get(uid)
            .cloned()
    }

    pub fn set_role(&self, uid: &str, role: &str) {
        self.roles
            .write()
            .expect("roles lock poisoned")
            .insert(uid.to_string(), role.to_string());
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn roles(&self) -> Vec<(String, String)> {
        let mut roles: Vec<_> = self
            .roles
            .read()
            .expect("roles lock poisoned")
            .iter()
            .map(|(uid, role)| (uid.clone(), role.clone()))
            .collect();
        roles.sort();
        roles
    }

    pub fn game_mode(&self, uid: &str) -> Option<i32> {
        self.game_modes
            .read()
            .expect("game modes lock poisoned")
            .get(uid)
            .copied()
    }

    pub fn set_game_mode(&self, uid: &str, mode: i32) {
        self.game_modes
            .write()
            .expect("game modes lock poisoned")
            .insert(uid.to_string(), mode);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn move_speed(&self, uid: &str) -> Option<i32> {
        self.move_speeds
            .read()
            .expect("move speeds lock poisoned")
            .get(uid)
            .copied()
    }

    pub fn set_move_speed(&self, uid: &str, speed: i32) {
        self.move_speeds
            .write()
            .expect("move speeds lock poisoned")
            .insert(uid.to_string(), speed.max(1));
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn player_privileges(&self, uid: &str) -> Vec<String> {
        self.player_privileges
            .read()
            .expect("player privileges lock poisoned")
            .get(uid)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_player_privileges(&self, uid: &str, privileges: Vec<String>) {
        self.player_privileges
            .write()
            .expect("player privileges lock poisoned")
            .insert(uid.to_string(), privileges);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn denied_privileges(&self, uid: &str) -> Vec<String> {
        self.denied_privileges
            .read()
            .expect("denied privileges lock poisoned")
            .get(uid)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_denied_privileges(&self, uid: &str, privileges: Vec<String>) {
        self.denied_privileges
            .write()
            .expect("denied privileges lock poisoned")
            .insert(uid.to_string(), privileges);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn add_ban(&self, entry: BanEntry) {
        self.bans
            .write()
            .expect("bans lock poisoned")
            .insert(entry.uid.clone(), entry);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn remove_ban(&self, key: &str) -> bool {
        let mut bans = self.bans.write().expect("bans lock poisoned");
        let before = bans.len();
        if bans.remove(key).is_some() {
            self.dirty.store(true, Ordering::Relaxed);
            return true;
        }
        let key_lower = key.to_ascii_lowercase();
        let matching: Vec<String> = bans
            .iter()
            .filter(|(uid, entry)| {
                uid.to_ascii_lowercase() == key_lower
                    || entry.name.to_ascii_lowercase() == key_lower
            })
            .map(|(uid, _)| uid.clone())
            .collect();
        for uid in matching {
            bans.remove(&uid);
        }
        let removed = bans.len() != before;
        if removed {
            self.dirty.store(true, Ordering::Relaxed);
        }
        removed
    }

    pub fn bans(&self) -> Vec<BanEntry> {
        let mut bans: Vec<_> = self
            .bans
            .read()
            .expect("bans lock poisoned")
            .values()
            .filter(|entry| !entry.expired())
            .cloned()
            .collect();
        bans.sort_by(|a, b| a.name.cmp(&b.name));
        bans
    }

    pub fn ban_entry(&self, uid: &str, name: &str) -> Option<BanEntry> {
        let bans = self.bans.read().expect("bans lock poisoned");
        if let Some(entry) = bans.get(uid) {
            if !entry.expired() {
                return Some(entry.clone());
            }
        }
        bans.values()
            .find(|entry| entry.name.eq_ignore_ascii_case(name) && !entry.expired())
            .cloned()
    }

    pub fn set_whitelist_enabled(&self, enabled: bool) {
        self.whitelist_enabled.store(enabled, Ordering::Relaxed);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn whitelist_enabled(&self) -> bool {
        self.whitelist_enabled.load(Ordering::Relaxed)
    }

    pub fn whitelist_contains(&self, uid: &str, name: &str) -> bool {
        let whitelist = self.whitelist.read().expect("whitelist lock poisoned");
        whitelist.contains(uid)
            || whitelist.contains(&name.to_ascii_lowercase())
            || whitelist.contains(name)
    }

    pub fn add_whitelist(&self, token: &str) {
        let mut whitelist = self.whitelist.write().expect("whitelist lock poisoned");
        whitelist.insert(token.to_string());
        whitelist.insert(token.to_ascii_lowercase());
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn remove_whitelist(&self, token: &str) -> bool {
        let mut whitelist = self.whitelist.write().expect("whitelist lock poisoned");
        let removed = whitelist.remove(token) | whitelist.remove(&token.to_ascii_lowercase());
        if removed {
            self.dirty.store(true, Ordering::Relaxed);
        }
        removed
    }

    pub fn whitelist_entries(&self) -> Vec<String> {
        let mut entries: Vec<_> = self
            .whitelist
            .read()
            .expect("whitelist lock poisoned")
            .iter()
            .cloned()
            .collect();
        entries.sort();
        entries.dedup();
        entries
    }

    pub fn set_muted(&self, uid: &str, muted: bool) {
        let mut set = self.muted.write().expect("muted lock poisoned");
        if muted {
            set.insert(uid.to_string());
        } else {
            set.remove(uid);
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn is_muted(&self, uid: &str) -> bool {
        self.muted
            .read()
            .expect("muted lock poisoned")
            .contains(uid)
    }

    pub fn muted_players(&self) -> Vec<String> {
        let mut values: Vec<_> = self
            .muted
            .read()
            .expect("muted lock poisoned")
            .iter()
            .cloned()
            .collect();
        values.sort();
        values
    }

    pub fn set_player_spawn(&self, uid: &str, position: Position) {
        self.spawns
            .write()
            .expect("spawns lock poisoned")
            .insert(uid.to_string(), position);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn player_spawn(&self, uid: &str) -> Option<Position> {
        self.spawns
            .read()
            .expect("spawns lock poisoned")
            .get(uid)
            .copied()
    }

    pub fn set_last_position(&self, uid: &str, position: Position) {
        if !position.x.is_finite()
            || !position.y.is_finite()
            || !position.z.is_finite()
            || !position.yaw.is_finite()
            || !position.pitch.is_finite()
        {
            return;
        }
        let mut positions = self.positions.write().expect("positions lock poisoned");
        if let Some(existing) = positions.get_mut(uid) {
            *existing = position;
        } else {
            positions.insert(uid.to_string(), position);
        }
    }

    /// All remembered player positions. The live entity snapshot mirrors this
    /// map so travel is durable even when the world blob has no other changes.
    pub fn all_last_positions(&self) -> HashMap<String, Position> {
        self.positions
            .read()
            .expect("positions lock poisoned")
            .clone()
    }

    /// Apply positions from a newer live-entity snapshot.
    pub fn merge_last_positions(&self, positions: &HashMap<String, Position>) {
        if positions.is_empty() {
            return;
        }
        let mut current = self.positions.write().expect("positions lock poisoned");
        for (uid, position) in positions {
            if position.x.is_finite()
                && position.y.is_finite()
                && position.z.is_finite()
                && position.yaw.is_finite()
                && position.pitch.is_finite()
            {
                current.insert(uid.clone(), *position);
            }
        }
    }

    /// Every player inventory currently known to the world.
    pub fn all_player_inventories(&self) -> HashMap<String, PlayerInventory> {
        self.inventories
            .read()
            .expect("inventory lock poisoned")
            .clone()
    }

    /// Union of every UID present in any player table. Used by the vanilla
    /// save writer so offline players are not dropped.
    pub fn all_player_uids(&self) -> HashSet<String> {
        let mut uids = HashSet::new();
        uids.extend(
            self.inventories
                .read()
                .expect("inventory lock poisoned")
                .keys()
                .cloned(),
        );
        uids.extend(
            self.positions
                .read()
                .expect("positions lock poisoned")
                .keys()
                .cloned(),
        );
        uids.extend(
            self.survival
                .read()
                .expect("survival lock poisoned")
                .keys()
                .cloned(),
        );
        uids.extend(
            self.characters
                .read()
                .expect("characters lock poisoned")
                .keys()
                .cloned(),
        );
        uids.extend(
            self.names
                .read()
                .expect("names lock poisoned")
                .keys()
                .cloned(),
        );
        uids.extend(
            self.spawns
                .read()
                .expect("spawns lock poisoned")
                .keys()
                .cloned(),
        );
        uids
    }

    /// Chunks containing live block or decor edits. The vanilla writer only
    /// has to re-encode these rows.
    pub fn edited_chunks(&self) -> HashSet<(i32, i32, i32)> {
        let mut chunks: HashSet<(i32, i32, i32)> = self
            .blocks
            .read()
            .expect("blocks lock poisoned")
            .keys()
            .copied()
            .collect();
        let decor = self.decor_edits.read().expect("decor lock poisoned");
        for key in decor.keys() {
            let mut parts = key.split(',');
            if let (Some(x), Some(y), Some(z)) = (parts.next(), parts.next(), parts.next()) {
                if let (Ok(x), Ok(y), Ok(z)) = (x.parse(), y.parse(), z.parse()) {
                    chunks.insert((x, y, z));
                }
            }
        }
        chunks
    }

    pub fn block_edits_in_chunk(&self, key: (i32, i32, i32)) -> HashMap<(i32, i32, i32), i32> {
        self.blocks
            .read()
            .expect("blocks lock poisoned")
            .get(&key)
            .map(|m| m.iter().map(|(k, v)| (*k, *v)).collect())
            .unwrap_or_default()
    }

    pub fn decor_edits_for_chunk(&self, key: (i32, i32, i32)) -> Option<Vec<(i32, i32)>> {
        self.decor_edits
            .read()
            .expect("decor lock poisoned")
            .get(&Self::decor_chunk_key(key))
            .cloned()
    }

    /// Persisted survival values for every known player, including offline
    /// ones.
    pub fn all_survival_states(&self) -> HashMap<String, SurvivalState> {
        self.survival
            .read()
            .expect("survival lock poisoned")
            .clone()
    }

    /// Forget a dead player's saved health so the next join respawns at full
    /// health.
    pub fn clear_player_health(&self, uid: &str) {
        if let Some(state) = self
            .survival
            .write()
            .expect("survival lock poisoned")
            .get_mut(uid)
        {
            state.health = None;
        }
    }

    /// Apply the full survival state from a live-entity snapshot. The next
    /// join restores health after the class/nutrition maximum calculation.
    pub fn merge_player_survival(&self, saved: &HashMap<String, SurvivalState>) {
        if saved.is_empty() {
            return;
        }
        let mut survival = self.survival.write().expect("survival lock poisoned");
        for (uid, state) in saved {
            let mut state = state.clone();
            if !state
                .health
                .is_some_and(|health| health.is_finite() && health > 0.0)
            {
                state.health = None;
            }
            survival.insert(uid.clone(), state);
        }
    }

    pub fn last_position(&self, uid: &str) -> Option<Position> {
        self.positions
            .read()
            .expect("positions lock poisoned")
            .get(uid)
            .copied()
    }

    pub fn unset_player_spawn(&self, uid: &str) -> bool {
        let removed = self
            .spawns
            .write()
            .expect("spawns lock poisoned")
            .remove(uid)
            .is_some();
        if removed {
            self.dirty.store(true, Ordering::Relaxed);
        }
        removed
    }

    pub fn set_total_seconds(&self, seconds: i64) {
        self.total_seconds.store(seconds, Ordering::Relaxed);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn time_paused(&self) -> bool {
        self.time_paused.load(Ordering::Relaxed)
    }

    pub fn set_time_paused(&self, paused: bool) {
        self.time_paused.store(paused, Ordering::Relaxed);
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// 0 means the configured default is used.
    pub fn time_scale_override(&self) -> i64 {
        self.time_scale.load(Ordering::Relaxed)
    }

    pub fn set_time_scale_override(&self, scale: i64) {
        self.time_scale.store(scale.max(0), Ordering::Relaxed);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn effective_time_scale(&self, default: i64) -> i64 {
        if self.time_paused() {
            0
        } else {
            let override_scale = self.time_scale_override();
            if override_scale > 0 {
                override_scale
            } else {
                default
            }
        }
    }

    pub fn player_inventory(&self, uid: &str) -> Option<PlayerInventory> {
        self.inventories
            .read()
            .expect("inventory lock poisoned")
            .get(uid)
            .cloned()
    }

    pub fn set_player_inventory(&self, uid: &str, inventory: PlayerInventory) {
        self.inventories
            .write()
            .expect("inventory lock poisoned")
            .insert(uid.to_string(), inventory);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn player_inventory_count(&self) -> usize {
        self.inventories
            .read()
            .expect("inventory lock poisoned")
            .len()
    }

    pub fn add_connection(&self, client_id: i32, outbound: Arc<OutboundQueue>) {
        self.connections
            .write()
            .expect("connections lock poisoned")
            .insert(client_id, outbound);
    }

    pub fn remove_connection(&self, client_id: i32) {
        self.connections
            .write()
            .expect("connections lock poisoned")
            .remove(&client_id);
    }

    pub fn connection_outbound(&self, client_id: i32) -> Option<Arc<OutboundQueue>> {
        self.connections
            .read()
            .expect("connections lock poisoned")
            .get(&client_id)
            .cloned()
    }

    pub fn add_player(&self, player: Arc<PlayerHandle>) {
        self.set_player_name(&player.uid, &player.name);
        self.players_by_entity
            .write()
            .expect("entity players lock poisoned")
            .insert(player.entity_id, Arc::clone(&player));
        self.players
            .write()
            .expect("players lock poisoned")
            .insert(player.client_id, player);
    }

    pub fn remove_player(&self, client_id: i32) -> Option<Arc<PlayerHandle>> {
        let removed = self
            .players
            .write()
            .expect("players lock poisoned")
            .remove(&client_id);
        if let Some(player) = &removed {
            self.players_by_entity
                .write()
                .expect("entity players lock poisoned")
                .remove(&player.entity_id);
        }
        removed
    }

    pub fn player(&self, client_id: i32) -> Option<Arc<PlayerHandle>> {
        self.players
            .read()
            .expect("players lock poisoned")
            .get(&client_id)
            .cloned()
    }

    pub fn player_by_entity_id(&self, entity_id: i64) -> Option<Arc<PlayerHandle>> {
        self.players_by_entity
            .read()
            .expect("entity players lock poisoned")
            .get(&entity_id)
            .cloned()
    }

    pub fn player_by_uid(&self, uid: &str) -> Option<Arc<PlayerHandle>> {
        self.players
            .read()
            .expect("players lock poisoned")
            .values()
            .find(|player| player.uid == uid)
            .cloned()
    }

    pub fn players(&self) -> Vec<Arc<PlayerHandle>> {
        self.players
            .read()
            .expect("players lock poisoned")
            .values()
            .cloned()
            .collect()
    }

    pub fn player_count(&self) -> usize {
        self.players.read().expect("players lock poisoned").len()
    }

    /// Broadcast an already encoded frame to players within `range` blocks.
    ///
    /// Used for ground-item spawn/despawn/position traffic, which is spatial
    /// but not part of the player-only visibility snapshot path.
    pub fn broadcast_around(
        &self,
        position: Position,
        range: f64,
        frame: Arc<[u8]>,
        except: Option<i32>,
    ) {
        let range_sq = range * range;
        for player in self.players() {
            if Some(player.client_id) == except || !player.is_ready() {
                continue;
            }
            let p = player.position();
            let dx = p.x - position.x;
            let dy = p.y - position.y;
            let dz = p.z - position.z;
            if dx * dx + dy * dy + dz * dz <= range_sq {
                player.outbound.push(Outbound::Frame(Arc::clone(&frame)));
            }
        }
    }

    /// Send a frame to every player that has the block's chunk loaded, as
    /// vanilla does for block entity updates (`MarkDirty`). Block edits use
    /// the same audience, so a client never gets a block without its entity.
    pub fn broadcast_to_chunk(&self, pos: (i32, i32, i32), frame: Arc<[u8]>, except: Option<i32>) {
        let chunk = chunk_key(pos);
        for player in self.players() {
            if Some(player.client_id) == except || !player.is_subscribed_to_chunk(chunk) {
                continue;
            }
            if !player.outbound.push(Outbound::Frame(Arc::clone(&frame))) {
                player.outbound.close();
            }
        }
    }

    /// Send a packet to every registered player, optionally skipping one.
    ///
    /// The packet is encoded and compressed once and the resulting frame is
    /// shared by every recipient.
    pub fn broadcast(&self, packet: &proto::Server, except: Option<i32>) {
        let payload = packets::encode(packet);
        let frame: Arc<[u8]> = match encode_frame(&payload, self.compress, COMPRESSION_THRESHOLD) {
            Ok(frame) => frame.into(),
            Err(err) => {
                warn!("could not encode broadcast packet: {err}");
                return;
            }
        };
        for player in self.players() {
            if Some(player.client_id) == except {
                continue;
            }
            if !player.outbound.push(Outbound::Frame(Arc::clone(&frame))) {
                player.outbound.close();
            }
        }
    }

    /// Broadcast a single block edit to clients that have the chunk loaded.
    pub fn broadcast_block_edit(&self, pos: (i32, i32, i32), id: i32, except: Option<i32>) {
        let chunk = chunk_key(pos);
        let targets: Vec<Arc<PlayerHandle>> = self
            .players()
            .into_iter()
            .filter(|player| {
                Some(player.client_id) != except && player.is_subscribed_to_chunk(chunk)
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let frame = packets::set_block_frame(pos.0, pos.1, pos.2, id, self.compress);
        let frame: Arc<[u8]> = frame.into();
        for player in targets {
            if !player.outbound.push(Outbound::Frame(Arc::clone(&frame))) {
                player.outbound.close();
            }
        }
    }

    /// Broadcast an `ExchangeBlock` edit: the client swaps the id but keeps
    /// the block entity (chiseled shapes, plant stages).
    pub fn broadcast_block_exchange(&self, pos: (i32, i32, i32), id: i32, except: Option<i32>) {
        let chunk = chunk_key(pos);
        let targets: Vec<Arc<PlayerHandle>> = self
            .players()
            .into_iter()
            .filter(|player| {
                Some(player.client_id) != except && player.is_subscribed_to_chunk(chunk)
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let frame = packets::exchange_block_frame(pos.0, pos.1, pos.2, id, self.compress);
        let frame: Arc<[u8]> = frame.into();
        for player in targets {
            if !player.outbound.push(Outbound::Frame(Arc::clone(&frame))) {
                player.outbound.close();
            }
        }
    }

    /// Broadcast a fluid-layer edit. Vanilla encodes liquid changes as
    /// `-blockId - 1` in `Packet_ServerSetBlock`.
    pub fn broadcast_fluid_edit(&self, pos: (i32, i32, i32), id: i32, except: Option<i32>) {
        let chunk = chunk_key(pos);
        let targets: Vec<Arc<PlayerHandle>> = self
            .players()
            .into_iter()
            .filter(|player| {
                Some(player.client_id) != except && player.is_subscribed_to_chunk(chunk)
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let wire_id = -id - 1;
        let frame = packets::set_block_frame(pos.0, pos.1, pos.2, wire_id, self.compress);
        let frame: Arc<[u8]> = frame.into();
        for player in targets {
            if !player.outbound.push(Outbound::Frame(Arc::clone(&frame))) {
                player.outbound.close();
            }
        }
    }

    /// Share an already encoded wire frame with every player.
    pub fn broadcast_shared_frame(&self, frame: Arc<[u8]>, except: Option<i32>) {
        for player in self.players() {
            if Some(player.client_id) == except {
                continue;
            }
            if !player.outbound.push(Outbound::Frame(Arc::clone(&frame))) {
                player.outbound.close();
            }
        }
    }

    #[allow(dead_code)]
    pub fn broadcast_raw(&self, frame: &[u8], except: Option<i32>) {
        let frame: Arc<[u8]> = frame.into();
        self.broadcast_shared_frame(frame, except);
    }

    /// Save only when a block edit happened since the last save.
    pub fn save_if_dirty(&self) -> Result<()> {
        if !self.dirty.swap(false, Ordering::Relaxed) {
            return Ok(());
        }
        if let Err(err) = self.save() {
            self.dirty.store(true, Ordering::Relaxed);
            return Err(err);
        }
        Ok(())
    }

    fn save_data(&self) -> SaveData {
        // Native tables own these fields once an official save is attached.
        let native = self.official.get().is_some();
        let mut blocks: Vec<SavedBlock> = if native {
            Vec::new()
        } else {
            self.blocks
                .read()
                .expect("blocks lock poisoned")
                .values()
                .flat_map(|chunk_blocks| {
                    chunk_blocks
                        .iter()
                        .map(|(&(x, y, z), &id)| SavedBlock { x, y, z, id })
                })
                .collect()
        };
        blocks.sort_by_key(|block| (block.x, block.y, block.z));
        let mut doors = self.all_door_states();
        doors.sort_by_key(|door| (door.x, door.y, door.z));
        let teleporter_locations = self.all_teleporter_locations();
        let last_deaths = self.last_deaths.read().expect("last death lock").clone();
        let mut trapdoors = self.all_trapdoor_states();
        trapdoors.sort_by_key(|trapdoor| (trapdoor.x, trapdoor.y, trapdoor.z));
        let mut covers: Vec<SavedBlock> = self
            .covers
            .read()
            .expect("covers lock poisoned")
            .iter()
            .map(|((x, y, z), id)| SavedBlock {
                x: *x,
                y: *y,
                z: *z,
                id: *id,
            })
            .collect();
        covers.sort_by_key(|cover| (cover.x, cover.y, cover.z));
        let mut clay_forms: Vec<SavedClayForm> = self
            .clay_forms
            .lock()
            .expect("clay forms lock poisoned")
            .values()
            .map(SavedClayForm::from_state)
            .collect();
        clay_forms.sort_by_key(|form| (form.x, form.y, form.z));
        let player_json = self.player_json_enabled.load(Ordering::Acquire);
        let players = if player_json {
            self.inventories
                .read()
                .expect("inventory lock poisoned")
                .iter()
                .map(|(uid, inventory)| (uid.clone(), SavedInventory::from(inventory)))
                .collect()
        } else {
            HashMap::new()
        };
        let characters = if player_json {
            self.characters
                .read()
                .expect("characters lock poisoned")
                .clone()
        } else {
            HashMap::new()
        };
        let character_dates = self
            .character_dates
            .read()
            .expect("character dates lock poisoned")
            .clone();
        let mut liquids: Vec<SavedBlock> = if native {
            Vec::new()
        } else {
            self.liquids
                .read()
                .expect("liquids lock poisoned")
                .values()
                .flat_map(|chunk_liquids| {
                    chunk_liquids
                        .iter()
                        .map(|(&(x, y, z), &id)| SavedBlock { x, y, z, id })
                })
                .collect()
        };
        liquids.sort_by_key(|block| (block.x, block.y, block.z));
        SaveData {
            version: SAVE_VERSION,
            total_seconds: self.total_seconds(),
            total_seconds_start: self.total_seconds_start(),
            blocks,
            liquids,
            reinforcements: self
                .reinforcements
                .read()
                .expect("reinforcement lock poisoned")
                .iter()
                .map(|((x, y, z), state)| SavedReinforcement {
                    x: *x,
                    y: *y,
                    z: *z,
                    state: state.clone(),
                })
                .collect(),
            reinforcement_chunks: self
                .reinforcement_chunks
                .read()
                .expect("reinforcement chunk lock poisoned")
                .iter()
                .copied()
                .collect(),
            microblocks: self
                .dirty_microblocks()
                .into_iter()
                .map(|((x, y, z), state)| SavedMicroblock {
                    x,
                    y,
                    z,
                    data: state.to_tree_bytes(),
                })
                .collect(),
            decor_edits: self
                .decor_edits
                .read()
                .expect("decor lock poisoned")
                .clone(),
            runtime_block_entities: self
                .runtime_block_entities
                .read()
                .expect("runtime block entity lock")
                .iter()
                .map(|(pos, data)| (*pos, data.clone()))
                .collect(),
            claims: if native {
                Vec::new()
            } else {
                self.claims.read().expect("claims lock poisoned").clone()
            },
            waypoints: self.waypoints.snapshot(),
            death_waypointing: self.waypoints.death_settings(),
            signs: self
                .signs
                .read()
                .expect("signs lock poisoned")
                .iter()
                .map(|(&(x, y, z), state)| SavedSign {
                    x,
                    y,
                    z,
                    state: state.clone(),
                })
                .collect(),
            rift_weather: if native {
                None
            } else {
                self.rift_weather.read().expect("rift weather lock").clone()
            },
            rifts: if native {
                Vec::new()
            } else {
                self.rifts.read().expect("rifts lock").clone()
            },
            support_beams: {
                let beams = self
                    .support_beams
                    .read()
                    .expect("support beams lock poisoned");
                let edited = self
                    .support_beams_edited
                    .read()
                    .expect("support beams edited lock poisoned");
                edited
                    .iter()
                    .filter_map(|pos| beams.get(pos).map(|beams| (*pos, beams)))
                    .map(|((x, y, z), beams)| SavedSupportBeam {
                        x,
                        y,
                        z,
                        beams: beams.clone(),
                    })
                    .collect()
            },
            doors,
            teleporter_locations,
            last_deaths,
            trapdoors,
            covers,
            clay_forms,
            dungeon_regions: self
                .dungeon_regions
                .read()
                .expect("dungeon regions lock poisoned")
                .iter()
                .map(|(&(x, z), state)| (format!("{x},{z}"), state.clone()))
                .collect(),
            story_schematics_spawned: self
                .story_schematics_spawned
                .read()
                .expect("story schematics lock poisoned")
                .clone(),
            rain_heights: if native {
                Vec::new()
            } else {
                self.rain_heights
                    .read()
                    .expect("rain height lock poisoned")
                    .iter()
                    .map(|(&(x, z), &height)| (x, z, i32::from(height)))
                    .collect()
            },
            players,
            characters,
            character_dates,
            names: {
                // Include connected players even if their handle was added
                // concurrently with the save snapshot.
                let mut names = self.names.read().expect("names lock poisoned").clone();
                for player in self.players() {
                    names.insert(player.uid.clone(), player.name.clone());
                }
                names
            },
            roles: self.roles.read().expect("roles lock poisoned").clone(),
            game_modes: if player_json {
                self.game_modes
                    .read()
                    .expect("game modes lock poisoned")
                    .clone()
            } else {
                HashMap::new()
            },
            move_speeds: if player_json {
                self.move_speeds
                    .read()
                    .expect("move speeds lock poisoned")
                    .clone()
            } else {
                HashMap::new()
            },
            player_privileges: self
                .player_privileges
                .read()
                .expect("player privileges lock poisoned")
                .clone(),
            denied_privileges: self
                .denied_privileges
                .read()
                .expect("denied privileges lock poisoned")
                .clone(),
            bans: self.bans.read().expect("bans lock poisoned").clone(),
            whitelist: self
                .whitelist
                .read()
                .expect("whitelist lock poisoned")
                .clone(),
            whitelist_enabled: self.whitelist_enabled.load(Ordering::Relaxed),
            muted: self.muted.read().expect("muted lock poisoned").clone(),
            spawns: if player_json {
                self.spawns.read().expect("spawns lock poisoned").clone()
            } else {
                HashMap::new()
            },
            positions: if player_json {
                self.positions
                    .read()
                    .expect("positions lock poisoned")
                    .clone()
            } else {
                HashMap::new()
            },
            survival: if player_json {
                let mut survival = self
                    .survival
                    .read()
                    .expect("survival lock poisoned")
                    .clone();
                for player in self.players.read().expect("players lock poisoned").values() {
                    survival.insert(player.uid.clone(), player.survival_state());
                }
                survival
            } else {
                HashMap::new()
            },
            time_paused: self.time_paused.load(Ordering::Relaxed),
            time_scale: Some(self.time_scale.load(Ordering::Relaxed)),
        }
    }

    pub fn save(&self) -> Result<()> {
        // Official saves are written through `VanillaSave` into native tables
        // and gamedata moddata. Only development/flat worlds use `vsstate.db`.
        if self.official.get().is_some() {
            return Ok(());
        }
        let bytes = self.encode_save_bytes()?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create world dir {}", parent.display()))?;
        }
        crate::server_store::write(&self.path, &[(crate::server_store::WORLD_KEY, &bytes)])?;
        // Remove the old JSON mirror only after the save contains the same
        // state. A failed write leaves the legacy file in place for recovery.
        // A fresh `--new-world` never owned those sidecars, so leave them.
        if self.fresh {
            return Ok(());
        }
        let legacy = self.dir.join("world.json");
        if legacy.exists() {
            if let Err(err) = fs::remove_file(&legacy) {
                warn!("could not remove migrated {}: {err}", legacy.display());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vs-server-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn death_drops_offhand_but_clears_the_skill_slot() {
        let mut inventory = PlayerInventory::new();
        let stack = |id: i32| proto::ItemStack {
            item_class: Some(1),
            item_id: Some(id),
            stack_size: Some(1),
            attributes: None,
        };
        inventory.hotbar[0] = Some(stack(10));
        inventory.hotbar[10] = Some(stack(11));
        inventory.hotbar[11] = Some(stack(12));
        inventory.backpack[0] = Some(stack(13));
        inventory.character[0] = Some(stack(14));
        let drops = inventory.drain_droppable();
        let ids: Vec<i32> = drops.iter().filter_map(|stack| stack.item_id).collect();
        assert_eq!(ids, vec![10, 12, 13, 14]);
        assert!(
            inventory.hotbar[10].is_none(),
            "the skill slot is cleared without dropping"
        );
        assert!(
            inventory.hotbar[11].is_none(),
            "the offhand item must leave the player after death"
        );
    }

    #[test]
    fn character_dates_survive_save_and_load() {
        let dir = temp_dir("character-dates");
        {
            let world = World::load(&dir, false);
            let dates = world.touch_character_dates("uid", 1_000);
            assert_eq!(dates.first_join, 1_000);
            assert_eq!(dates.last_selection, 0);
            world.touch_character_dates("uid", 5_000);
            assert_eq!(
                world.character_dates("uid").unwrap().first_join,
                1_000,
                "the first join timestamp is never overwritten"
            );
            world.set_last_character_selection("uid", 2_000);
            world.save().expect("save world");
        }
        let world = World::load(&dir, false);
        let dates = world.character_dates("uid").expect("character dates");
        assert_eq!(dates.first_join, 1_000);
        assert_eq!(dates.last_selection, 2_000);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clay_forms_survive_save_and_load() {
        let dir = temp_dir("clay-form-save");
        let world = World::load(&dir, false);
        let mut voxels = vec![false; 4096];
        voxels[1 * 256 + 0 * 16 + 2] = true;
        voxels[3 * 256 + 1 * 16 + 4] = true;
        let form = ClayFormState {
            x: 4,
            y: 100,
            z: 2,
            base_material: proto::ItemStack {
                item_class: Some(1),
                item_id: Some(100),
                stack_size: Some(1),
                attributes: None,
            },
            work_item: proto::ItemStack {
                item_class: Some(1),
                item_id: Some(101),
                stack_size: Some(1),
                attributes: None,
            },
            voxels,
            available_voxels: 17,
            selected_recipe: 12,
        };
        world.set_clay_form(form.clone());
        world.save().unwrap();
        let loaded = World::load(&dir, false);
        let restored = loaded.clay_form((4, 100, 2)).expect("clay form");
        assert_eq!(restored.base_material.item_id, Some(100));
        assert_eq!(restored.work_item.item_id, Some(101));
        assert_eq!(restored.available_voxels, 17);
        assert_eq!(restored.selected_recipe, 12);
        assert!(restored.voxels[1 * 256 + 0 * 16 + 2]);
        assert!(restored.voxels[3 * 256 + 1 * 16 + 4]);
        assert!(!restored.voxels[0]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn player_attribute_updates_keep_the_current_position_and_look() {
        let empty: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let position = Position {
            x: 123.5,
            y: 80.25,
            z: -4.75,
            yaw: 1.1,
            pitch: -0.2,
        };
        let handle = PlayerHandle::new(
            1,
            11,
            "Player".to_string(),
            "uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&empty),
            Arc::clone(&empty),
            None,
            position,
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        );
        assert!(!handle.is_sleeping());
        handle.set_sleeping(true);
        assert!(handle.is_sleeping());
        assert_eq!(handle.ping_rtt_ms(), 0);
        handle.set_ping_rtt_ms(42);
        assert_eq!(handle.ping_rtt_ms(), 42);
        handle.set_ping_rtt_ms(-5);
        assert_eq!(handle.ping_rtt_ms(), 0);
        handle.receive_damage(1.0);
        assert!(!handle.is_sleeping());
        let mut tree = crate::treeattr::Tree::new();
        tree.push((
            "health".to_string(),
            crate::treeattr::Attr::Tree(vec![(
                "currenthealth".to_string(),
                crate::treeattr::Attr::Float(10.0),
            )]),
        ));
        let mut data = Vec::new();
        data.extend_from_slice(&11i64.to_le_bytes());
        data.extend_from_slice(&treeattr::encode(&tree));
        data.extend_from_slice(&[0u8; 88]);
        handle.set_entity_data(Some(data));

        let moved = Position {
            x: 200.0,
            y: 70.0,
            z: 5.0,
            yaw: 0.7,
            pitch: 0.3,
        };
        handle.set_position(moved);
        handle.set_rotation(0.7, 0.3, 0.8, 0.9, 0.25, (0.1, 0.2, 0.3));
        handle.update_attributes(|tree| {
            treeattr::set_float_path(tree, "health/currenthealth", 9.0);
        });

        let data = handle
            .attributes_data
            .read()
            .expect("attributes data lock")
            .clone()
            .expect("entity data");
        let (_, tree, suffix) = treeattr::split_entity_data(&data).unwrap();
        assert_eq!(f64::from_le_bytes(suffix[0..8].try_into().unwrap()), 200.0);
        assert_eq!(f64::from_le_bytes(suffix[8..16].try_into().unwrap()), 70.0);
        assert_eq!(f64::from_le_bytes(suffix[16..24].try_into().unwrap()), 5.0);
        assert_eq!(f32::from_le_bytes(suffix[28..32].try_into().unwrap()), 0.7);
        assert_eq!(f32::from_le_bytes(suffix[32..36].try_into().unwrap()), 0.3);
        assert_eq!(treeattr::get_float_path(&tree, "headYaw"), Some(0.9));
        assert_eq!(treeattr::get_float_path(&tree, "headPitch"), Some(0.25));
        assert_eq!(f64::from_le_bytes(suffix[40..48].try_into().unwrap()), 0.1);
    }

    #[test]
    fn post_spawn_attribute_updates_are_partial_and_omit_the_pose() {
        use prost::Message;

        let empty: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let handle = PlayerHandle::new(
            1,
            11,
            "Player".to_string(),
            "uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&empty),
            Arc::clone(&empty),
            None,
            Position::default(),
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        );
        let mut tree = crate::treeattr::Tree::new();
        tree.push((
            "health".to_string(),
            crate::treeattr::Attr::Tree(vec![(
                "currenthealth".to_string(),
                crate::treeattr::Attr::Float(10.0),
            )]),
        ));
        tree.push((
            "hunger".to_string(),
            crate::treeattr::Attr::Tree(vec![(
                "currentsaturation".to_string(),
                crate::treeattr::Attr::Float(1000.0),
            )]),
        ));
        let mut data = Vec::new();
        data.extend_from_slice(&11i64.to_le_bytes());
        data.extend_from_slice(&treeattr::encode(&tree));
        data.extend_from_slice(&[0u8; 88]);
        handle.set_entity_data(Some(data));

        let decode = |frame: Arc<[u8]>| proto::Server::decode(&frame[4..]).unwrap();
        let full = decode(handle.attributes_frame().unwrap());
        assert_eq!(full.id, Some(proto::server_id::ENTITY_ATTRIBUTES));

        handle.set_position(Position {
            x: 200.0,
            y: 70.0,
            z: 5.0,
            yaw: 0.7,
            pitch: 0.3,
        });
        handle.set_rotation(0.7, 0.3, 0.8, 0.9, 0.25, (0.1, 0.2, 0.3));
        handle.update_attributes(|tree| {
            treeattr::set_float_path(tree, "health/currenthealth", 7.0);
            treeattr::set_float_path(tree, "hunger/currentsaturation", 800.0);
        });

        let partial = decode(handle.attributes_frame().unwrap());
        assert_eq!(partial.id, Some(proto::server_id::ENTITY_ATTRIBUTE_UPDATE));
        let update = partial.entity_attribute_update.unwrap();
        assert_eq!(update.entity_id, Some(11));
        let mut paths: Vec<&str> = update
            .attributes
            .iter()
            .filter_map(|attribute| attribute.path.as_deref())
            .collect();
        paths.sort_unstable();
        assert_eq!(paths, ["health", "hunger"]);

        let health = update
            .attributes
            .iter()
            .find(|attribute| attribute.path.as_deref() == Some("health"))
            .and_then(|attribute| attribute.data.as_deref())
            .expect("health update data");
        assert_eq!(health[0], 6, "payload starts with the Tree attribute id");
        let (tree, _) = treeattr::decode(&health[1..]).unwrap();
        assert_eq!(treeattr::get_float_path(&tree, "currenthealth"), Some(7.0));
    }

    #[test]
    fn player_runtime_controls_track_move_keys_and_settings() {
        let empty_frame: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let handle = PlayerHandle::new(
            1,
            11,
            "Player".to_string(),
            "uid".to_string(),
            Arc::new(OutboundQueue::new(64 * 1024)),
            Arc::clone(&empty_frame),
            Arc::clone(&empty_frame),
            None,
            Position::default(),
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        );
        assert!(!handle.sneak());
        assert!(handle.set_move_key(5, true));
        assert!(handle.sneak());
        assert!(!handle.set_move_key(5, true));
        assert!(handle.set_move_key(5, false));
        assert!(!handle.sneak());

        handle.set_afk_warned(true);
        handle.mark_activity(1234);
        assert_eq!(handle.last_activity_ms(), 1234);
        assert!(!handle.afk_warned());
        handle.set_leave_message("gone".to_string());
        assert_eq!(handle.take_leave_message().as_deref(), Some("gone"));
        assert_eq!(handle.take_leave_message(), None);

        handle.set_item_collect_mode(1);
        assert_eq!(handle.item_collect_mode(), 1);
        handle.set_view_distance(2048);
        assert_eq!(handle.view_distance(), 2048);
        handle.set_picking_range(12_800);
        assert_eq!(handle.picking_range(), 12_800);
        handle.set_immersive_fp_mode(true);
        assert!(handle.immersive_fp_mode());
        handle.set_free_move(true);
        assert!(handle.free_move());
        handle.set_no_clip(true);
        assert!(handle.no_clip());
        handle.set_tool_mode(2);
        assert_eq!(handle.tool_mode(), 2);
    }

    #[test]
    fn block_edits_survive_save_and_load() {
        let dir = temp_dir("blocks");
        let world = World::load(&dir, false);
        world.set_block((10, 100, 20), 0);
        world.set_block((11, 100, 20), 42);
        world.save_if_dirty().unwrap();
        world.save_if_dirty().unwrap();
        drop(world);

        let loaded = World::load(&dir, false);
        assert_eq!(loaded.block_at_or((10, 100, 20), 7), 0);
        assert_eq!(loaded.block_at_or((11, 100, 20), 7), 42);
        assert_eq!(loaded.block_at_or((12, 100, 20), 7), 7);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn new_world_uses_vsstate_and_leaves_existing_save_untouched() {
        let dir = temp_dir("new-world-store");
        let save = dir.join("world.vcdbs");
        fs::write(&save, b"existing save bytes").unwrap();
        let world = World::load_new(&dir, false);
        assert_eq!(world.path(), dir.join("vsstate.db"));
        world.set_block((10, 100, 20), 42);
        world.save_if_dirty().unwrap();
        assert_eq!(fs::read(&save).unwrap(), b"existing save bytes");
        drop(world);

        let loaded = World::load_new(&dir, false);
        assert_eq!(loaded.block_at_or((10, 100, 20), 7), 42);
        assert_eq!(fs::read(&save).unwrap(), b"existing save bytes");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn characters_survive_new_world_save_and_load() {
        let dir = temp_dir("character-save");
        let world = World::load_new(&dir, false);
        world.set_character(
            "uid-character",
            SavedCharacter {
                skin_parts: vec![("hair".to_string(), "hair-1".to_string())],
                character_class: Some("hunter".to_string()),
                voice_type: Some("altoflute".to_string()),
                voice_pitch: Some("low".to_string()),
            },
        );
        world.save().unwrap();
        drop(world);

        let loaded = World::load_new(&dir, false);
        let character = loaded.character("uid-character").expect("saved character");
        assert_eq!(character.character_class.as_deref(), Some("hunter"));
        assert_eq!(character.skin_parts.len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rift_weather_and_rifts_survive_save_load() {
        let dir = temp_dir("rifts");
        let world = World::load(&dir, false);
        world.set_rift_weather(RiftWeatherState {
            code: "high".to_string(),
            until_hours: 123.5,
        });
        world.set_rifts(vec![RiftState {
            id: 3,
            size: 3.5,
            x: 10.0,
            y: 100.0,
            z: 20.0,
            spawned_hours: 1.0,
            die_hours: 9.0,
        }]);
        world.save().unwrap();
        drop(world);

        let loaded = World::load(&dir, false);
        let weather = loaded.rift_weather().expect("rift weather");
        assert_eq!(weather.code, "high");
        assert_eq!(weather.until_hours, 123.5);
        let rifts = loaded.rifts();
        assert_eq!(rifts.len(), 1);
        assert_eq!(rifts[0].id, 3);
        assert_eq!(rifts[0].size, 3.5);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn support_beams_survive_save_load_and_block_replacement() {
        let dir = temp_dir("support-beams");
        let world = World::load(&dir, false);
        let beam = PlacedBeam {
            start: [0.5, 0.0, 0.5],
            end: [2.5, 0.5, 0.5],
            block_id: 4224,
            facing: 4,
        };
        world.set_support_beams((1, 100, 1), vec![beam]);
        world.save().unwrap();
        drop(world);

        let loaded = World::load(&dir, false);
        let beams = loaded
            .support_beams_at((1, 100, 1))
            .expect("persisted beams");
        assert_eq!(beams, vec![beam]);
        assert_eq!(
            loaded
                .support_beams_in_chunks(&HashSet::from([(0, 3, 0)]))
                .len(),
            1
        );

        loaded.set_support_beams((1, 100, 1), Vec::new());
        loaded.save().unwrap();
        drop(loaded);
        let loaded = World::load(&dir, false);
        assert_eq!(
            loaded.support_beams_at((1, 100, 1)),
            Some(Vec::new()),
            "an empty beam list must stay as an override for chiseled blocks"
        );
        loaded.set_block((1, 100, 1), 42);
        assert!(
            loaded.support_beams_at((1, 100, 1)).is_none(),
            "replacing the block must drop its beam segments"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fluid_layer_edits_round_trip_through_world_json() {
        let dir = temp_dir("liquids");
        let world = World::load(&dir, false);
        world.set_block((1, 100, 1), 7);
        world.set_liquid_block((1, 100, 1), 42);
        world.set_liquid_block((2, 100, 1), 0);
        world.save().unwrap();
        let loaded = World::load(&dir, false);
        assert_eq!(loaded.liquid_edit((1, 100, 1)), Some(42));
        assert_eq!(loaded.liquid_edit((2, 100, 1)), Some(0));
        assert_eq!(loaded.block_at_or((1, 100, 1), 0), 7);
        assert_eq!(loaded.block_at_or((3, 100, 1), 9), 9);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn blocks_in_chunks_filters_by_chunk() {
        let dir = temp_dir("chunks");
        let world = World::load(&dir, false);
        world.set_block((32, 96, 0), 5);
        world.set_block((64, 96, 0), 6);
        let mut chunks = HashSet::new();
        chunks.insert((1, 3, 0));
        assert_eq!(world.blocks_in_chunks(&chunks), vec![((32, 96, 0), 5)]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn remote_player_data_exposes_character_inventory() {
        let inventory = PlayerInventory::new();
        let contents = inventory.visible_inventory_contents(7, "uid");
        let classes: Vec<_> = contents
            .iter()
            .map(|contents| contents.inventory_class.as_deref().unwrap())
            .collect();
        assert_eq!(classes, vec!["hotbar", "character", "backpack"]);
        let character = &contents[1];
        assert_eq!(character.itemstacks.len(), CHARACTER_SLOTS);
        assert_eq!(character.inventory_id.as_deref(), Some("character-uid"));
    }

    #[test]
    fn active_hotbar_slot_only_returns_blocks() {
        let mut inventory = PlayerInventory::new();
        inventory.set_hotbar(
            0,
            Some(proto::ItemStack {
                item_class: Some(0),
                item_id: Some(12),
                stack_size: Some(1),
                attributes: None,
            }),
        );
        assert_eq!(inventory.active_block_id(), Some(12));

        inventory.set_hotbar(
            0,
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(12),
                stack_size: Some(1),
                attributes: None,
            }),
        );
        assert_eq!(inventory.active_block_id(), None);

        inventory.set_hotbar(
            0,
            Some(proto::ItemStack {
                item_class: Some(-1),
                item_id: Some(0),
                stack_size: Some(0),
                attributes: None,
            }),
        );
        assert_eq!(inventory.active_block_id(), None);
    }

    #[test]
    fn hotbar_slots_can_be_swapped_and_selected() {
        let mut inventory = PlayerInventory::new();
        inventory.set_hotbar(
            1,
            Some(proto::ItemStack {
                item_class: Some(0),
                item_id: Some(99),
                stack_size: Some(1),
                attributes: None,
            }),
        );
        inventory.set_active_slot(1);
        assert_eq!(inventory.active_block_id(), Some(99));
        inventory.swap_hotbar(1, 4);
        assert_eq!(inventory.active_block_id(), None);
        inventory.set_active_slot(4);
        assert_eq!(inventory.active_block_id(), Some(99));
    }

    #[test]
    fn player_inventories_survive_save_and_load() {
        let dir = temp_dir("inventories");
        let world = World::load(&dir, false);
        let mut inventory = PlayerInventory::new();
        inventory.set_hotbar(
            3,
            Some(proto::ItemStack {
                item_class: Some(0),
                item_id: Some(11045),
                stack_size: Some(7),
                attributes: Some(vec![0]),
            }),
        );
        inventory.active_slot = 3;
        world.set_player_inventory("player-uid", inventory);
        world.save_if_dirty().unwrap();
        drop(world);

        let loaded = World::load(&dir, false);
        let inventory = loaded.player_inventory("player-uid").unwrap();
        assert_eq!(inventory.active_slot, 3);
        let stack = inventory.hotbar[3].as_ref().unwrap();
        assert_eq!(stack.item_id, Some(11045));
        assert_eq!(stack.stack_size, Some(7));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn player_names_survive_save_and_load() {
        let dir = temp_dir("player-names");
        let world = World::load(&dir, false);
        world.set_player_name("player-uid", "Bot");
        world.save_if_dirty().unwrap();
        drop(world);

        let loaded = World::load(&dir, false);
        assert_eq!(loaded.player_name("player-uid").as_deref(), Some("Bot"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn last_player_position_survives_save_and_load() {
        let dir = temp_dir("last-position");
        let world = World::load(&dir, false);
        let position = Position {
            x: 512_000.5,
            y: 158.0,
            z: 511_999.25,
            yaw: 1.25,
            pitch: -0.5,
        };
        world.set_last_position("player-uid", position);
        world.save().unwrap();
        drop(world);

        let loaded = World::load(&dir, false);
        assert_eq!(loaded.last_position("player-uid"), Some(position));

        let newer = Position {
            y: 170.0,
            ..position
        };
        loaded.merge_last_positions(&HashMap::from([("player-uid".to_string(), newer)]));
        assert_eq!(loaded.last_position("player-uid"), Some(newer));
        assert_eq!(loaded.all_last_positions().len(), 1);
        let mut snapshot_survival = SurvivalState::default();
        snapshot_survival.health = Some(7.5);
        snapshot_survival.wetness = 0.25;
        loaded.merge_player_survival(&HashMap::from([(
            "player-uid".to_string(),
            snapshot_survival,
        )]));
        assert_eq!(
            loaded
                .survival_state("player-uid")
                .and_then(|state| state.health),
            Some(7.5)
        );
        assert_eq!(
            loaded
                .survival_state("player-uid")
                .map(|state| state.wetness),
            Some(0.25)
        );
        loaded.clear_player_health("player-uid");
        assert_eq!(
            loaded
                .survival_state("player-uid")
                .and_then(|state| state.health),
            None
        );
        let mut survival = SurvivalState::default();
        survival.health = Some(6.25);
        loaded.set_survival_state("player-uid", survival);
        loaded.save().unwrap();
        drop(loaded);
        let reloaded = World::load(&dir, false);
        assert_eq!(
            reloaded
                .survival_state("player-uid")
                .and_then(|state| state.health),
            Some(6.25)
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn roles_bans_whitelist_and_game_modes_survive_save_and_load() {
        let dir = temp_dir("admin-data");
        let world = World::load(&dir, false);
        world.set_role("uid-a", "admin");
        world.set_game_mode("uid-a", 2);
        world.set_move_speed("uid-a", 128);
        world.set_player_privileges("uid-a", vec!["give".to_string()]);
        world.set_denied_privileges("uid-a", vec!["ban".to_string()]);
        world.add_ban(BanEntry {
            name: "Griefer".to_string(),
            uid: "uid-b".to_string(),
            reason: "spam".to_string(),
            until: None,
            by: "console".to_string(),
        });
        world.add_whitelist("uid-a");
        world.add_whitelist("Friend");
        world.set_whitelist_enabled(true);
        world.set_muted("uid-b", true);
        world.set_player_spawn(
            "uid-a",
            Position {
                x: 1.0,
                y: 100.0,
                z: 2.0,
                yaw: 0.5,
                pitch: 0.25,
            },
        );
        world.set_time_paused(true);
        world.set_time_scale_override(120);
        world.save_if_dirty().unwrap();
        drop(world);

        let loaded = World::load(&dir, false);
        assert_eq!(loaded.role("uid-a").as_deref(), Some("admin"));
        assert_eq!(loaded.game_mode("uid-a"), Some(2));
        assert_eq!(loaded.move_speed("uid-a"), Some(128));
        assert_eq!(loaded.player_privileges("uid-a"), vec!["give"]);
        assert_eq!(loaded.denied_privileges("uid-a"), vec!["ban"]);
        assert!(loaded.ban_entry("uid-b", "Griefer").is_some());
        assert!(loaded.whitelist_enabled());
        assert!(loaded.whitelist_contains("uid-a", "user-a"));
        assert!(loaded.whitelist_contains("uid-c", "Friend"));
        assert!(loaded.is_muted("uid-b"));
        assert!(loaded.player_spawn("uid-a").is_some());
        assert!(loaded.time_paused());
        assert_eq!(loaded.time_scale_override(), 120);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn starting_kit_contains_tools_and_building_blocks() {
        let registry =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .unwrap();
        let inventory = PlayerInventory::starting_kit(&registry);
        assert_eq!(
            inventory.hotbar[0].as_ref().unwrap().item_id,
            registry.item_by_code("axe-felling-copper").unwrap().item_id
        );
        assert_eq!(
            inventory.hotbar[9].as_ref().unwrap().item_id,
            registry.block_by_code("rock-granite").unwrap().block_id
        );
        let bag = inventory.backpack[0]
            .as_ref()
            .expect("starting backpack missing");
        assert_eq!(
            bag.item_id,
            registry.item_by_code("backpack-normal").unwrap().item_id
        );
        let (tree, _) = crate::treeattr::decode(bag.attributes.as_deref().unwrap()).unwrap();
        let backpack = tree
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("backpack", crate::treeattr::Attr::Tree(backpack)) => Some(backpack),
                _ => None,
            })
            .expect("backpack attributes missing");
        let slots = backpack
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("slots", crate::treeattr::Attr::Tree(slots)) => Some(slots),
                _ => None,
            })
            .expect("backpack slots missing");
        assert_eq!(slots.len(), 3);
        assert!(inventory.backpack[1].is_none());
    }

    #[test]
    fn clock_advances() {
        let dir = temp_dir("clock");
        let world = World::load(&dir, false);
        let before = world.total_seconds();
        world.advance(30);
        assert_eq!(world.total_seconds(), before + 30);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn block_edits_update_the_runtime_rain_height() {
        let dir = std::env::temp_dir().join(format!("vs-rain-height-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let assets =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .unwrap();
        let stone = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .unwrap();
        let world = World::load(&dir, false);
        world.configure_block_metadata(&assets);
        let mut column = GeneratedChunkData::default();
        column.rain_height = vec![100u16; 1024];
        world.set_generated_column(0, 0, column);
        assert_eq!(world.rain_height_at(0, 0), Some(100));

        world.set_block((0, 100, 0), stone);
        assert_eq!(world.rain_height_at(0, 0), Some(100));
        assert!(world.snow_column_changes.lock().unwrap().len() >= 1);

        world.set_block((0, 105, 0), stone);
        assert_eq!(world.rain_height_at(0, 0), Some(105));
        world.set_block((0, 105, 0), 0);
        assert_eq!(world.rain_height_at(0, 0), Some(100));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn player_json_can_defer_to_the_vanilla_save() {
        let dir = temp_dir("player-json-slim");
        let world = World::load(&dir, false);
        world.set_player_inventory("offline-uid", PlayerInventory::new());
        world.set_player_json_enabled(false);
        world.save().unwrap();
        let loaded = World::load(&dir, false);
        assert!(loaded.player_inventory("offline-uid").is_none());
        assert!(
            !dir.join("world.json").exists(),
            "the legacy JSON mirror must not be recreated"
        );
        let raw = crate::server_store::read(
            &crate::server_store::path_for_world(&dir),
            crate::server_store::WORLD_KEY,
        )
        .unwrap()
        .unwrap();
        let value: serde_json::Value = crate::server_store::decode_state(&raw).unwrap();
        assert_eq!(
            value.get("players"),
            Some(&serde_json::Value::Object(Default::default())),
            "player list was not omitted"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_world_state_round_trips() {
        let dir = temp_dir("native-world-state");
        let world = World::load(&dir, false);
        world.set_time(12345, 99);
        world.set_block((1, 100, 2), 7);
        world.set_cover((1, 100, 2), 8);
        world.set_door_state(DoorState::new((3, 100, 4), 90, 1, 2));
        let bytes = world.encode_save_bytes().unwrap();
        let loaded = World::load(&dir, false);
        loaded.restore_save_bytes(&bytes).unwrap();
        assert_eq!(loaded.total_seconds(), 12345);
        assert_eq!(loaded.total_seconds_start(), 99);
        assert_eq!(loaded.edited_block((1, 100, 2)), Some(7));
        assert_eq!(loaded.cover_at((1, 100, 2)), Some(8));
        assert_eq!(
            loaded.door_state((3, 100, 4)).map(|door| door.rot),
            Some(90)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn waypoints_and_death_settings_round_trip_native_state() {
        let dir = temp_dir("waypoint-native-state");
        let world = World::load(&dir, false);
        let mut waypoint = crate::waypoints::Waypoint::new(
            "uid-a",
            (512_000.5, 100.0, 512_000.5),
            "Home",
            0xFFFF0000u32 as i32,
        );
        waypoint.icon = "house".to_string();
        waypoint.pinned = true;
        world.add_waypoint(waypoint);
        world.set_death_waypointing("uid-a", false);
        let bytes = world.encode_save_bytes().unwrap();
        let loaded = World::load(&dir, false);
        loaded.restore_save_bytes(&bytes).unwrap();
        assert_eq!(loaded.waypoints_owned("uid-a").len(), 1);
        assert_eq!(loaded.waypoints_owned("uid-a")[0].title, "Home");
        assert_eq!(loaded.death_waypointing("uid-a"), Some(false));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_world_json_is_migrated_into_the_save_and_removed() {
        let dir = temp_dir("legacy-json-migration");
        fs::write(
            dir.join("world.json"),
            br#"{"version":1,"total_seconds":6400,"total_seconds_start":128}"#,
        )
        .unwrap();
        let world = World::load(&dir, false);
        assert_eq!(world.total_seconds(), 6400);
        world.save().unwrap();
        assert!(
            !dir.join("world.json").exists(),
            "legacy file was not removed"
        );
        let loaded = World::load(&dir, false);
        assert_eq!(loaded.total_seconds(), 6400);
        assert_eq!(loaded.total_seconds_start(), 128);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

static WORLD_RAND: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0x2545_f491_4f6c_dd1d);

/// Server-wide uniform `[0, 1)` roll standing in for vanilla `world.Rand`.
pub fn world_random() -> f64 {
    let mut value = WORLD_RAND.load(Ordering::Relaxed);
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    WORLD_RAND.store(value, Ordering::Relaxed);
    ((value >> 11) as f64) / ((1u64 << 53) as f64)
}

#[cfg(test)]
mod sanitize_stack_tests {
    use super::*;

    #[test]
    fn client_block_stacks_without_item_class_are_blocks() {
        // Creative pick-block sends ItemClass 0 omitted on the wire.
        let stack = proto::ItemStack {
            item_class: None,
            item_id: Some(42),
            stack_size: Some(1),
            attributes: None,
        };
        let stored = sanitize_stack(Some(stack)).expect("kept");
        assert_eq!(stored.item_class, Some(0));
        let mut inventory = PlayerInventory::default();
        inventory.set_hotbar(0, Some(stored));
        inventory.set_active_slot(0);
        assert_eq!(inventory.active_block_id(), Some(42));
    }
}
