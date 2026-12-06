//! Generic non-living entity support.
//!
//! Vanilla has many `Entity` subclasses that are not `EntityAgent` mobs:
//! boats, boat constructions, elevators and falling blocks. They share the
//! base `Entity.ToBytes(forClient)` sync layout, with class-specific suffixes
//! for falling blocks. This manager keeps them server-authoritative, broadcasts
//! spawn/position/despawn packets, applies simple gravity/collision (plus
//! boat buoyancy) and persists them in the writable `.vcdbs`.
//!
//! Entity classes with their own projectile or item payloads remain handled by
//! `ProjectileManager`/`EntityManager`; `EntityAgent` subclasses are handled by
//! the mob catalog.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::collision::{self, Collision};
use crate::config::Config;
use crate::packets;
use crate::persistence::SavedGenericEntity;
use crate::treeattr::{self, Attr, Tree};
use crate::session::ServerState;
use crate::world::{PlayerHandle, Position, World};

const SIMULATION_RANGE: i32 = 128;
const GRAVITY: f64 = 18.0;
const TERMINAL_VELOCITY: f64 = 50.0;
const POSITION_SCALE: f64 = 16_384.0;

/// Base `Entity` subclasses whose client sync payload is understood here.
pub fn supports_class(class: &str) -> bool {
    matches!(
        class,
        "EntityBoat" | "EntityBoatConstruction" | "EntityElevator" | "EntityBlockfalling"
    )
}

pub fn supports_code(assets: Option<&AssetRegistry>, code: &str) -> bool {
    assets
        .and_then(|assets| assets.entity_by_code(code))
        .and_then(|entity| entity.class.as_deref())
        .is_some_and(supports_class)
}

pub fn class_for_code(assets: Option<&AssetRegistry>, code: &str) -> Option<String> {
    assets
        .and_then(|assets| assets.entity_by_code(code))
        .and_then(|entity| entity.class.clone())
}

#[derive(Clone)]
struct GenericDefinition {
    code: String,
    class: String,
    hitbox_x: f64,
    hitbox_y: f64,
    /// `EntityBoat.speedMultiplier`.
    speed_multiplier: f64,
    /// `EntityBoat.swimmingOffsetY`: how far the entity origin sits below the
    /// water surface.
    swimming_offset_y: f64,
    /// Rafts require an item with `paddlingTool: true` in the active hand.
    requires_paddling_tool: bool,
    /// Sailed boats ignore oar input while the sail is unfurled.
    unfurl_sails: bool,
    /// `rightClickPickup` (rafts).
    right_click_pickup: bool,
    /// `selectionboxes.selectionBoxes`, in client selection order.
    selection_boxes: Vec<String>,
    /// `rideableaccessories.wearableSlots`.
    wearable_slots: Vec<WearableSlot>,
    /// `rideableaccessories.useShiftAttach` (Ctrl by default).
    use_shift_attach: bool,
    /// `EntityBehaviorEllipsoidalRepulseAgents` `offset`/`radius`.
    ellipsoid_repulse: Option<EllipsoidRepulse>,
}

/// Vanilla `EntityBehaviorEllipsoidalRepulseAgents` configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EllipsoidRepulse {
    pub offset: (f64, f64, f64),
    pub radius: (f64, f64, f64),
}

/// A live entity with an ellipsoidal repulse behavior, as seen by other
/// entities' `EntityBehaviorRepulseAgents.WalkEntity`.
#[derive(Clone, Copy, Debug)]
pub struct EllipsoidRepulser {
    pub entity_id: i64,
    pub position: Position,
    pub config: EllipsoidRepulse,
    /// `SelectionBox.Length * SelectionBox.Height` of the repulsing entity.
    pub size: f64,
}

impl EllipsoidRepulser {
    /// Vanilla `RelDistanceToEllipsoid`.
    pub fn rel_distance(&self, x: f64, z: f64) -> f64 {
        let yaw = self.position.yaw as f64;
        let wdt = self.config.radius.0;
        let len = self.config.radius.2;
        let x_prime = x * yaw.cos() - z * yaw.sin() + self.config.offset.0;
        let z_prime = x * yaw.sin() + z * yaw.cos() + self.config.offset.2;
        x_prime * x_prime / (wdt * wdt) + z_prime * z_prime / (len * len)
    }

    /// Vanilla `EntityBehaviorEllipsoidalRepulseAgents.Repulse`: the push
    /// added to the other entity's push vector (before its own clamp and
    /// `/30` scaling). `other_height`/`other_size` are the other entity's
    /// selection box height and `Length * Height`.
    pub fn repulse(
        &self,
        other: Position,
        other_height: f64,
        other_size: f64,
        other_on_ground: bool,
    ) -> Option<(f64, f64, f64)> {
        if other.y > self.position.y + self.config.radius.1
            || self.position.y > other.y + other_height
        {
            return None;
        }
        let dx = self.position.x - other.x;
        let dz = self.position.z - other.z;
        let dist = self.rel_distance(dx, dz);
        if dist >= 1.0 {
            return None;
        }
        let push_force = -(1.0 - dist);
        let mut push_diff = (other_size / self.size.max(1e-6)).clamp(0.0, 1.0) / 1.5;
        if other_on_ground {
            push_diff *= 10.0;
        }
        Some((dx * push_force * push_diff, 0.0, dz * push_force * push_diff))
    }
}

fn parse_ellipsoid_repulse(entity: &proto::EntityType) -> Option<EllipsoidRepulse> {
    let behavior = behavior_json(entity)
        .find(|behavior| behavior_code(behavior) == Some("ellipsoidalrepulseagents"))?;
    let vec = |key: &str| -> Option<(f64, f64, f64)> {
        let value = behavior.get(key)?;
        let axis = |axis: &str| {
            value
                .get(axis)
                .or_else(|| value.get(axis.to_uppercase()))
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0)
        };
        Some((axis("x"), axis("y"), axis("z")))
    };
    Some(EllipsoidRepulse {
        offset: vec("offset").unwrap_or((0.0, 0.0, 0.0)),
        radius: vec("radius")?,
    })
}

#[derive(Clone, Default)]
struct WearableSlot {
    code: String,
    attachment_point: Option<String>,
    for_category_codes: Vec<String>,
}

fn behavior_json(entity: &proto::EntityType) -> impl Iterator<Item = serde_json::Value> + '_ {
    entity.behaviors.iter().filter_map(|behavior| {
        behavior
            .attributes
            .as_deref()
            .and_then(|attributes| serde_json::from_str(attributes).ok())
    })
}

fn behavior_code(value: &serde_json::Value) -> Option<&str> {
    value.get("code").and_then(serde_json::Value::as_str)
}

fn parse_wearable_slots(value: &serde_json::Value) -> Vec<WearableSlot> {
    value
        .get("wearableSlots")
        .and_then(serde_json::Value::as_array)
        .map(|slots| {
            slots
                .iter()
                .map(|slot| WearableSlot {
                    code: slot
                        .get("code")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    attachment_point: slot
                        .get("attachmentPointCode")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                    for_category_codes: slot
                        .get("forCategoryCodes")
                        .and_then(serde_json::Value::as_array)
                        .map(|codes| {
                            codes
                                .iter()
                                .filter_map(serde_json::Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_attachables(entity: &proto::EntityType) -> (Vec<String>, Vec<WearableSlot>, bool) {
    let mut selection_boxes = Vec::new();
    let mut wearable_slots = Vec::new();
    let mut use_shift_attach = false;
    for behavior in behavior_json(entity) {
        match behavior_code(&behavior) {
            Some("selectionboxes") => {
                if let Some(boxes) = behavior
                    .get("selectionBoxes")
                    .and_then(serde_json::Value::as_array)
                {
                    selection_boxes = boxes
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_string)
                        .collect();
                }
            }
            Some("rideableaccessories") | Some("attachable") => {
                wearable_slots = parse_wearable_slots(&behavior);
                use_shift_attach = behavior
                    .get("useShiftAttach")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
            }
            _ => {}
        }
    }
    (selection_boxes, wearable_slots, use_shift_attach)
}

impl GenericDefinition {
    fn from_assets_any(assets: &AssetRegistry, code: &str) -> Option<Self> {
        let entity = assets.entity_by_code(code)?;
        let class = entity.class.clone()?;
        let scale = 10_240_000.0;
        let attributes: serde_json::Value = entity
            .attributes
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(serde_json::Value::Null);
        let attr_bool = |key: &str| {
            attributes
                .get(key)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        };
        let attr_f64 = |key: &str, default: f64| {
            attributes
                .get(key)
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(default)
        };
        let (selection_boxes, wearable_slots, use_shift_attach) = parse_attachables(entity);
        Some(Self {
            code: entity.code.clone()?,
            class,
            hitbox_x: entity.collision_box_length.unwrap_or(6_000_000) as f64 / scale,
            hitbox_y: entity.collision_box_height.unwrap_or(13_000_000) as f64 / scale,
            speed_multiplier: attr_f64("speedMultiplier", 1.0),
            swimming_offset_y: attr_f64("swimmingOffsetY", 0.15),
            requires_paddling_tool: attr_bool("requiresPaddlingTool"),
            unfurl_sails: attr_bool("unfurlSails"),
            right_click_pickup: attr_bool("rightClickPickup"),
            selection_boxes,
            wearable_slots,
            use_shift_attach,
            ellipsoid_repulse: parse_ellipsoid_repulse(entity),
        })
    }

    fn from_assets(assets: &AssetRegistry, code: &str) -> Option<Self> {
        let def = Self::from_assets_any(assets, code)?;
        supports_class(&def.class).then_some(def)
    }

    fn opaque(code: &str, class_name: Option<&str>) -> Self {
        Self {
            code: code.to_string(),
            class: class_name.unwrap_or("Entity").to_string(),
            hitbox_x: 0.6,
            hitbox_y: 1.8,
            speed_multiplier: 1.0,
            swimming_offset_y: 0.15,
            requires_paddling_tool: false,
            unfurl_sails: false,
            right_click_pickup: false,
            selection_boxes: Vec::new(),
            wearable_slots: Vec::new(),
            use_shift_attach: false,
            ellipsoid_repulse: None,
        }
    }
}

pub struct GenericEntity {
    pub entity_id: i64,
    def: GenericDefinition,
    position: RwLock<Position>,
    motion: RwLock<(f64, f64, f64)>,
    tree: RwLock<Tree>,
    data: RwLock<Arc<[u8]>>,
    block_code: Option<String>,
    initial_pos: (i32, i32, i32),
    /// Vanilla `EntityBlockFalling.impactDamageMul`; cave-in rock uses the
    /// per-block behavior value.
    impact_damage_mul: f32,
    /// Vanilla cave-in blocks use `canFallSideways: true`.
    can_fall_sideways: bool,
    /// Per-entity shuffled fall directions and the previous direction.
    last_fall_direction: std::sync::atomic::AtomicUsize,
    /// Vanilla `hopUpHeight` retry counter (1..3).
    fall_hops: std::sync::atomic::AtomicI32,
    /// `Packet_EntityPosition.MountControls` of the riding client.
    mount_controls: std::sync::atomic::AtomicI32,
    /// Vanilla `EntityBoat.ForwardSpeed` / `AngularVelocity` smoothing.
    boat_forward_speed: Mutex<f64>,
    boat_angular_velocity: Mutex<f64>,
    /// Pending `EntityBoatConstruction` launch animation.
    boat_launch: Mutex<Option<BoatLaunch>>,
    /// Original save blob for opaque/dead entities. `None` for simulated
    /// classes whose wire payload is rebuilt from live state.
    raw: Option<Arc<[u8]>>,
    raw_tree_offset: Option<usize>,
    raw_tree_len: Option<usize>,
    /// Remapped watched tree used in the client payload for opaque entities.
    raw_attributes: Option<Arc<[u8]>>,
    /// `EntityBlockFalling.blockEntityAttributes` of a falling coal pile.
    pile: Mutex<Option<FallingPile>>,
}

struct BoatLaunch {
    started: Instant,
    player_name: String,
    player_uid: String,
}

impl GenericEntity {
    pub fn position(&self) -> Position {
        *self.position.read().expect("generic position lock")
    }

    pub fn motion(&self) -> (f64, f64, f64) {
        *self.motion.read().expect("generic motion lock")
    }

    fn set_position(&self, position: Position) {
        *self.position.write().expect("generic position lock") = position;
    }

    pub fn set_motion(&self, motion: (f64, f64, f64)) {
        *self.motion.write().expect("generic motion lock") = motion;
    }

    fn rebuild_data(&self) {
        let data = build_data(
            self.entity_id,
            &self.def,
            self.position(),
            self.motion(),
            &self.tree.read().expect("generic tree lock"),
            self.block_code.as_deref(),
            self.initial_pos,
        );
        *self.data.write().expect("generic data lock") = data.into();
    }
}

pub struct GenericSpawn {
    pub entity_id: i64,
    pub position: Position,
    pub spawn_frame: Arc<[u8]>,
}

pub struct GenericStep {
    pub moved: Vec<(i64, Position, Position, (f64, f64, f64))>,
    pub despawned: Vec<(i64, Position)>,
    /// (position, block id) pairs placed by falling blocks.
    pub block_edits: Vec<((i32, i32, i32), i32)>,
    /// (block position, damage) pairs for entities crushed by a falling block.
    pub impacts: Vec<((i32, i32, i32), f32)>,
    /// Falling coal piles that landed (`OnFallOnto` merge, placement or
    /// dropped contents).
    pub pile_landings: Vec<PileLanding>,
    /// `EntityBlockFalling.DropItems` when the landing cell is blocked: the
    /// dropped block id at the final position.
    pub falling_drops: Vec<((i32, i32, i32), i32)>,
}

/// The coal pile block entity tree a falling pile carries
/// (`BlockEntityCoalPile.ToTreeAttributes`).
#[derive(Debug, Clone, PartialEq)]
pub struct FallingPile {
    pub inventory: Vec<Option<proto::ItemStack>>,
    pub burning: bool,
    pub burn_start_hours: f64,
    pub cokable: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PileLandingKind {
    /// `BlockCoalPile.CanAcceptFallOnto`: merge into the pile at `pos`.
    Merge,
    /// The pile block was placed at `pos`; restore its block entity.
    Placed,
    /// `DropItems`: the contents drop at `pos`.
    Drop,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PileLanding {
    pub pos: (i32, i32, i32),
    pub kind: PileLandingKind,
    pub pile: FallingPile,
}

#[derive(Clone, Default)]
struct ElevatorNetwork {
    entity_id: Option<i64>,
    controls: Vec<i32>,
}

#[derive(Clone, Copy)]
struct ElevatorRuntime {
    last_stop_index: i32,
    current_height: i32,
}

pub struct GenericEntityManager {
    world: Arc<World>,
    assets: Option<Arc<AssetRegistry>>,
    entities: RwLock<HashMap<i64, Arc<GenericEntity>>>,
    next_id: AtomicI64,
    flat: bool,
    replay: bool,
    ground_y: i32,
    compress: bool,
    mounted_boats: Mutex<HashMap<i64, Vec<MountedBoat>>>,
    player_boats: Mutex<HashMap<i32, i64>>,
    mounted_elevators: Mutex<HashMap<i64, Vec<MountedBoat>>>,
    player_elevators: Mutex<HashMap<i32, i64>>,
    /// Last client-authoritative mount position (`UdpPacket{Id=3}`) per
    /// entity. While fresh, server movement must not overwrite it.
    mount_position_at: Mutex<HashMap<i64, Instant>>,
    elevator_networks: Mutex<HashMap<String, ElevatorNetwork>>,
    elevator_runtime: Mutex<HashMap<i64, ElevatorRuntime>>,
}

#[derive(Clone)]
struct MountedBoat {
    client_id: i32,
    seat_index: usize,
    seat_id: String,
}

#[derive(Clone)]
struct SeatInfo {
    seat_id: String,
    controllable: bool,
    ap_name: String,
}

fn base_seat_infos(code: &str) -> Vec<SeatInfo> {
    if code.contains("raft") {
        vec![
            SeatInfo {
                seat_id: "baseseat-0".to_string(),
                controllable: true,
                ap_name: "BackSeatAP".to_string(),
            },
            SeatInfo {
                seat_id: "baseseat-1".to_string(),
                controllable: true,
                ap_name: "FrontSeatAP".to_string(),
            },
        ]
    } else {
        vec![
            SeatInfo {
                seat_id: "baseseat-0".to_string(),
                controllable: false,
                ap_name: "LeftSeatAP".to_string(),
            },
            SeatInfo {
                seat_id: "baseseat-1".to_string(),
                controllable: true,
                ap_name: "RightSeatAP".to_string(),
            },
        ]
    }
}

fn first_controller(occupants: &[MountedBoat], seats: &[SeatInfo]) -> Option<MountedBoat> {
    occupants
        .iter()
        .filter(|occupant| {
            seats
                .get(occupant.seat_index)
                .is_some_and(|seat| seat.controllable)
        })
        .min_by_key(|occupant| occupant.seat_index)
        .cloned()
}

fn selection_index(selection: i32) -> Option<usize> {
    (selection > 0).then(|| (selection - 1) as usize)
}

fn wildcard_matches(text: &str, pattern: &str) -> bool {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        text.len() >= prefix.len() + suffix.len()
            && text.starts_with(prefix)
            && text.ends_with(suffix)
    } else {
        text == pattern
    }
}

fn collectible_attributes(
    assets: &AssetRegistry,
    stack: &proto::ItemStack,
) -> Option<(serde_json::Value, String)> {
    let id = stack.item_id.unwrap_or(0);
    match stack.item_class.unwrap_or(1) {
        0 => {
            let block = assets.block(id)?;
            Some((
                block
                    .attributes
                    .as_deref()
                    .and_then(|text| serde_json::from_str(text).ok())
                    .unwrap_or(serde_json::Value::Null),
                block.code.clone().unwrap_or_default(),
            ))
        }
        _ => {
            let item = assets.item(id)?;
            Some((
                item.attributes
                    .as_deref()
                    .and_then(|text| serde_json::from_str(text).ok())
                    .unwrap_or(serde_json::Value::Null),
                item.code.clone().unwrap_or_default(),
            ))
        }
    }
}

fn attachable_info<'a>(attributes: &'a serde_json::Value, code: &str) -> Option<&'a serde_json::Value> {
    if let Some(info) = attributes
        .get("attachableToEntity")
        .filter(|value| value.is_object())
    {
        return Some(info);
    }
    attributes
        .get("attachableToEntityByType")
        .and_then(serde_json::Value::as_object)
        .and_then(|by_type| {
            by_type
                .iter()
                .find(|(pattern, _)| wildcard_matches(code, pattern))
                .map(|(_, value)| value)
        })
}

fn stack_category(assets: &AssetRegistry, stack: &proto::ItemStack) -> Option<String> {
    let block_class = (stack.item_class == Some(0))
        .then(|| assets.block(stack.item_id.unwrap_or(0)))
        .flatten()
        .and_then(|block| block.blockclass.clone());
    // `BlockCrate.GetCategoryCode` is hardcoded.
    if block_class.as_deref() == Some("BlockCrate") {
        return Some("crate".to_string());
    }
    let (attributes, code) = collectible_attributes(assets, stack)?;
    let short = code.rsplit(':').next().unwrap_or(&code);
    if let Some(category) = attachable_info(&attributes, short)
        .and_then(|info| info.get("categoryCode"))
        .and_then(serde_json::Value::as_str)
    {
        return Some(category.to_string());
    }
    // `BlockGenericTypedContainer.GetCategoryCode`:
    // `attachableCategoryCode[type].AsString("chest")`.
    let typed_container = block_class
        .as_deref()
        .is_some_and(|class| class.starts_with("BlockGenericTypedContainer"));
    let Some(by_type) = attributes
        .get("attachableCategoryCode")
        .and_then(serde_json::Value::as_object)
    else {
        return typed_container.then(|| "chest".to_string());
    };
    let stack_attrs = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok().map(|(tree, _)| tree));
    let type_name = stack_attrs
        .as_ref()
        .and_then(|tree| treeattr::get_string_path(tree, "type"))
        .or_else(|| {
            attributes
                .get("defaultType")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| short.rsplit_once('-').map(|(_, suffix)| suffix.to_string()));
    let category = type_name.and_then(|type_name| {
        by_type
            .get(&type_name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    });
    category.or_else(|| typed_container.then(|| "chest".to_string()))
}

fn stack_seat_config(
    assets: &AssetRegistry,
    stack: &proto::ItemStack,
    slot_code: &str,
) -> Option<serde_json::Value> {
    let (attributes, code) = collectible_attributes(assets, stack)?;
    let short = code.rsplit(':').next().unwrap_or(&code);
    let info = attachable_info(&attributes, short)?;
    if let Some(config) = info
        .get("seatConfigBySlotCode")
        .and_then(serde_json::Value::as_object)
        .and_then(|by_slot| {
            by_slot
                .iter()
                .find(|(pattern, _)| wildcard_matches(slot_code, pattern))
                .map(|(_, value)| value.clone())
        })
    {
        return Some(config);
    }
    info.get("seatConfig").cloned()
}

impl GenericEntityManager {
    pub fn new(world: Arc<World>, assets: Option<Arc<AssetRegistry>>, config: &Config) -> Self {
        Self {
            world,
            assets,
            entities: RwLock::new(HashMap::new()),
            // 4e9 keeps generic ids disjoint from ground items (1e9),
            // projectiles (2e9) and mobs (3e9).
            next_id: AtomicI64::new(4_000_000_000),
            flat: config.flat_world,
            replay: config.replay_world,
            ground_y: config.ground_y,
            compress: config.compress_packets(),
            mounted_boats: Mutex::new(HashMap::new()),
            player_boats: Mutex::new(HashMap::new()),
            mounted_elevators: Mutex::new(HashMap::new()),
            player_elevators: Mutex::new(HashMap::new()),
            mount_position_at: Mutex::new(HashMap::new()),
            elevator_networks: Mutex::new(HashMap::new()),
            elevator_runtime: Mutex::new(HashMap::new()),
        }
    }

    pub fn count(&self) -> usize {
        self.entities.read().expect("generic entities lock").len()
    }

    pub fn ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self
            .entities
            .read()
            .expect("generic entities lock")
            .keys()
            .copied()
            .collect();
        ids.sort_unstable();
        ids
    }

    pub fn position(&self, entity_id: i64) -> Option<Position> {
        self.entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .map(|entity| entity.position())
    }

    /// Vanilla `GetNearestEntity(pos.Add(0.5,0.5,0.5), 1f, 1.5f, ...)`
    /// check used by `BlockBehaviorUnstableRock.collapseLayer`.
    pub fn falling_at(&self, pos: (i32, i32, i32)) -> bool {
        let center = (
            pos.0 as f64 + 0.5,
            pos.1 as f64 + 0.5,
            pos.2 as f64 + 0.5,
        );
        self.entities
            .read()
            .expect("generic entities lock")
            .values()
            .any(|entity| {
                entity.def.class == "EntityBlockfalling"
                    && entity.initial_pos == pos
                    && {
                        let p = entity.position();
                        let dx = p.x - center.0;
                        let dy = p.y - center.1;
                        let dz = p.z - center.2;
                        dx * dx + dz * dz <= 1.0 && dy.abs() <= 1.5
                    }
            })
    }

    pub fn code(&self, entity_id: i64) -> Option<String> {
        self.entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .map(|entity| entity.def.code.clone())
    }

    pub fn is_elevator(&self, entity_id: i64) -> bool {
        self.entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .is_some_and(|entity| entity.def.class == "EntityElevator")
    }

    /// Vanilla `ModsystemElevator.RegisterElevator`: bind a network code to
    /// the entity and keep its visible `maxHeight` in sync.
    pub fn set_elevator_network(&self, entity_id: i64, network_code: &str) -> bool {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if entity.def.class != "EntityElevator" || network_code.is_empty() {
            return false;
        }
        {
            let mut tree = entity.tree.write().expect("generic tree lock");
            tree.retain(|(key, _)| key != "networkCode");
            tree.push((
                "networkCode".to_string(),
                Attr::Str(network_code.to_string()),
            ));
        }
        entity.rebuild_data();
        let mut networks = self
            .elevator_networks
            .lock()
            .expect("elevator networks lock");
        let network = networks.entry(network_code.to_string()).or_default();
        if let Some(previous) = network.entity_id.filter(|id| *id != entity_id) {
            if previous != entity_id {
                // Only one entity per network, like vanilla `ElevatorSys.Entity`.
                tracing::warn!(
                    "elevator network {network_code} moved from entity {previous} to {entity_id}"
                );
            }
        }
        network.entity_id = Some(entity_id);
        if let Some(height) = network.controls.last().copied() {
            let mut tree = entity.tree.write().expect("generic tree lock");
            set_tree_int(&mut tree, "maxHeight", height);
        }
        true
    }

    pub fn register_elevator_control(&self, network_code: &str, height: i32) {
        if network_code.is_empty() {
            return;
        }
        let mut networks = self
            .elevator_networks
            .lock()
            .expect("elevator networks lock");
        let network = networks.entry(network_code.to_string()).or_default();
        if !network.controls.contains(&height) {
            network.controls.push(height);
            network.controls.sort_unstable();
        }
        if let Some(entity_id) = network.entity_id {
            let top = network.controls.last().copied().unwrap_or(height);
            drop(networks);
            if let Some(entity) = self
                .entities
                .read()
                .expect("generic entities lock")
                .get(&entity_id)
                .cloned()
            {
                let mut tree = entity.tree.write().expect("generic tree lock");
                let current = tree_int(&tree, "maxHeight").unwrap_or(i32::MIN);
                if top > current {
                    set_tree_int(&mut tree, "maxHeight", top);
                    drop(tree);
                    entity.rebuild_data();
                }
            }
        }
    }

    pub fn elevator_networks_snapshot(
        &self,
    ) -> Vec<(String, Option<i64>, Vec<i32>)> {
        self.elevator_networks
            .lock()
            .expect("elevator networks lock")
            .iter()
            .map(|(code, network)| (code.clone(), network.entity_id, network.controls.clone()))
            .collect()
    }

    pub fn set_elevator_max_height(&self, network_code: &str, height: i32) -> bool {
        let entity_id = self
            .elevator_networks
            .lock()
            .expect("elevator networks lock")
            .get(network_code)
            .and_then(|network| network.entity_id);
        let Some(entity_id) = entity_id else {
            return false;
        };
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let mut tree = entity.tree.write().expect("generic tree lock");
        set_tree_int(&mut tree, "maxHeight", height);
        drop(tree);
        entity.rebuild_data();
        true
    }

    pub fn elevator_control_positions(&self, network_code: &str) -> Vec<i32> {
        self.elevator_networks
            .lock()
            .expect("elevator networks lock")
            .get(network_code)
            .map(|network| network.controls.clone())
            .unwrap_or_default()
    }

    /// Vanilla `EntityElevator.CallElevator`: register the stop and select its
    /// index on the bound entity.
    pub fn call_elevator(&self, network_code: &str, height: i32) -> bool {
        self.register_elevator_control(network_code, height);
        let entity_id = self
            .elevator_networks
            .lock()
            .expect("elevator networks lock")
            .get(network_code)
            .and_then(|network| network.entity_id);
        let Some(entity_id) = entity_id else {
            return false;
        };
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let index = self
            .elevator_networks
            .lock()
            .expect("elevator networks lock")
            .get(network_code)
            .and_then(|network| {
                network
                    .controls
                    .iter()
                    .position(|control| *control == height)
            });
        let Some(index) = index else {
            return false;
        };
        let mut tree = entity.tree.write().expect("generic tree lock");
        set_tree_int(&mut tree, "currentStopIndex", index as i32);
        let current_max = tree_int(&tree, "maxHeight").unwrap_or(i32::MIN);
        if height > current_max {
            set_tree_int(&mut tree, "maxHeight", height);
        }
        drop(tree);
        entity.rebuild_data();
        tracing::debug!(
            "elevator {entity_id} on network {network_code} called to {height} (stop {index})"
        );
        true
    }

    fn falling_side_direction(
        &self,
        entity: &Arc<GenericEntity>,
        pos: (i32, i32, i32),
    ) -> Option<(i32, i32)> {
        let assets = self.assets.as_deref()?;
        let replaceable = |target: (i32, i32, i32)| {
            let id = crate::blocks::effective_block_for(
                &self.world,
                Some(assets),
                self.flat,
                self.ground_y,
                target,
            );
            if id == 0 {
                9999
            } else {
                assets
                    .block(id)
                    .and_then(|block| block.replacable)
                    .unwrap_or(0)
            }
        };
        let order = falling_direction_order(entity.entity_id);
        let last = entity
            .last_fall_direction
            .load(Ordering::Relaxed);
        let opposites = [2usize, 3, 0, 1];
        for direction in order {
            if last != usize::MAX && opposites[direction] == last {
                continue;
            }
            let (dx, dz) = [(0, -1), (1, 0), (0, 1), (-1, 0)][direction];
            if replaceable((pos.0 + dx, pos.1, pos.2 + dz)) >= 6000
                && replaceable((pos.0 + dx, pos.1 - 1, pos.2 + dz)) >= 6000
            {
                entity
                    .last_fall_direction
                    .store(direction, Ordering::Relaxed);
                return Some((dx, dz));
            }
        }
        None
    }

    /// Vanilla `EntityElevator.updatePosition`, driven by the 10 Hz generic
    /// entity step.
    fn step_elevator(&self, entity: &Arc<GenericEntity>, dt: f64, result: &mut GenericStep) {
        let Some(assets) = self.assets.as_deref() else {
            return;
        };
        let Some(network_code) = ({
            let tree = entity.tree.read().expect("generic tree lock");
            tree_string(&tree, "networkCode")
        }) else {
            return;
        };
        let controls = self
            .elevator_networks
            .lock()
            .expect("elevator networks lock")
            .get(&network_code)
            .map(|network| network.controls.clone())
            .unwrap_or_default();
        if controls.is_empty() {
            return;
        }
        let Some(collider_id) = assets
            .block_by_code("meta-collider")
            .and_then(|block| block.block_id)
        else {
            return;
        };
        let previous = entity.position();
        let initial_index = {
            let tree = entity.tree.read().expect("generic tree lock");
            tree_int(&tree, "currentStopIndex").unwrap_or(0)
        };
        let mut runtime = self
            .elevator_runtime
            .lock()
            .expect("elevator runtime lock")
            .entry(entity.entity_id)
            .or_insert(ElevatorRuntime {
                last_stop_index: initial_index,
                current_height: previous.y.floor() as i32,
            })
            .to_owned();
        let stop_index = initial_index.clamp(0, controls.len() as i32 - 1) as usize;
        let stop_height = controls[stop_index];
        let mut moving_up;
        let mut moving_down;
        {
            let tree = entity.tree.read().expect("generic tree lock");
            moving_up = tree_bool(&tree, "isMovingUp").unwrap_or(false);
            moving_down = tree_bool(&tree, "isMovingDown").unwrap_or(false);
        }
        let mut next = previous;
        let diff = (previous.y - f64::from(stop_height)).abs();
        if diff >= 0.02 {
            if moving_down && runtime.current_height != previous.y.floor() as i32 {
                self.elevator_ground(entity, runtime.current_height, true, collider_id, result);
                self.elevator_ground(
                    entity,
                    runtime.current_height,
                    false,
                    collider_id,
                    result,
                );
                runtime.current_height = previous.y.floor() as i32;
            } else if !moving_up && !moving_down {
                let last = controls[runtime.last_stop_index.clamp(0, controls.len() as i32 - 1) as usize];
                self.elevator_ground(entity, last, false, collider_id, result);
            }
            let mul = diff.clamp(0.0, 1.0).max(0.5);
            let step = dt * 1.5 * mul;
            if previous.y < f64::from(stop_height) {
                next.y = (previous.y + step).min(f64::from(stop_height));
                moving_up = true;
            } else {
                next.y = (previous.y - step).max(f64::from(stop_height));
                moving_down = true;
            }
        } else if moving_up || moving_down {
            self.elevator_ground(
                entity,
                runtime.current_height,
                false,
                collider_id,
                result,
            );
            runtime.current_height = stop_height;
            self.elevator_ground(entity, stop_height, true, collider_id, result);
            moving_up = false;
            moving_down = false;
        }
        if (next.y - previous.y).abs() > 1e-6 {
            entity.set_position(next);
        }
        {
            let mut tree = entity.tree.write().expect("generic tree lock");
            set_tree_int(&mut tree, "currentStopIndex", stop_index as i32);
            set_tree_bool(&mut tree, "isMovingUp", moving_up);
            set_tree_bool(&mut tree, "isMovingDown", moving_down);
        }
        entity.rebuild_data();
        if (next.y - previous.y).abs() > 1e-6 {
            result
                .moved
                .push((entity.entity_id, previous, next, (0.0, 0.0, 0.0)));
        }
        self.elevator_runtime
            .lock()
            .expect("elevator runtime lock")
            .insert(entity.entity_id, runtime);
    }

    fn elevator_ground(
        &self,
        entity: &Arc<GenericEntity>,
        height: i32,
        solid: bool,
        collider_id: i32,
        result: &mut GenericStep,
    ) {
        let center = entity.position();
        let x = center.x.floor() as i32;
        let z = center.z.floor() as i32;
        for dx in -1..=1 {
            for dz in -1..=1 {
                let pos = (x + dx, height, z + dz);
                let current = crate::blocks::effective_block_for(
                    &self.world,
                    self.assets.as_deref(),
                    self.flat,
                    self.ground_y,
                    pos,
                );
                if solid {
                    if current == 0 {
                        self.world.set_block(pos, collider_id);
                        result.block_edits.push((pos, collider_id));
                    }
                } else if current == collider_id {
                    self.world.set_block(pos, 0);
                    result.block_edits.push((pos, 0));
                }
            }
        }
    }

    /// `EntityBoat.AllowPickup`: rafts set `rightClickPickup`.
    pub fn boat_is_pickupable(&self, entity_id: i64) -> bool {
        self.entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .is_some_and(|entity| {
                entity.def.class == "EntityBoat" && entity.def.right_click_pickup
            })
    }

    /// Map a client `SelectionBoxIndex` to the seat it belongs to, matching
    /// vanilla `EntityBehaviorSeatable.OnInteract`.
    pub fn boat_seat_for_selection(&self, entity_id: i64, selection: i32) -> Option<usize> {
        let entity = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()?;
        let ap_code = entity
            .def
            .selection_boxes
            .get(selection_index(selection)?)?;
        self.seat_infos(&entity)
            .iter()
            .position(|seat| seat.ap_name == *ap_code)
    }

    /// Attach key for `EntityBehaviorAttachable` (`useShiftAttach`).
    pub fn boat_attach_key(&self, entity_id: i64, ctrl: bool, shift: bool) -> bool {
        self.entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .is_some_and(|entity| {
                if entity.def.use_shift_attach {
                    shift
                } else {
                    ctrl
                }
            })
    }

    /// Wearable slot index addressed by a client `SelectionBoxIndex`.
    pub fn boat_wearable_slot_for_selection(
        &self,
        entity_id: i64,
        selection: i32,
    ) -> Option<usize> {
        let entity = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()?;
        let ap_code = entity
            .def
            .selection_boxes
            .get(selection_index(selection)?)?;
        entity
            .def
            .wearable_slots
            .iter()
            .position(|slot| slot.attachment_point.as_deref() == Some(ap_code.as_str()))
    }

    /// `LowerMastAP` selection box on the sailed boat.
    pub fn boat_sail_selection(&self, entity_id: i64) -> Option<i32> {
        let code = self.code(entity_id)?;
        (!code.contains("raft")).then_some(16)
    }

    pub fn boat_has_occupants(&self, entity_id: i64) -> bool {
        self.mounted_boats
            .lock()
            .expect("mounted boats lock")
            .get(&entity_id)
            .is_some_and(|occupants| !occupants.is_empty())
    }

    fn wearables_for(&self, entity: &GenericEntity) -> Vec<Option<proto::ItemStack>> {
        let mut out = vec![None; entity.def.wearable_slots.len()];
        let tree = entity.tree.read().expect("generic tree lock");
        let Some((_, Attr::Tree(inventory))) = tree
            .iter()
            .find(|(key, _)| key == "wearablesInv")
        else {
            return out;
        };
        let Some((_, Attr::Tree(slots))) = inventory.iter().find(|(key, _)| key == "slots") else {
            return out;
        };
        for (key, value) in slots {
            let Ok(index) = key.parse::<usize>() else {
                continue;
            };
            if index >= out.len() {
                continue;
            }
            if let Attr::ItemStack(Some(stack)) = value {
                out[index] = Some(stack.to_proto());
            }
        }
        out
    }

    fn write_wearables(
        &self,
        entity: &Arc<GenericEntity>,
        stacks: &[Option<proto::ItemStack>],
    ) -> Attr {
        let mut slots = Vec::new();
        for (index, stack) in stacks.iter().enumerate() {
            if let Some(stack) = stack {
                slots.push((
                    index.to_string(),
                    Attr::ItemStack(Some(treeattr::ItemStackAttr::from_proto(stack))),
                ));
            }
        }
        let inventory = Attr::Tree(vec![
            ("qslots".to_string(), Attr::Int(stacks.len() as i32)),
            ("slots".to_string(), Attr::Tree(slots)),
        ]);
        {
            let mut tree = entity.tree.write().expect("generic tree lock");
            tree.retain(|(key, _)| key != "wearablesInv");
            tree.push(("wearablesInv".to_string(), inventory.clone()));
        }
        entity.rebuild_data();
        inventory
    }

    fn broadcast_wearables(&self, entity: &Arc<GenericEntity>, inventory: &Attr) {
        let packet = packets::entity_attribute_update(
            entity.entity_id,
            vec![(
                "wearablesInv".to_string(),
                Some(treeattr::encode_attribute(inventory)),
            )],
        );
        let frame: Arc<[u8]> = packets::frame(&packet, self.compress).into();
        self.world
            .broadcast_around(entity.position(), 96.0, frame, None);
    }

    pub fn wearables_empty(&self, entity_id: i64) -> bool {
        self.entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .is_some_and(|entity| self.wearables_for(entity).iter().all(Option::is_none))
    }

    pub fn wearable_stacks(&self, entity_id: i64) -> Vec<proto::ItemStack> {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return Vec::new();
        };
        self.wearables_for(&entity).into_iter().flatten().collect()
    }

    fn seat_infos(&self, entity: &Arc<GenericEntity>) -> Vec<SeatInfo> {
        let mut seats = base_seat_infos(&entity.def.code);
        let wearables = self.wearables_for(entity);
        for (index, stack) in wearables.iter().enumerate() {
            let Some(stack) = stack else {
                continue;
            };
            let Some(slot) = entity.def.wearable_slots.get(index) else {
                continue;
            };
            let Some(assets) = self.assets.as_deref() else {
                continue;
            };
            if let Some(config) = stack_seat_config(assets, stack, &slot.code) {
                let ap_name = config
                    .get("apName")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
                    .or_else(|| slot.attachment_point.clone())
                    .unwrap_or_else(|| slot.code.clone());
                seats.push(SeatInfo {
                    seat_id: format!("attachableseat-{index}"),
                    controllable: config
                        .get("controllable")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false),
                    ap_name,
                });
            }
        }
        seats
    }

    fn sync_occupants(&self, entity: &Arc<GenericEntity>) {
        let seats = self.seat_infos(entity);
        let mut mounted = self.mounted_boats.lock().expect("mounted boats lock");
        let mut remove = false;
        if let Some(occupants) = mounted.get_mut(&entity.entity_id) {
            occupants.retain_mut(|occupant| {
                if let Some((index, _)) = seats
                    .iter()
                    .enumerate()
                    .find(|(_, seat)| seat.seat_id == occupant.seat_id)
                {
                    occupant.seat_index = index;
                    true
                } else {
                    false
                }
            });
            remove = occupants.is_empty();
        }
        if remove {
            mounted.remove(&entity.entity_id);
        }
    }

    /// `EntityBehaviorAttachable.TryAttach` for generic vehicles.
    pub fn attach_wearable(
        &self,
        entity_id: i64,
        selection_box: i32,
        stack: proto::ItemStack,
        state: &ServerState,
    ) -> Option<usize> {
        let entity = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()?;
        if entity.def.class != "EntityBoat" || entity.def.wearable_slots.is_empty() {
            return None;
        }
        let assets = self.assets.as_deref()?;
        let selection = selection_index(selection_box)?;
        let ap_code = entity.def.selection_boxes.get(selection)?;
        let index = entity.def.wearable_slots.iter().position(|slot| {
            slot.attachment_point.as_deref() == Some(ap_code.as_str())
        })?;
        let slot = &entity.def.wearable_slots[index];
        let category = stack_category(assets, &stack)?;
        if !slot
            .for_category_codes
            .iter()
            .any(|code| code.eq_ignore_ascii_case(&category))
        {
            return None;
        }
        let mut wearables = self.wearables_for(&entity);
        if wearables.get(index).is_some_and(Option::is_some) {
            return None;
        }
        {
            let mounted = self.mounted_boats.lock().expect("mounted boats lock");
            let seats = self.seat_infos(&entity);
            if mounted.get(&entity_id).is_some_and(|occupants| {
                occupants.iter().any(|occupant| {
                    seats
                        .get(occupant.seat_index)
                        .is_some_and(|seat| seat.ap_name == *ap_code)
                })
            }) {
                return None;
            }
        }
        let mut stored = stack;
        stored.stack_size = Some(1);
        wearables[index] = Some(stored);
        let inventory = self.write_wearables(&entity, &wearables);
        self.sync_occupants(&entity);
        // Send seatdata first so the client has the new seat ids before the
        // `wearablesInv` listener registers each attached seat config.
        self.broadcast_seatdata(&entity, state);
        self.broadcast_wearables(&entity, &inventory);
        Some(index)
    }

    /// `EntityBehaviorAttachable.TryRemoveAttachment` for generic vehicles.
    pub fn detach_wearable(
        &self,
        entity_id: i64,
        selection_box: i32,
        state: &ServerState,
    ) -> Option<proto::ItemStack> {
        let entity = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()?;
        if entity.def.class != "EntityBoat" || entity.def.wearable_slots.is_empty() {
            return None;
        }
        let selection = selection_index(selection_box)?;
        let ap_code = entity.def.selection_boxes.get(selection)?;
        let index = entity.def.wearable_slots.iter().position(|slot| {
            slot.attachment_point.as_deref() == Some(ap_code.as_str())
        })?;
        {
            let seat_id = format!("attachableseat-{index}");
            let mounted = self.mounted_boats.lock().expect("mounted boats lock");
            if mounted.get(&entity_id).is_some_and(|occupants| {
                occupants
                    .iter()
                    .any(|occupant| occupant.seat_id == seat_id)
            }) {
                return None;
            }
        }
        let mut wearables = self.wearables_for(&entity);
        let stack = wearables.get_mut(index)?.take()?;
        let inventory = self.write_wearables(&entity, &wearables);
        self.sync_occupants(&entity);
        self.broadcast_seatdata(&entity, state);
        self.broadcast_wearables(&entity, &inventory);
        Some(stack)
    }

    /// The stack in one `wearablesInv` slot (attached bag, crate, chest...).
    pub fn wearable_at(&self, entity_id: i64, index: usize) -> Option<proto::ItemStack> {
        let entity = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()?;
        self.wearables_for(&entity).get(index).cloned().flatten()
    }

    /// Replace one `wearablesInv` slot in place and broadcast the watched
    /// attribute, as `EntityBehaviorAttachable.storeInv` does after an
    /// attached container's contents changed.
    pub fn set_wearable_at(
        &self,
        entity_id: i64,
        index: usize,
        stack: Option<proto::ItemStack>,
    ) -> bool {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        let mut wearables = self.wearables_for(&entity);
        let Some(slot) = wearables.get_mut(index) else {
            return false;
        };
        *slot = stack;
        let inventory = self.write_wearables(&entity, &wearables);
        self.broadcast_wearables(&entity, &inventory);
        true
    }

    /// Collision box (length, height) for pick-range checks.
    pub fn hitbox(&self, entity_id: i64) -> Option<(f64, f64)> {
        let entities = self.entities.read().expect("generic entities lock");
        let entity = entities.get(&entity_id)?;
        Some((entity.def.hitbox_x, entity.def.hitbox_y))
    }

    pub fn is_boat(&self, entity_id: i64) -> bool {
        self.entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .is_some_and(|entity| entity.def.class == "EntityBoat")
    }

    pub fn mounted_boat(&self, client_id: i32) -> Option<i64> {
        self.player_boats
            .lock()
            .expect("player boats lock")
            .get(&client_id)
            .copied()
    }

    /// Seat a player in the first free boat seat. The player's `mountedOn`
    /// watched attribute is the vanilla client mount hook; the boat's
    /// `seatdata` keeps other clients and reconnecting players in sync.
    pub fn mount_boat(
        &self,
        entity_id: i64,
        player: &PlayerHandle,
        state: &ServerState,
    ) -> bool {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if entity.def.class != "EntityBoat" {
            return false;
        }
        let seats = self.seat_infos(&entity);
        let occupants = self
            .mounted_boats
            .lock()
            .expect("mounted boats lock")
            .get(&entity_id)
            .cloned()
            .unwrap_or_default();
        let free = |index: usize| {
            !occupants
                .iter()
                .any(|occupant| occupant.seat_index == index)
        };
        let seat_index = seats
            .iter()
            .enumerate()
            .find_map(|(index, seat)| (seat.controllable && free(index)).then_some(index))
            .or_else(|| seats.iter().enumerate().find_map(|(index, _)| free(index).then_some(index)));
        let Some(seat_index) = seat_index else {
            return false;
        };
        self.mount_boat_seat(entity_id, player, state, seat_index)
    }

    /// Mount a specific seat, matching vanilla's selection-box driven
    /// `EntityBehaviorSeatable.OnInteract`.
    pub fn mount_boat_seat(
        &self,
        entity_id: i64,
        player: &PlayerHandle,
        state: &ServerState,
        seat_index: usize,
    ) -> bool {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if entity.def.class != "EntityBoat" {
            return false;
        }
        let seats = self.seat_infos(&entity);
        let Some(seat) = seats.get(seat_index) else {
            return false;
        };
        let seat_id = seat.seat_id.clone();
        if self
            .player_boats
            .lock()
            .expect("player boats lock")
            .contains_key(&player.client_id)
            || self
                .player_elevators
                .lock()
                .expect("player elevators lock")
                .contains_key(&player.client_id)
        {
            return false;
        }
        {
            let mut mounted = self.mounted_boats.lock().expect("mounted boats lock");
            let occupants = mounted.entry(entity_id).or_default();
            if occupants.iter().any(|occupant| occupant.seat_index == seat_index) {
                return false;
            }
            occupants.push(MountedBoat {
                client_id: player.client_id,
                seat_index,
                seat_id: seat_id.clone(),
            });
        }
        self.player_boats
            .lock()
            .expect("player boats lock")
            .insert(player.client_id, entity_id);
        tracing::info!(
            "client {} mounted boat {} seat {}",
            player.client_id,
            entity_id,
            seat_id
        );
        player.update_attributes(|tree| {
            tree.retain(|(key, _)| key != "mountedOn");
            tree.push((
                "mountedOn".to_string(),
                Attr::Tree(vec![
                    ("seatId".to_string(), Attr::Str(seat_id)),
                    ("entityIdMount".to_string(), Attr::Long(entity_id)),
                    ("className".to_string(), Attr::Str("boat".to_string())),
                ]),
            ));
        });
        self.broadcast_seatdata(&entity, state);
        true
    }

    pub fn dismount_boat(
        &self,
        client_id: i32,
        player: &PlayerHandle,
        state: &ServerState,
    ) -> bool {
        let Some(boat_id) = self
            .player_boats
            .lock()
            .expect("player boats lock")
            .remove(&client_id)
        else {
            return false;
        };
        {
            let mut mounted = self.mounted_boats.lock().expect("mounted boats lock");
            if let Some(occupants) = mounted.get_mut(&boat_id) {
                occupants.retain(|occupant| occupant.client_id != client_id);
                if occupants.is_empty() {
                    mounted.remove(&boat_id);
                }
            }
        }
        tracing::info!("client {} dismounted boat {}", client_id, boat_id);
        player.update_attributes(|tree| {
            tree.retain(|(key, _)| key != "mountedOn");
        });
        if let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&boat_id)
            .cloned()
        {
            self.broadcast_seatdata(&entity, state);
        }
        true
    }

    /// Accept a client-authoritative mount position (`UdpPacket{Id=3}`).
    /// Vanilla lets the mounted player drive boats/elevators; the server mirrors
    /// the packet and relays the resulting position to observers.
    pub fn apply_mount_position(
        &self,
        entity_id: i64,
        position: Position,
        mount_controls: i32,
    ) -> bool {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if !matches!(entity.def.class.as_str(), "EntityBoat" | "EntityElevator") {
            return false;
        }
        entity.set_position(position);
        entity.set_motion((0.0, 0.0, 0.0));
        entity
            .mount_controls
            .store(mount_controls, Ordering::Relaxed);
        entity.rebuild_data();
        self.mount_position_at
            .lock()
            .expect("mount position lock")
            .insert(entity_id, Instant::now());
        true
    }

    fn client_mount_position_fresh(&self, entity_id: i64) -> bool {
        self.mount_position_at
            .lock()
            .expect("mount position lock")
            .get(&entity_id)
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
    }

    pub fn mounted_elevator(&self, client_id: i32) -> Option<i64> {
        self.player_elevators
            .lock()
            .expect("player elevators lock")
            .get(&client_id)
            .copied()
    }

    pub fn mount_elevator(
        &self,
        entity_id: i64,
        player: &PlayerHandle,
        state: &ServerState,
        seat_index: usize,
    ) -> bool {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if entity.def.class != "EntityElevator" {
            return false;
        }
        // `EntityElevatorSeat.CanMount` rejects while the platform is moving.
        {
            let tree = entity.tree.read().expect("generic tree lock");
            if tree_bool(&tree, "isMovingUp").unwrap_or(false)
                || tree_bool(&tree, "isMovingDown").unwrap_or(false)
            {
                return false;
            }
        }
        if self
            .player_boats
            .lock()
            .expect("player boats lock")
            .contains_key(&player.client_id)
            || self
                .player_elevators
                .lock()
                .expect("player elevators lock")
                .contains_key(&player.client_id)
        {
            return false;
        }
        let seat_ids = ["baseseat-0", "baseseat-1"];
        let seat_index = seat_index.min(seat_ids.len() - 1);
        let seat_id = seat_ids[seat_index].to_string();
        {
            let mut mounted = self
                .mounted_elevators
                .lock()
                .expect("mounted elevators lock");
            let occupants = mounted.entry(entity_id).or_default();
            if occupants.iter().any(|occupant| occupant.seat_index == seat_index) {
                return false;
            }
            occupants.push(MountedBoat {
                client_id: player.client_id,
                seat_index,
                seat_id: seat_id.clone(),
            });
        }
        self.player_elevators
            .lock()
            .expect("player elevators lock")
            .insert(player.client_id, entity_id);
        player.update_attributes(|tree| {
            tree.retain(|(key, _)| key != "mountedOn");
            tree.push((
                "mountedOn".to_string(),
                Attr::Tree(vec![
                    ("seatId".to_string(), Attr::Str(seat_id.clone())),
                    ("entityIdMount".to_string(), Attr::Long(entity_id)),
                    ("className".to_string(), Attr::Str("elevator".to_string())),
                ]),
            ));
        });
        let occupants = self
            .mounted_elevators
            .lock()
            .expect("mounted elevators lock")
            .get(&entity_id)
            .cloned()
            .unwrap_or_default();
        self.broadcast_seatdata_with(&entity, &seat_ids, &occupants);
        let _ = state;
        true
    }

    pub fn dismount_elevator(
        &self,
        client_id: i32,
        player: &PlayerHandle,
        state: &ServerState,
    ) -> bool {
        let Some(entity_id) = self
            .player_elevators
            .lock()
            .expect("player elevators lock")
            .get(&client_id)
            .copied()
        else {
            return false;
        };
        // `EntityElevatorSeat.CanUnmount` rejects while the platform is moving.
        if let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
        {
            let tree = entity.tree.read().expect("generic tree lock");
            if tree_bool(&tree, "isMovingUp").unwrap_or(false)
                || tree_bool(&tree, "isMovingDown").unwrap_or(false)
            {
                return false;
            }
        }
        self.player_elevators
            .lock()
            .expect("player elevators lock")
            .remove(&client_id);
        {
            let mut mounted = self
                .mounted_elevators
                .lock()
                .expect("mounted elevators lock");
            if let Some(occupants) = mounted.get_mut(&entity_id) {
                occupants.retain(|occupant| occupant.client_id != client_id);
                if occupants.is_empty() {
                    mounted.remove(&entity_id);
                }
            }
        }
        player.update_attributes(|tree| {
            tree.retain(|(key, _)| key != "mountedOn");
        });
        if let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        {
            self.broadcast_seatdata_with(&entity, &["baseseat-0", "baseseat-1"], &[]);
        }
        let _ = state;
        tracing::info!("client {client_id} dismounted elevator {entity_id}");
        true
    }

    /// Vanilla EntityElevator.OnInteract UpAP/DownAP lever handling.
    pub fn shift_elevator_stop(&self, entity_id: i64, delta: i32) -> bool {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if entity.def.class != "EntityElevator" {
            return false;
        }
        let network_code = {
            let tree = entity.tree.read().expect("generic tree lock");
            tree_string(&tree, "networkCode")
        };
        let Some(network_code) = network_code else {
            return false;
        };
        let controls = self
            .elevator_networks
            .lock()
            .expect("elevator networks lock")
            .get(&network_code)
            .map(|network| network.controls.clone())
            .unwrap_or_default();
        if controls.is_empty() {
            return false;
        }
        let mut tree = entity.tree.write().expect("generic tree lock");
        let current = tree_int(&tree, "currentStopIndex").unwrap_or(0);
        let next = if delta > 0 {
            let max_height = tree_int(&tree, "maxHeight").unwrap_or(i32::MAX);
            let max_index = controls
                .iter()
                .position(|height| *height == max_height)
                .unwrap_or(controls.len() - 1);
            let next = (current + 1).min(controls.len() as i32 - 1);
            if max_index >= next as usize {
                next
            } else {
                current
            }
        } else {
            (current - 1).max(0)
        };
        set_tree_int(&mut tree, "currentStopIndex", next);
        drop(tree);
        entity.rebuild_data();
        true
    }

    pub fn is_boat_construction(&self, entity_id: i64) -> bool {
        self.entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .is_some_and(|entity| entity.def.class == "EntityBoatConstruction")
    }

    pub fn boat_construction_state(
        &self,
        entity_id: i64,
    ) -> Option<(i32, HashMap<String, String>)> {
        let entity = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()?;
        if entity.def.class != "EntityBoatConstruction" {
            return None;
        }
        let tree = entity.tree.read().expect("generic tree lock");
        let stage = tree_int(&tree, "currentStage").unwrap_or(0);
        let mut wildcards = HashMap::new();
        if let Some((_, Attr::Tree(subtree))) = tree
            .iter()
            .find(|(key, _)| key == "wildcards")
        {
            for (key, value) in subtree {
                if let Attr::Str(value) = value {
                    wildcards.insert(key.clone(), value.clone());
                }
            }
        }
        Some((stage, wildcards))
    }

    pub fn set_boat_construction_state(
        &self,
        entity_id: i64,
        stage: i32,
        wildcards: &HashMap<String, String>,
    ) -> bool {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if entity.def.class != "EntityBoatConstruction" {
            return false;
        }
        let wildcard_tree: Tree = wildcards
            .iter()
            .map(|(key, value)| (key.clone(), Attr::Str(value.clone())))
            .collect();
        {
            let mut tree = entity.tree.write().expect("generic tree lock");
            set_tree_int(&mut tree, "currentStage", stage);
            if let Some((_, slot)) = tree
                .iter_mut()
                .find(|(key, _)| key == "wildcards")
            {
                *slot = Attr::Tree(wildcard_tree.clone());
            } else {
                tree.push(("wildcards".to_string(), Attr::Tree(wildcard_tree.clone())));
            }
        }
        entity.rebuild_data();
        let packet = packets::entity_attribute_update(
            entity.entity_id,
            vec![
                (
                    "currentStage".to_string(),
                    Some(treeattr::encode_attribute(&Attr::Int(stage))),
                ),
                (
                    "wildcards".to_string(),
                    Some(treeattr::encode_attribute(&Attr::Tree(wildcard_tree))),
                ),
            ],
        );
        let frame: Arc<[u8]> = packets::frame(&packet, self.compress).into();
        self.world
            .broadcast_around(entity.position(), 96.0, frame, None);
        true
    }

    /// Start the vanilla two-second `launch` animation. The boat spawns when
    /// the animation completes, not on the same tick as the last stage.
    pub fn start_boat_launch(&self, entity_id: i64, player: &PlayerHandle) -> bool {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if entity.def.class != "EntityBoatConstruction" {
            return false;
        }
        *entity.boat_launch.lock().expect("boat launch lock") = Some(BoatLaunch {
            started: Instant::now(),
            player_name: player.name.clone(),
            player_uid: player.uid.clone(),
        });
        let payload = crate::mobs::animation_payload(
            entity_id,
            &[(crate::mobs::animation_crc("launch"), 1024)],
        );
        let frame: Arc<[u8]> = packets::frame(
            &packets::custom_packet(1, 0, payload),
            self.compress,
        )
        .into();
        self.world
            .broadcast_around(entity.position(), 96.0, frame, None);
        true
    }

    fn finish_boat_launch(&self, entity: &Arc<GenericEntity>, launch: &BoatLaunch) {
        let Some((_, wildcards)) = self.boat_construction_state(entity.entity_id) else {
            return;
        };
        self.set_boat_construction_state(entity.entity_id, 0, &wildcards);
        let wood = wildcards
            .get("wood")
            .cloned()
            .unwrap_or_else(|| "oak".to_string());
        let code = format!("boat-sailed-{wood}");
        let position = entity.position();
        // The `launch` animation translates the root `ORIGINBoat` by -108/16
        // blocks along model X. With the construction's root 180-degree
        // rotation and `Pos.Yaw`, that is world `(-sin(yaw), -cos(yaw))`.
        let dx = -f64::from(position.yaw.sin());
        let dz = -f64::from(position.yaw.cos());
        // The final keyframe is 6.75 blocks out, 10% further when the site
        // faces exactly east or west.
        let mut distance = 6.75;
        let yaw_degrees = position.yaw.to_degrees().abs() as i32;
        if yaw_degrees == 90 || yaw_degrees == 270 {
            distance *= 1.1;
        }
        let spawn_position = Position {
            x: position.x + dx * distance,
            y: position.y + 0.5,
            z: position.z + dz * distance,
            yaw: position.yaw,
            pitch: 0.0,
        };
        let Some(spawn) = self.spawn(&code, spawn_position, None) else {
            return;
        };
        self.set_created_by(spawn.entity_id, &launch.player_name, &launch.player_uid);
        {
            let entities = self.entities.read().expect("generic entities lock");
            if let Some(boat) = entities.get(&spawn.entity_id) {
                // `Pos.Motion.Add(offset.X / 50, 0, offset.Z / 50)`; motion is
                // per 1/60 s, so the world velocity is 1.2 * offset.
                boat.set_motion((dx * distance * 1.2, 0.0, dz * distance * 1.2));
                boat.rebuild_data();
            }
        }
        if let Some(frame) = self.spawn_frame(spawn.entity_id) {
            self.world
                .broadcast_around(spawn.position, 96.0, frame, None);
        }
    }

    fn set_created_by(&self, entity_id: i64, name: &str, uid: &str) {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return;
        };
        {
            let mut tree = entity.tree.write().expect("generic tree lock");
            set_tree_string(&mut tree, "createdByPlayername", name);
            set_tree_string(&mut tree, "createdByPlayerUID", uid);
        }
        entity.rebuild_data();
    }

    /// Cycle the sail position (0 furled, 1 half, 2 full). Sailed boats only.
    pub fn toggle_boat_sail(&self, entity_id: i64, state: &ServerState) -> bool {
        let Some(entity) = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()
        else {
            return false;
        };
        if entity.def.class != "EntityBoat" || entity.def.code.contains("raft") {
            return false;
        }
        let Some(value) = cycle_sail(&entity) else {
            return false;
        };
        entity.rebuild_data();
        tracing::info!("boat {} sail position {}", entity_id, value);
        let packet = packets::entity_attribute_update(
            entity_id,
            vec![(
                "sailPosition".to_string(),
                Some(treeattr::encode_attribute(&Attr::Int(value))),
            )],
        );
        let frame: Arc<[u8]> = packets::frame(&packet, self.compress).into();
        self.world
            .broadcast_around(entity.position(), 96.0, frame, None);
        true
    }

    fn broadcast_seatdata(&self, entity: &Arc<GenericEntity>, state: &ServerState) {
        let _ = state;
        let seats = self.seat_infos(entity);
        let seat_ids: Vec<&str> = seats.iter().map(|seat| seat.seat_id.as_str()).collect();
        let occupants = self
            .mounted_boats
            .lock()
            .expect("mounted boats lock")
            .get(&entity.entity_id)
            .cloned()
            .unwrap_or_default();
        self.broadcast_seatdata_with(entity, &seat_ids, &occupants);
    }

    fn broadcast_seatdata_with(
        &self,
        entity: &Arc<GenericEntity>,
        seats: &[&str],
        occupants: &[MountedBoat],
    ) {
        let mut seat_tree = Tree::new();
        for (index, seat) in seats.iter().enumerate() {
            let passenger = occupants
                .iter()
                .find(|mount| mount.seat_index == index)
                .and_then(|mount| {
                    self.world
                        .player(mount.client_id)
                        .map(|player| player.entity_id)
                })
                .unwrap_or(0);
            seat_tree.push((
                format!("s{index}"),
                Attr::Tree(vec![
                    ("passenger".to_string(), Attr::Long(passenger)),
                    ("seatid".to_string(), Attr::Str((*seat).to_string())),
                ]),
            ));
        }
        {
            let mut tree = entity.tree.write().expect("generic tree lock");
            tree.retain(|(key, _)| key != "seatdata");
            tree.push(("seatdata".to_string(), Attr::Tree(seat_tree.clone())));
        }
        entity.rebuild_data();
        let packet = packets::entity_attribute_update(
            entity.entity_id,
            vec![(
                "seatdata".to_string(),
                Some(treeattr::encode_attribute(&Attr::Tree(seat_tree))),
            )],
        );
        let frame: Arc<[u8]> = packets::frame(&packet, self.compress).into();
        self.world
            .broadcast_around(entity.position(), 96.0, frame, None);
    }

    /// Spawn a supported non-mob entity. Falling blocks accept an optional
    /// block code; boats/elevators ignore it.
    pub fn spawn(
        &self,
        code: &str,
        position: Position,
        block_code: Option<&str>,
    ) -> Option<GenericSpawn> {
        self.spawn_with_impact(code, position, block_code, 1.0)
    }

    /// Cave-in blocks carry the unstable-rock `impactDamageMul` and crush
    /// entities when they land (`EntityBlockFalling.OnFallToGround`).
    pub fn spawn_with_impact(
        &self,
        code: &str,
        position: Position,
        block_code: Option<&str>,
        impact_damage_mul: f32,
    ) -> Option<GenericSpawn> {
        self.spawn_with_options(code, position, block_code, impact_damage_mul, false)
    }

    pub fn spawn_with_options(
        &self,
        code: &str,
        position: Position,
        block_code: Option<&str>,
        impact_damage_mul: f32,
        can_fall_sideways: bool,
    ) -> Option<GenericSpawn> {
        self.spawn_inner(
            code,
            position,
            block_code,
            impact_damage_mul,
            can_fall_sideways,
            None,
            None,
        )
    }

    /// `BlockEntityCoalPile.TryPartialCollapse`: a falling coal pile that
    /// carries `pile` and does not remove the block at `initial_pos`
    /// (`DoRemoveBlock = false`).
    pub fn spawn_falling_pile(
        &self,
        position: Position,
        block_code: &str,
        initial_pos: (i32, i32, i32),
        pile: FallingPile,
    ) -> Option<GenericSpawn> {
        self.spawn_inner(
            "blockfalling",
            position,
            Some(block_code),
            0.0,
            true,
            Some(initial_pos),
            Some(pile),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_inner(
        &self,
        code: &str,
        position: Position,
        block_code: Option<&str>,
        impact_damage_mul: f32,
        can_fall_sideways: bool,
        initial_pos: Option<(i32, i32, i32)>,
        pile: Option<FallingPile>,
    ) -> Option<GenericSpawn> {
        let assets = self.assets.as_deref()?;
        let def = GenericDefinition::from_assets(assets, code)?;
        let block_code = if def.class == "EntityBlockfalling" {
            let code = block_code
                .map(str::to_string)
                .or_else(|| {
                    assets
                        .block_by_code("rock-granite")
                        .and_then(|block| block.code.clone())
                })
                .or_else(|| {
                    assets
                        .blocks()
                        .find(|block| (block.block_id.unwrap_or(0)) > 0)
                        .and_then(|block| block.code.clone())
                })?;
            assets.block_by_code(&code)?;
            Some(code)
        } else {
            None
        };
        let entity_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let tree = default_tree(&def, block_code.as_deref());
        let initial_pos = initial_pos.unwrap_or((
            position.x.floor() as i32,
            position.y.floor() as i32,
            position.z.floor() as i32,
        ));
        let data = build_data(
            entity_id,
            &def,
            position,
            (0.0, 0.0, 0.0),
            &tree,
            block_code.as_deref(),
            initial_pos,
        );
        let data: Arc<[u8]> = data.into();
        let entity = Arc::new(GenericEntity {
            entity_id,
            def: def.clone(),
            position: RwLock::new(position),
            motion: RwLock::new((0.0, 0.0, 0.0)),
            tree: RwLock::new(tree),
            data: RwLock::new(Arc::clone(&data)),
            block_code,
            initial_pos,
            impact_damage_mul: impact_damage_mul.max(0.0),
            can_fall_sideways,
            last_fall_direction: std::sync::atomic::AtomicUsize::new(usize::MAX),
            fall_hops: std::sync::atomic::AtomicI32::new(0),
            mount_controls: std::sync::atomic::AtomicI32::new(0),
            boat_forward_speed: Mutex::new(0.0),
            boat_angular_velocity: Mutex::new(0.0),
            boat_launch: Mutex::new(None),
            raw: None,
            raw_tree_offset: None,
            raw_tree_len: None,
            raw_attributes: None,
            pile: Mutex::new(pile),
        });
        let spawn_frame: Arc<[u8]> = packets::frame(
            &packets::entity_spawn(vec![proto::Entity {
                entity_type: Some(def.code.clone()),
                entity_id: Some(entity_id),
                simulation_range: Some(SIMULATION_RANGE),
                data: Some(data.to_vec()),
            }]),
            self.compress,
        )
        .into();
        self.entities
            .write()
            .expect("generic entities lock")
            .insert(entity_id, entity);
        Some(GenericSpawn {
            entity_id,
            position,
            spawn_frame,
        })
    }

    pub fn remove(&self, entity_id: i64) -> Option<Position> {
        self.entities
            .write()
            .expect("generic entities lock")
            .remove(&entity_id)
            .map(|entity| entity.position())
    }

    pub fn nearby_spawn_frame(&self, position: Position, radius: f64) -> Option<Arc<[u8]>> {
        let radius_sq = radius * radius;
        let entities: Vec<proto::Entity> = self
            .entities
            .read()
            .expect("generic entities lock")
            .values()
            .filter_map(|entity| {
                let p = entity.position();
                let dx = p.x - position.x;
                let dy = p.y - position.y;
                let dz = p.z - position.z;
                (dx * dx + dy * dy + dz * dz <= radius_sq).then(|| proto::Entity {
                    entity_type: Some(entity.def.code.clone()),
                    entity_id: Some(entity.entity_id),
                    simulation_range: Some(SIMULATION_RANGE),
                    data: Some(entity.data.read().expect("generic data lock").to_vec()),
                })
            })
            .collect();
        if entities.is_empty() {
            return None;
        }
        Some(packets::frame(&packets::entity_spawn(entities), self.compress).into())
    }

    pub fn network_snapshots(&self) -> Vec<crate::positions::EntitySnapshot> {
        self.entities
            .read()
            .expect("generic entities lock")
            .values()
            .map(|entity| crate::positions::EntitySnapshot {
                entity_id: entity.entity_id,
                position: entity.position(),
                range: crate::positions::TRACKING_RANGE,
                kind: crate::positions::EntityKind::Generic,
                spawn_already_broadcast: false,
            })
            .collect()
    }

    pub fn spawn_frame(&self, entity_id: i64) -> Option<Arc<[u8]>> {
        let entity = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()?;
        let spawn = proto::Entity {
            entity_type: Some(entity.def.code.clone()),
            entity_id: Some(entity.entity_id),
            simulation_range: Some(SIMULATION_RANGE),
            data: Some(entity.data.read().expect("generic data lock").to_vec()),
        };
        Some(packets::frame(&packets::entity_spawn(vec![spawn]), self.compress).into())
    }

    pub fn position_payload(&self, entity_id: i64, tick: i32) -> Option<Arc<[u8]>> {
        let entity = self
            .entities
            .read()
            .expect("generic entities lock")
            .get(&entity_id)
            .cloned()?;
        let position = entity.position();
        let motion = entity.motion();
        let extra = packets::PositionExtra {
            body_yaw: (position.yaw * 1024.0) as i32,
            head_yaw: (position.yaw * 1024.0) as i32,
            head_pitch: (position.pitch * 1024.0) as i32,
            motion_x: (motion.0 * POSITION_SCALE) as i64,
            motion_y: (motion.1 * POSITION_SCALE) as i64,
            motion_z: (motion.2 * POSITION_SCALE) as i64,
            mount_controls: entity.mount_controls.load(Ordering::Relaxed),
            ..Default::default()
        };
        let moving = motion.0 * motion.0 + motion.2 * motion.2 > 0.0001;
        Some(
            packets::position_entry_payload(
                entity_id,
                (position.x * POSITION_SCALE) as i64,
                (position.y * POSITION_SCALE) as i64,
                (position.z * POSITION_SCALE) as i64,
                (position.yaw * 1024.0) as i32,
                (position.pitch * 1024.0) as i32,
                tick,
                i32::from(moving),
                &extra,
            )
            .into(),
        )
    }

    /// Live simulated entities carrying `ellipsoidalrepulseagents` (sailed
    /// boats), for the mob repulsion pass.
    pub fn ellipsoid_repulsers(&self) -> Vec<EllipsoidRepulser> {
        self.entities
            .read()
            .expect("generic entities lock")
            .values()
            .filter(|entity| entity.raw.is_none())
            .filter_map(|entity| {
                let config = entity.def.ellipsoid_repulse?;
                Some(EllipsoidRepulser {
                    entity_id: entity.entity_id,
                    position: *entity.position.read().expect("generic position lock"),
                    config,
                    size: entity.def.hitbox_x * entity.def.hitbox_y,
                })
            })
            .collect()
    }

    pub fn step(&self, dt: f64) -> GenericStep {
        let mut result = GenericStep {
            moved: Vec::new(),
            despawned: Vec::new(),
            block_edits: Vec::new(),
            impacts: Vec::new(),
            pile_landings: Vec::new(),
            falling_drops: Vec::new(),
        };
        let entities: Vec<Arc<GenericEntity>> = self
            .entities
            .read()
            .expect("generic entities lock")
            .values()
            .cloned()
            .collect();
        if entities.is_empty() {
            return result;
        }
        let collision = Collision::from_parts(
            &self.world,
            self.assets.as_deref(),
            self.flat,
            self.replay,
            self.ground_y,
            collision::surface_block(self.assets.as_deref()),
        );
        for entity in entities {
            if entity.raw.is_some() {
                // Opaque entities are persisted for the client/save but not
                // simulated until their class gets a dedicated manager.
                continue;
            }
            if entity.def.class == "EntityBoatConstruction" {
                let elapsed = {
                    let launch = entity.boat_launch.lock().expect("boat launch lock");
                    launch.as_ref().map(|launch| launch.started.elapsed())
                };
                if let Some(elapsed) = elapsed {
                    if elapsed < Duration::from_secs(2) {
                        continue;
                    }
                    let launch = entity
                        .boat_launch
                        .lock()
                        .expect("boat launch lock")
                        .take();
                    if let Some(launch) = launch {
                        self.finish_boat_launch(&entity, &launch);
                    }
                    continue;
                }
            }
            // Mounted boats/elevators are client-authoritative: the rider's
            // `UdpPacket{Id=3}` position drives them. Server-side movement
            // would otherwise overwrite every client update between packets.
            if entity.def.class == "EntityBoat"
                && self
                    .mounted_boats
                    .lock()
                    .expect("mounted boats lock")
                    .contains_key(&entity.entity_id)
                && self.client_mount_position_fresh(entity.entity_id)
            {
                continue;
            }
            if entity.def.class == "EntityElevator" && self.client_mount_position_fresh(entity.entity_id) {
                continue;
            }
            if entity.def.class == "EntityElevator" {
                self.step_elevator(&entity, dt, &mut result);
                continue;
            }
            let previous = entity.position();
            let (mut vx, mut vy, mut vz) = entity.motion();
            let mut desired = previous;
            let mounted_boat = self
                .mounted_boats
                .lock()
                .expect("mounted boats lock")
                .get(&entity.entity_id)
                .cloned()
                .unwrap_or_default();
            let swimming = self.in_water(previous);
            if entity.def.class == "EntityBoat" {
                let seats = self.seat_infos(&entity);
                let controller = first_controller(&mounted_boat, &seats);
                let mut target_forward = 0.0;
                let mut target_angular = 0.0;
                let mut forward_key = 0;
                let sail = {
                    let tree = entity.tree.read().expect("generic tree lock");
                    tree_int(&tree, "sailPosition").unwrap_or(0)
                };
                // Vanilla `SeatsToMotion` uses a fixed 1/30 s physics frame
                // and `Pos.Motion` is expressed in blocks per 1/60 s, so a
                // per-frame contribution `x` becomes `2 * x` blocks/second.
                let speed = entity.def.speed_multiplier;
                if let Some(mount) = &controller {
                    if let Some(player) = self.world.player(mount.client_id) {
                        let has_paddle = !entity.def.requires_paddling_tool
                            || player_has_paddling_tool(self.assets.as_deref(), player.as_ref());
                        if has_paddle {
                            forward_key = i32::from(player.move_key(0))
                                - i32::from(player.move_key(1));
                            let turn = i32::from(player.move_key(2))
                                - i32::from(player.move_key(3));
                            let mut row = forward_key as f64;
                            if entity.def.requires_paddling_tool {
                                // `GameMath.AngleRadDistance(Pos.Yaw,
                                // seat.Passenger.Pos.Yaw) > PI/2` reverses the
                                // oar stroke.
                                let mut diff = (previous.yaw - player.position().yaw)
                                    .rem_euclid(std::f32::consts::TAU);
                                if diff > std::f32::consts::PI {
                                    diff = std::f32::consts::TAU - diff;
                                }
                                if diff > std::f32::consts::FRAC_PI_2 {
                                    row = -row;
                                }
                            }
                            if entity.def.unfurl_sails && sail > 0 {
                                // The sail drives the boat even with the oars
                                // shipped (`linearMotion += sail * 1.5 * dt`).
                                target_forward += sail as f64 * 1.5 * 2.0 * speed;
                            }
                            if row != 0.0 {
                                let strength = if entity.def.unfurl_sails {
                                    if sail == 0 {
                                        0.4
                                    } else {
                                        0.0
                                    }
                                } else {
                                    2.0
                                };
                                target_forward += row * strength * 2.0 * speed;
                            }
                            if turn != 0 {
                                target_angular += turn as f64 * speed / 30.0;
                            }
                        }
                    }
                }
                if !swimming {
                    // Vanilla only nudges a grounded boat when an oar is
                    // actually being pulled; a sailed boat with the sail up
                    // does not move over land at all.
                    if (entity.def.unfurl_sails && sail > 0) || forward_key == 0 {
                        target_forward = 0.0;
                        target_angular = 0.0;
                    } else {
                        target_forward *= 0.5;
                        target_angular *= 0.5;
                    }
                }
                let blend = dt.clamp(0.0, 0.5);
                let mut forward_speed = entity
                    .boat_forward_speed
                    .lock()
                    .expect("boat forward speed lock");
                *forward_speed += (target_forward - *forward_speed) * blend;
                let mut angular = entity
                    .boat_angular_velocity
                    .lock()
                    .expect("boat angular velocity lock");
                *angular += (target_angular - *angular) * blend;
                let yaw = previous.yaw + (*angular * dt * 30.0) as f32;
                desired.yaw = yaw;
                vx = (yaw as f64).sin() * *forward_speed;
                vz = (yaw as f64).cos() * *forward_speed;
            }
            if entity.def.class == "EntityBoat" && swimming {
                // Vanilla boats float with their bottom slightly submerged.
                if let Some(surface) = self.water_surface(previous) {
                    let target = surface - entity.def.swimming_offset_y;
                    desired.y = previous.y + (target - previous.y) * (dt * 8.0).min(1.0);
                }
                vy = 0.0;
                vx *= 0.98;
                vz *= 0.98;
            } else {
                vy = (vy - GRAVITY * dt).max(-TERMINAL_VELOCITY);
                desired.y = previous.y + vy * dt;
                if !mounted_boat.is_empty() {
                    vx *= 0.85;
                    vz *= 0.85;
                }
            }
            desired.x = previous.x + vx * dt;
            desired.z = previous.z + vz * dt;
            let (mut next, _) = collision.resolve_box(
                previous,
                desired,
                entity.def.hitbox_x.max(0.25) * 0.5,
                0.0,
                entity.def.hitbox_y.max(0.25),
            );
            next.yaw = desired.yaw;
            let landed = vy <= 0.0 && next.y > desired.y + 1e-6;
            let impact_speed = vy.abs();
            if landed {
                vy = 0.0;
                vx = 0.0;
                vz = 0.0;
            }
            let moved = (next.x - previous.x).abs() > 1e-4
                || (next.y - previous.y).abs() > 1e-4
                || (next.z - previous.z).abs() > 1e-4;
            entity.set_motion((vx, vy, vz));
            if moved {
                entity.set_position(next);
                entity.rebuild_data();
                result
                    .moved
                    .push((entity.entity_id, previous, next, (vx, vy, vz)));
            }
            if next.y < -64.0 {
                self.entities
                    .write()
                    .expect("generic entities lock")
                    .remove(&entity.entity_id);
                result.despawned.push((entity.entity_id, next));
                continue;
            }
            if entity.def.class == "EntityBlockfalling" && landed {
                let falling_pos = (
                    next.x.floor() as i32,
                    next.y.floor() as i32,
                    next.z.floor() as i32,
                );
                let pile = entity.pile.lock().expect("falling pile lock").clone();
                if let Some(pile) = pile.as_ref() {
                    // `BlockCoalPile.CanAcceptFallOnto`: another coal pile
                    // takes the falling one in (`OnFallOnto` -> `MergeWith`).
                    if self.is_coal_pile_block(falling_pos) {
                        result.pile_landings.push(PileLanding {
                            pos: falling_pos,
                            kind: PileLandingKind::Merge,
                            pile: pile.clone(),
                        });
                        self.entities
                            .write()
                            .expect("generic entities lock")
                            .remove(&entity.entity_id);
                        result.despawned.push((entity.entity_id, next));
                        continue;
                    }
                }
                if entity.can_fall_sideways {
                    if let Some((dx, dz)) = self.falling_side_direction(&entity, falling_pos) {
                        next.x += f64::from(dx);
                        next.z += f64::from(dz);
                        entity.set_position(next);
                        entity.rebuild_data();
                        result
                            .moved
                            .push((entity.entity_id, previous, next, (0.0, 0.0, 0.0)));
                        continue;
                    }
                }
                let current = crate::blocks::effective_block_for(
                    &self.world,
                    self.assets.as_deref(),
                    self.flat,
                    self.ground_y,
                    falling_pos,
                );
                let current_replaceable = if current == 0 {
                    9999
                } else {
                    self.assets
                        .as_deref()
                        .and_then(|assets| assets.block(current))
                        .and_then(|block| block.replacable)
                        .unwrap_or(0)
                };
                if current != 0 && current_replaceable < 6000 {
                    let hops = entity.fall_hops.load(Ordering::Relaxed);
                    if hops < 3 {
                        next.y += f64::from(hops + 1);
                        entity.fall_hops.store(hops + 1, Ordering::Relaxed);
                        entity.set_position(next);
                        entity.rebuild_data();
                        result
                            .moved
                            .push((entity.entity_id, previous, next, (0.0, 0.0, 0.0)));
                        continue;
                    }
                }
                let mut placed_pos = None;
                let mut falling_block_id = None;
                if let (Some(block_code), Some(assets)) =
                    (entity.block_code.as_deref(), self.assets.as_deref())
                {
                    if let Some(block_id) = assets
                        .block_by_code(block_code)
                        .and_then(|block| block.block_id)
                        .filter(|id| *id > 0)
                    {
                        falling_block_id = Some(block_id);
                        let pos = (
                            next.x.floor() as i32,
                            next.y.floor() as i32,
                            next.z.floor() as i32,
                        );
                        let current = crate::blocks::effective_block_for(
                            &self.world,
                            self.assets.as_deref(),
                            self.flat,
                            self.ground_y,
                            pos,
                        );
                        // Vanilla replaces air and any block whose
                        // `Replaceable` is at least 6000 (plants, snow
                        // layers), but not a solid block under its feet.
                        let replaceable = if current == 0 {
                            9999
                        } else {
                            assets
                                .block(current)
                                .and_then(|block| block.replacable)
                                .unwrap_or(0)
                        };
                        if replaceable >= 6000 {
                            self.world.set_block(pos, block_id);
                            result.block_edits.push((pos, block_id));
                            placed_pos = Some(pos);
                            if let Some(pile) = pile.clone() {
                                result.pile_landings.push(PileLanding {
                                    pos,
                                    kind: PileLandingKind::Placed,
                                    pile,
                                });
                            }
                        }
                    }
                }
                if placed_pos.is_none() {
                    if let Some(block_id) = falling_block_id {
                        result.falling_drops.push((falling_pos, block_id));
                    }
                    if let Some(pile) = pile {
                        result.pile_landings.push(PileLanding {
                            pos: falling_pos,
                            kind: PileLandingKind::Drop,
                            pile,
                        });
                    }
                }
                let impact_pos = placed_pos.unwrap_or((
                    next.x.floor() as i32,
                    next.y.floor() as i32,
                    next.z.floor() as i32,
                ));
                if entity.impact_damage_mul > 0.0 && impact_speed > 0.0 {
                    // Vanilla `18 * |motionY| * impactDamageMul`.
                    let damage = 18.0 * impact_speed as f32 * entity.impact_damage_mul;
                    if damage > 0.0 {
                        result.impacts.push((impact_pos, damage));
                    }
                }
                self.entities
                    .write()
                    .expect("generic entities lock")
                    .remove(&entity.entity_id);
                result.despawned.push((entity.entity_id, next));
            }
        }
        result
    }

    fn is_coal_pile_block(&self, pos: (i32, i32, i32)) -> bool {
        let block = crate::blocks::effective_block_for(
            &self.world,
            self.assets.as_deref(),
            self.flat,
            self.ground_y,
            pos,
        );
        block != 0
            && self
                .assets
                .as_deref()
                .and_then(|assets| assets.block(block))
                .is_some_and(|block| block.blockclass.as_deref() == Some("BlockCoalPile"))
    }

    fn in_water(&self, position: Position) -> bool {
        let block = crate::blocks::effective_block_for(
            &self.world,
            self.assets.as_deref(),
            self.flat,
            self.ground_y,
            (
                position.x.floor() as i32,
                position.y.floor() as i32,
                position.z.floor() as i32,
            ),
        );
        self.assets
            .as_ref()
            .and_then(|assets| assets.block(block))
            .and_then(|block| block.code.clone())
            .is_some_and(|code| code.starts_with("water"))
    }

    fn water_surface(&self, position: Position) -> Option<f64> {
        let x = position.x.floor() as i32;
        let z = position.z.floor() as i32;
        let y = position.y.floor() as i32;
        let mut surface = None;
        for by in (y - 4)..=(y + 2) {
            let here = crate::blocks::effective_block_for(
                &self.world,
                self.assets.as_deref(),
                self.flat,
                self.ground_y,
                (x, by, z),
            );
            let above = crate::blocks::effective_block_for(
                &self.world,
                self.assets.as_deref(),
                self.flat,
                self.ground_y,
                (x, by + 1, z),
            );
            let here_water = self
                .assets
                .as_ref()
                .and_then(|assets| assets.block(here))
                .and_then(|block| block.code.clone())
                .is_some_and(|code| code.starts_with("water"));
            let above_water = self
                .assets
                .as_ref()
                .and_then(|assets| assets.block(above))
                .and_then(|block| block.code.clone())
                .is_some_and(|code| code.starts_with("water"));
            if here_water && !above_water {
                surface = Some((by + 1) as f64);
            }
        }
        surface
    }

    /// Live generic entities in the shape used by the vanilla save writer.
    pub fn save_entities(
        &self,
    ) -> Vec<(
        i64,
        String,
        String,
        Position,
        (f64, f64, f64),
        Vec<u8>,
        Option<String>,
        (i32, i32, i32),
    )> {
        self.entities
            .read()
            .expect("generic entities lock")
            .values()
            .filter(|entity| entity.raw.is_none())
            .map(|entity| {
                (
                    entity.entity_id,
                    entity.def.class.clone(),
                    entity.def.code.clone(),
                    entity.position(),
                    entity.motion(),
                    treeattr::encode(&entity.tree.read().expect("generic tree lock")),
                    entity.block_code.clone(),
                    entity.initial_pos,
                )
            })
            .collect()
    }

    /// Opaque entities written back byte-for-byte into the vanilla save.
    pub fn save_raw_entities(&self) -> Vec<(i64, Vec<u8>)> {
        self.entities
            .read()
            .expect("generic entities lock")
            .values()
            .filter_map(|entity| {
                entity
                    .raw
                    .as_ref()
                    .map(|raw| (entity.entity_id, raw.to_vec()))
            })
            .collect()
    }

    pub fn entity_classes(&self) -> std::collections::HashSet<String> {
        self.entities
            .read()
            .expect("generic entities lock")
            .values()
            .filter(|entity| entity.raw.is_none())
            .map(|entity| entity.def.class.clone())
            .collect()
    }

    /// Source save ids of opaque entities. They are removed individually from
    /// source chunks, never class-wide, so unrelated entities of the same
    /// class remain untouched.
    pub fn raw_entity_ids(&self) -> std::collections::HashSet<i64> {
        self.entities
            .read()
            .expect("generic entities lock")
            .values()
            .filter_map(|entity| entity.raw.as_ref().map(|_| entity.entity_id))
            .collect()
    }

    /// Snapshot generic entities for the `.vcdbs` state.
    pub fn snapshot(&self) -> Vec<SavedGenericEntity> {
        self.entities
            .read()
            .expect("generic entities lock")
            .values()
            .map(|entity| {
                let tree = entity.tree.read().expect("generic tree lock");
                SavedGenericEntity {
                    code: entity.def.code.clone(),
                    class_name: Some(entity.def.class.clone()),
                    entity_id: Some(entity.entity_id),
                    position: entity.position(),
                    motion: {
                        let motion = entity.motion();
                        [motion.0, motion.1, motion.2]
                    },
                    attributes: entity
                        .raw_attributes
                        .as_ref()
                        .map(|attributes| attributes.to_vec())
                        .or_else(|| (!tree.is_empty()).then(|| treeattr::encode(&tree))),
                    block_code: entity.block_code.clone(),
                    initial_pos: Some(entity.initial_pos),
                    impact_damage_mul: entity.impact_damage_mul,
                    can_fall_sideways: entity.can_fall_sideways,
                    raw: entity.raw.as_ref().map(|raw| raw.to_vec()),
                    tree_offset: entity.raw_tree_offset,
                    tree_len: entity.raw_tree_len,
                }
            })
            .collect()
    }

    /// Restore generic entities from the `.vcdbs` state.
    pub fn restore(&self, saved: &[SavedGenericEntity]) {
        let mut used: std::collections::HashSet<i64> = self
            .entities
            .read()
            .expect("generic entities lock")
            .keys()
            .copied()
            .collect();
        let mut restored = 0usize;
        for entry in saved {
            if !entry.position.x.is_finite()
                || !entry.position.y.is_finite()
                || !entry.position.z.is_finite()
            {
                continue;
            }
            let Some(raw_save) = entry.raw.as_ref() else {
                let Some(assets) = self.assets.as_deref() else {
                    continue;
                };
                let Some(def) = GenericDefinition::from_assets(assets, &entry.code) else {
                    continue;
                };
                let tree = entry
                    .attributes
                    .as_deref()
                    .and_then(|data| treeattr::decode(data).ok().map(|(tree, _)| tree))
                    .unwrap_or_else(|| default_tree(&def, entry.block_code.as_deref()));
                let mut entity_id = self.next_id.fetch_add(1, Ordering::Relaxed);
                while used.contains(&entity_id) {
                    entity_id = self.next_id.fetch_add(1, Ordering::Relaxed);
                }
                used.insert(entity_id);
                let initial_pos = entry.initial_pos.unwrap_or((
                    entry.position.x.floor() as i32,
                    entry.position.y.floor() as i32,
                    entry.position.z.floor() as i32,
                ));
                let motion = (
                    entry.motion[0].clamp(-64.0, 64.0),
                    entry.motion[1].clamp(-64.0, 64.0),
                    entry.motion[2].clamp(-64.0, 64.0),
                );
                let data: Arc<[u8]> = build_data(
                    entity_id,
                    &def,
                    entry.position,
                    motion,
                    &tree,
                    entry.block_code.as_deref(),
                    initial_pos,
                )
                .into();
                let entity = Arc::new(GenericEntity {
                    entity_id,
                    def,
                    position: RwLock::new(entry.position),
                    motion: RwLock::new(motion),
                    tree: RwLock::new(tree),
                    data: RwLock::new(data),
                    block_code: entry.block_code.clone(),
                    initial_pos,
                    impact_damage_mul: entry.impact_damage_mul,
                    can_fall_sideways: entry.can_fall_sideways,
                    last_fall_direction: std::sync::atomic::AtomicUsize::new(usize::MAX),
                    fall_hops: std::sync::atomic::AtomicI32::new(0),
                    mount_controls: std::sync::atomic::AtomicI32::new(0),
                    boat_forward_speed: Mutex::new(0.0),
                    boat_angular_velocity: Mutex::new(0.0),
                    boat_launch: Mutex::new(None),
                    raw: None,
                    raw_tree_offset: None,
                    raw_tree_len: None,
                    raw_attributes: None,
                    pile: Mutex::new(None),
                });
                self.entities
                    .write()
                    .expect("generic entities lock")
                    .insert(entity_id, entity);
                restored += 1;
                continue;
            };

            let mut raw = raw_save.clone();
            let (computed_offset, computed_len) = raw_tree_offsets(&raw).unwrap_or((0, 0));
            let tree_offset = entry.tree_offset.unwrap_or(computed_offset);
            let tree_len = entry.tree_len.unwrap_or(computed_len);
            let mut entity_id = entry
                .entity_id
                .unwrap_or_else(|| self.next_id.fetch_add(1, Ordering::Relaxed));
            if used.contains(&entity_id) {
                entity_id = self.next_id.fetch_add(1, Ordering::Relaxed);
                while used.contains(&entity_id) {
                    entity_id = self.next_id.fetch_add(1, Ordering::Relaxed);
                }
                if tree_offset >= 8 {
                    patch_raw_entity_id(&mut raw, tree_offset, entity_id);
                }
            }
            used.insert(entity_id);
            let def = self
                .assets
                .as_deref()
                .and_then(|assets| GenericDefinition::from_assets_any(assets, &entry.code))
                .unwrap_or_else(|| {
                    GenericDefinition::opaque(&entry.code, entry.class_name.as_deref())
                });
            let data_offset = tree_offset.saturating_sub(8);
            let data = raw_client_data(
                &raw,
                data_offset,
                tree_offset,
                tree_len,
                entry.attributes.as_deref(),
            )
            .unwrap_or_else(|| {
                tracing::warn!(
                    "opaque entity {} ({}) has an unreadable save blob; sending it unchanged",
                    entity_id,
                    entry.code
                );
                raw[data_offset.min(raw.len())..].to_vec()
            });
            let initial_pos = entry.initial_pos.unwrap_or((
                entry.position.x.floor() as i32,
                entry.position.y.floor() as i32,
                entry.position.z.floor() as i32,
            ));
            let entity = Arc::new(GenericEntity {
                entity_id,
                def,
                position: RwLock::new(entry.position),
                motion: RwLock::new((
                    entry.motion[0].clamp(-64.0, 64.0),
                    entry.motion[1].clamp(-64.0, 64.0),
                    entry.motion[2].clamp(-64.0, 64.0),
                )),
                tree: RwLock::new(Tree::new()),
                data: RwLock::new(data.into()),
                block_code: entry.block_code.clone(),
                initial_pos,
                impact_damage_mul: entry.impact_damage_mul,
                can_fall_sideways: entry.can_fall_sideways,
                last_fall_direction: std::sync::atomic::AtomicUsize::new(usize::MAX),
                fall_hops: std::sync::atomic::AtomicI32::new(0),
                mount_controls: std::sync::atomic::AtomicI32::new(0),
                boat_forward_speed: Mutex::new(0.0),
                boat_angular_velocity: Mutex::new(0.0),
                boat_launch: Mutex::new(None),
                raw: Some(raw.into()),
                raw_tree_offset: Some(tree_offset),
                raw_tree_len: Some(tree_len),
                raw_attributes: entry.attributes.clone().map(Arc::from),
                pile: Mutex::new(None),
            });
            self.entities
                .write()
                .expect("generic entities lock")
                .insert(entity_id, entity);
            restored += 1;
        }
        if restored > 0 {
            tracing::info!("restored {restored} generic entit(ies)");
        }
    }
}

fn falling_direction_order(entity_id: i64) -> [usize; 4] {
    let mut order = [0usize, 1, 2, 3];
    let mut state = entity_id as u64 ^ 0x9e37_79b9_7f4a_7c15;
    for index in (1..4).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let swap = (state % (index as u64 + 1)) as usize;
        order.swap(index, swap);
    }
    order
}

fn tree_string(tree: &Tree, key: &str) -> Option<String> {
    tree.iter().find_map(|(name, value)| {
        if name == key {
            if let Attr::Str(value) = value {
                return Some(value.clone());
            }
        }
        None
    })
}

fn tree_int(tree: &Tree, key: &str) -> Option<i32> {
    tree.iter().find_map(|(name, value)| {
        if name == key {
            if let Attr::Int(value) = value {
                return Some(*value);
            }
        }
        None
    })
}

fn tree_bool(tree: &Tree, key: &str) -> Option<bool> {
    tree.iter().find_map(|(name, value)| {
        if name == key {
            if let Attr::Bool(value) = value {
                return Some(*value);
            }
        }
        None
    })
}

fn set_tree_int(tree: &mut Tree, key: &str, value: i32) {
    if let Some((_, slot)) = tree.iter_mut().find(|(name, _)| name == key) {
        *slot = Attr::Int(value);
    } else {
        tree.push((key.to_string(), Attr::Int(value)));
    }
}

fn set_tree_bool(tree: &mut Tree, key: &str, value: bool) {
    if let Some((_, slot)) = tree.iter_mut().find(|(name, _)| name == key) {
        *slot = Attr::Bool(value);
    } else {
        tree.push((key.to_string(), Attr::Bool(value)));
    }
}

/// Read a .NET BinaryWriter 7-bit encoded string/array length.
pub(crate) fn read_7bit(data: &[u8], offset: &mut usize) -> Option<usize> {
    let mut value = 0usize;
    let mut shift = 0;
    loop {
        let byte = *data.get(*offset)?;
        *offset += 1;
        value |= ((byte & 0x7f) as usize) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift > 28 {
            return None;
        }
    }
}

/// Locate `(tree_offset, tree_len)` in a raw `EntitiesSerialized` blob.
pub(crate) fn raw_tree_offsets(raw: &[u8]) -> Option<(usize, usize)> {
    let mut offset = 0usize;
    for _ in 0..2 {
        let len = read_7bit(raw, &mut offset)?;
        offset = offset.checked_add(len)?;
    }
    offset = offset.checked_add(8)?; // entity id
    let (_, consumed) = treeattr::decode(raw.get(offset..)?).ok()?;
    Some((offset, consumed))
}

fn patch_raw_entity_id(raw: &mut [u8], tree_offset: usize, entity_id: i64) {
    if tree_offset < 8 {
        return;
    }
    let start = tree_offset - 8;
    if start + 8 <= raw.len() {
        raw[start..start + 8].copy_from_slice(&entity_id.to_le_bytes());
    }
}

/// Convert a saved entity (`Entity.ToBytes(writer, forClient: false)`,
/// starting at the entity id) into the client spawn layout
/// (`forClient: true`).
///
/// The save layout is `id, WatchedAttributes, Pos, PositionBeforeFalling,
/// Code, Attributes, AnimTree, <subclass tail>`; the client layout drops
/// `Attributes` and inserts `Tags` (32 bytes) and the mount controls int
/// after the anim tree. Sending the save layout makes the client read past
/// the end of the blob (`EndOfStreamException` in `Entity.FromBytes`).
/// `attributes` optionally replaces the watched-attribute tree.
pub(crate) fn raw_client_data(
    raw: &[u8],
    data_offset: usize,
    tree_offset: usize,
    tree_len: usize,
    attributes: Option<&[u8]>,
) -> Option<Vec<u8>> {
    if data_offset + 8 != tree_offset || tree_len == 0 {
        return None;
    }
    let tree_end = tree_offset.checked_add(tree_len)?;
    // EntityPos.ToBytes (3 doubles, 3 floats, stance int, 3 doubles) and
    // PositionBeforeFalling (3 doubles).
    let mut cursor = tree_end.checked_add(64 + 24)?;
    let code_len = read_7bit(raw, &mut cursor)?;
    cursor = cursor.checked_add(code_len)?;
    let code_end = cursor;
    let (_, attributes_len) = treeattr::decode(raw.get(cursor..)?).ok()?;
    cursor += attributes_len;
    let anim_start = cursor;
    let (_, anim_len) = treeattr::decode(raw.get(cursor..)?).ok()?;
    cursor += anim_len;
    if cursor > raw.len() {
        return None;
    }
    let tree = attributes.unwrap_or(&raw[tree_offset..tree_end]);
    let mut out = Vec::with_capacity(raw.len() - data_offset + 36);
    out.extend_from_slice(&raw[data_offset..tree_offset]);
    out.extend_from_slice(tree);
    out.extend_from_slice(&raw[tree_end..code_end]);
    out.extend_from_slice(&raw[anim_start..cursor]);
    // Tags (TagSetFast, 4 x ulong) and mount controls.
    out.extend_from_slice(&[0u8; 32]);
    out.extend_from_slice(&0i32.to_le_bytes());
    // Subclass tail, e.g. `EntityAgent.controls.ToBytes`.
    out.extend_from_slice(&raw[cursor..]);
    Some(out)
}

fn set_tree_string(tree: &mut Tree, key: &str, value: &str) {
    if let Some((_, slot)) = tree.iter_mut().find(|(name, _)| name == key) {
        *slot = Attr::Str(value.to_string());
    } else {
        tree.push((key.to_string(), Attr::Str(value.to_string())));
    }
}

fn player_has_paddling_tool(assets: Option<&AssetRegistry>, player: &PlayerHandle) -> bool {
    let Some(assets) = assets else {
        return false;
    };
    let inventory = player.inventory();
    let Some(stack) = inventory.active_stack() else {
        return false;
    };
    let Some(item) = assets.item(stack.item_id.unwrap_or(0)) else {
        return false;
    };
    item.attributes
        .as_deref()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|value| {
            value
                .get("paddlingTool")
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(false)
}

fn cycle_sail(entity: &GenericEntity) -> Option<i32> {
    let mut tree = entity.tree.write().expect("generic tree lock");
    let (_, Attr::Int(value)) = tree
        .iter_mut()
        .find(|(key, _)| key == "sailPosition")?
    else {
        return None;
    };
    *value = (*value + 1) % 3;
    Some(*value)
}

fn default_tree(def: &GenericDefinition, block_code: Option<&str>) -> Tree {
    let mut tree = Tree::new();
    tree.push(("entityDead".to_string(), Attr::Int(0)));
    match def.class.as_str() {
        "EntityBoat" => {
            tree.push(("sailPosition".to_string(), Attr::Int(0)));
            tree.push(("isMovingUp".to_string(), Attr::Bool(false)));
            tree.push(("isMovingDown".to_string(), Attr::Bool(false)));
            if !def.wearable_slots.is_empty() {
                tree.push((
                    "wearablesInv".to_string(),
                    Attr::Tree(vec![
                        (
                            "qslots".to_string(),
                            Attr::Int(def.wearable_slots.len() as i32),
                        ),
                        ("slots".to_string(), Attr::Tree(Vec::new())),
                    ]),
                ));
            }
        }
        "EntityBoatConstruction" => {
            tree.push(("currentStage".to_string(), Attr::Int(0)));
        }
        "EntityBlockfalling" => {
            tree.push(("canFallSideways".to_string(), Attr::Bool(false)));
            tree.push(("dustIntensity".to_string(), Attr::Float(1.0)));
            tree.push(("maxSpawnHeightForParticles".to_string(), Attr::Float(1.4)));
            let _ = block_code;
        }
        _ => {}
    }
    tree
}

/// `Entity.ToBytes(writer, forClient: true)` including class-specific tails.
fn build_data(
    entity_id: i64,
    def: &GenericDefinition,
    position: Position,
    motion: (f64, f64, f64),
    tree: &Tree,
    block_code: Option<&str>,
    initial_pos: (i32, i32, i32),
) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(&entity_id.to_le_bytes());
    out.extend_from_slice(&treeattr::encode(tree));
    // EntityPos.ToBytes
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    out.extend_from_slice(&0f32.to_le_bytes()); // roll
    out.extend_from_slice(&position.yaw.to_le_bytes());
    out.extend_from_slice(&position.pitch.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes()); // stance
    out.extend_from_slice(&motion.0.to_le_bytes());
    out.extend_from_slice(&motion.1.to_le_bytes());
    out.extend_from_slice(&motion.2.to_le_bytes());
    // PositionBeforeFalling
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    treeattr::write_dotnet_string(&mut out, &def.code);
    // Empty animation tree and TagSetFast (four ulongs).
    out.push(0);
    out.extend_from_slice(&[0u8; 32]);
    // Base Entity controlling controls.
    out.extend_from_slice(&0i32.to_le_bytes());
    if def.class == "EntityBlockfalling" {
        out.extend_from_slice(&initial_pos.0.to_le_bytes());
        out.extend_from_slice(&initial_pos.1.to_le_bytes());
        out.extend_from_slice(&initial_pos.2.to_le_bytes());
        treeattr::write_dotnet_string(&mut out, block_code.unwrap_or("rock-granite"));
        out.push(1); // blockEntityAttributes == null
        out.push(0); // DoRemoveBlock
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn registry() -> Arc<AssetRegistry> {
        Arc::new(
            AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| AssetRegistry::load(std::path::Path::new("data/serverassets.frame")))
                .expect("asset registry"),
        )
    }

    fn manager(tag: &str) -> (Arc<GenericEntityManager>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("vs-generic-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let world = Arc::new(World::load(&dir, false));
        let manager = Arc::new(GenericEntityManager::new(world, Some(registry()), &config));
        (manager, dir)
    }

    #[test]
    fn supported_classes_cover_vanilla_non_mob_entities() {
        let assets = registry();
        assert!(supports_code(Some(&assets), "boat-sailed-oak"));
        assert!(supports_code(Some(&assets), "elevator"));
        assert!(supports_code(Some(&assets), "blockfalling"));
        assert!(!supports_code(Some(&assets), "chicken-hen"));
        assert!(!supports_code(Some(&assets), "item"));
    }

    #[test]
    fn boat_definitions_read_the_vanilla_attributes() {
        let assets = registry();
        let sailed =
            GenericDefinition::from_assets(&assets, "boat-sailed-oak").expect("sailed boat");
        assert!((sailed.speed_multiplier - 1.2).abs() < 1e-9);
        assert!((sailed.swimming_offset_y - 1.0).abs() < 1e-9);
        assert!(sailed.unfurl_sails);
        assert!(!sailed.requires_paddling_tool);
        assert!(!sailed.right_click_pickup);
        assert_eq!(
            sailed.ellipsoid_repulse,
            Some(EllipsoidRepulse {
                offset: (0.1, 0.0, 1.5),
                radius: (1.9, 1.5, 4.6),
            })
        );
        let raft =
            GenericDefinition::from_assets(&assets, "boat-raft-aged").expect("raft");
        assert!((raft.speed_multiplier - 1.0).abs() < 1e-9);
        assert!((raft.swimming_offset_y - 0.45).abs() < 1e-9);
        assert!(!raft.unfurl_sails);
        assert!(raft.requires_paddling_tool);
        assert!(raft.right_click_pickup);
    }

    #[test]
    fn sailed_boat_ellipse_repulses_like_vanilla() {
        let repulser = EllipsoidRepulser {
            entity_id: 1,
            position: Position { x: 0.0, y: 0.0, z: 0.0, yaw: 0.0, pitch: 0.0 },
            config: EllipsoidRepulse {
                offset: (0.1, 0.0, 1.5),
                radius: (1.9, 1.5, 4.6),
            },
            size: 3.0 * 1.2,
        };
        let at = |x: f64, y: f64, z: f64| Position { x, y, z, yaw: 0.0, pitch: 0.0 };
        // dx = -1, dz = 1.5 (relative boat - other): x' = -0.9, z' = 3.0.
        let rel = repulser.rel_distance(-1.0, 1.5);
        let expected = 0.81 / (1.9 * 1.9) + 9.0 / (4.6 * 4.6);
        assert!((rel - expected).abs() < 1e-12);
        let (px, py, pz) = repulser
            .repulse(at(1.0, 0.0, -1.5), 0.9, 0.9 * 0.9, false)
            .expect("inside ellipse");
        let push_diff = (0.81 / 3.6) / 1.5;
        assert!((px - (-1.0 * -(1.0 - expected) * push_diff)).abs() < 1e-12);
        assert!(px > 0.0, "pushed away from the boat along +X");
        assert_eq!(py, 0.0);
        assert!(pz < 0.0, "pushed away from the boat along -Z");
        let (gx, _, _) = repulser
            .repulse(at(1.0, 0.0, -1.5), 0.9, 0.81, true)
            .expect("inside ellipse");
        assert!((gx - px * 10.0).abs() < 1e-12);
        // Outside the ellipse, above it or below its bottom: no push.
        assert!(repulser.repulse(at(5.0, 0.0, 0.0), 0.9, 0.81, false).is_none());
        assert!(repulser.repulse(at(1.0, 1.6, -1.5), 0.9, 0.81, false).is_none());
        assert!(repulser.repulse(at(1.0, -1.0, -1.5), 0.9, 0.81, false).is_none());
    }

    #[test]
    fn boat_spawns_with_a_position_and_sync_blob() {
        let (manager, dir) = manager("boat");
        let spawn = manager
            .spawn(
                "boat-sailed-oak",
                Position {
                    x: 3.5,
                    y: 101.0,
                    z: 4.5,
                    yaw: 0.5,
                    pitch: 0.0,
                },
                None,
            )
            .expect("boat spawn");
        assert!(spawn.entity_id >= 4_000_000_000);
        assert_eq!(manager.count(), 1);
        assert_eq!(
            manager.code(spawn.entity_id).as_deref(),
            Some("boat-sailed-oak")
        );
        assert!(manager.nearby_spawn_frame(spawn.position, 128.0).is_some());
        assert!(manager.position_payload(spawn.entity_id, 1).is_some());
        assert!(manager.remove(spawn.entity_id).is_some());
        assert_eq!(manager.count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn elevator_moves_between_registered_stops_and_sets_colliders() {
        let (manager, dir) = manager("elevator");
        let assets = manager.assets.as_deref().expect("assets");
        let collider = assets
            .block_by_code("meta-collider")
            .and_then(|block| block.block_id)
            .expect("meta collider");
        let spawn = manager
            .spawn(
                "elevator",
                Position {
                    x: 2.5,
                    y: 100.0,
                    z: 3.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                None,
            )
            .expect("elevator spawn");
        assert!(manager.is_elevator(spawn.entity_id));
        assert!(manager.set_elevator_network(spawn.entity_id, "main"));
        manager.register_elevator_control("main", 100);
        manager.register_elevator_control("main", 110);
        assert_eq!(manager.elevator_control_positions("main"), vec![100, 110]);
        assert!(manager.call_elevator("main", 110));
        let mut edits = Vec::new();
        for _ in 0..200 {
            edits.extend(manager.step(0.1).block_edits);
        }
        let position = manager.position(spawn.entity_id).expect("elevator");
        assert!(
            (position.y - 110.0).abs() < 0.05,
            "elevator should stop at 110: {}",
            position.y
        );
        assert!(
            edits
                .iter()
                .any(|((x, y, z), id)| *id == collider
                    && *y == 110
                    && (1..=3).contains(x)
                    && (2..=4).contains(z)),
            "stopping should place the 3x3 meta-collider floor: {edits:?}"
        );

        assert!(manager.call_elevator("main", 100));
        let mut down_edits = Vec::new();
        for _ in 0..400 {
            down_edits.extend(manager.step(0.1).block_edits);
        }
        let position = manager.position(spawn.entity_id).expect("elevator");
        assert!(
            (position.y - 100.0).abs() < 0.05,
            "elevator should return to 100: {}",
            position.y
        );
        assert!(
            down_edits
                .iter()
                .any(|((_, y, _), id)| *id == collider && *y == 100),
            "the lower stop should receive a collider floor"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn falling_block_lands_and_places_its_block() {
        let (manager, dir) = manager("falling");
        let assets = manager.assets.as_deref().expect("assets");
        let block_id = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .expect("granite block");
        let spawn = manager
            .spawn_with_impact(
                "blockfalling",
                Position {
                    x: 2.5,
                    y: 110.0,
                    z: 3.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                Some("rock-granite"),
                6.0,
            )
            .expect("falling block spawn");
        let mut edits = Vec::new();
        let mut impacts = Vec::new();
        for _ in 0..80 {
            let step = manager.step(0.1);
            edits.extend(step.block_edits);
            impacts.extend(step.impacts);
            if manager.position(spawn.entity_id).is_none() {
                break;
            }
        }
        assert_eq!(
            manager.count(),
            0,
            "falling block should despawn on landing"
        );
        assert!(
            edits.iter().any(|(_, id)| *id == block_id),
            "falling block should place the configured block"
        );
        let damage = impacts.first().map(|(_, damage)| *damage).unwrap_or(0.0);
        assert!(
            damage > 100.0,
            "cave-in rock should report crushing damage: {impacts:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opaque_entity_snapshot_round_trips() {
        let (manager, dir) = manager("opaque");
        let position = Position {
            x: 4.5,
            y: 100.0,
            z: 6.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let mut tree = Tree::new();
        tree.push(("entityDead".to_string(), Attr::Int(0)));
        let encoded_tree = treeattr::encode(&tree);
        let mut raw = Vec::new();
        treeattr::write_dotnet_string(&mut raw, "EntityArmorStand");
        treeattr::write_dotnet_string(&mut raw, "1.22.7");
        raw.extend_from_slice(&77i64.to_le_bytes());
        let tree_offset = raw.len();
        raw.extend_from_slice(&encoded_tree);
        raw.extend_from_slice(&[0u8; 8]);
        let entry = SavedGenericEntity {
            code: "armorstand-aged".to_string(),
            class_name: Some("EntityArmorStand".to_string()),
            entity_id: Some(77),
            position,
            motion: [0.0, 0.0, 0.0],
            attributes: Some(encoded_tree.clone()),
            block_code: None,
            initial_pos: None,
            impact_damage_mul: 1.0,
            can_fall_sideways: false,
            raw: Some(raw.clone()),
            tree_offset: Some(tree_offset),
            tree_len: Some(encoded_tree.len()),
        };
        manager.restore(&[entry]);
        assert_eq!(manager.count(), 1);
        assert_eq!(manager.code(77).as_deref(), Some("armorstand-aged"));
        assert_eq!(manager.save_raw_entities(), vec![(77, raw.clone())]);
        let snapshot = manager.snapshot();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].raw.as_deref(), Some(raw.as_slice()));
        assert_eq!(snapshot[0].entity_id, Some(77));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn generic_snapshot_round_trips() {
        let (manager, dir) = manager("snapshot");
        let spawn = manager
            .spawn(
                "boat-sailed-birch",
                Position {
                    x: 1.5,
                    y: 101.0,
                    z: 2.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                None,
            )
            .expect("boat");
        let snapshot = manager.snapshot();
        assert_eq!(snapshot.len(), 1);
        let restored = manager_with_assets("restore");
        restored.manager.restore(&snapshot);
        assert_eq!(restored.manager.count(), 1);
        let id = restored.manager.ids()[0];
        assert_eq!(
            restored.manager.code(id).as_deref(),
            Some("boat-sailed-birch")
        );
        manager.remove(spawn.entity_id);
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(restored.dir).unwrap();
    }

    struct Restored {
        manager: Arc<GenericEntityManager>,
        dir: std::path::PathBuf,
    }

    fn manager_with_assets(tag: &str) -> Restored {
        let (manager, dir) = manager(tag);
        Restored { manager, dir }
    }
    #[test]
    fn boat_seats_and_sail_positions_are_vanilla_ordered() {
        let sailed = base_seat_infos("boat-sailed-oak");
        assert_eq!(sailed.len(), 2);
        assert_eq!(sailed[0].seat_id, "baseseat-0");
        assert_eq!(sailed[0].ap_name, "LeftSeatAP");
        assert!(!sailed[0].controllable);
        assert_eq!(sailed[1].seat_id, "baseseat-1");
        assert_eq!(sailed[1].ap_name, "RightSeatAP");
        assert!(sailed[1].controllable);
        let raft = base_seat_infos("boat-raft-aged");
        assert_eq!(raft[0].ap_name, "BackSeatAP");
        assert_eq!(raft[1].ap_name, "FrontSeatAP");
        assert!(raft[0].controllable && raft[1].controllable);
        let (manager, dir) = manager("boat-sail-cycle");
        let spawned = manager
            .spawn(
                "boat-sailed-oak",
                Position {
                    x: 0.5,
                    y: 100.0,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                None,
            )
            .expect("boat spawn");
        let entity = manager
            .entities
            .read()
            .unwrap()
            .get(&spawned.entity_id)
            .cloned()
            .unwrap();
        assert_eq!(cycle_sail(&entity), Some(1));
        assert_eq!(cycle_sail(&entity), Some(2));
        assert_eq!(cycle_sail(&entity), Some(0));
        std::fs::remove_dir_all(dir).unwrap();
    }

}

#[cfg(test)]
mod raw_save_conversion_tests {
    use super::*;

    /// Structure of vanilla `EntityAgent.FromBytes(reader, isSync: true)`;
    /// returns the bytes left after the agent controls.
    fn parse_client_agent(data: &[u8]) -> Result<usize, String> {
        let mut c = 8usize;
        let (_, n) = treeattr::decode(&data[c..]).map_err(|e| format!("tree {e}"))?;
        c += n + 64 + 24;
        let len = read_7bit(data, &mut c).ok_or("code length")?;
        c += len;
        let (_, n) = treeattr::decode(data.get(c..).ok_or("anim tree")?)
            .map_err(|e| format!("anim {e}"))?;
        // Tags, mount controls, `EntityAgent.controls`.
        c += n + 32 + 4 + 4;
        if c > data.len() {
            return Err(format!("end of stream: need {c}, have {}", data.len()));
        }
        Ok(data.len() - c)
    }

    /// `EntitiesSerialized` entry for an armor stand: class name, then
    /// `Entity.ToBytes(forClient: false)` and the agent controls.
    fn saved_armor_stand(entity_id: i64) -> Vec<u8> {
        let mut raw = Vec::new();
        treeattr::write_dotnet_string(&mut raw, "EntityArmorStand");
        treeattr::write_dotnet_string(&mut raw, "1.22.7");
        raw.extend_from_slice(&entity_id.to_le_bytes());
        let mut watched = Tree::new();
        watched.push(("entityDead".to_string(), Attr::Int(0)));
        raw.extend_from_slice(&treeattr::encode(&watched));
        raw.extend_from_slice(&[0u8; 64 + 24]);
        treeattr::write_dotnet_string(&mut raw, "armorstand-aged");
        let mut attributes = Tree::new();
        attributes.push(("deathTime".to_string(), Attr::Float(0.0)));
        raw.extend_from_slice(&treeattr::encode(&attributes));
        raw.extend_from_slice(&treeattr::encode(&Tree::new()));
        raw.extend_from_slice(&0i32.to_le_bytes());
        raw
    }

    #[test]
    fn saved_agent_blob_is_converted_to_the_client_layout() {
        let raw = saved_armor_stand(42);
        let (tree_offset, tree_len) = raw_tree_offsets(&raw).unwrap();
        // Sending the save layout reproduces the client crash.
        assert!(parse_client_agent(&raw[tree_offset - 8..]).is_err());
        let client = raw_client_data(&raw, tree_offset - 8, tree_offset, tree_len, None).unwrap();
        assert_eq!(parse_client_agent(&client), Ok(0));
        assert_eq!(&client[..8], &42i64.to_le_bytes());
    }

    #[test]
    fn converted_blob_uses_the_replacement_watched_tree() {
        let raw = saved_armor_stand(7);
        let (tree_offset, tree_len) = raw_tree_offsets(&raw).unwrap();
        let mut watched = Tree::new();
        watched.push(("entityDead".to_string(), Attr::Int(1)));
        watched.push(("extra".to_string(), Attr::Str("x".to_string())));
        let replacement = treeattr::encode(&watched);
        let client =
            raw_client_data(&raw, tree_offset - 8, tree_offset, tree_len, Some(&replacement))
                .unwrap();
        assert_eq!(parse_client_agent(&client), Ok(0));
        assert_eq!(&client[8..8 + replacement.len()], replacement.as_slice());
    }
}
