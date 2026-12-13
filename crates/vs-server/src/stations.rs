//! Server-side crafting stations: anvils, firepits, ovens and barrels.
//!
//! The official client owns the visual recipe selectors and container dialogs.
//! This module keeps the authoritative station state, applies item movement and
//! processing, and emits the block-entity trees the client renders from.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::crafting::{AlloyRecipes, BarrelRecipe, BarrelRecipes, CookingRecipes, SmithingRecipes};
use crate::heating;
use crate::persistence::SavedStack;
use crate::treeattr::{self, Attr, Tree};
use crate::world::{Position, World};

fn default_creative_power() -> i32 {
    3
}

fn default_creative_speed() -> i32 {
    3
}

fn default_construct_stage() -> i32 {
    6
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StationKind {
    Anvil,
    AnvilPart,
    Forge,
    Bloomery,
    Firepit,
    Oven,
    Barrel,
    /// Chests, crates and bookshelves: ordinary inventories with an
    /// open/slot-move dialog but no processing timer.
    Container,
    /// Wall-mounted 4-slot tool rack; items are inserted/taken directly by
    /// hitting one of its four visual slots.
    ToolRack,
    /// Four-slot display case with per-slot item rotations.
    DisplayCase,
    /// Mechanical clutch block; toggles the adjacent transmission.
    Clutch,
    /// Mechanical transmission; power only crosses while engaged.
    Transmission,
    Pulverizer,
    HelveHammer,
    Mold,
    Windmill,
    Waterwheel,
    CreativeRotor,
    Brake,
    GroundStorage,
    /// `BlockEntityCoalPile`: a one-slot layered pile of coal/charcoal/coke.
    CoalPile,
    PitKiln,
    CharcoalPit,
    Bucket,
    WateringCan,
    CookedContainer,
    Meal,
    Crock,
    Pie,
    Cheese,
    CheeseCurdsBundle,
    Shelf,
    /// A server-simulated vanilla block entity outside the crafting-station
    /// kinds (berry bushes, beehives, piles, teleporters, ...).
    Extra,
}

impl StationKind {
    pub fn from_class(classname: &str) -> Option<Self> {
        match classname {
            "Anvil" => Some(Self::Anvil),
            "AnvilPart" => Some(Self::AnvilPart),
            "Forge" => Some(Self::Forge),
            "Bloomery" => Some(Self::Bloomery),
            "Firepit" | "Stove" => Some(Self::Firepit),
            "Oven" => Some(Self::Oven),
            "Barrel" => Some(Self::Barrel),
            "GenericTypedContainer" | "Crate" | "Bookshelf" | "ItemFlow" | "LabeledChest" => {
                Some(Self::Container)
            }
            "Toolrack" | "ToolRack" => Some(Self::ToolRack),
            "DisplayCase" => Some(Self::DisplayCase),
            "Clutch" => Some(Self::Clutch),
            "Transmission" => Some(Self::Transmission),
            "Pulverizer" => Some(Self::Pulverizer),
            "HelveHammer" => Some(Self::HelveHammer),
            "ToolMold" | "IngotMold" => Some(Self::Mold),
            "WindmillRotor" => Some(Self::Windmill),
            "Waterwheel" => Some(Self::Waterwheel),
            "CreativeRotor" => Some(Self::CreativeRotor),
            "Brake" => Some(Self::Brake),
            "GroundStorage" => Some(Self::GroundStorage),
            "CoalPile" => Some(Self::CoalPile),
            "PitKiln" | "BlockPitkiln" => Some(Self::PitKiln),
            "CharcoalPit" | "BlockCharcoalPit" => Some(Self::CharcoalPit),
            "Bucket" => Some(Self::Bucket),
            "WateringCan" => Some(Self::WateringCan),
            "CookedContainer" => Some(Self::CookedContainer),
            "Meal" => Some(Self::Meal),
            "Crock" => Some(Self::Crock),
            "Pie" => Some(Self::Pie),
            "Cheese" => Some(Self::Cheese),
            "CheeseCurdsBundle" => Some(Self::CheeseCurdsBundle),
            "Shelf" => Some(Self::Shelf),
            other if crate::extra::is_extra_class(other) => Some(Self::Extra),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anvil => "anvil",
            Self::AnvilPart => "anvilpart",
            Self::Forge => "forge",
            Self::Bloomery => "bloomery",
            Self::Firepit => "firepit",
            Self::Oven => "oven",
            Self::Barrel => "barrel",
            Self::Container => "container",
            Self::ToolRack => "toolrack",
            Self::DisplayCase => "displaycase",
            Self::Clutch => "clutch",
            Self::Transmission => "transmission",
            Self::Pulverizer => "pulverizer",
            Self::HelveHammer => "helvehammer",
            Self::Mold => "mold",
            Self::Windmill => "windmill",
            Self::Waterwheel => "waterwheel",
            Self::CreativeRotor => "creativerotor",
            Self::Brake => "brake",
            Self::GroundStorage => "groundstorage",
            Self::CoalPile => "coalpile",
            Self::PitKiln => "pitkiln",
            Self::CharcoalPit => "charcoalpit",
            Self::Bucket => "bucket",
            Self::WateringCan => "wateringcan",
            Self::CookedContainer => "cookedcontainer",
            Self::Meal => "meal",
            Self::Crock => "crock",
            Self::Pie => "pie",
            Self::Cheese => "cheese",
            Self::CheeseCurdsBundle => "curdsbundle",
            Self::Shelf => "shelf",
            Self::Extra => "extra",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "anvil" => Some(Self::Anvil),
            "anvilpart" => Some(Self::AnvilPart),
            "forge" => Some(Self::Forge),
            "bloomery" => Some(Self::Bloomery),
            "firepit" => Some(Self::Firepit),
            "oven" => Some(Self::Oven),
            "barrel" => Some(Self::Barrel),
            "container" => Some(Self::Container),
            "toolrack" => Some(Self::ToolRack),
            "displaycase" => Some(Self::DisplayCase),
            "clutch" => Some(Self::Clutch),
            "transmission" => Some(Self::Transmission),
            "pulverizer" => Some(Self::Pulverizer),
            "helvehammer" => Some(Self::HelveHammer),
            "mold" => Some(Self::Mold),
            "windmill" => Some(Self::Windmill),
            "waterwheel" => Some(Self::Waterwheel),
            "creativerotor" => Some(Self::CreativeRotor),
            "brake" => Some(Self::Brake),
            "groundstorage" => Some(Self::GroundStorage),
            "coalpile" => Some(Self::CoalPile),
            "pitkiln" => Some(Self::PitKiln),
            "charcoalpit" => Some(Self::CharcoalPit),
            "bucket" => Some(Self::Bucket),
            "wateringcan" => Some(Self::WateringCan),
            "cookedcontainer" => Some(Self::CookedContainer),
            "meal" => Some(Self::Meal),
            "crock" => Some(Self::Crock),
            "pie" => Some(Self::Pie),
            "cheese" => Some(Self::Cheese),
            "curdsbundle" => Some(Self::CheeseCurdsBundle),
            "shelf" => Some(Self::Shelf),
            "extra" => Some(Self::Extra),
            _ => None,
        }
    }

    pub fn slot_count(self) -> usize {
        match self {
            Self::Anvil => 0,
            Self::AnvilPart => 3,
            Self::Forge => 2,
            Self::Bloomery => 3,
            Self::Firepit => 7,
            Self::Oven => 5,
            Self::Barrel => 2,
            Self::Container => 0,
            Self::ToolRack => 4,
            Self::DisplayCase => 4,
            Self::Clutch | Self::Transmission => 0,
            Self::Pulverizer => 3,
            Self::HelveHammer => 0,
            Self::Mold => 0,
            Self::Windmill => 0,
            Self::Waterwheel => 0,
            Self::CreativeRotor => 0,
            Self::Brake => 0,
            Self::GroundStorage => 4,
            Self::CoalPile => 1,
            Self::PitKiln => 10,
            Self::CharcoalPit => 0,
            Self::Bucket => 1,
            Self::WateringCan => 0,
            Self::CookedContainer | Self::Meal => 4,
            Self::Crock => 6,
            Self::Pie | Self::Cheese | Self::CheeseCurdsBundle => 1,
            Self::Shelf => 8,
            Self::Extra => 0,
        }
    }

    pub fn inventory_class(self) -> &'static str {
        match self {
            Self::Anvil => "",
            Self::AnvilPart => "",
            Self::Forge => "forge",
            Self::Bloomery => "",
            Self::Firepit => "smelting",
            Self::Oven => "oven",
            Self::Barrel => "barrel",
            Self::Container => "",
            Self::ToolRack => "",
            Self::DisplayCase => "",
            Self::Clutch | Self::Transmission => "",
            Self::Pulverizer => "pulverizer",
            Self::HelveHammer => "",
            Self::Mold => "",
            Self::Windmill => "",
            Self::Waterwheel => "",
            Self::CreativeRotor => "",
            Self::Brake => "",
            Self::GroundStorage => "groundstorage",
            Self::CoalPile => "coalpile",
            Self::PitKiln => "pitkiln",
            Self::CharcoalPit => "charcoalpit",
            Self::Bucket => "bucket",
            Self::WateringCan => "",
            Self::CookedContainer => "cookedcontainer",
            Self::Meal => "meal",
            Self::Crock => "crock",
            Self::Pie => "pie",
            Self::Cheese => "cheese",
            Self::CheeseCurdsBundle => "curdsbundle",
            Self::Shelf => "shelf",
            Self::Extra => "",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ContainerSpec {
    pub inventory_class: String,
    pub title: String,
    pub columns: u8,
    pub slots: usize,
    pub entity_class: String,
    /// Bookshelves, crates and tool racks are display inventories: items are
    /// put in and taken out directly in the world, not through a GUI dialog.
    pub direct: bool,
    pub container_type: String,
    pub retrieve_only: bool,
}

pub fn container_spec(
    assets: &AssetRegistry,
    classname: &str,
    block_code: &str,
) -> Option<ContainerSpec> {
    container_spec_with_type(assets, classname, block_code, None)
}

pub fn typed_property<'a>(
    object: &'a serde_json::Value,
    type_name: &str,
) -> Option<&'a serde_json::Value> {
    if type_name.is_empty() {
        return None;
    }
    object
        .get(type_name)
        .or_else(|| object.get("*"))
}

fn container_spec_with_type(
    assets: &AssetRegistry,
    classname: &str,
    block_code: &str,
    type_name: Option<&str>,
) -> Option<ContainerSpec> {
    let block = assets.block_by_code(block_code)?;
    let attributes = block.attributes.as_deref().unwrap_or("");
    let value: serde_json::Value = serde_json::from_str(attributes).unwrap_or_default();
    let default_type = value
        .get("defaultType")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let type_name = type_name.filter(|value| !value.is_empty()).unwrap_or(default_type);
    let (inventory_class, title, columns, slots, retrieve_only) = match classname {
        "GenericTypedContainer" => {
            let class = value
                .get("inventoryClassName")
                .and_then(|value| value.as_str())
                .unwrap_or("chest")
                .to_string();
            let slots = value
                .get("quantitySlots")
                .and_then(|quantity| match quantity {
                    serde_json::Value::Object(_) => typed_property(quantity, type_name)
                        .and_then(|value| value.as_u64()),
                    _ => quantity.as_u64(),
                })
                .unwrap_or(16) as usize;
            let retrieve_only = value
                .get("retrieveOnly")
                .and_then(|value| typed_property(value, type_name))
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            let title = if class == "basket" { "Basket" } else { "Chest" };
            (class, title.to_string(), 4u8, slots, retrieve_only)
        }
        "Crate" => {
            let properties = value.get("properties");
            let slots = properties
                .and_then(|value| typed_property(value, type_name))
                .and_then(|properties| properties.get("quantitySlots"))
                .and_then(|value| value.as_u64())
                .unwrap_or(20) as usize;
            let retrieve_only = properties
                .and_then(|value| typed_property(value, type_name))
                .and_then(|properties| properties.get("retrieveOnly"))
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            ("crate".to_string(), "Crate".to_string(), 5u8, slots, retrieve_only)
        }
        "Bookshelf" => (
            "bookshelf".to_string(),
            "Bookshelf".to_string(),
            7u8,
            14,
            false,
        ),
        "LabeledChest" => {
            let slots = value
                .get("quantitySlots")
                .and_then(|quantity| match quantity {
                    serde_json::Value::Object(_) => typed_property(quantity, type_name)
                        .and_then(|value| value.as_u64()),
                    _ => quantity.as_u64(),
                })
                .unwrap_or(16) as usize;
            ("chest".to_string(), "Chest".to_string(), 4u8, slots, false)
        }
        "ItemFlow" => {
            let inventory_class = value
                .get("inventoryClassName")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("hopper")
                .to_string();
            let slots = value
                .get("quantitySlots")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(1)
                .max(1) as usize;
            let title = if inventory_class == "chute" || block_code.contains("chute") {
                "Chute"
            } else {
                "Hopper"
            };
            (inventory_class, title.to_string(), 4u8, slots, false)
        }
        "Toolrack" | "ToolRack" => (
            "toolrack".to_string(),
            "Tool rack".to_string(),
            4u8,
            4,
            false,
        ),
        _ => return None,
    };
    Some(ContainerSpec {
        inventory_class,
        title,
        columns,
        slots: slots.max(1),
        entity_class: classname.to_string(),
        direct: matches!(classname, "Bookshelf" | "Crate" | "Toolrack" | "ToolRack"),
        container_type: type_name.to_string(),
        retrieve_only,
    })
}

#[derive(Debug, Clone, Default)]
pub struct AnvilData {
    /// 16x6x16 voxels: 0 empty, 1 metal, 2 slag.
    pub voxels: Vec<u8>,
    pub selected_recipe_id: i32,
    pub rotation: i32,
    pub work_item: Option<proto::ItemStack>,
    pub metal: Option<String>,
    pub tier: i32,
    /// `BlockEntityAnvil.returnOnCancelStack`: the exact stack taken from the
    /// player's hand by the last `TryPut`. Cancelling a recipe selection
    /// returns this stack (the base material for a freshly placed ingot), not
    /// the work item the anvil created from it.
    pub return_on_cancel: Option<proto::ItemStack>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BakeSlot {
    #[serde(default)]
    pub baked_level: f32,
    #[serde(default)]
    pub temp: f32,
    #[serde(default)]
    pub time_to_bake: f32,
    #[serde(default = "default_browning_point")]
    pub browning_point: f32,
    #[serde(default = "default_height_mul")]
    pub height_mul: f32,
}

fn default_browning_point() -> f32 {
    160.0
}

fn default_height_mul() -> f32 {
    1.0
}

impl Default for BakeSlot {
    fn default() -> Self {
        Self {
            baked_level: 0.0,
            temp: 20.0,
            time_to_bake: 0.0,
            browning_point: 160.0,
            height_mul: 1.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct StationData {
    pub kind: StationKind,
    pub inventory: Vec<Option<proto::ItemStack>>,
    pub anvil: AnvilData,
    /// `BlockEntityAnvilPart.hammerHits`: welding hits on a two-part anvil.
    pub hammer_hits: i32,
    /// `BlockEntityGenericTypedContainer.isPerPlayer`: each player may take
    /// up to the original stack size once.
    pub per_player: bool,
    pub player_quantities: HashMap<String, Vec<i32>>,
    /// `BlockEntityBloomery`: 10 in-game hours of burn, then one smelt.
    pub bloomery_burning: bool,
    pub bloomery_until_days: f64,
    pub bloomery_start_days: f64,
    pub furnace_temperature: f32,
    /// Firepit `inputStackTemp`: the crucible/container temperature is tracked
    /// separately from the fuel furnace temperature and its contents.
    pub input_temperature: f32,
    pub max_temperature: i32,
    pub fuel_burn_time: f32,
    pub max_fuel_burn_time: f32,
    pub cooking_time: f32,
    /// Forge: fuel is consumed gradually (`partialFuelConsumed`) while the
    /// work item is heated. These mirror BlockEntityForge.
    pub forge_burning: bool,
    pub forge_partial_fuel: f32,
    pub forge_last_tick_hours: f64,
    pub forge_extra_oxygen: f32,
    pub can_ignite_fuel: bool,
    pub extinguished_hours: f64,
    pub sealed: bool,
    pub sealed_since_hours: f64,
    pub barrel_recipe_code: Option<String>,
    pub barrel_output_size: i32,
    /// Container dialogs reuse the station inventory machinery.
    pub inventory_class: String,
    pub dialog_title: String,
    pub columns: u8,
    pub entity_class: String,
    pub direct: bool,
    pub baking: Vec<BakeSlot>,
    pub has_l_pounder: bool,
    pub has_r_pounder: bool,
    pub has_axle: bool,
    pub cap_tier: i32,
    pub crush_left_accum: f32,
    pub crush_right_accum: f32,
    pub hammer_accum: f32,
    pub hammer_stack: Option<proto::ItemStack>,
    pub facing: i32,
    pub molten_metal: Option<proto::ItemStack>,
    pub fill_level: i32,
    pub required_units: i32,
    pub mold_shattered: bool,
    pub mesh_angle: f32,
    pub sail_length: i32,
    pub turbulence_exposed: bool,
    pub construct_stage: i32,
    pub construct_wildcards: BTreeMap<String, String>,
    pub power_setting: i32,
    pub speed_setting: i32,
    pub brake_engaged: bool,
    /// Display case `haveCenterPlacement`: the first item was placed in the
    /// middle of an empty case and is rendered centered.
    pub display_have_center: bool,
    /// Display case per-slot rotations in radians (multiples of PI/2).
    pub display_rotations: [f32; 4],
    pub container_type: String,
    pub retrieve_only: bool,
    pub clutch_engaged: bool,
    pub transmission_engaged: bool,
    pub watering_seconds: f32,
    pub meal_recipe_code: Option<String>,
    pub meal_servings: f32,
    pub meal_sealed: bool,
    pub curds_state: i32,
    pub curds_squeezed: bool,
    pub curds_squeeze_until: f64,
    /// Pit kiln build stage (0 = empty, total stages = ignitable complete kiln).
    pub pitkiln_stage: i32,
    pub pitkiln_lit: bool,
    pub pitkiln_burn_until: f64,
    pub pitkiln_burn_time: f32,
    /// Transient: the burn deadline passed and the kiln should be replaced by
    /// a ground-storage pile by the station tick loop.
    pub pitkiln_fired: bool,
    /// Charcoal pit state: 0 = warmup, 1 = sealed, 2 = unsealed.
    pub charcoal_pit_state: i32,
    /// Charcoal pit lit flag.
    pub charcoal_pit_lit: bool,
    /// Total world hours at which warmup ends (ignition + 30 in-game minutes).
    pub charcoal_pit_starting_hours: f64,
    /// Total world hours at which the sealed/unsealed timer ends.
    pub charcoal_pit_finished_hours: f64,
    /// Player who built the pit; used by vanilla for hole ignition.
    pub charcoal_pit_started_by_uid: String,
    /// Transient 3-second tick accumulator (vanilla BE ticks at 3000 ms).
    pub charcoal_pit_accum: f32,
    /// Original `GroundStorable` JSON used by a ground pile (or the pile a pit
    /// kiln was built from). Vanilla `BlockEntityGroundStorage` keeps these
    /// properties after firing, even when the fired item itself is no longer
    /// ground-storable (for example a fired tool mold). The client needs the
    /// same JSON to render and interact with the pile.
    pub storage_props: Option<String>,
    /// Set when `ForceStorageProps` was used; the client then reads
    /// `storageProps` from the block-entity tree instead of the item.
    pub force_storage_props: bool,
    /// `BlockEntityGroundStorage.burning`: an ignited firewood/peat pile.
    pub gs_burning: bool,
    /// `BlockEntityGroundStorage.burnStartTotalHours`, persisted as
    /// `lastTickTotalHours`.
    pub gs_burn_start_hours: f64,
    /// Transient accumulator for the 10 s `OnBurningTickServer` listener.
    pub gs_burn_accum: f32,
    /// `BlockEntityCoalPile.isCokable`: the burning pile sits in a complete
    /// coke oven. Coal piles reuse `gs_burning`/`gs_burn_start_hours` for
    /// `burning`/`burnStartTotalHours`.
    pub pile_cokable: bool,
    /// Encoded vanilla block-entity tree for `StationKind::Extra`. Keeping
    /// the original tree preserves unknown client fields; the simulation
    /// edits known keys in place.
    pub extra: Vec<u8>,
    /// Set when the station changed and needs a block-entity broadcast.
    pub dirty: bool,
}

impl StationData {
    fn new(kind: StationKind, tier: i32) -> Self {
        let mut anvil = AnvilData::default();
        anvil.tier = tier;
        anvil.voxels = vec![0; 16 * 6 * 16];
        Self {
            kind,
            inventory: vec![None; kind.slot_count()],
            anvil,
            hammer_hits: 0,
            per_player: false,
            player_quantities: HashMap::new(),
            bloomery_burning: false,
            bloomery_until_days: 0.0,
            bloomery_start_days: 0.0,
            furnace_temperature: heating::DEFAULT_TEMPERATURE,
            input_temperature: heating::DEFAULT_TEMPERATURE,
            max_temperature: 0,
            fuel_burn_time: 0.0,
            max_fuel_burn_time: 0.0,
            cooking_time: 0.0,
            forge_burning: false,
            forge_partial_fuel: 0.0,
            forge_last_tick_hours: -1.0,
            forge_extra_oxygen: 0.0,
            can_ignite_fuel: false,
            extinguished_hours: 0.0,
            sealed: false,
            sealed_since_hours: 0.0,
            barrel_recipe_code: None,
            barrel_output_size: 0,
            inventory_class: kind.inventory_class().to_string(),
            dialog_title: match kind {
                StationKind::Firepit => "Firepit".to_string(),
                StationKind::Oven => "Oven".to_string(),
                StationKind::Barrel => "Barrel".to_string(),
                StationKind::Anvil => "Anvil".to_string(),
                StationKind::AnvilPart => "Anvil parts".to_string(),
                StationKind::Forge => "Forge".to_string(),
                StationKind::Bloomery => "Bloomery".to_string(),
                StationKind::Container => "Container".to_string(),
                StationKind::ToolRack => "Tool rack".to_string(),
                StationKind::DisplayCase => "Display case".to_string(),
                StationKind::Clutch => "Clutch".to_string(),
                StationKind::Transmission => "Transmission".to_string(),
                StationKind::Pulverizer => "Pulverizer".to_string(),
                StationKind::HelveHammer => "Helve hammer".to_string(),
                StationKind::Mold => "Mold".to_string(),
                StationKind::Windmill => "Windmill rotor".to_string(),
                StationKind::Waterwheel => "Waterwheel".to_string(),
                StationKind::CreativeRotor => "Creative rotor".to_string(),
                StationKind::Brake => "Brake".to_string(),
                StationKind::GroundStorage => "Ground storage".to_string(),
                StationKind::CoalPile => "Coal pile".to_string(),
                StationKind::PitKiln => "Pit kiln".to_string(),
                StationKind::CharcoalPit => "Charcoal pit".to_string(),
                StationKind::Bucket => "Bucket".to_string(),
                StationKind::WateringCan => "Watering can".to_string(),
                StationKind::CookedContainer => "Cooked container".to_string(),
                StationKind::Meal => "Meal".to_string(),
                StationKind::Crock => "Crock".to_string(),
                StationKind::Pie => "Pie".to_string(),
                StationKind::Cheese => "Cheese".to_string(),
                StationKind::CheeseCurdsBundle => "Curd bundle".to_string(),
                StationKind::Shelf => "Shelf".to_string(),
                StationKind::Extra => "Block".to_string(),
            },
            columns: 4,
            entity_class: String::new(),
            direct: false,
            baking: vec![BakeSlot::default(); 4],
            has_l_pounder: false,
            has_r_pounder: false,
            has_axle: false,
            cap_tier: 0,
            crush_left_accum: 0.0,
            crush_right_accum: 0.0,
            hammer_accum: 0.0,
            hammer_stack: None,
            facing: 0,
            molten_metal: None,
            fill_level: 0,
            required_units: 100,
            mold_shattered: false,
            mesh_angle: 0.0,
            sail_length: 0,
            turbulence_exposed: false,
            construct_stage: 6,
            construct_wildcards: BTreeMap::new(),
            power_setting: 3,
            speed_setting: 3,
            brake_engaged: false,
            display_have_center: false,
            display_rotations: [0.0; 4],
            container_type: String::new(),
            retrieve_only: false,
            clutch_engaged: false,
            transmission_engaged: false,
            watering_seconds: 0.0,
            meal_recipe_code: None,
            meal_servings: 0.0,
            meal_sealed: false,
            curds_state: 0,
            curds_squeezed: false,
            curds_squeeze_until: 0.0,
            pitkiln_stage: 0,
            pitkiln_lit: false,
            pitkiln_burn_until: 0.0,
            pitkiln_burn_time: 20.0,
            pitkiln_fired: false,
            charcoal_pit_state: 0,
            charcoal_pit_lit: false,
            charcoal_pit_starting_hours: 0.0,
            charcoal_pit_finished_hours: 0.0,
            charcoal_pit_started_by_uid: String::new(),
            charcoal_pit_accum: 0.0,
            storage_props: None,
            force_storage_props: false,
            gs_burning: false,
            gs_burn_start_hours: 0.0,
            gs_burn_accum: 0.0,
            pile_cokable: false,
            extra: Vec::new(),
            dirty: false,
        }
    }

    fn new_container(spec: &ContainerSpec) -> Self {
        let mut data = Self::new(StationKind::Container, 0);
        data.inventory = vec![None; spec.slots];
        data.inventory_class = spec.inventory_class.clone();
        data.dialog_title = spec.title.clone();
        data.columns = spec.columns;
        data.entity_class = spec.entity_class.clone();
        data.direct = spec.direct;
        data.container_type = spec.container_type.clone();
        data.retrieve_only = spec.retrieve_only;
        data
    }
}

pub struct Station {
    pub pos: (i32, i32, i32),
    data: Mutex<StationData>,
}

impl Station {
    pub fn data(&self) -> std::sync::MutexGuard<'_, StationData> {
        self.data.lock().expect("station data lock")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedAnvil {
    #[serde(default)]
    pub voxels: Vec<u8>,
    #[serde(default)]
    pub selected_recipe_id: i32,
    #[serde(default)]
    pub rotation: i32,
    #[serde(default)]
    pub work_item: Option<SavedStack>,
    #[serde(default)]
    pub metal: Option<String>,
    #[serde(default)]
    pub tier: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedStation {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub kind: String,
    #[serde(default)]
    pub inventory: Vec<Option<SavedStack>>,
    #[serde(default)]
    pub anvil: Option<SavedAnvil>,
    #[serde(default)]
    pub hammer_hits: i32,
    #[serde(default)]
    pub per_player: bool,
    #[serde(default)]
    pub player_quantities: HashMap<String, Vec<i32>>,
    #[serde(default)]
    pub bloomery_burning: bool,
    #[serde(default)]
    pub bloomery_until_days: f64,
    #[serde(default)]
    pub bloomery_start_days: f64,
    #[serde(default)]
    pub furnace_temperature: f32,
    #[serde(default)]
    pub input_temperature: f32,
    #[serde(default)]
    pub max_temperature: i32,
    #[serde(default)]
    pub fuel_burn_time: f32,
    #[serde(default)]
    pub max_fuel_burn_time: f32,
    #[serde(default)]
    pub cooking_time: f32,
    #[serde(default)]
    pub forge_burning: bool,
    #[serde(default)]
    pub forge_partial_fuel: f32,
    #[serde(default)]
    pub forge_last_tick_hours: f64,
    #[serde(default)]
    pub forge_extra_oxygen: f32,
    #[serde(default)]
    pub can_ignite_fuel: bool,
    #[serde(default)]
    pub extinguished_hours: f64,
    #[serde(default)]
    pub sealed: bool,
    #[serde(default)]
    pub sealed_since_hours: f64,
    #[serde(default)]
    pub barrel_recipe_code: Option<String>,
    #[serde(default)]
    pub barrel_output_size: i32,
    #[serde(default)]
    pub inventory_class: String,
    #[serde(default)]
    pub dialog_title: String,
    #[serde(default)]
    pub columns: u8,
    #[serde(default)]
    pub entity_class: String,
    #[serde(default)]
    pub direct: bool,
    #[serde(default)]
    pub charcoal_pit_state: i32,
    #[serde(default)]
    pub charcoal_pit_lit: bool,
    #[serde(default)]
    pub charcoal_pit_starting_hours: f64,
    #[serde(default)]
    pub charcoal_pit_finished_hours: f64,
    #[serde(default)]
    pub charcoal_pit_started_by_uid: String,
    #[serde(default)]
    pub storage_props: Option<String>,
    #[serde(default)]
    pub force_storage_props: bool,
    /// Ground-storage and coal-pile `burning`.
    #[serde(default)]
    pub pile_burning: bool,
    /// `burnStartTotalHours` of a burning pile.
    #[serde(default)]
    pub pile_burn_start_hours: f64,
    #[serde(default)]
    pub pile_cokable: bool,
    /// Encoded tree for `StationKind::Extra` block entities.
    #[serde(default)]
    pub extra: Vec<u8>,
    #[serde(default)]
    pub baking: Vec<BakeSlot>,
    #[serde(default)]
    pub has_l_pounder: bool,
    #[serde(default)]
    pub has_r_pounder: bool,
    #[serde(default)]
    pub has_axle: bool,
    #[serde(default)]
    pub cap_tier: i32,
    #[serde(default)]
    pub hammer_stack: Option<SavedStack>,
    #[serde(default)]
    pub facing: i32,
    #[serde(default)]
    pub molten_metal: Option<SavedStack>,
    #[serde(default)]
    pub fill_level: i32,
    #[serde(default)]
    pub required_units: i32,
    #[serde(default)]
    pub mold_shattered: bool,
    #[serde(default)]
    pub mesh_angle: f32,
    #[serde(default)]
    pub pitkiln_stage: i32,
    #[serde(default)]
    pub pitkiln_lit: bool,
    #[serde(default)]
    pub pitkiln_burn_until: f64,
    #[serde(default)]
    pub pitkiln_burn_time: f32,
    #[serde(default)]
    pub sail_length: i32,
    #[serde(default)]
    pub turbulence_exposed: bool,
    #[serde(default = "default_construct_stage")]
    pub construct_stage: i32,
    #[serde(default)]
    pub construct_wildcards: BTreeMap<String, String>,
    #[serde(default = "default_creative_power")]
    pub power_setting: i32,
    #[serde(default = "default_creative_speed")]
    pub speed_setting: i32,
    #[serde(default)]
    pub brake_engaged: bool,
    #[serde(default)]
    pub display_have_center: bool,
    #[serde(default)]
    pub display_rotations: [f32; 4],
    #[serde(default)]
    pub container_type: String,
    #[serde(default)]
    pub retrieve_only: bool,
    #[serde(default)]
    pub clutch_engaged: bool,
    #[serde(default)]
    pub transmission_engaged: bool,
    #[serde(default)]
    pub watering_seconds: f32,
    #[serde(default)]
    pub meal_recipe_code: Option<String>,
    #[serde(default)]
    pub meal_servings: f32,
    #[serde(default)]
    pub meal_sealed: bool,
    #[serde(default)]
    pub curds_state: i32,
    #[serde(default)]
    pub curds_squeezed: bool,
    #[serde(default)]
    pub curds_squeeze_until: f64,
}

pub struct StationManager {
    pub smithing: SmithingRecipes,
    pub cooking: CookingRecipes,
    pub barrel: BarrelRecipes,
    pub alloy: AlloyRecipes,
    stations: RwLock<HashMap<(i32, i32, i32), Arc<Station>>>,
    revision: AtomicI64,
    dirty: AtomicBool,
}

impl StationManager {
    pub fn new(assets: Option<&AssetRegistry>) -> Self {
        let (smithing, cooking, barrel, alloy) = match assets {
            Some(assets) => (
                SmithingRecipes::from_assets(assets).unwrap_or_default(),
                CookingRecipes::from_assets(assets).unwrap_or_default(),
                BarrelRecipes::from_assets(assets).unwrap_or_default(),
                AlloyRecipes::from_assets(assets).unwrap_or_default(),
            ),
            None => (
                SmithingRecipes::default(),
                CookingRecipes::default(),
                BarrelRecipes::default(),
                AlloyRecipes::default(),
            ),
        };
        Self {
            smithing,
            cooking,
            barrel,
            alloy,
            stations: RwLock::new(HashMap::new()),
            revision: AtomicI64::new(0),
            dirty: AtomicBool::new(false),
        }
    }

    #[allow(dead_code)]
    pub fn revision(&self) -> i64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn station(&self, pos: (i32, i32, i32)) -> Option<Arc<Station>> {
        self.stations
            .read()
            .expect("stations lock")
            .get(&pos)
            .cloned()
    }

    pub fn ensure_block(
        &self,
        pos: (i32, i32, i32),
        classname: &str,
        block_code: &str,
    ) -> Option<Arc<Station>> {
        let kind = StationKind::from_class(classname)?;
        let mut stations = self.stations.write().expect("stations lock");
        if let Some(station) = stations.get(&pos) {
            return Some(Arc::clone(station));
        }
        let tier = if kind == StationKind::Anvil {
            anvil_tier(block_code)
        } else {
            0
        };
        let mut data = StationData::new(kind, tier);
        data.facing = facing_from_code(block_code);
        if kind == StationKind::Extra {
            data.entity_class = classname.to_string();
            crate::extra::configure_new(&mut data, classname, block_code);
        }
        let station = Arc::new(Station {
            pos,
            data: Mutex::new(data),
        });
        stations.insert(pos, Arc::clone(&station));
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        Some(station)
    }

    pub fn ensure_container(&self, pos: (i32, i32, i32), spec: &ContainerSpec) -> Arc<Station> {
        let mut stations = self.stations.write().expect("stations lock");
        if let Some(station) = stations.get(&pos) {
            return Arc::clone(station);
        }
        let station = Arc::new(Station {
            pos,
            data: Mutex::new(StationData::new_container(spec)),
        });
        stations.insert(pos, Arc::clone(&station));
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        station
    }

    pub fn configure_container(
        &self,
        pos: (i32, i32, i32),
        type_name: &str,
        assets: &AssetRegistry,
        block_code: &str,
    ) -> bool {
        let classname = assets
            .block_by_code(block_code)
            .and_then(|block| block.entity_class.as_deref())
            .unwrap_or("GenericTypedContainer");
        let Some(spec) =
            container_spec_with_type(assets, classname, block_code, Some(type_name))
        else {
            return false;
        };
        let Some(station) = self.station(pos) else {
            return false;
        };
        let mut data = station.data();
        data.inventory_class = spec.inventory_class;
        data.dialog_title = spec.title;
        data.columns = spec.columns;
        data.direct = spec.direct;
        data.container_type = spec.container_type;
        data.retrieve_only = spec.retrieve_only;
        data.inventory.resize(spec.slots, None);
        data.dirty = true;
        drop(data);
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        true
    }

    pub fn all_positions(&self) -> Vec<(i32, i32, i32)> {
        self.stations
            .read()
            .expect("stations lock")
            .keys()
            .copied()
            .collect()
    }

    /// Adopt an official-save block entity into a live station. The save
    /// stays read-only; inventory and processing state are copied into the
    /// Rust snapshot on first interaction.
    pub fn adopt(
        &self,
        pos: (i32, i32, i32),
        classname: &str,
        block_code: &str,
        assets: &AssetRegistry,
        entity: &proto::BlockEntity,
    ) -> Option<Arc<Station>> {
        let kind = StationKind::from_class(classname)?;
        let mut stations = self.stations.write().expect("stations lock");
        if let Some(station) = stations.get(&pos) {
            return Some(Arc::clone(station));
        }
        let tree = entity
            .data
            .as_deref()
            .and_then(|data| treeattr::decode(data).ok())
            .map(|(tree, _)| tree)
            .unwrap_or_default();
        let mut data = if kind == StationKind::Container {
            StationData::new_container(&container_spec(assets, classname, block_code)?)
        } else {
            StationData::new(kind, anvil_tier(block_code))
        };
        data.facing = facing_from_code(block_code);
        if kind == StationKind::Extra {
            data.entity_class = classname.to_string();
            data.extra = entity.data.clone().unwrap_or_default();
            crate::extra::configure_adopted(&mut data, classname, block_code, &tree);
        }
        if kind == StationKind::Mold {
            data.entity_class = classname.to_string();
            if let Some(attributes) = assets
                .block_by_code(block_code)
                .and_then(|block| block.attributes.as_deref())
            {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(attributes) {
                    data.required_units = value
                        .get("requiredUnits")
                        .and_then(|value| value.as_u64())
                        .unwrap_or(100) as i32;
                }
            }
        }
        if kind == StationKind::Container && classname == "LabeledChest" {
            data.extra = entity.data.clone().unwrap_or_default();
        }
        if kind == StationKind::Container {
            if let Some(type_name) = treeattr::get_string_path(&tree, "type") {
                data.container_type = type_name.clone();
                if type_name.contains("basket") {
                    data.inventory_class = "basket".to_string();
                    data.dialog_title = "Basket".to_string();
                } else if let Some(spec) =
                    container_spec_with_type(assets, classname, block_code, Some(&type_name))
                {
                    data.inventory_class = spec.inventory_class;
                    data.dialog_title = spec.title;
                    data.columns = spec.columns;
                    data.direct = spec.direct;
                    data.retrieve_only = spec.retrieve_only;
                }
            }
        }
        if let Some(inventory) = tree.iter().find_map(|(key, value)| {
            if key == "inventory" {
                if let Attr::Tree(tree) = value {
                    return Some(tree);
                }
            }
            None
        }) {
            let slots = if kind == StationKind::Container {
                tree_int(inventory, "qslots")
                    .map(|slots| slots.max(1) as usize)
                    .unwrap_or(data.inventory.len())
            } else {
                kind.slot_count()
            };
            data.inventory = tree_inventory(inventory, slots);
        }
        if kind == StationKind::DisplayCase {
            data.display_have_center =
                tree_bool(&tree, "haveCenterPlacement").unwrap_or(false);
            for (index, rotation) in data.display_rotations.iter_mut().enumerate() {
                *rotation = tree_float(&tree, &format!("rotation{index}")).unwrap_or(0.0);
            }
        }
        if kind == StationKind::Forge {
            // BlockEntityForge inherits BlockEntityContainer, whose inventory
            // tree is written at the root (qslots/slots), not nested under
            // "inventory" like the firepit.
            data.inventory = tree_inventory(&tree, 2);
        }
        if kind == StationKind::Forge && data.inventory.get(0).and_then(Option::as_ref).is_none() {
            if let Some(contents) = tree.iter().find_map(|(key, value)| {
                if key == "contents" {
                    if let Attr::ItemStack(Some(stack)) = value {
                        return Some(stack.to_proto());
                    }
                }
                None
            }) {
                data.inventory[0] = Some(contents);
            }
        }
        match kind {
            StationKind::Extra => {}
            StationKind::Anvil => {
                if let Some(voxels) = tree.iter().find_map(|(key, value)| {
                    if key == "voxels" {
                        if let Attr::ByteArray(bytes) = value {
                            return Some(bytes.clone());
                        }
                    }
                    None
                }) {
                    data.anvil.voxels = deserialize_anvil_voxels(&voxels);
                }
                data.anvil.work_item = tree.iter().find_map(|(key, value)| {
                    if key == "workItemStack" {
                        if let Attr::ItemStack(Some(stack)) = value {
                            return Some(stack.to_proto());
                        }
                    }
                    None
                });
                data.anvil.selected_recipe_id = tree_int(&tree, "selectedRecipeId").unwrap_or(-1);
                data.anvil.rotation = tree_int(&tree, "rotation").unwrap_or(0);
                // Without an asset registry here the metal code is resolved
                // lazily the first time the anvil is used.
            }
            StationKind::AnvilPart => {
                data.hammer_hits = tree_int(&tree, "hammerHits").unwrap_or(0);
            }
            StationKind::Bloomery => {
                data.bloomery_burning = tree_int(&tree, "burning").unwrap_or(0) > 0;
                data.bloomery_until_days =
                    tree_double(&tree, "burningUntilTotalDays").unwrap_or(0.0);
                data.bloomery_start_days =
                    tree_double(&tree, "burningStartTotalDays").unwrap_or(0.0);
            }
            StationKind::Forge => {
                data.forge_partial_fuel = tree_float(&tree, "partialFuelConsumed").unwrap_or(0.0);
                data.forge_burning = tree_int(&tree, "burning").unwrap_or(0) > 0;
                data.forge_last_tick_hours =
                    tree_double(&tree, "lastTickTotalHours").unwrap_or(0.0);
                data.mesh_angle = tree_float(&tree, "meshAngle").unwrap_or(0.0);
            }
            StationKind::Firepit => {
                data.furnace_temperature =
                    tree_float(&tree, "furnaceTemperature").unwrap_or(heating::DEFAULT_TEMPERATURE);
                data.input_temperature =
                    tree_float(&tree, "inputStackTemp").unwrap_or(heating::DEFAULT_TEMPERATURE);
                data.max_temperature = tree_int(&tree, "maxTemperature").unwrap_or(0);
                data.cooking_time = tree_float(&tree, "oreCookingTime").unwrap_or(0.0);
                data.fuel_burn_time = tree_float(&tree, "fuelBurnTime").unwrap_or(0.0);
                data.max_fuel_burn_time = tree_float(&tree, "maxFuelBurnTime").unwrap_or(0.0);
                data.extinguished_hours =
                    tree_double(&tree, "extinguishedTotalHours").unwrap_or(0.0);
                data.can_ignite_fuel = tree_bool(&tree, "canIgniteFuel").unwrap_or(true);
            }
            StationKind::Oven => {
                data.furnace_temperature =
                    tree_float(&tree, "ovenTemperature").unwrap_or(heating::DEFAULT_TEMPERATURE);
                data.fuel_burn_time = tree_float(&tree, "fuelBurnTime").unwrap_or(0.0);
                data.max_fuel_burn_time = tree_float(&tree, "maxFuelBurnTime").unwrap_or(0.0);
                data.max_temperature = tree_int(&tree, "maxTemperature").unwrap_or(300);
                data.baking.resize(4, BakeSlot::default());
                for index in 0..4 {
                    data.baking[index] = BakeSlot {
                        browning_point: tree_float(&tree, &format!("brown{index}"))
                            .unwrap_or(160.0),
                        time_to_bake: tree_float(&tree, &format!("tbake{index}")).unwrap_or(0.0),
                        baked_level: tree_float(&tree, &format!("baked{index}")).unwrap_or(0.0),
                        height_mul: tree_float(&tree, &format!("heightmul{index}")).unwrap_or(1.0),
                        temp: tree_float(&tree, &format!("temp{index}")).unwrap_or(20.0),
                    };
                }
            }
            StationKind::Barrel => {
                data.sealed = tree_bool(&tree, "sealed").unwrap_or(false);
                data.sealed_since_hours =
                    tree_double(&tree, "sealedSinceTotalHours").unwrap_or(0.0);
            }
            StationKind::Container => {
                data.per_player = tree_bool(&tree, "isPerPlayer").unwrap_or(false);
                if let Some((_, Attr::IntArray(quantities))) =
                    tree.iter().find(|(key, _)| key == "Quantities")
                {
                    for (index, quantity) in quantities.iter().enumerate() {
                        if let Some(Some(stack)) = data.inventory.get_mut(index) {
                            stack.stack_size = Some((*quantity).max(0));
                        }
                    }
                }
                if let Some((_, Attr::Tree(players))) =
                    tree.iter().find(|(key, _)| key == "PlayerQuantities")
                {
                    for (uid, value) in players {
                        if let Attr::IntArray(quantities) = value {
                            data.player_quantities.insert(uid.clone(), quantities.clone());
                        }
                    }
                }
            }
            StationKind::CookedContainer | StationKind::Meal | StationKind::Crock => {
                data.meal_recipe_code = crate::food::tree_string(&tree, "recipeCode");
                data.meal_servings = tree_float(&tree, "quantityServings").unwrap_or(0.0);
                data.meal_sealed = tree_bool(&tree, "sealed").unwrap_or(false);
            }
            StationKind::Pie
            | StationKind::Cheese
            | StationKind::CheeseCurdsBundle
            | StationKind::Shelf => {
                data.meal_recipe_code = crate::food::tree_string(&tree, "recipeCode");
                data.meal_servings = tree_float(&tree, "quantityServings").unwrap_or(0.0);
                data.meal_sealed = tree_bool(&tree, "sealed").unwrap_or(false);
                data.curds_state = tree_int(&tree, "state").unwrap_or(0);
                data.curds_squeezed = tree_bool(&tree, "squeezezd").unwrap_or(false);
                data.mesh_angle = tree_float(&tree, "meshAngle").unwrap_or(0.0);
            }
            StationKind::Pulverizer => {
                data.has_l_pounder = tree_bool(&tree, "hasLPounder").unwrap_or(false);
                data.has_r_pounder = tree_bool(&tree, "hasRPounder").unwrap_or(false);
                data.has_axle = tree_bool(&tree, "hasAxle").unwrap_or(false);
            }
            StationKind::HelveHammer => {
                data.hammer_stack = tree.iter().find_map(|(key, value)| {
                    if key == "hammerStack" {
                        if let Attr::ItemStack(Some(stack)) = value {
                            return Some(stack.to_proto());
                        }
                    }
                    None
                });
            }
            StationKind::Windmill => {
                data.sail_length = tree_int(&tree, "sailLength").unwrap_or(0);
                data.turbulence_exposed = tree_bool(&tree, "turbulenceExposed").unwrap_or(false);
            }
            StationKind::Waterwheel => {
                data.construct_stage = tree_int(&tree, "currentStage")
                    .unwrap_or(6)
                    .clamp(0, 6);
                data.construct_wildcards.clear();
                if let Some((_, crate::treeattr::Attr::Tree(subtree))) =
                    tree.iter().find(|(key, _)| key == "wildcards")
                {
                    for (key, value) in subtree {
                        if let crate::treeattr::Attr::Str(value) = value {
                            data.construct_wildcards.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
            StationKind::CreativeRotor => {
                let power = tree_int(&tree, "p").unwrap_or(3);
                let speed = tree_int(&tree, "s").unwrap_or(3);
                data.power_setting = if (1..=10).contains(&power) { power } else { 3 };
                data.speed_setting = speed;
            }
            StationKind::Brake => {
                data.brake_engaged = tree_bool(&tree, "engaged").unwrap_or(false);
            }
            StationKind::GroundStorage => {
                data.gs_burning = tree_bool(&tree, "burning").unwrap_or(false);
                data.gs_burn_start_hours = tree_double(&tree, "lastTickTotalHours").unwrap_or(0.0);
            }
            StationKind::CoalPile => {
                data.gs_burning = tree_bool(&tree, "burning").unwrap_or(false);
                data.gs_burn_start_hours = tree_double(&tree, "lastTickTotalHours").unwrap_or(0.0);
                data.pile_cokable = tree_bool(&tree, "isCokable").unwrap_or(false);
            }
            StationKind::PitKiln => {
                data.pitkiln_stage = tree_int(&tree, "currentBuildStage").unwrap_or(0);
                data.pitkiln_lit = tree_bool(&tree, "lit").unwrap_or(false);
                data.pitkiln_burn_until = tree_double(&tree, "burnUntil").unwrap_or(0.0);
            }
            StationKind::CharcoalPit => {
                data.charcoal_pit_state = tree_int(&tree, "state").unwrap_or(0);
                data.charcoal_pit_lit = tree_bool(&tree, "lit").unwrap_or(true);
                data.charcoal_pit_starting_hours =
                    tree_double(&tree, "startingAfterTotalHours").unwrap_or(0.0);
                data.charcoal_pit_finished_hours =
                    tree_double(&tree, "finishedAfterTotalHours").unwrap_or(0.0);
                data.charcoal_pit_started_by_uid = tree
                    .iter()
                    .find_map(|(key, value)| {
                        if key == "startedByPlayerUid" {
                            if let Attr::Str(value) = value {
                                return Some(value.clone());
                            }
                        }
                        None
                    })
                    .unwrap_or_default();
            }
            StationKind::Bucket => {}
            StationKind::WateringCan => {
                data.watering_seconds = tree_float(&tree, "secondsWateringLeft").unwrap_or(0.0);
                data.mesh_angle = tree_float(&tree, "meshAngle").unwrap_or(0.0);
            }
            StationKind::Mold => {
                data.molten_metal = tree.iter().find_map(|(key, value)| {
                    if key == "contents" || key == "contentsLeft" {
                        if let Attr::ItemStack(Some(stack)) = value {
                            return Some(stack.to_proto());
                        }
                    }
                    None
                });
                data.fill_level = tree_int(&tree, "fillLevel")
                    .or_else(|| tree_int(&tree, "fillLevelLeft"))
                    .unwrap_or(0);
                data.mold_shattered = tree_bool(&tree, "shattered")
                    .or_else(|| tree_bool(&tree, "shatteredLeft"))
                    .unwrap_or(false);
                data.mesh_angle = tree_float(&tree, "meshAngle").unwrap_or(0.0);
            }
            StationKind::ToolRack | StationKind::DisplayCase => {}
            StationKind::Clutch => {
                data.clutch_engaged = tree_bool(&tree, "engaged").unwrap_or(false);
            }
            StationKind::Transmission => {
                data.transmission_engaged = tree_bool(&tree, "engaged").unwrap_or(false);
            }
        }
        let station = Arc::new(Station {
            pos,
            data: Mutex::new(data),
        });
        stations.insert(pos, Arc::clone(&station));
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        Some(station)
    }

    /// Run powered pulverizers and helve hammers from the mechanical graph.
    pub fn tick_mechanical(
        &self,
        state: &crate::session::ServerState,
        speeds: &HashMap<(i32, i32, i32), f32>,
        dt: f32,
    ) {
        let stations: Vec<Arc<Station>> = self
            .stations
            .read()
            .expect("stations lock")
            .values()
            .cloned()
            .collect();
        for station in stations {
            let kind = station.data().kind;
            let speed = match kind {
                StationKind::HelveHammer => {
                    let facing = station.data().facing;
                    let offset = match facing {
                        0 => (0, 0, -1),
                        1 => (1, 0, 0),
                        2 => (0, 0, 1),
                        _ => (-1, 0, 0),
                    };
                    let toggle_pos = (
                        station.pos.0 + offset.0,
                        station.pos.1 + offset.1,
                        station.pos.2 + offset.2,
                    );
                    speeds.get(&toggle_pos).copied().unwrap_or(0.0)
                }
                _ => speeds.get(&station.pos).copied().unwrap_or(0.0),
            };
            if speed.abs() <= 1e-6 {
                continue;
            }
            match kind {
                StationKind::Pulverizer => {
                    let changed = self.tick_pulverizer(state, &station, speed, dt);
                    if changed {
                        crate::session::broadcast_station(state, station.pos, None);
                    }
                }
                StationKind::HelveHammer => {
                    let changed = self.tick_helve(state, &station, speed, dt);
                    if changed {
                        crate::session::broadcast_station(state, station.pos, None);
                    }
                }
                _ => {}
            }
        }
    }

    fn tick_pulverizer(
        &self,
        state: &crate::session::ServerState,
        station: &Station,
        speed: f32,
        dt: f32,
    ) -> bool {
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        let mut data = station.data();
        if !(data.has_axle
            && data.has_l_pounder
            && data.has_r_pounder
            && data.inventory.get(2).and_then(Option::as_ref).is_some())
        {
            return false;
        }
        let mut changed = false;
        let cap_tier = data.cap_tier;
        // BEPulverizer.OnServerTick: dt * abs(network.Speed * 3) * GearedRatio.
        let network_speed = (speed * 3.0).abs();
        let mut remaining = dt;
        while remaining > 1e-6 {
            // BEPulverizer registers a 200 ms server tick.
            let step = remaining.min(0.2);
            if data.inventory.get(0).and_then(Option::as_ref).is_some() {
                data.crush_left_accum += step * network_speed;
                if data.crush_left_accum > 5.0 {
                    data.crush_left_accum = 0.0;
                    changed |= crush_slot(state, assets, &mut data, 0, cap_tier, station.pos);
                }
            }
            if data.inventory.get(1).and_then(Option::as_ref).is_some() {
                data.crush_right_accum += step * network_speed;
                if data.crush_right_accum > 5.0 {
                    data.crush_right_accum = 0.0;
                    changed |= crush_slot(state, assets, &mut data, 1, cap_tier, station.pos);
                }
            }
            remaining -= step;
        }
        if changed {
            data.dirty = true;
        }
        changed
    }

    fn tick_helve(
        &self,
        state: &crate::session::ServerState,
        station: &Station,
        speed: f32,
        dt: f32,
    ) -> bool {
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        let (hammer, facing, mut accum) = {
            let data = station.data();
            (data.hammer_stack.clone(), data.facing, data.hammer_accum)
        };
        // BEHelveHammer registers a 25 ms server tick.
        let mut remaining = dt;
        while remaining > 1e-6 {
            let step = remaining.min(0.025);
            accum += speed.abs() * 0.62 * step * 8.0;
            remaining -= step;
        }
        if hammer.is_none() {
            return false;
        }
        let offset = match facing {
            0 => (0, 0, -1),
            1 => (1, 0, 0),
            2 => (0, 0, 1),
            _ => (-1, 0, 0),
        };
        let toggle_pos = (
            station.pos.0 + offset.0,
            station.pos.1 + offset.1,
            station.pos.2 + offset.2,
        );
        if !toggle_valid_hammer_base(state, toggle_pos, station.pos) {
            return false;
        }
        if helve_obstructed(state, assets, station.pos, facing) {
            return false;
        }
        let anvil_pos = match facing {
            0 => (station.pos.0, station.pos.1, station.pos.2 - 3),
            1 => (station.pos.0 + 3, station.pos.1, station.pos.2),
            2 => (station.pos.0, station.pos.1, station.pos.2 + 3),
            _ => (station.pos.0 - 3, station.pos.1, station.pos.2),
        };
        let Some(anvil_station) = self.station(anvil_pos) else {
            return false;
        };
        if anvil_station.data().kind != StationKind::Anvil {
            return false;
        }
        let hours = state.world.total_seconds() as f64 / 3600.0;
        let mut changed = false;
        while accum > std::f32::consts::FRAC_PI_2 {
            accum -= std::f32::consts::FRAC_PI_2;
            let (voxels_changed, output) = {
                let anvil = anvil_station.data();
                let Some(recipe) = self.smithing.get(anvil.anvil.selected_recipe_id) else {
                    break;
                };
                let work_code = anvil
                    .anvil
                    .work_item
                    .as_ref()
                    .and_then(|stack| stack_code_of(assets, stack))
                    .unwrap_or_default();
                let mode = helve_workable_mode(&work_code, recipe.name.as_deref());
                drop(anvil);
                self.with_anvil(anvil_pos, |anvil| {
                    if anvil.work_item.is_none() {
                        return (false, None);
                    }
                    if !anvil
                        .work_item
                        .as_ref()
                        .is_some_and(|work_item| stack_can_work(state, work_item))
                    {
                        return (false, None);
                    }
                    if mode == HelveWorkableMode::NotWorkable {
                        return (false, None);
                    }
                    // BlockEntityAnvil.OnHelveHammerHit resets the work item
                    // rotation before applying the helve blow.
                    anvil.rotation = 0;
                    if !anvil_on_helve_hit(&mut anvil.voxels, &recipe.voxels, mode) {
                        return (false, None);
                    }
                    if anvil_matches_recipe(&anvil.voxels, &recipe.voxels, anvil.rotation) {
                        let temperature = anvil
                            .work_item
                            .as_ref()
                            .map(|stack| crate::heating::stack_temperature(stack, hours))
                            .unwrap_or(crate::heating::DEFAULT_TEMPERATURE);
                        let mut output = recipe.output.clone();
                        crate::heating::set_stack_temperature(
                            &mut output,
                            temperature,
                            hours,
                            true,
                        );
                        clear_anvil_workspace(anvil);
                        return (true, Some(output));
                    }
                    (true, None)
                })
                .unwrap_or((false, None))
            };
            if voxels_changed {
                changed = true;
            }
            if let Some(output) = output {
                spawn_station_item(state, anvil_pos, output);
                changed = true;
                break;
            }
        }
        if let Some(station) = self.station(station.pos) {
            let mut data = station.data();
            data.hammer_accum = accum;
        }
        changed
    }

    /// Advance perishable items in every station/container inventory.
    pub fn tick_perishables(
        &self,
        assets: &AssetRegistry,
        elapsed_hours: f64,
        total_hours: f64,
    ) -> Vec<(i32, i32, i32)> {
        self.tick_perishables_impl(None, assets, elapsed_hours, total_hours)
    }

    pub fn tick_perishables_with_state(
        &self,
        state: &crate::session::ServerState,
        elapsed_hours: f64,
        total_hours: f64,
    ) -> Vec<(i32, i32, i32)> {
        let Some(assets) = state.assets.as_deref() else {
            return Vec::new();
        };
        self.tick_perishables_impl(Some(state), assets, elapsed_hours, total_hours)
    }

    fn tick_perishables_impl(
        &self,
        state: Option<&crate::session::ServerState>,
        assets: &AssetRegistry,
        elapsed_hours: f64,
        total_hours: f64,
    ) -> Vec<(i32, i32, i32)> {
        let stations: Vec<Arc<Station>> = self
            .stations
            .read()
            .expect("stations lock")
            .values()
            .cloned()
            .collect();
        let mut changed = Vec::new();
        for station in stations {
            let mut data = station.data();
            let mut station_changed = false;
            let rate = station_perish_rate(&data);
            let type_rates = state.and_then(|state| {
                matches!(data.kind, StationKind::Shelf | StationKind::DisplayCase)
                    .then(|| shelf_transition_rates(state, station.pos))
            });
            for slot in data.inventory.iter_mut() {
                let Some(stack) = slot.as_ref() else {
                    continue;
                };
                let advance = if let Some(rates) = type_rates {
                    crate::spoilage::advance_stack_with_type_rates(
                        assets,
                        stack,
                        elapsed_hours,
                        total_hours,
                        rates,
                    )
                } else {
                    crate::spoilage::advance_stack_with_rate(
                        assets,
                        stack,
                        elapsed_hours,
                        total_hours,
                        rate,
                    )
                };
                match advance {
                    crate::spoilage::Advance::Unchanged => {}
                    crate::spoilage::Advance::Changed(next) => {
                        let next = state
                            .and_then(|state| {
                                blue_cheese_transition(
                                    state,
                                    station.pos,
                                    stack,
                                    &next,
                                )
                            })
                            .unwrap_or(next);
                        *slot = Some(next);
                        station_changed = true;
                    }
                    crate::spoilage::Advance::Removed => {
                        *slot = None;
                        station_changed = true;
                    }
                }
            }
            if station_changed {
                data.dirty = true;
                changed.push(station.pos);
            }
        }
        changed
    }

    pub fn positions_in_chunks(
        &self,
        chunks: &std::collections::HashSet<(i32, i32, i32)>,
    ) -> Vec<(i32, i32, i32)> {
        self.stations
            .read()
            .expect("stations lock")
            .keys()
            .filter(|(x, y, z)| {
                chunks.contains(&(x.div_euclid(32), y.div_euclid(32), z.div_euclid(32)))
            })
            .copied()
            .collect()
    }

    /// Remove a station and return its non-empty inventory and work item.
    /// Bloomery break drops: while burning vanilla drops only the fuel and
    /// output slots; the ore is lost with the destroyed kiln.
    pub fn remove_bloomery(&self, pos: (i32, i32, i32), burning: bool) -> Vec<proto::ItemStack> {
        let Some(station) = self.stations.write().expect("stations lock").remove(&pos) else {
            return Vec::new();
        };
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        let data = station.data();
        data.inventory
            .iter()
            .enumerate()
            .filter(|(index, _)| !burning || *index != 1)
            .filter_map(|(_, stack)| stack.clone())
            .collect()
    }

    pub fn remove(&self, pos: (i32, i32, i32)) -> Vec<proto::ItemStack> {
        let Some(station) = self.stations.write().expect("stations lock").remove(&pos) else {
            return Vec::new();
        };
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        let data = station.data();
        let mut drops: Vec<proto::ItemStack> = data.inventory.iter().flatten().cloned().collect();
        if let Some(mut work_item) = data.anvil.work_item.clone() {
            // BlockEntityAnvil.OnBlockBroken serializes the current voxels and
            // recipe id into the dropped work item. It deliberately does not
            // store the rotation; vanilla loses rotation when the anvil breaks.
            set_bytes_attr(
                &mut work_item,
                "voxels",
                serialize_anvil_voxels(&data.anvil.voxels),
            );
            set_int_attr(&mut work_item, "selectedRecipeId", data.anvil.selected_recipe_id);
            drops.push(work_item);
        }
        if let Some(hammer) = &data.hammer_stack {
            drops.push(hammer.clone());
        }
        if let Some(metal) = &data.molten_metal {
            drops.push(metal.clone());
        }
        drops
    }

    pub fn meal_contents(
        &self,
        pos: (i32, i32, i32),
    ) -> Option<(Option<String>, f32, Vec<Option<proto::ItemStack>>)> {
        let station = self.station(pos)?;
        let data = station.data();
        (matches!(
            data.kind,
            StationKind::CookedContainer | StationKind::Meal | StationKind::Crock
        ))
        .then(|| {
            (
                data.meal_recipe_code.clone(),
                data.meal_servings,
                data.inventory.clone(),
            )
        })
    }

    pub fn set_meal(
        &self,
        pos: (i32, i32, i32),
        recipe_code: Option<String>,
        servings: f32,
        contents: Vec<Option<proto::ItemStack>>,
    ) -> bool {
        let Some(station) = self.station(pos) else {
            return false;
        };
        let mut data = station.data();
        if !matches!(
            data.kind,
            StationKind::CookedContainer | StationKind::Meal | StationKind::Crock
        ) {
            return false;
        }
        data.meal_recipe_code = recipe_code;
        data.meal_servings = servings.max(0.0);
        data.inventory = contents;
        let slots = data.kind.slot_count();
        data.inventory.resize(slots, None);
        data.dirty = true;
        drop(data);
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        true
    }

    pub fn set_meal_from_stack(&self, pos: (i32, i32, i32), stack: &proto::ItemStack) -> bool {
        let contents = crate::food::meal_contents(stack);
        self.set_meal(
            pos,
            crate::food::meal_recipe_code(stack),
            crate::food::meal_servings(stack),
            contents,
        )
    }

    pub fn meal_item_stack(
        &self,
        pos: (i32, i32, i32),
        block_code: &str,
        assets: &AssetRegistry,
    ) -> Option<proto::ItemStack> {
        let (recipe_code, servings, contents) = self.meal_contents(pos)?;
        let block = assets.block_by_code(block_code)?;
        let mut stack = proto::ItemStack {
            item_class: Some(0),
            item_id: block.block_id,
            stack_size: Some(1),
            attributes: None,
        };
        crate::food::set_meal_recipe_code(&mut stack, recipe_code.as_deref());
        crate::food::set_meal_servings(&mut stack, servings.max(0.0));
        crate::food::set_meal_contents(&mut stack, &contents);
        if self
            .station(pos)
            .is_some_and(|station| station.data().kind == StationKind::Crock)
        {
            let sealed = self
                .station(pos)
                .is_some_and(|station| station.data().meal_sealed);
            crate::food::set_stack_bool(&mut stack, "sealed", sealed);
        }
        Some(stack)
    }

    pub fn consume_meal(&self, pos: (i32, i32, i32), servings: f32) -> Option<f32> {
        let station = self.station(pos)?;
        let mut data = station.data();
        if !matches!(
            data.kind,
            StationKind::CookedContainer | StationKind::Meal | StationKind::Crock
        ) {
            return None;
        }
        data.meal_servings = (data.meal_servings - servings.max(0.0)).max(0.0);
        data.dirty = true;
        let left = data.meal_servings;
        drop(data);
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        Some(left)
    }

    pub fn with_station_data<R>(
        &self,
        pos: (i32, i32, i32),
        f: impl FnOnce(&mut StationData) -> R,
    ) -> Option<R> {
        let station = self.station(pos)?;
        let mut data = station.data();
        Some(f(&mut data))
    }

    pub fn set_inventory_slot(
        &self,
        pos: (i32, i32, i32),
        slot: usize,
        stack: Option<proto::ItemStack>,
    ) -> bool {
        let Some(station) = self.station(pos) else {
            return false;
        };
        let mut data = station.data();
        if slot >= data.inventory.len() {
            return false;
        }
        data.inventory[slot] = stack;
        data.dirty = true;
        drop(data);
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        true
    }

    pub fn inventory(&self, pos: (i32, i32, i32)) -> Option<Vec<Option<proto::ItemStack>>> {
        self.station(pos)
            .map(|station| station.data().inventory.clone())
    }

    pub fn with_anvil<R>(
        &self,
        pos: (i32, i32, i32),
        f: impl FnOnce(&mut AnvilData) -> R,
    ) -> Option<R> {
        let station = self.station(pos)?;
        if station.data().kind != StationKind::Anvil {
            return None;
        }
        let mut data = station.data();
        let result = f(&mut data.anvil);
        data.dirty = true;
        drop(data);
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        Some(result)
    }

    pub fn anvil(&self, pos: (i32, i32, i32)) -> Option<AnvilData> {
        let station = self.station(pos)?;
        let data = station.data();
        (data.kind == StationKind::Anvil).then(|| data.anvil.clone())
    }

    pub fn resolve_inventory(&self, id: &str) -> Option<((i32, i32, i32), StationKind)> {
        let prefixed = if let Some(rest) = id.strip_prefix("smelting-") {
            Some((StationKind::Firepit, rest))
        } else if let Some(rest) = id.strip_prefix("forge-") {
            Some((StationKind::Forge, rest))
        } else if let Some(rest) = id.strip_prefix("oven-") {
            Some((StationKind::Oven, rest))
        } else if let Some(rest) = id.strip_prefix("barrel-") {
            Some((StationKind::Barrel, rest))
        } else {
            None
        };
        if let Some((kind, rest)) = prefixed {
            if let Some(pos) = parse_station_pos(rest) {
                if let Some(station) = self.station(pos) {
                    let actual = station.data().kind;
                    if actual == kind {
                        return Some((pos, actual));
                    }
                }
            }
        }
        // Container inventory ids use their inventory class (`chest-1, 2, 3`)
        // rather than a fixed prefix, so fall back to an exact match scan.
        let stations = self.stations.read().expect("stations lock");
        for (pos, station) in stations.iter() {
            let data = station.data();
            if data.kind != StationKind::Container {
                continue;
            }
            let candidate = format!("{}-{}, {}, {}", data.inventory_class, pos.0, pos.1, pos.2);
            if candidate == id {
                return Some((*pos, StationKind::Container));
            }
        }
        None
    }

    pub fn inventory_id(&self, pos: (i32, i32, i32)) -> Option<String> {
        let station = self.station(pos)?;
        let kind = station.data().kind;
        Some(match kind {
            StationKind::Firepit => format!("smelting-{}/{}/{}", pos.0, pos.1, pos.2),
            StationKind::Forge => format!("forge-{}/{}/{}", pos.0, pos.1, pos.2),
            StationKind::Oven => format!("oven-{}, {}, {}", pos.0, pos.1, pos.2),
            StationKind::Barrel => format!("barrel-{}, {}, {}", pos.0, pos.1, pos.2),
            StationKind::Container => format!(
                "{}-{}, {}, {}",
                station.data().inventory_class,
                pos.0,
                pos.1,
                pos.2
            ),
            StationKind::Extra => format!(
                "{}-{}, {}, {}",
                station.data().entity_class,
                pos.0,
                pos.1,
                pos.2
            ),
            StationKind::ToolRack => format!("toolrack-{}, {}, {}", pos.0, pos.1, pos.2),
            StationKind::DisplayCase => {
                format!("displaycase-{}, {}, {}", pos.0, pos.1, pos.2)
            }
            StationKind::Clutch
            | StationKind::Transmission
            | StationKind::Waterwheel
            | StationKind::AnvilPart
            | StationKind::Bloomery
            | StationKind::CreativeRotor => return None,
            StationKind::Anvil
            | StationKind::Pulverizer
            | StationKind::HelveHammer
            | StationKind::Mold
            | StationKind::Bucket
            | StationKind::WateringCan
            | StationKind::Windmill
            | StationKind::Brake
            | StationKind::GroundStorage
            | StationKind::CoalPile
            | StationKind::PitKiln
            | StationKind::CharcoalPit
            | StationKind::CookedContainer
            | StationKind::Meal
            | StationKind::Crock
            | StationKind::Pie
            | StationKind::Cheese
            | StationKind::CheeseCurdsBundle
            | StationKind::Shelf => return None,
        })
    }

    pub fn snapshot(&self) -> Vec<SavedStation> {
        self.stations
            .read()
            .expect("stations lock")
            .values()
            .map(|station| {
                let data = station.data();
                SavedStation {
                    x: station.pos.0,
                    y: station.pos.1,
                    z: station.pos.2,
                    kind: data.kind.as_str().to_string(),
                    inventory: data
                        .inventory
                        .iter()
                        .map(|stack| stack.as_ref().map(SavedStack::from))
                        .collect(),
                    anvil: (data.kind == StationKind::Anvil).then(|| SavedAnvil {
                        voxels: data.anvil.voxels.clone(),
                        selected_recipe_id: data.anvil.selected_recipe_id,
                        rotation: data.anvil.rotation,
                        work_item: data.anvil.work_item.as_ref().map(SavedStack::from),
                        metal: data.anvil.metal.clone(),
                        tier: data.anvil.tier,
                    }),
                    hammer_hits: data.hammer_hits,
                    per_player: data.per_player,
                    player_quantities: data.player_quantities.clone(),
                    bloomery_burning: data.bloomery_burning,
                    bloomery_until_days: data.bloomery_until_days,
                    bloomery_start_days: data.bloomery_start_days,
                    furnace_temperature: data.furnace_temperature,
                    input_temperature: data.input_temperature,
                    max_temperature: data.max_temperature,
                    fuel_burn_time: data.fuel_burn_time,
                    max_fuel_burn_time: data.max_fuel_burn_time,
                    cooking_time: data.cooking_time,
                    forge_burning: data.forge_burning,
                    forge_partial_fuel: data.forge_partial_fuel,
                    forge_last_tick_hours: data.forge_last_tick_hours,
                    forge_extra_oxygen: data.forge_extra_oxygen,
                    can_ignite_fuel: data.can_ignite_fuel,
                    extinguished_hours: data.extinguished_hours,
                    sealed: data.sealed,
                    sealed_since_hours: data.sealed_since_hours,
                    barrel_recipe_code: data.barrel_recipe_code.clone(),
                    barrel_output_size: data.barrel_output_size,
                    inventory_class: data.inventory_class.clone(),
                    dialog_title: data.dialog_title.clone(),
                    columns: data.columns,
                    entity_class: data.entity_class.clone(),
                    direct: data.direct,
                    charcoal_pit_state: data.charcoal_pit_state,
                    charcoal_pit_lit: data.charcoal_pit_lit,
                    charcoal_pit_starting_hours: data.charcoal_pit_starting_hours,
                    charcoal_pit_finished_hours: data.charcoal_pit_finished_hours,
                    charcoal_pit_started_by_uid: data.charcoal_pit_started_by_uid.clone(),
                    storage_props: data.storage_props.clone(),
                    force_storage_props: data.force_storage_props,
                    pile_burning: data.gs_burning,
                    pile_burn_start_hours: data.gs_burn_start_hours,
                    pile_cokable: data.pile_cokable,
                    extra: data.extra.clone(),
                    baking: data.baking.clone(),
                    has_l_pounder: data.has_l_pounder,
                    has_r_pounder: data.has_r_pounder,
                    has_axle: data.has_axle,
                    cap_tier: data.cap_tier,
                    hammer_stack: data.hammer_stack.as_ref().map(SavedStack::from),
                    facing: data.facing,
                    molten_metal: data.molten_metal.as_ref().map(SavedStack::from),
                    fill_level: data.fill_level,
                    required_units: data.required_units,
                    mold_shattered: data.mold_shattered,
                    mesh_angle: data.mesh_angle,
                    pitkiln_stage: data.pitkiln_stage,
                    pitkiln_lit: data.pitkiln_lit,
                    pitkiln_burn_until: data.pitkiln_burn_until,
                    pitkiln_burn_time: data.pitkiln_burn_time,
                    sail_length: data.sail_length,
                    turbulence_exposed: data.turbulence_exposed,
                    construct_stage: data.construct_stage,
                    construct_wildcards: data.construct_wildcards.clone(),
                    power_setting: data.power_setting,
                    speed_setting: data.speed_setting,
                    brake_engaged: data.brake_engaged,
                    display_have_center: data.display_have_center,
                    display_rotations: data.display_rotations,
                    container_type: data.container_type.clone(),
                    retrieve_only: data.retrieve_only,
                    clutch_engaged: data.clutch_engaged,
                    transmission_engaged: data.transmission_engaged,
                    watering_seconds: data.watering_seconds,
                    meal_recipe_code: data.meal_recipe_code.clone(),
                    meal_servings: data.meal_servings,
                    meal_sealed: data.meal_sealed,
                    curds_state: data.curds_state,
                    curds_squeezed: data.curds_squeezed,
                    curds_squeeze_until: data.curds_squeeze_until,
                }
            })
            .collect()
    }

    pub fn restore(&self, saved: &[SavedStation]) {
        let mut stations = self.stations.write().expect("stations lock");
        for entry in saved {
            let Some(kind) = StationKind::from_str(&entry.kind) else {
                continue;
            };
            let mut data =
                StationData::new(kind, entry.anvil.as_ref().map(|a| a.tier).unwrap_or(0));
            data.inventory = entry
                .inventory
                .iter()
                .map(|stack| stack.as_ref().map(proto::ItemStack::from))
                .collect();
            if kind == StationKind::Container {
                data.inventory_class = if entry.inventory_class.is_empty() {
                    "chest".to_string()
                } else {
                    entry.inventory_class.clone()
                };
                data.dialog_title = if entry.dialog_title.is_empty() {
                    "Chest".to_string()
                } else {
                    entry.dialog_title.clone()
                };
                data.columns = entry.columns.max(1);
                data.entity_class = if entry.entity_class.is_empty() {
                    "GenericTypedContainer".to_string()
                } else {
                    entry.entity_class.clone()
                };
                data.direct = entry.direct;
                data.baking = entry.baking.clone();
                data.baking.resize(4, BakeSlot::default());
                data.inventory.resize(data.inventory.len().max(1), None);
            } else if kind == StationKind::Extra {
                data.extra = entry.extra.clone();
                data.entity_class = entry.entity_class.clone();
                let slots = crate::extra::slot_count(&entry.entity_class);
                data.inventory.resize(slots, None);
            } else {
                data.inventory.resize(kind.slot_count(), None);
            }
            data.hammer_hits = entry.hammer_hits.max(0);
            data.per_player = entry.per_player;
            data.player_quantities = entry.player_quantities.clone();
            data.bloomery_burning = entry.bloomery_burning;
            data.bloomery_until_days = entry.bloomery_until_days;
            data.bloomery_start_days = entry.bloomery_start_days;
            if let Some(anvil) = &entry.anvil {
                data.anvil.voxels = if anvil.voxels.len() == 16 * 6 * 16 {
                    anvil.voxels.clone()
                } else {
                    vec![0; 16 * 6 * 16]
                };
                data.anvil.selected_recipe_id = anvil.selected_recipe_id;
                data.anvil.rotation = anvil.rotation;
                data.anvil.work_item = anvil.work_item.as_ref().map(proto::ItemStack::from);
                data.anvil.metal = anvil.metal.clone();
                data.anvil.tier = anvil.tier;
            }
            data.furnace_temperature = entry.furnace_temperature.max(0.0);
            data.input_temperature = entry.input_temperature.max(0.0);
            data.max_temperature = entry.max_temperature.max(0);
            data.fuel_burn_time = entry.fuel_burn_time.max(0.0);
            data.max_fuel_burn_time = entry.max_fuel_burn_time.max(0.0);
            data.cooking_time = entry.cooking_time.max(0.0);
            data.forge_burning = entry.forge_burning;
            data.forge_partial_fuel = entry.forge_partial_fuel.max(0.0);
            data.forge_last_tick_hours = if entry.forge_last_tick_hours > 0.0 {
                entry.forge_last_tick_hours
            } else {
                -1.0
            };
            data.forge_extra_oxygen = entry.forge_extra_oxygen.max(0.0);
            data.can_ignite_fuel = entry.can_ignite_fuel;
            data.extinguished_hours = entry.extinguished_hours;
            data.sealed = entry.sealed;
            data.sealed_since_hours = entry.sealed_since_hours;
            data.barrel_recipe_code = entry.barrel_recipe_code.clone();
            data.barrel_output_size = entry.barrel_output_size;
            data.has_l_pounder = entry.has_l_pounder;
            data.has_r_pounder = entry.has_r_pounder;
            data.has_axle = entry.has_axle;
            data.cap_tier = entry.cap_tier;
            data.hammer_stack = entry.hammer_stack.as_ref().map(proto::ItemStack::from);
            data.facing = entry.facing;
            data.molten_metal = entry.molten_metal.as_ref().map(proto::ItemStack::from);
            data.fill_level = entry.fill_level;
            data.required_units = entry.required_units.max(1);
            data.mold_shattered = entry.mold_shattered;
            data.mesh_angle = entry.mesh_angle;
            data.pitkiln_stage = entry.pitkiln_stage;
            data.pitkiln_lit = entry.pitkiln_lit;
            data.pitkiln_burn_until = entry.pitkiln_burn_until;
            data.pitkiln_burn_time = entry.pitkiln_burn_time.max(0.0);
            data.charcoal_pit_state = entry.charcoal_pit_state;
            data.charcoal_pit_lit = entry.charcoal_pit_lit;
            data.charcoal_pit_starting_hours = entry.charcoal_pit_starting_hours;
            data.charcoal_pit_finished_hours = entry.charcoal_pit_finished_hours;
            data.charcoal_pit_started_by_uid = entry.charcoal_pit_started_by_uid.clone();
            data.storage_props = entry.storage_props.clone();
            data.force_storage_props = entry.force_storage_props;
            data.gs_burning = entry.pile_burning;
            data.gs_burn_start_hours = entry.pile_burn_start_hours;
            data.pile_cokable = entry.pile_cokable;
            data.sail_length = entry.sail_length;
            data.turbulence_exposed = entry.turbulence_exposed;
            data.construct_stage = entry.construct_stage.clamp(0, 6);
            data.construct_wildcards = entry.construct_wildcards.clone();
            data.power_setting = if (1..=10).contains(&entry.power_setting) {
                entry.power_setting
            } else {
                3
            };
            data.speed_setting = entry.speed_setting.clamp(0, 10);
            data.brake_engaged = entry.brake_engaged;
            data.display_have_center = entry.display_have_center;
            data.display_rotations = entry.display_rotations;
            data.container_type = entry.container_type.clone();
            data.retrieve_only = entry.retrieve_only;
            data.clutch_engaged = entry.clutch_engaged;
            data.transmission_engaged = entry.transmission_engaged;
            data.watering_seconds = entry.watering_seconds.max(0.0);
            data.meal_recipe_code = entry.meal_recipe_code.clone();
            data.meal_servings = entry.meal_servings;
            data.meal_sealed = entry.meal_sealed;
            data.curds_state = entry.curds_state;
            data.curds_squeezed = entry.curds_squeezed;
            data.curds_squeeze_until = entry.curds_squeeze_until;
            stations.insert(
                (entry.x, entry.y, entry.z),
                Arc::new(Station {
                    pos: (entry.x, entry.y, entry.z),
                    data: Mutex::new(data),
                }),
            );
        }
        if !saved.is_empty() {
            tracing::info!("restored {} crafting station(s)", saved.len());
        }
    }

    /// Replace a fired pit kiln with the vanilla ground-storage pile. Called
    /// by the station tick loop after `step_pit_kiln` marks it fired.
    pub fn finish_fired_pit_kiln(
        &self,
        state: &crate::session::ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
    ) -> bool {
        let Some(station) = self.station(pos) else {
            return false;
        };
        let (mut inventory, fired, storage_props) = {
            let data = station.data();
            if data.kind != StationKind::PitKiln || !data.pitkiln_fired {
                return false;
            }
            (data.inventory.clone(), true, data.storage_props.clone())
        };
        if fired && crate::session::pit_kiln_supported(state, pos) {
            for slot in inventory.iter_mut().take(4) {
                let Some(stack) = slot.clone() else {
                    continue;
                };
                let Some(mut fired_stack) = heating::smelted_stack(assets, &stack) else {
                    continue;
                };
                let ratio = heating::smelt_ratio(assets, &stack).max(1);
                fired_stack.stack_size = Some(stack.stack_size.unwrap_or(1) / ratio);
                *slot = Some(fired_stack);
            }
        }
        if !fired {
            return false;
        }
        let Some(ground_id) = assets
            .block_by_code("groundstorage")
            .and_then(|block| block.block_id)
        else {
            return false;
        };
        // Remove first so worldsim does not spill the kiln contents.
        self.remove(pos);
        state.worldsim.set_block(state, pos, ground_id);
        let Some(station) = self.ensure_block(pos, "GroundStorage", "groundstorage") else {
            return false;
        };
        {
            let mut data = station.data();
            data.inventory.resize(4, None);
            for (index, stack) in inventory.iter().take(4).enumerate() {
                data.inventory[index] = stack.clone();
            }
            // Vanilla `KillFire(true)` calls
            // `ForceStorageProps(storeprops ?? StorageProps)`. Piles of fired
            // tool molds are no longer ground-storable as items, so the
            // original raw-item layout must be sent to the client explicitly.
            let fired_props = inventory
                .iter()
                .take(4)
                .flatten()
                .next()
                .and_then(|stack| crate::session::ground_storable_props_json(state, stack));
            data.storage_props = fired_props.or(storage_props);
            data.force_storage_props = true;
            data.dirty = true;
        }
        true
    }

    pub fn ignite_oven(&self, pos: (i32, i32, i32), assets: &AssetRegistry) -> bool {
        let Some(station) = self.station(pos) else {
            return false;
        };
        let mut data = station.data();
        if data.kind != StationKind::Oven || data.fuel_burn_time > 0.0 {
            return false;
        }
        let Some(fuel) = data.inventory.get(4).and_then(Option::as_ref).cloned() else {
            return false;
        };
        let is_fuel = crate::food::collectible_attributes(assets, &fuel)
            .and_then(|value| {
                value
                    .get("isClayOvenFuel")
                    .and_then(|value| value.as_bool())
            })
            .unwrap_or(false)
            || crate::heating::combustible(assets, &fuel)
                .and_then(|props| props.burn_temperature)
                .unwrap_or(0)
                > 0;
        if !is_fuel {
            return false;
        }
        let size = fuel.stack_size.unwrap_or(1).max(1);
        data.fuel_burn_time = 45.0 + size as f32 * 5.0;
        data.max_fuel_burn_time = data.fuel_burn_time;
        data.max_temperature = 300;
        data.dirty = true;
        drop(data);
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        true
    }

    pub fn seal_barrel(&self, pos: (i32, i32, i32), assets: &AssetRegistry, hours: f64) -> bool {
        let Some(station) = self.station(pos) else {
            return false;
        };
        let mut data = station.data();
        if data.kind != StationKind::Barrel || data.sealed {
            return false;
        }
        let Some((recipe, output_size)) =
            match_barrel_recipe(assets, &self.barrel, &data.inventory)
        else {
            return false;
        };
        if recipe.seal_hours <= 0.0 {
            apply_barrel_output(&mut data, assets, recipe, output_size);
            data.dirty = true;
            drop(data);
            self.revision.fetch_add(1, Ordering::AcqRel);
            self.dirty.store(true, Ordering::Release);
            return true;
        }
        data.sealed = true;
        data.sealed_since_hours = hours;
        data.barrel_recipe_code = Some(recipe.code.clone());
        data.barrel_output_size = output_size;
        data.dirty = true;
        drop(data);
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        true
    }

    /// Advance charcoal pits. Vanilla runs `BlockEntityCharcoalPit.OnServerTick`
    /// every 3 seconds; this keeps a small accumulator and returns positions
    /// whose block-entity tree changed. Conversion edits blocks directly.
    /// `BlockEntityGroundStorage.TryIgnite`: light a pile whose first slot
    /// holds a `burnHoursPerItem` item burning hotter than 200 C.
    pub fn try_ignite_ground_storage(
        &self,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        total_hours: f64,
    ) -> bool {
        let Some(station) = self.station(pos) else {
            return false;
        };
        let mut data = station.data();
        if data.kind != StationKind::GroundStorage
            || data.gs_burning
            || !ground_storage_can_ignite(assets, &data)
        {
            return false;
        }
        data.gs_burning = true;
        data.gs_burn_start_hours = total_hours;
        data.gs_burn_accum = 0.0;
        data.dirty = true;
        true
    }

    /// `BlockEntityGroundStorage.OnBurningTickServer`, registered every
    /// 10 s while a pile burns: ignite one neighbouring pile or spread fire,
    /// then consume one item per `burnHoursPerItem` and remove the block when
    /// the pile is gone. Changed piles are marked dirty for the station
    /// broadcast in `step`.
    pub fn step_burning_ground_storage(&self, state: &crate::session::ServerState, dt: f32) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let stations: Vec<Arc<Station>> = self
            .stations
            .read()
            .expect("stations lock")
            .values()
            .cloned()
            .collect();
        for station in stations {
            let pos = station.pos;
            {
                let mut data = station.data();
                if data.kind != StationKind::GroundStorage || !data.gs_burning {
                    continue;
                }
                data.gs_burn_accum += dt;
                if data.gs_burn_accum < 10.0 {
                    continue;
                }
                data.gs_burn_accum -= 10.0;
            }
            let hours = state.world.total_seconds() as f64 / 3600.0;
            let mut rng = BurnRng::new(hours, pos);
            let mut facings = BURN_FACINGS;
            rng.shuffle(&mut facings);
            for offset in facings {
                let npos = (pos.0 + offset.0, pos.1 + offset.1, pos.2 + offset.2);
                let neighbour_kind = self.station(npos).map(|neighbour| neighbour.data().kind);
                if neighbour_kind == Some(StationKind::CoalPile) {
                    self.try_ignite_coal_pile(npos, hours);
                    if rng.next_f64() < 0.75 {
                        break;
                    }
                } else if neighbour_kind == Some(StationKind::GroundStorage) {
                    self.try_ignite_ground_storage(assets, npos, hours);
                    if rng.next_f64() < 0.75 {
                        break;
                    }
                } else if state.config.allow_fire_spread
                    && 0.5 > rng.next_f64()
                    && self.try_spread_fire_to(state, assets, npos, hours)
                    && rng.next_f64() < 0.75
                {
                    break;
                }
            }
            let burned_out = {
                let mut data = station.data();
                if data.kind != StationKind::GroundStorage || !data.gs_burning {
                    continue;
                }
                let per_item = ground_storage_burn_hours(assets, &data) as f64;
                let mut burned_out = false;
                let mut consumed = false;
                while hours - data.gs_burn_start_hours > per_item {
                    data.gs_burn_start_hours += per_item;
                    let empty = match data.inventory.first_mut() {
                        Some(Some(stack)) => {
                            let size = stack.stack_size.unwrap_or(1) - 1;
                            stack.stack_size = Some(size);
                            size <= 0
                        }
                        _ => true,
                    };
                    if empty {
                        if let Some(slot) = data.inventory.first_mut() {
                            *slot = None;
                        }
                        burned_out = true;
                        break;
                    }
                    consumed = true;
                }
                if consumed && !burned_out {
                    data.dirty = true;
                }
                burned_out
            };
            if burned_out {
                // `SetBlock(0, Pos)`: the pile and any other slots vanish.
                self.remove(pos);
                state.worldsim.set_block(state, pos, 0);
            }
        }
    }

    /// `BlockEntityCoalPile.TryIgnite`.
    pub fn try_ignite_coal_pile(&self, pos: (i32, i32, i32), total_hours: f64) -> bool {
        let Some(station) = self.station(pos) else {
            return false;
        };
        let mut data = station.data();
        if data.kind != StationKind::CoalPile || data.gs_burning {
            return false;
        }
        data.gs_burning = true;
        data.gs_burn_start_hours = total_hours;
        data.gs_burn_accum = 0.0;
        data.dirty = true;
        true
    }

    /// `BlockEntityCoalPile.Extinguish`. Returns whether the pile was burning.
    pub fn extinguish_coal_pile(&self, pos: (i32, i32, i32)) -> bool {
        let Some(station) = self.station(pos) else {
            return false;
        };
        let mut data = station.data();
        if data.kind != StationKind::CoalPile || !data.gs_burning {
            return false;
        }
        data.gs_burning = false;
        data.dirty = true;
        true
    }

    /// `BlockEntityCoalPile.OnBurningTickServer`, registered every 10 s while
    /// a pile burns: ignite one neighbouring coal or ground-storage pile,
    /// then either cook coke inside a complete coke oven (12 hours) or burn
    /// one item every `BurnHoursPerLayer / 2` hours, removing the block once
    /// the pile is gone. Returns the positions whose layer count changed.
    pub fn step_burning_coal_piles(
        &self,
        state: &crate::session::ServerState,
        dt: f32,
    ) -> Vec<(i32, i32, i32)> {
        let mut changed_layers = Vec::new();
        let Some(assets) = state.assets.as_deref() else {
            return changed_layers;
        };
        let stations: Vec<Arc<Station>> = self
            .stations
            .read()
            .expect("stations lock")
            .values()
            .cloned()
            .collect();
        for station in stations {
            let pos = station.pos;
            {
                let mut data = station.data();
                if data.kind != StationKind::CoalPile || !data.gs_burning {
                    continue;
                }
                data.gs_burn_accum += dt;
                if data.gs_burn_accum < 10.0 {
                    continue;
                }
                data.gs_burn_accum -= 10.0;
            }
            let hours = state.world.total_seconds() as f64 / 3600.0;
            let mut rng = BurnRng::new(hours, pos);
            let mut facings = BURN_FACINGS;
            rng.shuffle(&mut facings);
            for offset in facings {
                let npos = (pos.0 + offset.0, pos.1 + offset.1, pos.2 + offset.2);
                let kind = self.station(npos).map(|neighbour| neighbour.data().kind);
                match kind {
                    Some(StationKind::CoalPile) => {
                        if self.try_ignite_coal_pile(npos, hours) {
                            changed_layers.push(npos);
                        }
                    }
                    Some(StationKind::GroundStorage) => {
                        self.try_ignite_ground_storage(assets, npos, hours);
                    }
                    _ => continue,
                }
                if rng.next_f64() < 0.75 {
                    break;
                }
            }
            let cokable = coal_pile_coke_rate(assets, &station.data()) > 0.0
                && coke_oven_complete(state, assets, pos);
            let burned_out = {
                let mut data = station.data();
                if data.kind != StationKind::CoalPile || !data.gs_burning {
                    continue;
                }
                let rate = coal_pile_coke_rate(assets, &data);
                if rate > 0.0 {
                    data.pile_cokable = cokable;
                }
                if rate > 0.0 && cokable {
                    if hours - data.gs_burn_start_hours > 12.0 {
                        let size = data.inventory.first().and_then(Option::as_ref)
                            .and_then(|stack| stack.stack_size)
                            .unwrap_or(0);
                        let coke = assets.item_by_code("coke").and_then(|item| item.item_id);
                        let out = (size as f32 * rate) as i32;
                        data.gs_burning = false;
                        data.dirty = true;
                        match coke {
                            Some(id) if out > 0 => {
                                data.inventory[0] = Some(proto::ItemStack {
                                    item_class: Some(1),
                                    item_id: Some(id),
                                    stack_size: Some(out),
                                    attributes: None,
                                });
                                changed_layers.push(pos);
                                false
                            }
                            // A one-item pile converts to an empty stack.
                            _ => true,
                        }
                    } else {
                        data.dirty = true;
                        false
                    }
                } else {
                    let mut burned_out = false;
                    let mut consumed = false;
                    while hours - data.gs_burn_start_hours > f64::from(COAL_PILE_BURN_HOURS_PER_LAYER / 2.0) {
                        data.gs_burn_start_hours += f64::from(COAL_PILE_BURN_HOURS_PER_LAYER / 2.0);
                        let empty = match data.inventory.first_mut() {
                            Some(Some(stack)) => {
                                let size = stack.stack_size.unwrap_or(1) - 1;
                                stack.stack_size = Some(size);
                                size <= 0
                            }
                            _ => true,
                        };
                        if empty {
                            burned_out = true;
                            break;
                        }
                        consumed = true;
                    }
                    if consumed && !burned_out {
                        data.dirty = true;
                        changed_layers.push(pos);
                    }
                    burned_out
                }
            };
            if burned_out {
                // `SetBlock(0, Pos)`: removed, not broken, so nothing drops.
                self.remove(pos);
                state.worldsim.set_block(state, pos, 0);
                changed_layers.push(pos);
            }
        }
        changed_layers
    }

    /// `BEBehaviorBurning.TrySpreadTo` as called by a burning pile (no
    /// `startedByPlayerUid`, so no claim check): place fire in a replaceable
    /// cell next to fuel, or ignite a neighbouring pile.
    fn try_spread_fire_to(
        &self,
        state: &crate::session::ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
        hours: f64,
    ) -> bool {
        let pile = self
            .station(pos)
            .is_some_and(|station| station.data().kind == StationKind::GroundStorage);
        let id = crate::blocks::effective_block_id(state, pos);
        let block = assets.block(id);
        let replaceable = if id == 0 {
            9999
        } else {
            block.and_then(|block| block.replacable).unwrap_or(0)
        };
        if replaceable < 6000 && !pile {
            return false;
        }
        // A fire block's own `BEBehaviorBurning` is already burning.
        if block.and_then(|block| block.code.as_deref()) == Some("fire") {
            return false;
        }
        let mut has_fuel = BURN_FACINGS.iter().any(|offset| {
            let npos = (pos.0 + offset.0, pos.1 + offset.1, pos.2 + offset.2);
            self.fire_can_burn(state, assets, npos) && !has_burning_behavior(state, assets, npos)
        });
        let can_ignite_pile = pile
            && self.station(pos).is_some_and(|station| {
                let data = station.data();
                !data.gs_burning && ground_storage_can_ignite(assets, &data)
            });
        if !has_fuel && can_ignite_pile {
            has_fuel = true;
        }
        if !has_fuel {
            return false;
        }
        // `SpreadTo`: an idle pile is ignited, anything else becomes fire.
        if pile {
            self.try_ignite_ground_storage(assets, pos, hours);
            return true;
        }
        let Some(fire_id) = assets
            .block_by_code("fire")
            .and_then(|block| block.block_id)
        else {
            return false;
        };
        state.worldsim.set_block(state, pos, fire_id);
        state
            .worldsim
            .schedule(pos, crate::worldsim::TickKind::Fire, 1);
        true
    }

    /// `BEBehaviorBurning.canBurn`: combustible `BurnDuration` (or the
    /// ground-storage `ICombustible` duration) and not reinforced.
    fn fire_can_burn(
        &self,
        state: &crate::session::ServerState,
        assets: &AssetRegistry,
        pos: (i32, i32, i32),
    ) -> bool {
        let id = crate::blocks::effective_block_id(state, pos);
        let block_duration = assets
            .block(id)
            .and_then(|block| block.combustible_props.as_ref())
            .and_then(|props| props.burn_duration)
            .unwrap_or(0);
        let burns = block_duration > 0
            || self.station(pos).is_some_and(|station| {
                let data = station.data();
                data.kind == StationKind::GroundStorage
                    && data
                        .inventory
                        .iter()
                        .flatten()
                        .next()
                        .and_then(|stack| heating::combustible(assets, stack))
                        .and_then(|props| props.burn_duration)
                        .unwrap_or(0)
                        > 0
            });
        burns
            && !state
                .world
                .reinforcement_at(pos)
                .is_some_and(|reinforcement| reinforcement.strength > 0)
    }

    pub fn step_charcoal_pits(
        &self,
        state: &crate::session::ServerState,
        dt: f32,
    ) -> Vec<(i32, i32, i32)> {
        const BURN_HOURS: f64 = 18.0;
        let stations: Vec<Arc<Station>> = self
            .stations
            .read()
            .expect("stations lock")
            .values()
            .cloned()
            .collect();
        let mut changed = Vec::new();
        for station in stations {
            let pos = station.pos;
            let (lit, pit_state, starting, mut finished) = {
                let mut data = station.data();
                if data.kind != StationKind::CharcoalPit {
                    continue;
                }
                data.charcoal_pit_accum += dt;
                if data.charcoal_pit_accum < 3.0 {
                    continue;
                }
                data.charcoal_pit_accum = 0.0;
                (
                    data.charcoal_pit_lit,
                    data.charcoal_pit_state,
                    data.charcoal_pit_starting_hours,
                    data.charcoal_pit_finished_hours,
                )
            };
            if !lit {
                continue;
            }
            let now = state.world.total_seconds() as f64 / 3600.0;
            if pit_state == 0 {
                if now >= starting {
                    let mut data = station.data();
                    if data.kind == StationKind::CharcoalPit
                        && data.charcoal_pit_lit
                        && data.charcoal_pit_state == 0
                    {
                        data.charcoal_pit_state = 1;
                        data.charcoal_pit_finished_hours = now + BURN_HOURS;
                        data.dirty = true;
                        finished = data.charcoal_pit_finished_hours;
                        tracing::info!(
                            "charcoal pit at {}/{}/{} finished warming up, burning until hour {:.2}",
                            pos.0,
                            pos.1,
                            pos.2,
                            finished
                        );
                    }
                    drop(data);
                    changed.push(pos);
                }
                continue;
            }
            let Some(holes) = self.find_charcoal_pit_holes(state, pos) else {
                continue;
            };
            if !holes.is_empty() {
                let mut data = station.data();
                if data.kind == StationKind::CharcoalPit
                    && data.charcoal_pit_lit
                    && data.charcoal_pit_state != 2
                {
                    data.charcoal_pit_state = 2;
                    data.charcoal_pit_finished_hours = now + BURN_HOURS;
                    data.dirty = true;
                    tracing::info!(
                        "charcoal pit at {}/{}/{} unsealed: {} holes at {:?}",
                        pos.0,
                        pos.1,
                        pos.2,
                        holes.len(),
                        holes.iter().take(8).collect::<Vec<_>>()
                    );
                } else if data.kind == StationKind::CharcoalPit && data.charcoal_pit_lit {
                    // Vanilla resets the timer on every unsealed tick.
                    data.charcoal_pit_finished_hours = now + BURN_HOURS;
                }
                let started_by = data.charcoal_pit_started_by_uid.clone();
                drop(data);
                changed.extend(self.ignite_charcoal_pit_holes(state, pos, &started_by, &holes));
                changed.push(pos);
            } else {
                let was_sealed = pit_state == 1;
                let mut data = station.data();
                if data.kind == StationKind::CharcoalPit && data.charcoal_pit_lit {
                    if data.charcoal_pit_state != 1 {
                        data.charcoal_pit_state = 1;
                        data.dirty = true;
                        tracing::info!(
                            "charcoal pit at {}/{}/{} sealed again",
                            pos.0,
                            pos.1,
                            pos.2
                        );
                    }
                    finished = data.charcoal_pit_finished_hours;
                }
                drop(data);
                if !was_sealed {
                    changed.push(pos);
                }
                if now >= finished {
                    tracing::info!(
                        "charcoal pit at {}/{}/{} finished, converting to charcoal",
                        pos.0,
                        pos.1,
                        pos.2
                    );
                    self.convert_charcoal_pit(state, pos);
                    changed.retain(|candidate| *candidate != pos);
                }
            }
        }
        changed
    }

    fn find_charcoal_pit_holes(
        &self,
        state: &crate::session::ServerState,
        origin: (i32, i32, i32),
    ) -> Option<HashSet<(i32, i32, i32)>> {
        const FACES: [((i32, i32, i32), usize, usize); 6] = [
            ((0, 0, -1), 0, 2),
            ((1, 0, 0), 1, 3),
            ((0, 0, 1), 2, 0),
            ((-1, 0, 0), 3, 1),
            ((0, 1, 0), 4, 5),
            ((0, -1, 0), 5, 4),
        ];
        let assets = state.assets.as_deref()?;
        let charcoal_pit_id = assets
            .block_by_code("charcoalpit")
            .and_then(|block| block.block_id)?;
        let mut holes = HashSet::new();
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(origin);
        queue.push_back(origin);
        let mut min_pos = origin;
        let mut max_pos = origin;
        while let Some(bpos) = queue.pop_front() {
            for (delta, _face, opposite) in FACES {
                let npos = (bpos.0 + delta.0, bpos.1 + delta.1, bpos.2 + delta.2);
                if state.world.block_at_or(npos, -1) < 0 {
                    return None;
                }
                let is_firewood = crate::session::is_firewood_pile(state, npos);
                let contains_new = holes.contains(&npos);
                let nblock = crate::blocks::effective_block_id(state, npos);
                if !holes.contains(&bpos) || !contains_new {
                    if !is_firewood && nblock != charcoal_pit_id {
                        if assets.block(nblock).is_some_and(|block| {
                            block
                                .combustible_props
                                .as_ref()
                                .is_some_and(|props| props.burn_duration.unwrap_or(0) > 0)
                        }) {
                            holes.insert(npos);
                            holes.insert(bpos);
                        } else if !crate::worldsim::side_solid(assets, nblock, opposite) {
                            holes.insert(bpos);
                        }
                    } else if contains_new && nblock == charcoal_pit_id {
                        holes.insert(bpos);
                    }
                }
                if is_firewood
                    && in_charcoal_cube(npos, &mut min_pos, &mut max_pos)
                    && visited.insert(npos)
                {
                    queue.push_back(npos);
                }
            }
        }
        Some(holes)
    }

    fn walk_charcoal_pit(
        &self,
        state: &crate::session::ServerState,
        origin: (i32, i32, i32),
    ) -> Option<Vec<((i32, i32, i32), i32)>> {
        const FACES: [((i32, i32, i32), usize, usize); 6] = [
            ((0, 0, -1), 0, 2),
            ((1, 0, 0), 1, 3),
            ((0, 0, 1), 2, 0),
            ((-1, 0, 0), 3, 1),
            ((0, 1, 0), 4, 5),
            ((0, -1, 0), 5, 4),
        ];
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(origin);
        queue.push_back(origin);
        let mut min_pos = origin;
        let mut max_pos = origin;
        while let Some(bpos) = queue.pop_front() {
            let quantity = crate::session::firewood_pile_quantity(state, bpos).unwrap_or(0);
            out.push((bpos, quantity));
            for (delta, _, _) in FACES {
                let npos = (bpos.0 + delta.0, bpos.1 + delta.1, bpos.2 + delta.2);
                if state.world.block_at_or(npos, -1) < 0 {
                    return None;
                }
                if crate::session::is_firewood_pile(state, npos)
                    && in_charcoal_cube(npos, &mut min_pos, &mut max_pos)
                    && visited.insert(npos)
                {
                    queue.push_back(npos);
                }
            }
        }
        Some(out)
    }

    /// The hole loop of `BlockEntityCharcoalPit.OnServerTick`. A hole block
    /// that is `IIgnitable` and ignitable right now (an unlit firewood or
    /// other fuel pile, an unlit coal pile) is set burning with `burnChance`,
    /// on behalf of the player who started the pit or else the nearest
    /// player. Any other hole that is not air or the pit block itself gets
    /// fire in each air neighbour with the same chance. Returns the piles
    /// that were lit, whose block entities need a broadcast.
    fn ignite_charcoal_pit_holes(
        &self,
        state: &crate::session::ServerState,
        origin: (i32, i32, i32),
        started_by: &str,
        holes: &HashSet<(i32, i32, i32)>,
    ) -> Vec<(i32, i32, i32)> {
        // `BlockFacing.ALLFACES`: north, east, south, west, up, down.
        const FACES: [(i32, i32, i32); 6] = [
            (0, 0, -1),
            (1, 0, 0),
            (0, 0, 1),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
        ];
        let mut lit = Vec::new();
        let Some(assets) = state.assets.as_deref() else {
            return lit;
        };
        let Some(fire_id) = assets
            .block_by_code("fire")
            .and_then(|block| block.block_id)
        else {
            return lit;
        };
        let charcoal_pit_id = assets
            .block_by_code("charcoalpit")
            .and_then(|block| block.block_id);
        // `PlayerByUid(startedByPlayerUid)?.Entity ?? NearestPlayer(...)`:
        // any online player will do, so only "nobody online" matters.
        let has_player =
            state.world.player_by_uid(started_by).is_some() || state.world.player_count() > 0;
        let chance = (1.0 - 0.1 * (holes.len() as f32 - 1.0)).clamp(0.5, 1.0) as f64;
        let mut seed = 0x9e37_79b9_7f4a_7c15
            ^ state.world.total_seconds() as u64
            ^ ((origin.0 as u64) << 32)
            ^ (origin.2 as u64);
        for hole in holes {
            let pile_ignitable = crate::session::is_ignitable_ground_storage(state, *hole);
            let coal_ignitable = crate::session::is_ignitable_coal_pile(state, *hole);
            if has_player && (pile_ignitable || coal_ignitable) {
                if next_charcoal_random(&mut seed) < chance {
                    let ignited = if pile_ignitable {
                        crate::session::ignite_ground_storage(state, *hole)
                    } else {
                        crate::session::ignite_coal_pile(state, *hole)
                    };
                    if ignited {
                        lit.push(*hole);
                    }
                }
                continue;
            }
            let id = crate::blocks::effective_block_id(state, *hole);
            if id == 0 || Some(id) == charcoal_pit_id {
                continue;
            }
            for delta in FACES {
                let fire_pos = (hole.0 + delta.0, hole.1 + delta.1, hole.2 + delta.2);
                if crate::blocks::effective_block_id(state, fire_pos) == 0
                    && next_charcoal_random(&mut seed) < chance
                {
                    state.worldsim.set_block(state, fire_pos, fire_id);
                }
            }
        }
        lit
    }

    fn convert_charcoal_pit(
        &self,
        state: &crate::session::ServerState,
        origin: (i32, i32, i32),
    ) -> bool {
        let Some(cells) = self.walk_charcoal_pit(state, origin) else {
            return false;
        };
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        let mut columns: HashMap<(i32, i32), (i32, i32, i32)> = HashMap::new();
        let mut seed = 0x9e37_79b9_7f4a_7c15
            ^ state.world.total_seconds() as u64
            ^ ((origin.0 as u64) << 32)
            ^ (origin.2 as u64);
        for (cell, quantity) in &cells {
            let entry = columns
                .entry((cell.0, cell.2))
                .or_insert((cell.1, cell.1, 0));
            entry.0 = entry.0.min(cell.1);
            entry.1 = entry.1.max(cell.1);
            let efficiency = 0.5 + next_charcoal_random(&mut seed) * 0.5;
            let added =
                round_random_charcoal(&mut seed, (*quantity as f32 / 4.0) * efficiency as f32)
                    .clamp(0, 8);
            entry.2 += added;
        }
        let firewood_cells: Vec<(i32, i32, i32)> = cells
            .iter()
            .filter_map(|(cell, quantity)| (*quantity > 0).then_some(*cell))
            .collect();
        let mut pile_ids = [0i32; 8];
        for (index, id) in pile_ids.iter_mut().enumerate() {
            *id = assets
                .block_by_code(&format!("charcoalpile-{}", index + 1))
                .and_then(|block| block.block_id)
                .unwrap_or(0);
        }
        let mut outputs: Vec<((i32, i32, i32), i32)> = Vec::new();
        for ((x, z), (min_y, max_y, mut quantity)) in columns {
            for y in min_y..=max_y {
                let cell = (x, y, z);
                let is_pile = firewood_cells.contains(&cell) || cell == origin;
                if !is_pile {
                    continue;
                }
                if quantity > 0 {
                    let layer = quantity.clamp(1, 8) as usize;
                    outputs.push((cell, pile_ids[layer - 1]));
                    quantity -= 8;
                } else {
                    outputs.push((cell, 0));
                }
            }
        }
        // Remove firewood stations first so worldsim does not spill their
        // stacks into the world while the blocks change.
        for cell in firewood_cells {
            self.remove(cell);
        }
        self.remove(origin);
        for (cell, id) in outputs {
            state.worldsim.set_block(state, cell, id);
        }
        true
    }

    /// Advance processing stations. Returns positions whose block entity data
    /// changed and should be broadcast.
    pub fn step(&self, world: &World, assets: &AssetRegistry, dt: f32) -> Vec<(i32, i32, i32)> {
        let hours = world.total_seconds() as f64 / 3600.0;
        let stations: Vec<Arc<Station>> = self
            .stations
            .read()
            .expect("stations lock")
            .values()
            .cloned()
            .collect();
        let mut changed = Vec::new();
        for station in stations {
            let mut data = station.data();
            let station_changed = match data.kind {
                StationKind::Firepit => {
                    step_firepit(&mut data, assets, hours, dt, &self.cooking, &self.alloy)
                }
                StationKind::Forge => step_forge(&mut data, assets, hours),
                StationKind::Bloomery => step_bloomery(&mut data, assets, hours / 24.0),
                StationKind::Oven => step_oven(&mut data, assets, hours, dt),
                StationKind::Barrel => step_barrel(&mut data, assets, hours, &self.barrel),
                StationKind::PitKiln => step_pit_kiln(&mut data, assets, hours),
                StationKind::Anvil
                | StationKind::AnvilPart
                | StationKind::Container
                | StationKind::ToolRack
                | StationKind::DisplayCase
                | StationKind::Clutch
                | StationKind::Transmission
                | StationKind::Pulverizer
                | StationKind::HelveHammer
                | StationKind::Mold
                | StationKind::Windmill
                | StationKind::Waterwheel
                | StationKind::CreativeRotor
                | StationKind::Brake
                | StationKind::GroundStorage
                | StationKind::CoalPile
                | StationKind::CharcoalPit
                | StationKind::Bucket
                | StationKind::WateringCan
                | StationKind::CookedContainer
                | StationKind::Meal
                | StationKind::Crock
                | StationKind::Pie
                | StationKind::Cheese
                | StationKind::CheeseCurdsBundle
                | StationKind::Shelf
                | StationKind::Extra => false,
            };
            if station_changed {
                data.dirty = true;
            }
            if data.dirty {
                data.dirty = false;
                changed.push(station.pos);
            }
        }
        changed
    }

    /// Build a block entity for the station's current state.
    pub fn block_entity(
        &self,
        pos: (i32, i32, i32),
        assets: &AssetRegistry,
        block_code: &str,
    ) -> Option<proto::BlockEntity> {
        let station = self.station(pos)?;
        let data = station.data();
        if data.kind == StationKind::Extra {
            return crate::extra::block_entity(pos, &data, block_code);
        }
        let classname = match data.kind {
            StationKind::Anvil => "Anvil",
            StationKind::AnvilPart => "AnvilPart",
            StationKind::Forge => "Forge",
            StationKind::Bloomery => "Bloomery",
            StationKind::Firepit => "Firepit",
            StationKind::Oven => "Oven",
            StationKind::Barrel => "Barrel",
            StationKind::Container => {
                if data.entity_class.is_empty() {
                    "GenericTypedContainer"
                } else {
                    data.entity_class.as_str()
                }
            }
            StationKind::ToolRack => "ToolRack",
            StationKind::DisplayCase => "DisplayCase",
            StationKind::Clutch => "Clutch",
            StationKind::Transmission => "Generic",
            StationKind::Pulverizer => "Pulverizer",
            StationKind::HelveHammer => "HelveHammer",
            StationKind::Mold => mold_entity_class(block_code, &data.entity_class),
            StationKind::Windmill => "Generic",
            StationKind::Waterwheel => "Generic",
            StationKind::CreativeRotor => "Generic",
            StationKind::Brake => "Brake",
            StationKind::GroundStorage => "GroundStorage",
            StationKind::CoalPile => "CoalPile",
            StationKind::PitKiln => "PitKiln",
            StationKind::CharcoalPit => "CharcoalPit",
            StationKind::Bucket => "Bucket",
            StationKind::WateringCan => "WateringCan",
            StationKind::CookedContainer => "CookedContainer",
            StationKind::Meal => "Meal",
            StationKind::Crock => "Crock",
            StationKind::Pie => "Pie",
            StationKind::Cheese => "Cheese",
            StationKind::CheeseCurdsBundle => "CheeseCurdsBundle",
            StationKind::Shelf => "Shelf",
            StationKind::Extra => data.entity_class.as_str(),
        };
        let mut tree = vec![
            ("posx".to_string(), Attr::Int(pos.0)),
            ("posy".to_string(), Attr::Int(pos.1)),
            ("posz".to_string(), Attr::Int(pos.2)),
            ("blockCode".to_string(), Attr::Str(block_code.to_string())),
        ];
        match data.kind {
            StationKind::Extra => {}
            StationKind::Anvil => {
                tree.push((
                    "voxels".to_string(),
                    Attr::ByteArray(serialize_anvil_voxels(&data.anvil.voxels)),
                ));
                tree.push((
                    "workItemStack".to_string(),
                    Attr::ItemStack(
                        data.anvil
                            .work_item
                            .as_ref()
                            .map(treeattr::ItemStackAttr::from_proto),
                    ),
                ));
                tree.push((
                    "selectedRecipeId".to_string(),
                    Attr::Int(data.anvil.selected_recipe_id),
                ));
                tree.push(("rotation".to_string(), Attr::Int(data.anvil.rotation)));
                tree.push(("meshAngle".to_string(), Attr::Float(0.0)));
            }
            StationKind::AnvilPart => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push(("hammerHits".to_string(), Attr::Int(data.hammer_hits)));
            }
            StationKind::Bloomery => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push((
                    "burning".to_string(),
                    Attr::Int(if data.bloomery_burning { 1 } else { 0 }),
                ));
                tree.push((
                    "burningUntilTotalDays".to_string(),
                    Attr::Double(data.bloomery_until_days),
                ));
                tree.push((
                    "burningStartTotalDays".to_string(),
                    Attr::Double(data.bloomery_start_days),
                ));
            }
            StationKind::Forge => {
                // BlockEntityForge inherits BlockEntityContainer, whose
                // InWorldContainer stores the inventory under the "inventory"
                // tree key. Sending qslots/slots at the root left the client's
                // WorkItemSlot and FuelSlot empty, so the tooltip lost the
                // work-item temperature and the forge renderer lost its fuel.
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push((
                    "contents".to_string(),
                    Attr::ItemStack(
                        data.inventory
                            .first()
                            .and_then(Option::as_ref)
                            .map(treeattr::ItemStackAttr::from_proto),
                    ),
                ));
                tree.push((
                    "partialFuelConsumed".to_string(),
                    Attr::Float(data.forge_partial_fuel),
                ));
                tree.push((
                    "burning".to_string(),
                    Attr::Int(i32::from(data.forge_burning)),
                ));
                tree.push((
                    "lastTickTotalHours".to_string(),
                    Attr::Double(data.forge_last_tick_hours),
                ));
                tree.push(("meshAngle".to_string(), Attr::Float(data.mesh_angle)));
            }
            StationKind::Firepit => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push((
                    "furnaceTemperature".to_string(),
                    Attr::Float(data.furnace_temperature),
                ));
                tree.push((
                    "maxTemperature".to_string(),
                    Attr::Int(data.max_temperature),
                ));
                tree.push((
                    "inputStackTemp".to_string(),
                    Attr::Float(data.input_temperature),
                ));
                tree.push(("oreCookingTime".to_string(), Attr::Float(data.cooking_time)));
                tree.push(("fuelBurnTime".to_string(), Attr::Float(data.fuel_burn_time)));
                tree.push((
                    "maxFuelBurnTime".to_string(),
                    Attr::Float(data.max_fuel_burn_time),
                ));
                tree.push((
                    "extinguishedTotalHours".to_string(),
                    Attr::Double(data.extinguished_hours),
                ));
                tree.push((
                    "canIgniteFuel".to_string(),
                    Attr::Bool(data.can_ignite_fuel),
                ));
                tree.push(("cachedFuel".to_string(), Attr::Float(0.0)));
            }
            StationKind::Oven => {
                // InventoryOven writes its slots directly into the block
                // entity tree, unlike firepits/barrels which nest them.
                tree.extend(inventory_tree(&data.inventory));
                tree.push(("rota".to_string(), Attr::Int(0)));
                tree.push((
                    "burn".to_string(),
                    Attr::Int(i32::from(data.fuel_burn_time > 0.0)),
                ));
                tree.push(("temp".to_string(), Attr::Float(data.furnace_temperature)));
                tree.push(("tfuel".to_string(), Attr::Float(data.fuel_burn_time)));
                for (index, bake) in data.baking.iter().enumerate().take(4) {
                    tree.push((
                        format!("brown{index}"),
                        Attr::Float(bake.browning_point.max(160.0)),
                    ));
                    tree.push((
                        format!("tbake{index}"),
                        Attr::Float(bake.time_to_bake.max(1.0)),
                    ));
                    tree.push((format!("baked{index}"), Attr::Float(bake.baked_level)));
                    tree.push((format!("heightmul{index}"), Attr::Float(bake.height_mul)));
                    tree.push((format!("temp{index}"), Attr::Float(bake.temp)));
                }
            }
            StationKind::Barrel => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push(("sealed".to_string(), Attr::Bool(data.sealed)));
                tree.push((
                    "sealedSinceTotalHours".to_string(),
                    Attr::Double(data.sealed_since_hours),
                ));
            }
            StationKind::Container => {
                if data.entity_class == "ItemFlow" {
                    for entry in inventory_tree(&data.inventory) {
                        tree.push(entry);
                    }
                } else {
                    tree.push((
                        "inventory".to_string(),
                        Attr::Tree(inventory_tree(&data.inventory)),
                    ));
                }
                tree.push(("forBlockCode".to_string(), Attr::Str(block_code.to_string())));
                if !data.container_type.is_empty() {
                    tree.push((
                        "type".to_string(),
                        Attr::Str(data.container_type.clone()),
                    ));
                }
                if data.per_player {
                    tree.push(("isPerPlayer".to_string(), Attr::Bool(true)));
                    tree.push((
                        "Quantities".to_string(),
                        Attr::IntArray(
                            data.inventory
                                .iter()
                                .map(|stack| {
                                    stack.as_ref().and_then(|stack| stack.stack_size).unwrap_or(0)
                                })
                                .collect(),
                        ),
                    ));
                    tree.push((
                        "PlayerQuantities".to_string(),
                        Attr::Tree(
                            data.player_quantities
                                .iter()
                                .map(|(uid, quantities)| {
                                    (uid.clone(), Attr::IntArray(quantities.clone()))
                                })
                                .collect(),
                        ),
                    ));
                }
                tree.push(("meshAngle".to_string(), Attr::Float(0.0)));
                if data.entity_class == "LabeledChest" {
                    let label = crate::extra::decode_tree(&data.extra);
                    tree.push((
                        "text".to_string(),
                        Attr::Str(crate::extra::tree_string(&label, "text").unwrap_or_default()),
                    ));
                    tree.push((
                        "color".to_string(),
                        Attr::Int(crate::extra::tree_int(&label, "color").unwrap_or(-16777216)),
                    ));
                    tree.push((
                        "fontSize".to_string(),
                        Attr::Float(crate::extra::tree_float(&label, "fontSize").unwrap_or(20.0)),
                    ));
                }
            }
            StationKind::ToolRack => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
            }
            StationKind::DisplayCase => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push((
                    "haveCenterPlacement".to_string(),
                    Attr::Bool(data.display_have_center),
                ));
                for (index, rotation) in data.display_rotations.iter().enumerate() {
                    tree.push((
                        format!("rotation{index}"),
                        Attr::Float(*rotation),
                    ));
                }
            }
            StationKind::Clutch => {
                tree.push(("engaged".to_string(), Attr::Bool(data.clutch_engaged)));
            }
            StationKind::Transmission => {
                tree.push((
                    "engaged".to_string(),
                    Attr::Bool(data.transmission_engaged),
                ));
            }
            StationKind::Pulverizer => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push(("hasLPounder".to_string(), Attr::Bool(data.has_l_pounder)));
                tree.push(("hasRPounder".to_string(), Attr::Bool(data.has_r_pounder)));
                tree.push(("hasAxle".to_string(), Attr::Bool(data.has_axle)));
            }
            StationKind::HelveHammer => {
                tree.push((
                    "hammerStack".to_string(),
                    Attr::ItemStack(
                        data.hammer_stack
                            .as_ref()
                            .map(treeattr::ItemStackAttr::from_proto),
                    ),
                ));
                tree.push(("rnd".to_string(), Attr::Float(0.1)));
            }
            StationKind::Windmill => {
                tree.push(("sailLength".to_string(), Attr::Int(data.sail_length)));
                tree.push((
                    "turbulenceExposed".to_string(),
                    Attr::Bool(data.turbulence_exposed),
                ));
            }
            StationKind::Waterwheel => {
                tree.push(("currentStage".to_string(), Attr::Int(data.construct_stage)));
                tree.push((
                    "wildcards".to_string(),
                    Attr::Tree(
                        data.construct_wildcards
                            .iter()
                            .map(|(key, value)| (key.clone(), Attr::Str(value.clone())))
                            .collect(),
                    ),
                ));
            }
            StationKind::CreativeRotor => {
                tree.push(("p".to_string(), Attr::Int(data.power_setting)));
                tree.push(("s".to_string(), Attr::Int(data.speed_setting)));
            }
            StationKind::Brake => {
                tree.push(("engaged".to_string(), Attr::Bool(data.brake_engaged)));
            }
            StationKind::CookedContainer | StationKind::Meal | StationKind::Crock => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                if let Some(code) = &data.meal_recipe_code {
                    tree.push(("recipeCode".to_string(), Attr::Str(code.clone())));
                }
                tree.push((
                    "quantityServings".to_string(),
                    Attr::Float(data.meal_servings.max(0.0)),
                ));
                if data.kind == StationKind::Crock {
                    tree.push(("sealed".to_string(), Attr::Bool(data.meal_sealed)));
                }
            }
            StationKind::Pie => {
                // BEPie has a single slot holding the full pie item stack.
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push(("meshAngle".to_string(), Attr::Float(0.0)));
            }
            StationKind::Cheese => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
            }
            StationKind::CheeseCurdsBundle => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push(("squeezezd".to_string(), Attr::Bool(data.curds_squeezed)));
                tree.push(("state".to_string(), Attr::Int(data.curds_state)));
                tree.push(("meshAngle".to_string(), Attr::Float(data.mesh_angle)));
            }
            StationKind::Shelf => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push(("meshAngle".to_string(), Attr::Float(0.0)));
            }
            StationKind::GroundStorage => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push(("meshAngle".to_string(), Attr::Float(0.0)));
                tree.push(("attachFace".to_string(), Attr::Int(0)));
                tree.push(("burning".to_string(), Attr::Bool(data.gs_burning)));
                tree.push((
                    "lastTickTotalHours".to_string(),
                    Attr::Double(data.gs_burn_start_hours),
                ));
                // `BEBehaviorBurning` on the pile (`groundstorage.json`) stays
                // idle; `Initialize` points its fire/fuel at the pile itself.
                push_idle_burning_behavior(&mut tree, pos);
                // Vanilla `KillFire(true)` calls `ForceStorageProps` when a pit
                // kiln becomes a ground pile. Fired pottery is often no longer
                // itself ground-storable (fired tool molds), so the client
                // must receive the original pile layout explicitly. Legacy
                // piles without stored props also get the safest single-item
                // layout so their fired contents remain visible/takeable.
                let first = data.inventory.iter().flatten().next();
                let item_has_props = first.is_some_and(|stack| {
                    let behaviors = match stack.item_class.unwrap_or(1) {
                        0 => assets
                            .block(stack.item_id.unwrap_or(0))
                            .map(|block| block.behaviors.as_slice()),
                        _ => assets
                            .item(stack.item_id.unwrap_or(0))
                            .map(|item| item.behaviors.as_slice()),
                    };
                    behaviors.is_some_and(|behaviors| {
                        behaviors
                            .iter()
                            .any(|behavior| behavior.code.as_deref() == Some("GroundStorable"))
                    })
                });
                if data.force_storage_props || (first.is_some() && !item_has_props) {
                    let props = data
                        .storage_props
                        .clone()
                        .unwrap_or_else(|| "{\"layout\":\"SingleCenter\"}".to_string());
                    tree.push(("forceStorageProps".to_string(), Attr::Bool(true)));
                    tree.push(("storageProps".to_string(), Attr::Str(props)));
                }
            }
            StationKind::CoalPile => {
                // `BlockEntityCoalPile.ToTreeAttributes`.
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push(("burning".to_string(), Attr::Bool(data.gs_burning)));
                tree.push((
                    "lastTickTotalHours".to_string(),
                    Attr::Double(data.gs_burn_start_hours),
                ));
                tree.push(("isCokable".to_string(), Attr::Bool(data.pile_cokable)));
                tree.push(("isExternallyTicked".to_string(), Attr::Bool(false)));
            }
            StationKind::PitKiln => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push((
                    "currentBuildStage".to_string(),
                    Attr::Int(data.pitkiln_stage),
                ));
                tree.push(("lit".to_string(), Attr::Bool(data.pitkiln_lit)));
                tree.push((
                    "burnUntil".to_string(),
                    Attr::Double(data.pitkiln_burn_until),
                ));
                // `BlockEntityPitKiln` is a `BlockEntityGroundStorage` with a
                // `Burning` entity behavior. The client applies behavior
                // attributes before the block entity's own `lit` flag, so a
                // missing `isBurning` is treated as "fire went out" on every
                // refresh. That killed the client-side flame while the server
                // still had the kiln lit, making a lit kiln look unlit and
                // unignitable. Send the same state vanilla persists.
                let burning = data.pitkiln_lit;
                let duration = (data.pitkiln_burn_time.max(0.0) * 3600.0).max(1.0);
                tree.push((
                    "remainingBurnDuration".to_string(),
                    Attr::Float(if burning { duration } else { 0.0 }),
                ));
                tree.push((
                    "startDuration".to_string(),
                    Attr::Float(if burning { duration } else { 0.0 }),
                ));
                tree.push(("isBurning".to_string(), Attr::Bool(burning)));
                if burning {
                    let fire_y = pos.1.saturating_add(1);
                    tree.push(("fireposX".to_string(), Attr::Int(pos.0)));
                    tree.push(("fireposY".to_string(), Attr::Int(fire_y)));
                    tree.push(("fireposZ".to_string(), Attr::Int(pos.2)));
                    tree.push(("fuelposX".to_string(), Attr::Int(pos.0)));
                    tree.push(("fuelposY".to_string(), Attr::Int(pos.1)));
                    tree.push(("fuelposZ".to_string(), Attr::Int(pos.2)));
                }
                tree.push(("meshAngle".to_string(), Attr::Float(0.0)));
                tree.push(("attachFace".to_string(), Attr::Int(0)));
            }
            StationKind::CharcoalPit => {
                tree.push(("state".to_string(), Attr::Int(data.charcoal_pit_state)));
                tree.push(("lit".to_string(), Attr::Bool(data.charcoal_pit_lit)));
                tree.push((
                    "startingAfterTotalHours".to_string(),
                    Attr::Double(data.charcoal_pit_starting_hours),
                ));
                tree.push((
                    "finishedAfterTotalHours".to_string(),
                    Attr::Double(data.charcoal_pit_finished_hours),
                ));
                tree.push((
                    "startedByPlayerUid".to_string(),
                    Attr::Str(data.charcoal_pit_started_by_uid.clone()),
                ));
            }
            StationKind::Bucket => {
                tree.push((
                    "inventory".to_string(),
                    Attr::Tree(inventory_tree(&data.inventory)),
                ));
                tree.push(("meshAngle".to_string(), Attr::Float(data.mesh_angle)));
            }
            StationKind::WateringCan => {
                tree.push((
                    "secondsWateringLeft".to_string(),
                    Attr::Float(data.watering_seconds),
                ));
                tree.push(("meshAngle".to_string(), Attr::Float(data.mesh_angle)));
            }
            StationKind::Mold => {
                if data.entity_class == "IngotMold" {
                    tree.push((
                        "contentsLeft".to_string(),
                        Attr::ItemStack(
                            data.molten_metal
                                .as_ref()
                                .map(treeattr::ItemStackAttr::from_proto),
                        ),
                    ));
                    tree.push(("fillLevelLeft".to_string(), Attr::Int(data.fill_level)));
                    tree.push(("contentsRight".to_string(), Attr::ItemStack(None)));
                    tree.push(("fillLevelRight".to_string(), Attr::Int(0)));
                    tree.push(("quantityMolds".to_string(), Attr::Int(1)));
                    tree.push(("shatteredLeft".to_string(), Attr::Bool(data.mold_shattered)));
                    tree.push(("shatteredRight".to_string(), Attr::Bool(false)));
                    tree.push(("meshAngle".to_string(), Attr::Float(data.mesh_angle)));
                    tree.push((
                        "moldLeft".to_string(),
                        Attr::ItemStack(Some(treeattr::ItemStackAttr::from_proto(
                            &proto::ItemStack {
                                item_class: Some(0),
                                item_id: Some(block_id_for_code(assets, block_code).unwrap_or(0)),
                                stack_size: Some(1),
                                attributes: None,
                            },
                        ))),
                    ));
                } else {
                    tree.push((
                        "contents".to_string(),
                        Attr::ItemStack(
                            data.molten_metal
                                .as_ref()
                                .map(treeattr::ItemStackAttr::from_proto),
                        ),
                    ));
                    tree.push(("fillLevel".to_string(), Attr::Int(data.fill_level)));
                    tree.push(("shattered".to_string(), Attr::Bool(data.mold_shattered)));
                    tree.push(("meshAngle".to_string(), Attr::Float(data.mesh_angle)));
                }
            }
        }
        let _ = assets;
        if classname.is_empty() {
            tracing::warn!(
                "refusing to send block entity with empty class at {}/{}/{} code={}",
                pos.0,
                pos.1,
                pos.2,
                block_code
            );
            return None;
        }
        Some(proto::BlockEntity {
            classname: Some(classname.to_string()),
            pos_x: Some(pos.0),
            pos_y: Some(pos.1),
            pos_z: Some(pos.2),
            data: Some(treeattr::encode(&tree)),
        })
    }
}

fn toggle_valid_hammer_base(
    state: &crate::session::ServerState,
    toggle_pos: (i32, i32, i32),
    hammer_pos: (i32, i32, i32),
) -> bool {
    let Some(assets) = state.assets.as_deref() else {
        return false;
    };
    let id = crate::blocks::effective_block_id(state, toggle_pos);
    let Some(block) = assets.block(id) else {
        return false;
    };
    if block.blockclass.as_deref() != Some("BlockToggle") {
        return false;
    }
    let code = block.code.as_deref().unwrap_or_default();
    let suffix = code.rsplit('-').next().unwrap_or_default();
    let sides = match suffix {
        "ns" => [(-1, 0, 0), (1, 0, 0)],
        "we" => [(0, 0, -1), (0, 0, 1)],
        _ => return false,
    };
    sides
        .into_iter()
        .any(|(dx, dy, dz)| (toggle_pos.0 + dx, toggle_pos.1 + dy, toggle_pos.2 + dz) == hammer_pos)
}

fn helve_obstructed(
    state: &crate::session::ServerState,
    assets: &AssetRegistry,
    pos: (i32, i32, i32),
    facing: i32,
) -> bool {
    let mut npos = (pos.0, pos.1 + 1, pos.2);
    for level in 0..3 {
        let id = crate::blocks::effective_block_id(state, npos);
        let boxes = assets
            .block(id)
            .map(|block| block.collision_boxes.as_slice())
            .unwrap_or(&[]);
        let mut obstructed = !boxes.is_empty();
        if obstructed && level <= 1 {
            obstructed = false;
            for cube in boxes {
                let scale = |value: Option<i32>| value.unwrap_or(0) as f32 / 10_000.0;
                let x1 = scale(cube.minx);
                let y1 = scale(cube.miny);
                let z1 = scale(cube.minz);
                let x2 = scale(cube.maxx);
                let z2 = scale(cube.maxz);
                if level == 1 {
                    obstructed |= y1 < 0.375;
                } else {
                    let mut here = y1 < 0.2;
                    match facing {
                        0 => here &= z1 < 0.5,
                        1 => here &= x2 > 0.5,
                        2 => here &= z2 > 0.5,
                        _ => here &= x1 < 0.5,
                    }
                    obstructed |= here;
                }
            }
        }
        if obstructed {
            return true;
        }
        npos.1 += 1;
    }
    false
}

fn crush_slot(
    state: &crate::session::ServerState,
    assets: &AssetRegistry,
    data: &mut StationData,
    slot: usize,
    cap_tier: i32,
    pos: (i32, i32, i32),
) -> bool {
    let Some(stack) = data.inventory.get(slot).and_then(Option::as_ref).cloned() else {
        return false;
    };
    // BEPulverizer.Crush takes one item out even when the cap cannot crush it.
    let size = stack.stack_size.unwrap_or(1) - 1;
    data.inventory[slot] = (size > 0).then(|| {
        let mut rest = stack.clone();
        rest.stack_size = Some(size);
        rest
    });
    let props = match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.crushing_props.clone()),
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.crushing_props.clone()),
    };
    let Some(props) = props else {
        spawn_station_item(state, pos, stack);
        return true;
    };
    let can_crush = props.hardness_tier.unwrap_or(0) <= cap_tier;
    if !can_crush {
        spawn_station_item(state, pos, stack);
        return true;
    }
    let Some(bytes) = props.crushed_stack.as_deref() else {
        return true;
    };
    let mut reader = crate::binary::BinaryReader::new(bytes);
    let Ok(Some(mut output)) = crate::crafting::parse_json_item_stack_public(&mut reader, assets)
    else {
        return true;
    };
    let quantity = props.quantity.as_ref();
    let avg = quantity.and_then(|value| value.avg).unwrap_or(1024) as f32 / 1024.0;
    let var = quantity.and_then(|value| value.var).unwrap_or(0) as f32 / 1024.0;
    let dist = quantity.and_then(|value| value.dist).unwrap_or(0);
    let multiplier = output.stack_size.unwrap_or(1).max(1) as f32;
    let seed = (state.world.total_seconds() as u64)
        ^ ((pos.0 as u64) << 40)
        ^ ((pos.1 as u64) << 20)
        ^ (pos.2 as u64)
        ^ slot as u64;
    let value = sample_nat_float(avg, var, dist, multiplier, seed);
    output.stack_size = Some(value.round().max(0.0) as i32);
    if output.stack_size.unwrap_or(0) > 0 {
        spawn_station_item(state, pos, output);
    }
    true
}

fn sample_nat_float(avg: f32, var: f32, dist: i32, multiplier: f32, seed: u64) -> f32 {
    let unit = |offset: u64| -> f32 {
        let mut z = seed.wrapping_add(offset.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        (z >> 40) as f32 / ((1u64 << 24) as f32)
    };
    let centered = match dist {
        0 => unit(1) - 0.5,
        1 => (unit(1) + unit(2)) / 2.0 - 0.5,
        2 => (unit(1) + unit(2) + unit(3)) / 3.0 - 0.5,
        3 => (unit(1) + unit(2) + unit(3) + unit(4) + unit(5) + unit(6)) / 6.0 - 0.5,
        10 => (0..12).map(|index| unit(index + 1)).sum::<f32>() / 12.0 - 0.5,
        4 => {
            let value = (unit(1) + unit(2) + unit(3)) / 3.0;
            (if value > 0.5 {
                value - 0.5
            } else {
                value + 0.5
            }) - 0.5
        }
        5 => {
            let value = (0..6).map(|index| unit(index + 1)).sum::<f32>() / 6.0;
            (if value > 0.5 {
                value - 0.5
            } else {
                value + 0.5
            }) - 0.5
        }
        6 => return multiplier * (avg + unit(1) * unit(2) * var),
        7 => return multiplier * (avg + unit(1) * unit(2) * unit(3) * var),
        8 => return multiplier * (avg + unit(1) * unit(2) * unit(3) * unit(4) * var),
        9 => return multiplier * avg,
        _ => 0.0,
    };
    multiplier * (avg + centered * 2.0 * var)
}

fn spawn_station_item(
    state: &crate::session::ServerState,
    pos: (i32, i32, i32),
    stack: proto::ItemStack,
) {
    let position = Position {
        x: pos.0 as f64 + 0.5,
        y: pos.1 as f64 + 0.8,
        z: pos.2 as f64 + 0.5,
        yaw: 0.0,
        pitch: 0.0,
    };
    let outcome = state
        .entities
        .spawn_item_unmerged(stack, position, (0.0, 0.1, 0.0));
    if let Some(frame) = outcome.spawn_frame {
        state
            .world
            .broadcast_around(outcome.position, 64.0, frame, None);
    } else if let Some(frame) = outcome.update_frame {
        state
            .world
            .broadcast_around(outcome.position, 64.0, frame, None);
    }
}

fn is_smelting_container(assets: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    stack.item_class == Some(0)
        && assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.blockclass.as_deref())
            == Some("BlockSmeltingContainer")
}

fn stack_code_of(assets: &AssetRegistry, stack: &proto::ItemStack) -> Option<String> {
    match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.code.clone()),
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.code.clone()),
    }
}

fn crucible_output(
    assets: &AssetRegistry,
    ingredients: &[proto::ItemStack],
    alloys: &AlloyRecipes,
) -> Option<(proto::ItemStack, i32)> {
    if let Some((recipe, total)) = alloys.matching(assets, ingredients) {
        let units = (total * 100.0).round().max(1.0) as i32;
        return Some((recipe.output.clone(), units));
    }
    let first = ingredients.first()?;
    if heating::melting_point(assets, first) <= 0.0 {
        return None;
    }
    let smelted = heating::smelted_stack(assets, first)?;
    let mut total = 0.0f32;
    for stack in ingredients {
        if heating::melting_point(assets, stack) <= 0.0 {
            return None;
        }
        let current = heating::smelted_stack(assets, stack)?;
        if current.item_id != smelted.item_id {
            return None;
        }
        let output_size = current.stack_size.unwrap_or(1).max(1) as f32;
        total += stack.stack_size.unwrap_or(1) as f32 * output_size
            / heating::smelt_ratio(assets, stack).max(1) as f32;
    }
    Some((smelted, (total * 100.0).round().max(1.0) as i32))
}

fn set_item_attr(stack: &mut proto::ItemStack, key: &str, value: proto::ItemStack) {
    let mut tree = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok())
        .map(|(tree, _)| tree)
        .unwrap_or_default();
    tree.retain(|(name, _)| name != key);
    tree.push((
        key.to_string(),
        Attr::ItemStack(Some(treeattr::ItemStackAttr::from_proto(&value))),
    ));
    stack.attributes = Some(treeattr::encode(&tree));
}

fn set_int_attr(stack: &mut proto::ItemStack, key: &str, value: i32) {
    let mut tree = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok())
        .map(|(tree, _)| tree)
        .unwrap_or_default();
    tree.retain(|(name, _)| name != key);
    tree.push((key.to_string(), Attr::Int(value)));
    stack.attributes = Some(treeattr::encode(&tree));
}

fn set_bytes_attr(stack: &mut proto::ItemStack, key: &str, value: Vec<u8>) {
    let mut tree = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok())
        .map(|(tree, _)| tree)
        .unwrap_or_default();
    tree.retain(|(name, _)| name != key);
    tree.push((key.to_string(), Attr::ByteArray(value)));
    stack.attributes = Some(treeattr::encode(&tree));
}

fn change_temperature(from: f32, to: f32, dt: f32) -> f32 {
    let diff = (from - to).abs();
    let mut step = dt + dt * (diff / 28.0);
    if diff < step {
        return to;
    }
    if from > to {
        step = -step;
    }
    if diff < 1.0 {
        return to;
    }
    from + step
}

fn fuel_props<'a>(
    assets: &'a AssetRegistry,
    stack: &proto::ItemStack,
) -> Option<&'a proto::CombustibleProperties> {
    heating::combustible(assets, stack).filter(|props| props.burn_temperature.unwrap_or(0) > 0)
}

/// Advance a lit pit kiln. Vanilla `BlockEntityPitKiln.OnFired` converts the
/// first four slots through their `smeltedStack` and then the block becomes a
/// ground storage pile; the block conversion is handled by the caller.
fn step_pit_kiln(data: &mut StationData, _assets: &AssetRegistry, hours: f64) -> bool {
    // A previous finalization attempt may have failed (for example a chunk
    // transition); keep reporting the position so the station loop retries.
    if data.pitkiln_fired {
        return true;
    }
    if !data.pitkiln_lit {
        return false;
    }
    if hours < data.pitkiln_burn_until {
        return false;
    }
    data.pitkiln_lit = false;
    data.pitkiln_fired = true;
    true
}

fn step_firepit(
    data: &mut StationData,
    assets: &AssetRegistry,
    hours: f64,
    dt: f32,
    cooking: &CookingRecipes,
    alloy: &AlloyRecipes,
) -> bool {
    let mut changed = false;
    let was_burning = data.fuel_burn_time > 0.0;
    if data.fuel_burn_time > 0.0 {
        // BEFirepit.OnBurnTick: an empty firepit already at its target
        // temperature consumes fuel four times more slowly.
        let low_fuel_consumption = (data.furnace_temperature - data.max_temperature as f32).abs()
            < 50.0
            && data.inventory.get(1).and_then(Option::as_ref).is_none();
        let burn_dt = if low_fuel_consumption { dt / 4.0 } else { dt };
        data.fuel_burn_time = (data.fuel_burn_time - burn_dt).max(0.0);
        changed = true;
        if data.fuel_burn_time <= 0.0 {
            data.max_fuel_burn_time = 0.0;
        }
    }

    // BEFirepit.OnBurnTick clears the smouldering flag once an extinct
    // firepit has been cold for two in-game hours. Only do this when the
    // firepit was not already burning: a stack that just consumed its last
    // piece must still auto-ignite the next one. Clearing it on that tick
    // made long-running firepits extinguish themselves randomly.
    if !was_burning
        && data.fuel_burn_time <= 0.0
        && data.can_ignite_fuel
        && data.extinguished_hours > 0.0
        && hours - data.extinguished_hours > 2.0
    {
        data.can_ignite_fuel = false;
        changed = true;
    }

    let input_is_crucible = data
        .inventory
        .get(1)
        .and_then(Option::as_ref)
        .is_some_and(|stack| is_smelting_container(assets, stack));
    let pot_recipe = if input_is_crucible {
        None
    } else {
        cooking_recipe_for(data, assets, cooking)
    };
    if data.fuel_burn_time <= 0.0 && data.can_ignite_fuel {
        if let Some(fuel) = data.inventory.get(0).and_then(Option::as_ref).cloned() {
            if let Some(props) = fuel_props(assets, &fuel) {
                data.fuel_burn_time = heating::burn_duration(assets, &fuel);
                data.max_fuel_burn_time = data.fuel_burn_time;
                data.max_temperature = props.burn_temperature.unwrap_or(0);
                if let Some(slot) = data.inventory.get_mut(0) {
                    if let Some(stack) = slot {
                        let size = stack.stack_size.unwrap_or(0) - 1;
                        *slot = (size > 0).then(|| {
                            let mut stack = stack.clone();
                            stack.stack_size = Some(size);
                            stack
                        });
                    }
                }
                changed = true;
            }
        }
    }

    if data.fuel_burn_time > 0.0 {
        data.furnace_temperature =
            change_temperature(data.furnace_temperature, data.max_temperature as f32, dt);
        changed = true;
    } else {
        let next = change_temperature(data.furnace_temperature, heating::DEFAULT_TEMPERATURE, dt);
        if (next - data.furnace_temperature).abs() > 0.01 {
            data.furnace_temperature = next;
            changed = true;
        }
    }

    if input_is_crucible {
        return step_crucible(data, assets, hours, dt, alloy) || changed;
    }

    let Some(input) = data.inventory.get(1).and_then(Option::as_ref).cloned() else {
        return changed;
    };
    if pot_recipe.is_some() {
        // BlockCookingContainer heats the four cooking slots, not the pot
        // item itself. `InventorySmelting.InputStackTemp` is the lowest
        // cooking-slot temperature.
        let max_pot_temp = data
            .inventory
            .get(1)
            .and_then(Option::as_ref)
            .and_then(|stack| pot_max_temperature(assets, stack))
            .unwrap_or(200.0);
        if data.fuel_burn_time > 0.0 && data.input_temperature < data.furnace_temperature {
            let factor = (1.0
                + ((data.furnace_temperature - data.input_temperature) / 30.0).clamp(0.0, 1.6))
                * dt;
            data.input_temperature = change_temperature(
                data.input_temperature,
                data.furnace_temperature.min(max_pot_temp),
                factor,
            );
        } else if data.fuel_burn_time <= 0.0 {
            data.input_temperature =
                change_temperature(data.input_temperature, heating::DEFAULT_TEMPERATURE, dt);
        }
        let temperature = data.input_temperature;
        for slot in data.inventory.iter_mut().skip(3).take(4) {
            if let Some(stack) = slot {
                heating::set_stack_temperature(stack, temperature, hours, true);
            }
        }
        let melt_point = pot_melting_point(assets, data);
        if data.fuel_burn_time > 0.0 && temperature >= melt_point {
            let multiplier = ((temperature / melt_point.max(0.001)) as i32).clamp(1, 30) as f32;
            data.cooking_time += multiplier * dt;
        } else if data.cooking_time > 0.0 {
            data.cooking_time = (data.cooking_time - 1.0).max(0.0);
        }
        if let Some((recipe, servings)) = cooking_recipe_for(data, assets, cooking) {
            if servings <= 6 && data.cooking_time >= pot_cooking_duration(assets, data) {
                pot_smelt(data, assets, recipe, servings, hours);
                return true;
            }
        }
        return true;
    }
    if !is_heatable(assets, &input) {
        if data.cooking_time > 0.0 {
            data.cooking_time = 0.0;
            changed = true;
        }
        return changed;
    }
    let direct_smelt = heating::can_smelt_in_open_fire(assets, &input);
    let melting = heating::melting_point(assets, &input);
    if melting <= 0.0 {
        return changed;
    }
    let current = heating::stack_temperature(&input, hours);
    let mut next = current;
    if data.fuel_burn_time > 0.0 && current < data.furnace_temperature {
        let factor = (1.0 + ((data.furnace_temperature - current) / 30.0).clamp(0.0, 1.6)) * dt;
        next = change_temperature(current, data.furnace_temperature, factor);
    }
    if direct_smelt {
        if next >= melting {
            data.cooking_time += ((next / melting) as i32).clamp(1, 30) as f32 * dt;
        } else {
            data.cooking_time = (data.cooking_time - 1.0).max(0.0);
        }
    } else {
        data.cooking_time = 0.0;
    }
    if (next - current).abs() > 0.01 {
        if let Some(Some(stack)) = data.inventory.get_mut(1) {
            heating::set_stack_temperature(stack, next, hours, true);
            crate::metalworking::on_temperature_set(assets, stack, next, hours, true);
            changed = true;
        }
    }
    let duration = heating::melting_duration(assets, &input);
    if !direct_smelt || data.cooking_time <= duration {
        return changed;
    }
    let Some(smelted) = heating::smelted_stack(assets, &input) else {
        return changed;
    };
    let ratio = heating::smelt_ratio(assets, &input);
    let input_left = input.stack_size.unwrap_or(0) - ratio;
    if input_left > 0 {
        if let Some(Some(stack)) = data.inventory.get_mut(1) {
            stack.stack_size = Some(input_left);
        }
    } else if let Some(slot) = data.inventory.get_mut(1) {
        *slot = None;
    }
    let output = data.inventory.get_mut(2);
    if let Some(slot) = output {
        match slot {
            None => *slot = Some(smelted),
            Some(existing) if existing.item_id == smelted.item_id => {
                let max = 64;
                let total = existing.stack_size.unwrap_or(0) + smelted.stack_size.unwrap_or(0);
                existing.stack_size = Some(total.min(max));
            }
            _ => {}
        }
    }
    data.cooking_time = 0.0;
    true
}

struct CrucibleLoad {
    metal: proto::ItemStack,
    units: i32,
    melt_point: f32,
    duration: f32,
}

fn crucible_load(
    assets: &AssetRegistry,
    data: &StationData,
    alloy: &AlloyRecipes,
) -> Option<CrucibleLoad> {
    let ingredients: Vec<proto::ItemStack> = data
        .inventory
        .iter()
        .skip(3)
        .take(4)
        .filter_map(|stack| stack.clone())
        .filter(|stack| stack.stack_size.unwrap_or(0) > 0)
        .collect();
    if ingredients.is_empty() {
        return None;
    }
    let (metal, units) = crucible_output(assets, &ingredients, alloy)?;
    // BlockSmeltingContainer.GetMeltingPoint uses the un-smelted ingredient
    // melting points; GetMeltingDuration sums duration * amount / ratio.
    let melt_point = ingredients
        .iter()
        .map(|stack| heating::melting_point(assets, stack))
        .fold(0.0f32, f32::max);
    if melt_point <= 0.0 {
        return None;
    }
    let duration = ingredients
        .iter()
        .map(|stack| {
            heating::melting_duration(assets, stack) * stack.stack_size.unwrap_or(0) as f32
                / heating::smelt_ratio(assets, stack).max(1) as f32
        })
        .sum::<f32>();
    Some(CrucibleLoad {
        metal,
        units,
        melt_point,
        duration,
    })
}

fn step_crucible(
    data: &mut StationData,
    assets: &AssetRegistry,
    hours: f64,
    dt: f32,
    alloy: &AlloyRecipes,
) -> bool {
    let Some(load) = crucible_load(assets, data, alloy) else {
        data.cooking_time = 0.0;
        return false;
    };
    let mut changed = false;
    let old = data.input_temperature;
    if data.fuel_burn_time > 0.0 && old < data.furnace_temperature {
        let mut factor = (1.0 + ((data.furnace_temperature - old) / 30.0).clamp(0.0, 1.6)) * dt;
        if old >= load.melt_point {
            factor /= 11.0;
        }
        let next = change_temperature(old, data.furnace_temperature, factor);
        if (next - old).abs() > 0.001 {
            data.input_temperature = next;
            changed = true;
        }
    } else if data.fuel_burn_time <= 0.0 {
        let next = change_temperature(old, heating::DEFAULT_TEMPERATURE, dt);
        if (next - old).abs() > 0.001 {
            data.input_temperature = next;
            changed = true;
        }
    }
    if data.input_temperature >= load.melt_point {
        let multiplier = ((data.input_temperature / load.melt_point) as i32).clamp(1, 30) as f32;
        data.cooking_time += multiplier * dt;
        changed = true;
    } else if data.cooking_time > 0.0 {
        data.cooking_time = (data.cooking_time - 1.0).max(0.0);
        changed = true;
    }
    // The client GUI reads the crucible stack's temperature attribute, not
    // the firepit's separate input-temperature field. Keep both in sync so the
    // ore temperature rises while the firepit is burning and falls when it is
    // not, instead of always showing a cold crucible.
    let temperature = data.input_temperature;
    if let Some(crucible) = data.inventory.get_mut(1).and_then(Option::as_mut) {
        let before = heating::stack_temperature(crucible, hours);
        if (before - temperature).abs() > 0.01 {
            heating::set_stack_temperature(crucible, temperature, hours, true);
            crate::metalworking::on_temperature_set(
                assets,
                crucible,
                temperature,
                hours,
                true,
            );
            changed = true;
        }
    }
    for slot in data.inventory.iter_mut().skip(3).take(4) {
        if let Some(stack) = slot.as_mut() {
            let before = heating::stack_temperature(stack, hours);
            if (before - temperature).abs() > 0.01 {
                heating::set_stack_temperature(stack, temperature, hours, true);
                crate::metalworking::on_temperature_set(
                    assets,
                    stack,
                    temperature,
                    hours,
                    true,
                );
                changed = true;
            }
        }
    }
    let output_empty = data.inventory.get(2).and_then(Option::as_ref).is_none();
    if !output_empty || data.cooking_time <= load.duration {
        return changed;
    }
    let Some(input) = data.inventory.get(1).and_then(Option::as_ref).cloned() else {
        return changed;
    };
    let Some(code) = stack_code_of(assets, &input) else {
        return changed;
    };
    let output_code = code.replace("-fired", "-smelted");
    let Some(block) = assets.block_by_code(&output_code) else {
        return changed;
    };
    let mut output = proto::ItemStack {
        item_class: Some(0),
        item_id: block.block_id,
        stack_size: Some(1),
        attributes: None,
    };
    set_item_attr(&mut output, "output", load.metal);
    set_int_attr(&mut output, "units", load.units);
    // GetIngredientsTemperature returns the lowest ingredient temperature.
    let ingredient_temp = data
        .inventory
        .iter()
        .skip(3)
        .take(4)
        .filter_map(|stack| stack.as_ref())
        .map(|stack| heating::stack_temperature(stack, hours))
        .fold(f32::INFINITY, f32::min);
    heating::set_stack_temperature(
        &mut output,
        ingredient_temp
            .is_finite()
            .then_some(ingredient_temp)
            .unwrap_or(heating::DEFAULT_TEMPERATURE),
        hours,
        true,
    );
    data.inventory[2] = Some(output);
    data.inventory[1] = None;
    for slot in 3..data.inventory.len() {
        data.inventory[slot] = None;
    }
    data.cooking_time = 0.0;
    data.input_temperature = heating::DEFAULT_TEMPERATURE;
    true
}

fn pot_max_temperature(assets: &AssetRegistry, pot: &proto::ItemStack) -> Option<f32> {
    let raw = match pot.item_class.unwrap_or(1) {
        0 => assets
            .block(pot.item_id.unwrap_or(0))
            .and_then(|block| block.attributes.as_deref())?,
        _ => assets
            .item(pot.item_id.unwrap_or(0))
            .and_then(|item| item.attributes.as_deref())?,
    };
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    value
        .get("maxTemperature")
        .and_then(|value| value.as_f64())
        .map(|value| value as f32)
        .filter(|value| *value > 0.0)
}

fn pot_melting_point(assets: &AssetRegistry, data: &StationData) -> f32 {
    data.inventory
        .iter()
        .skip(3)
        .take(4)
        .flatten()
        .map(|stack| heating::melting_point(assets, stack))
        .fold(0.0f32, f32::max)
        .max(100.0)
}

fn pot_cooking_duration(assets: &AssetRegistry, data: &StationData) -> f32 {
    let mut duration = 0.0f32;
    for stack in data.inventory.iter().skip(3).take(4).flatten() {
        let mut portion = stack.stack_size.unwrap_or(1).max(1) as f32;
        if let Some(items_per_litre) = items_per_litre(assets, stack) {
            portion = (stack.stack_size.unwrap_or(1) as f32 / items_per_litre.max(0.0001)).max(0.0);
        }
        if let Some(props) = heating::combustible(assets, stack) {
            let single = heating::melting_duration(assets, stack);
            let ratio = props.smelted_ratio.unwrap_or(1).max(1) as f32;
            duration += single * portion / ratio;
        } else {
            duration += 20.0 * portion;
        }
    }
    (duration / 3.0).max(40.0)
}

fn pot_smelt(
    data: &mut StationData,
    assets: &AssetRegistry,
    recipe: &crate::crafting::CookingRecipe,
    servings: i32,
    hours: f64,
) -> bool {
    let Some(pot) = data.inventory.get(1).and_then(Option::as_ref).cloned() else {
        return false;
    };
    let Some(pot_code) = stack_code(assets, &pot) else {
        return false;
    };
    let servings = servings.max(1);
    let mut inputs: Vec<Option<proto::ItemStack>> =
        data.inventory.iter().skip(3).take(4).cloned().collect();
    let original_inputs = inputs.clone();
    let mut outputs: Vec<Option<proto::ItemStack>> = vec![None; 4];

    if let Some(cooks_into) = recipe.cooks_into.as_ref() {
        let mut output = cooks_into.clone();
        output.stack_size = Some(
            output
                .stack_size
                .unwrap_or(1)
                .saturating_mul(servings)
                .max(1),
        );
        if let Some(perishable) = recipe.perishable.as_ref() {
            let mut wrapped = vec![Some(output)];
            crate::food::carry_over_cooking_freshness(
                assets,
                &original_inputs,
                &mut wrapped,
                perishable,
                hours,
            );
            output = wrapped.remove(0).unwrap_or_else(|| cooks_into.clone());
        }
        heating::set_stack_temperature(&mut output, data.input_temperature, hours, true);
        for slot in data.inventory.iter_mut().skip(3) {
            *slot = None;
        }
        if let Some(slot) = data.inventory.get_mut(3) {
            *slot = Some(output);
        }
        let dirtied = if recipe.is_food {
            cooked_pot_code(&pot_code)
        } else {
            block_attributes(assets, &pot)
                .and_then(|value| {
                    value
                        .get("dirtiedBlockCode")
                        .and_then(|value| value.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| cooked_pot_code(&pot_code))
        };
        if let Some(block) = assets.block_by_code(&dirtied) {
            data.inventory[1] = Some(proto::ItemStack {
                item_class: Some(0),
                item_id: block.block_id,
                stack_size: Some(1),
                attributes: None,
            });
        }
        data.cooking_time = 0.0;
        return true;
    }

    for (index, input) in inputs.iter_mut().enumerate() {
        let Some(stack) = input.as_mut() else {
            continue;
        };
        stack.stack_size = Some((stack.stack_size.unwrap_or(1) / servings).max(1));
        let cooked = recipe
            .ingredients
            .iter()
            .find_map(|ingredient| ingredient.matching_stack(assets, stack))
            .and_then(|matching| matching.cooked.clone());
        if let Some(mut cooked) = cooked {
            cooked.stack_size = Some(
                cooked
                    .stack_size
                    .unwrap_or(stack.stack_size.unwrap_or(1))
                    .max(1),
            );
            *input = Some(cooked);
        }
        if let Some(cooked) = input.as_mut() {
            outputs[index] = Some(cooked.clone());
        }
    }
    if let Some(perishable) = recipe.perishable.as_ref() {
        crate::food::carry_over_cooking_freshness(
            assets,
            &original_inputs,
            &mut outputs,
            perishable,
            hours,
        );
    }
    let output_code = cooked_pot_code(&pot_code);
    let Some(output_block) = assets.block_by_code(&output_code) else {
        return false;
    };
    let mut output = proto::ItemStack {
        item_class: Some(0),
        item_id: output_block.block_id,
        stack_size: Some(1),
        attributes: None,
    };
    crate::food::set_meal_recipe_code(&mut output, Some(&recipe.code));
    crate::food::set_meal_servings(&mut output, servings as f32);
    crate::food::set_meal_contents(&mut output, &outputs);
    heating::set_stack_temperature(&mut output, data.input_temperature, hours, true);
    data.inventory[2] = Some(output);
    data.inventory[1] = None;
    for slot in data.inventory.iter_mut().skip(3) {
        *slot = None;
    }
    data.cooking_time = 0.0;
    true
}

fn cooked_pot_code(code: &str) -> String {
    if let Some(code) = code.strip_suffix("-fired") {
        format!("{code}-cooked")
    } else if let Some(code) = code.strip_suffix("-empty") {
        format!("{code}-cooked")
    } else {
        format!("{code}-cooked")
    }
}

fn block_attributes(assets: &AssetRegistry, stack: &proto::ItemStack) -> Option<serde_json::Value> {
    let raw = match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.attributes.as_deref())?,
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.attributes.as_deref())?,
    };
    serde_json::from_str(raw).ok()
}

fn cooking_recipe_for<'a>(
    data: &StationData,
    assets: &AssetRegistry,
    cooking: &'a CookingRecipes,
) -> Option<(&'a crate::crafting::CookingRecipe, i32)> {
    let input = data.inventory.get(1).and_then(Option::as_ref)?;
    if stack_code(assets, input)?.contains("claypot") == false {
        return None;
    }
    let stacks: Vec<Option<proto::ItemStack>> =
        data.inventory.iter().skip(3).take(4).cloned().collect();
    cooking
        .matching(assets, &stacks)
        .and_then(|(recipe, servings)| Some((recipe, servings)))
}

fn is_heatable(assets: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    heating::can_smelt_in_open_fire(assets, stack)
        || heating::combustible(assets, stack)
            .and_then(|props| props.melting_point)
            .unwrap_or(0)
            > 0
}

#[derive(Debug, Clone)]
struct BakingProps {
    temp: f32,
    level_from: f32,
    level_to: f32,
    start_scale_y: f32,
    end_scale_y: f32,
    result_code: Option<String>,
    #[allow(dead_code)]
    large_item: bool,
}

fn baking_props(assets: &AssetRegistry, stack: &proto::ItemStack) -> Option<BakingProps> {
    let attributes = match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.attributes.as_deref()),
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.attributes.as_deref()),
    }?;
    let value: serde_json::Value = serde_json::from_str(attributes).ok()?;
    let props = value.get("bakingProperties")?;
    let number = |key: &str, fallback: f32| {
        props
            .get(key)
            .and_then(|value| value.as_f64())
            .map(|value| value as f32)
            .unwrap_or(fallback)
    };
    let mut temp = number("temp", 0.0);
    if temp <= 0.0 {
        temp = heating::melting_point(assets, stack) - 40.0;
    }
    Some(BakingProps {
        temp,
        level_from: number("levelFrom", 0.0),
        level_to: number("levelTo", 1.0),
        start_scale_y: number("startScaleY", 1.0),
        end_scale_y: number("endScaleY", 1.0),
        result_code: props
            .get("resultCode")
            .and_then(|value| value.as_str())
            .map(str::to_string),
        large_item: props
            .get("largeItem")
            .or_else(|| props.get("LargeItem"))
            .and_then(|value| value.as_bool())
            .unwrap_or(false),
    })
}

fn baking_result(assets: &AssetRegistry, item_class: i32, code: &str) -> Option<proto::ItemStack> {
    if item_class == 0 {
        return assets.block_by_code(code).map(|block| proto::ItemStack {
            item_class: Some(0),
            item_id: block.block_id,
            stack_size: Some(1),
            attributes: None,
        });
    }
    assets.item_by_code(code).map(|item| proto::ItemStack {
        item_class: Some(1),
        item_id: item.item_id,
        stack_size: Some(1),
        attributes: None,
    })
}

fn result_perish_props(
    assets: &AssetRegistry,
    stack: &proto::ItemStack,
) -> Option<proto::TransitionableProperties> {
    match stack.item_class.unwrap_or(1) {
        0 => assets.block(stack.item_id.unwrap_or(0)).and_then(|block| {
            block
                .transitionable_props
                .iter()
                .find(|props| props.r#type.unwrap_or(0) == 0)
                .cloned()
        }),
        _ => assets.item(stack.item_id.unwrap_or(0)).and_then(|item| {
            item.transitionable_props
                .iter()
                .find(|props| props.r#type.unwrap_or(0) == 0)
                .cloned()
        }),
    }
}

fn produce_baked_item(
    assets: &AssetRegistry,
    old: &proto::ItemStack,
    result_code: &str,
    total_hours: f64,
) -> Option<proto::ItemStack> {
    let mut next = baking_result(assets, old.item_class.unwrap_or(1), result_code)?;
    next.stack_size = old.stack_size;
    // Copy pie container attributes exactly like BlockPie.OnBaked.
    let old_is_pie = old.item_class == Some(0)
        && assets
            .block(old.item_id.unwrap_or(0))
            .and_then(|block| block.blockclass.as_deref())
            == Some("BlockPie");
    if old_is_pie {
        let mut tree = crate::food::stack_tree(&next);
        let old_tree = crate::food::stack_tree(old);
        for key in ["contents", "pieSize", "topCrustType"] {
            if let Some((_, value)) = old_tree.iter().find(|(name, _)| name == key) {
                tree.retain(|(name, _)| name != key);
                tree.push((key.to_string(), value.clone()));
            }
        }
        let bake_level = crate::food::pie_bake_level(old) + 1;
        if let Some((_, value)) = tree.iter_mut().find(|(name, _)| name == "bakeLevel") {
            *value = Attr::Int(bake_level);
        } else {
            tree.push(("bakeLevel".to_string(), Attr::Int(bake_level)));
        }
        crate::food::set_stack_tree(&mut next, tree);
    }
    // Apply freshness to the final stack while preserving any copied attributes.
    if let Some(perish) = result_perish_props(assets, &next) {
        let mut wrapped = vec![Some(next)];
        crate::food::carry_over_perishable(
            assets,
            std::slice::from_ref(&Some(old.clone())),
            &mut wrapped,
            &perish,
            total_hours,
        );
        next = wrapped.remove(0).unwrap_or_default();
    }
    Some(next)
}

fn bake_time(assets: &AssetRegistry, stack: &proto::ItemStack) -> f32 {
    if heating::combustible(assets, stack).is_some() {
        heating::melting_duration(assets, stack).max(1.0) * 10.0
    } else {
        150.0
    }
}

fn oven_change_temperature(from: f32, to: f32, mut dt: f32) -> f32 {
    let diff = (from - to).abs();
    let diff = diff * diff.sqrt();
    dt += dt * (diff / 480.0);
    if diff < dt || (from - to).abs() < 1.0 {
        return to;
    }
    if from > to {
        from - dt
    } else {
        from + dt
    }
}

fn stack_max_temperature(assets: &AssetRegistry, stack: &proto::ItemStack) -> f32 {
    let combustible = heating::combustible(assets, stack)
        .and_then(|props| props.max_temperature)
        .unwrap_or(0) as f32;
    let attrs = match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.attributes.as_deref()),
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.attributes.as_deref()),
    }
    .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
    .and_then(|value| value.get("maxTemperature").and_then(|value| value.as_u64()))
    .unwrap_or(0) as f32;
    combustible.max(attrs)
}

fn forge_fuel_tuning(assets: &AssetRegistry, stack: &proto::ItemStack) -> (f32, f32) {
    let attributes = crate::food::collectible_attributes(assets, stack);
    let duration_mul = attributes
        .as_ref()
        .and_then(|value| value.get("inForge"))
        .and_then(|value| value.get("durationMul"))
        .and_then(|value| value.as_f64())
        .unwrap_or(1.0) as f32;
    let temp_gain = attributes
        .as_ref()
        .and_then(|value| value.get("inForge"))
        .and_then(|value| value.get("tempGainDeg"))
        .and_then(|value| value.as_f64())
        .unwrap_or(1.0) as f32;
    (duration_mul.max(0.001), temp_gain)
}

pub(crate) fn forge_fuel_level(data: &StationData) -> f32 {
    data.inventory
        .get(1)
        .and_then(Option::as_ref)
        .map(|stack| stack.stack_size.unwrap_or(0) as f32 - data.forge_partial_fuel)
        .unwrap_or(0.0)
}

/// `BlockEntityBloomery.DoSmelt`: one batch after ten in-game hours. The fuel
/// is consumed, the smelted ratio leaves the ore slot, and the result starts at
/// 900 degC.
fn step_bloomery(data: &mut StationData, assets: &AssetRegistry, total_days: f64) -> bool {
    if !data.bloomery_burning || data.bloomery_until_days > total_days {
        return false;
    }
    let Some(ore) = data.inventory.get(1).and_then(Option::as_ref).cloned() else {
        data.bloomery_burning = false;
        data.bloomery_until_days = 0.0;
        return true;
    };
    let Some(props) = heating::combustible(assets, &ore) else {
        data.bloomery_burning = false;
        data.bloomery_until_days = 0.0;
        return true;
    };
    let ratio = props.smelted_ratio.unwrap_or(1).max(1);
    let quantity = ore.stack_size.unwrap_or(0) / ratio;
    if let Some(mut output) = heating::smelted_stack(assets, &ore) {
        let merge_units = block_attributes(assets, &ore)
            .and_then(|value| {
                value
                    .get("mergeUnitsInBloomery")
                    .and_then(|value| value.as_bool())
            })
            .unwrap_or(false);
        if merge_units {
            output.stack_size = Some(1);
            let mut tree = output
                .attributes
                .as_deref()
                .and_then(|attributes| crate::treeattr::decode(attributes).ok())
                .map(|(tree, _)| tree)
                .unwrap_or_default();
            crate::treeattr::set_float_path(
                &mut tree,
                "units",
                (ore.stack_size.unwrap_or(0) as f32 / ratio as f32) * 100.0,
            );
            output.attributes = Some(crate::treeattr::encode(&tree));
        } else {
            output.stack_size = Some(output.stack_size.unwrap_or(1) * quantity);
        }
        if output.stack_size.unwrap_or(0) > 0 {
            heating::set_stack_temperature(&mut output, 900.0, total_days * 24.0, true);
            if data.inventory.len() < 3 {
                data.inventory.resize(3, None);
            }
            data.inventory[2] = Some(output);
        }
    }
    data.inventory[0] = None;
    let remaining = ore.stack_size.unwrap_or(0) - quantity * ratio;
    data.inventory[1] = if remaining > 0 {
        let mut ore = ore;
        ore.stack_size = Some(remaining);
        Some(ore)
    } else {
        None
    };
    data.bloomery_burning = false;
    data.bloomery_until_days = 0.0;
    true
}

fn step_forge(data: &mut StationData, assets: &AssetRegistry, hours: f64) -> bool {
    let mut changed = false;
    if data.forge_last_tick_hours < 0.0 {
        data.forge_last_tick_hours = hours;
    }
    let hours_passed = (hours - data.forge_last_tick_hours).max(0.0) as f32;
    if data.forge_burning {
        let mut fuel = data.inventory.get(1).and_then(Option::as_ref).cloned();
        if fuel.is_none() {
            data.forge_burning = false;
            data.forge_partial_fuel = 0.0;
            data.forge_extra_oxygen = 0.0;
            data.forge_last_tick_hours = hours;
            return true;
        }
        let (duration_mul, temp_gain) = forge_fuel_tuning(assets, fuel.as_ref().unwrap());
        let oxygen = 1.0 + data.forge_extra_oxygen;
        data.forge_partial_fuel += 0.5 / duration_mul * hours_passed * oxygen;
        if data.forge_partial_fuel >= 1.0 {
            let consumed = data.forge_partial_fuel.floor() as i32;
            data.forge_partial_fuel -= consumed as f32;
            let slot = data.inventory.get_mut(1).expect("forge fuel slot");
            if let Some(stack) = slot {
                let left = stack.stack_size.unwrap_or(0) - consumed;
                if left > 0 {
                    stack.stack_size = Some(left);
                } else {
                    *slot = None;
                }
            }
            changed = true;
        }
        if forge_fuel_level(data) <= 0.0 {
            data.forge_burning = false;
            data.forge_partial_fuel = 0.0;
        } else if let Some(work) = data.inventory.get_mut(0).and_then(Option::as_mut) {
            let max_temperature = (700.0 + temp_gain) * oxygen;
            let temperature = heating::stack_temperature(work, hours);
            if temperature < max_temperature && hours_passed > 0.0 {
                let next = (temperature + hours_passed * 1500.0 * oxygen).min(max_temperature);
                heating::set_stack_temperature(work, next, hours, true);
                crate::metalworking::on_temperature_set(assets, work, next, hours, true);
                changed = true;
            }
        }
        data.forge_extra_oxygen *= (1.0 - hours_passed * 30.0).max(0.0);
        changed = true;
    } else {
        data.forge_partial_fuel = 0.0;
        data.forge_extra_oxygen = 0.0;
    }
    data.forge_last_tick_hours = hours;
    changed
}

fn step_oven(data: &mut StationData, assets: &AssetRegistry, hours: f64, dt: f32) -> bool {
    let mut changed = false;
    if data.inventory.len() < 5 {
        data.inventory.resize(5, None);
    }
    if data.fuel_burn_time > 0.0 {
        data.fuel_burn_time = (data.fuel_burn_time - dt * 1.25).max(0.0);
        changed = true;
        if data.fuel_burn_time <= 0.0 {
            // Vanilla clears the fuel stack unless its combustible props
            // define a smelted result. Firewood has no smelted result.
            if let Some(slot) = data.inventory.get_mut(4) {
                *slot = None;
            }
            data.max_temperature = 0;
        }
    }
    let target = if data.fuel_burn_time > 0.0 {
        data.max_temperature as f32
    } else {
        heating::DEFAULT_TEMPERATURE
    };
    let next = oven_change_temperature(data.furnace_temperature, target, dt);
    if (next - data.furnace_temperature).abs() > 0.01 {
        data.furnace_temperature = next;
        changed = true;
    }
    if data.baking.len() < 4 {
        data.baking.resize(4, BakeSlot::default());
    }
    for index in 0..4 {
        let slot_index = index;
        let Some(stack) = data
            .inventory
            .get(slot_index)
            .and_then(Option::as_ref)
            .cloned()
        else {
            data.baking[index] = BakeSlot::default();
            continue;
        };
        if crate::food::stack_bool(&stack, "bakeable") == Some(false) {
            continue;
        }
        let Some(props) = baking_props(assets, &stack) else {
            continue;
        };
        let bake = &mut data.baking[index];
        if bake.time_to_bake <= 0.0 {
            bake.baked_level = props.level_from;
            bake.browning_point = props.temp;
            bake.height_mul = props.start_scale_y;
            bake.temp = heating::DEFAULT_TEMPERATURE;
            bake.time_to_bake = bake_time(assets, &stack);
        }
        let old_temp = bake.temp;
        let mut temp = old_temp;
        if old_temp < data.furnace_temperature {
            let factor =
                (1.0 + ((data.furnace_temperature - old_temp) / 28.0).clamp(0.0, 1.6)) * dt;
            temp = oven_change_temperature(old_temp, data.furnace_temperature, factor);
            let max_temp = stack_max_temperature(assets, &stack);
            if max_temp > 0.0 {
                temp = temp.min(max_temp);
            }
        } else if old_temp > data.furnace_temperature {
            let factor =
                (1.0 + ((old_temp - data.furnace_temperature) / 28.0).clamp(0.0, 1.6)) * dt;
            temp = oven_change_temperature(old_temp, data.furnace_temperature, factor);
        }
        if (temp - old_temp).abs() > 0.001 {
            bake.temp = temp;
            changed = true;
        }
        if temp >= 100.0 {
            let target_temp = if bake.browning_point > 0.0 {
                bake.browning_point
            } else {
                160.0
            };
            if temp > target_temp {
                let multiplier = (temp / target_temp) as i32;
                let multiplier = multiplier.clamp(1, 30) as f32;
                let delta = multiplier * (dt * 1.2) / bake.time_to_bake.max(1.0);
                bake.baked_level += delta;
                changed = true;
            }
            if bake.baked_level > props.level_to {
                if let Some(result_code) = props.result_code.as_deref() {
                    if let Some(result) = produce_baked_item(assets, &stack, result_code, hours) {
                        if let Some(slot) = data.inventory.get_mut(slot_index) {
                            *slot = Some(result.clone());
                        }
                        let next_props = baking_props(assets, &result);
                        let now_temp = bake.temp;
                        data.baking[index] = match next_props {
                            Some(next) => BakeSlot {
                                browning_point: next.temp,
                                time_to_bake: heating::melting_duration(assets, &result).max(1.0)
                                    * 10.0,
                                baked_level: next.level_from,
                                height_mul: next.start_scale_y,
                                temp: now_temp,
                            },
                            None => BakeSlot::default(),
                        };
                        changed = true;
                    }
                }
            } else {
                let progress = ((bake.baked_level - props.level_from)
                    / (props.level_to - props.level_from).max(0.0001))
                .clamp(0.0, 1.0);
                bake.height_mul =
                    props.start_scale_y + (props.end_scale_y - props.start_scale_y) * progress;
            }
        }
    }
    changed
}

fn step_barrel(
    data: &mut StationData,
    assets: &AssetRegistry,
    hours: f64,
    recipes: &BarrelRecipes,
) -> bool {
    let mut recipe = data
        .barrel_recipe_code
        .as_deref()
        .and_then(|code| recipes.all().iter().find(|recipe| recipe.code == code));
    if recipe.is_none() && data.sealed {
        if let Some((found, output_size)) = match_barrel_recipe(assets, recipes, &data.inventory) {
            recipe = Some(found);
            data.barrel_output_size = output_size;
            data.barrel_recipe_code = Some(found.code.clone());
        }
    }
    if !data.sealed {
        // Non-sealed recipes with SealHours <= 0 craft immediately.
        if let Some((recipe, output_size)) = match_barrel_recipe(assets, recipes, &data.inventory) {
            if recipe.seal_hours <= 0.0 {
                apply_barrel_output(data, assets, recipe, output_size);
                return true;
            }
        }
        return false;
    }
    let Some(recipe) = recipe else {
        data.sealed = false;
        data.barrel_recipe_code = None;
        return true;
    };
    if hours - data.sealed_since_hours < recipe.seal_hours {
        return false;
    }
    apply_barrel_output(data, assets, recipe, data.barrel_output_size);
    data.sealed = false;
    data.barrel_recipe_code = None;
    true
}

fn pair_barrel_ingredients<'a>(
    assets: &AssetRegistry,
    recipe: &'a BarrelRecipe,
    inventory: &[Option<proto::ItemStack>],
) -> Option<Vec<(usize, &'a crate::crafting::BarrelIngredient)>> {
    let non_empty = inventory.iter().filter(|slot| slot.is_some()).count();
    if recipe.ingredients.len() != non_empty {
        return None;
    }
    let mut used = vec![false; inventory.len()];
    let mut matched = Vec::with_capacity(recipe.ingredients.len());
    for ingredient in &recipe.ingredients {
        let index = inventory.iter().enumerate().position(|(index, slot)| {
            if used[index] {
                return false;
            }
            slot.as_ref().is_some_and(|stack| {
                crate::crafting::ingredient_matches(assets, &ingredient.ingredient, stack, false)
            })
        })?;
        used[index] = true;
        matched.push((index, ingredient));
    }
    Some(matched)
}

fn barrel_recipe_output_size(
    assets: &AssetRegistry,
    recipe: &BarrelRecipe,
    inventory: &[Option<proto::ItemStack>],
    matched: &[(usize, &crate::crafting::BarrelIngredient)],
) -> Option<i32> {
    let mut multiplier: Option<i32> = None;
    for (index, ingredient) in matched {
        let stack = inventory.get(*index).and_then(Option::as_ref)?;
        let size = stack.stack_size.unwrap_or(0).max(0);
        if ingredient.consume_quantity.is_none() {
            let quantity = ingredient.ingredient.quantity.max(1);
            if size % quantity != 0 {
                return None;
            }
            let candidate = size / quantity;
            if *multiplier.get_or_insert(candidate) != candidate {
                return None;
            }
        }
    }
    let multiplier = multiplier?;
    for (index, ingredient) in matched {
        let Some(consume) = ingredient.consume_quantity else {
            continue;
        };
        let size = inventory
            .get(*index)
            .and_then(Option::as_ref)
            .and_then(|stack| stack.stack_size)
            .unwrap_or(0);
        if size < consume.saturating_mul(multiplier) {
            return None;
        }
    }
    let base = if recipe.output_litres > 0.0 {
        items_per_litre(assets, &recipe.output)
            .map(|ipl| (recipe.output_litres * ipl).round() as i32)
            .unwrap_or(recipe.output.stack_size.unwrap_or(1))
    } else {
        recipe.output.stack_size.unwrap_or(1)
    };
    Some(base.saturating_mul(multiplier).max(0))
}

fn match_barrel_recipe<'a>(
    assets: &AssetRegistry,
    recipes: &'a BarrelRecipes,
    inventory: &[Option<proto::ItemStack>],
) -> Option<(&'a BarrelRecipe, i32)> {
    if inventory.iter().all(Option::is_none) {
        return None;
    }
    recipes.all().iter().find_map(|recipe| {
        if recipe.seal_hours == 0.0 && recipe.ingredients.is_empty() {
            return None;
        }
        let matched = pair_barrel_ingredients(assets, recipe, inventory)?;
        let output_size = barrel_recipe_output_size(assets, recipe, inventory, &matched)?;
        Some((recipe, output_size))
    })
}

fn apply_barrel_output(
    data: &mut StationData,
    assets: &AssetRegistry,
    recipe: &BarrelRecipe,
    output_size: i32,
) {
    let Some(matched) = pair_barrel_ingredients(assets, recipe, &data.inventory) else {
        return;
    };
    let mut output = recipe.output.clone();
    output.stack_size = Some(output_size.max(0));
    let liquid_output = stack_is_liquid(assets, &output);
    let output_slot = if liquid_output { 1 } else { 0 };
    let other_slot = 1 - output_slot;
    // Keep leftover consumed solids (salt, etc.) in their original slot.
    for (index, ingredient) in &matched {
        if let Some(consume) = ingredient.consume_quantity {
            let multiplier = output_size.max(0)
                / if recipe.output_litres > 0.0 {
                    items_per_litre(assets, &recipe.output)
                        .map(|ipl| (recipe.output_litres * ipl).round() as i32)
                        .unwrap_or(1)
                        .max(1)
                } else {
                    recipe.output.stack_size.unwrap_or(1).max(1)
                };
            if *index == output_slot {
                continue;
            }
            let size = data
                .inventory
                .get(*index)
                .and_then(Option::as_ref)
                .and_then(|stack| stack.stack_size)
                .unwrap_or(0);
            let left = size.saturating_sub(consume.saturating_mul(multiplier.max(1)));
            if let Some(slot) = data.inventory.get_mut(*index) {
                *slot = (left > 0).then(|| {
                    let mut stack = slot.clone().unwrap_or_default();
                    stack.stack_size = Some(left);
                    stack
                });
            }
        } else if *index != output_slot && *index == other_slot {
            if let Some(slot) = data.inventory.get_mut(*index) {
                *slot = None;
            }
        }
    }
    if let Some(slot) = data.inventory.get_mut(output_slot) {
        *slot = Some(output);
    }
}

fn stack_is_liquid(assets: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    let Some(code) = stack_code(assets, stack) else {
        return false;
    };
    if code.contains("portion") {
        return true;
    }
    let attributes = match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.attributes.as_deref()),
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.attributes.as_deref()),
    };
    let Some(attributes) = attributes else {
        return false;
    };
    attributes.contains("waterTightContainerProps")
}

fn items_per_litre(assets: &AssetRegistry, stack: &proto::ItemStack) -> Option<f32> {
    let attributes = match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.attributes.as_deref())?,
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.attributes.as_deref())?,
    };
    let value: serde_json::Value = serde_json::from_str(attributes).ok()?;
    value
        .get("waterTightContainerProps")?
        .get("itemsPerLitre")?
        .as_f64()
        .map(|value| value as f32)
}

fn stack_code<'a>(assets: &'a AssetRegistry, stack: &proto::ItemStack) -> Option<&'a str> {
    match stack.item_class.unwrap_or(1) {
        0 => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.code.as_deref()),
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.code.as_deref()),
    }
}

pub(crate) fn mold_entity_class(block_code: &str, stored: &str) -> &'static str {
    if stored == "IngotMold" || stored == "ToolMold" {
        return if stored == "IngotMold" {
            "IngotMold"
        } else {
            "ToolMold"
        };
    }
    let short = block_code.rsplit(':').next().unwrap_or(block_code);
    if short.starts_with("ingotmold") || short.starts_with("ingot-") {
        "IngotMold"
    } else {
        "ToolMold"
    }
}

fn in_charcoal_cube(
    pos: (i32, i32, i32),
    min_pos: &mut (i32, i32, i32),
    max_pos: &mut (i32, i32, i32),
) -> bool {
    let nmin = (
        min_pos.0.min(pos.0),
        min_pos.1.min(pos.1),
        min_pos.2.min(pos.2),
    );
    let nmax = (
        max_pos.0.max(pos.0),
        max_pos.1.max(pos.1),
        max_pos.2.max(pos.2),
    );
    if nmax.0 - nmin.0 + 1 <= 11 && nmax.1 - nmin.1 + 1 <= 11 && nmax.2 - nmin.2 + 1 <= 11 {
        *min_pos = nmin;
        *max_pos = nmax;
        true
    } else {
        false
    }
}

fn splitmix64_charcoal(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn next_charcoal_random(seed: &mut u64) -> f64 {
    *seed = splitmix64_charcoal(*seed);
    ((*seed >> 11) as f64) / ((1u64 << 53) as f64)
}

fn round_random_charcoal(seed: &mut u64, value: f32) -> i32 {
    let floor = value.floor();
    let fraction = value - floor;
    floor as i32 + i32::from((next_charcoal_random(seed) as f32) < fraction)
}

/// Vanilla shelf/display-case transition speeds. `GetPerishRate` uses the
/// sea-level climate, sunlight, and the room's skylight/cooling counts;
/// shelf inventories then apply that rate to Ripen while Perish uses 1 and
/// Dry/Melt uses 2 (enclosed) or 0.5 (open).
pub(crate) fn shelf_transition_rates(
    state: &crate::session::ServerState,
    pos: (i32, i32, i32),
) -> crate::spoilage::TransitionRates {
    let room = state.worldsim.room_info_at(state, pos, false);
    let total_cells = (room.skylight_count + room.non_skylight_count).max(1) as f32;
    let skylight_proportion = room.skylight_count as f32 / total_cells;
    let mut soil_temp_weight = 0.0f32;
    if room.is_small_room {
        soil_temp_weight = 1.0;
        soil_temp_weight -= 0.4 * skylight_proportion;
        soil_temp_weight -= 0.5
            * (room.non_cooling_wall_count as f32
                / (room.cooling_wall_count.max(1) as f32))
                .clamp(0.0, 1.0);
    }
    let sunlight = shelf_sunlight(state, pos);
    let mut light_importance = 0.1f32;
    if room.is_small_room {
        light_importance += 0.3 * soil_temp_weight + 1.75 * skylight_proportion;
    } else if room.exit_count as f32
        <= 0.1 * (room.cooling_wall_count + room.non_cooling_wall_count) as f32
    {
        light_importance += 1.25 * skylight_proportion;
    } else {
        light_importance += 0.5 * skylight_proportion;
    }
    light_importance = light_importance.clamp(0.0, 1.5);

    let temperature = state
        .climate()
        .sample(
            state,
            crate::world::Position {
                x: pos.0 as f64 + 0.5,
                y: state.config.sea_level as f64,
                z: pos.2 as f64 + 0.5,
                yaw: 0.0,
                pitch: 0.0,
            },
        )
        .temperature;
    let air_temp = temperature + (sunlight - 11).clamp(0, 10) as f32 * light_importance;
    let here_temp = (air_temp + (5.0 - air_temp) * soil_temp_weight).min(air_temp);
    let perish_rate = (3.0f32.powf(here_temp / 19.0 - 1.2) - 0.1).clamp(0.1, 2.4);
    crate::spoilage::TransitionRates {
        perish: 1.0,
        dry_melt: if room.exit_count == 0 { 2.0 } else { 0.5 },
        ripen: ((1.0 - perish_rate - 0.5) * 3.0).clamp(0.0, 1.0),
        other: 1.0,
    }
}

/// `ItemCheese.OnTransitionNow`: Ripen transitions in a room with at least one
/// exit and sunlight below 2 become blue cheese instead of cheddar.
fn blue_cheese_transition(
    state: &crate::session::ServerState,
    pos: (i32, i32, i32),
    current: &proto::ItemStack,
    next: &proto::ItemStack,
) -> Option<proto::ItemStack> {
    let assets = state.assets.as_deref()?;
    let current_code = stack_code(assets, current)?;
    let next_code = stack_code(assets, next)?;
    if !current_code.starts_with("rawcheese-")
        || !(next_code.starts_with("cheese-cheddar-4slice")
            || next_code.starts_with("cheese-waxedcheddar-4slice"))
    {
        return None;
    }
    let room = state.worldsim.room_info_at(state, pos, false);
    blue_cheese_stack(assets, next, room.exit_count, shelf_sunlight(state, pos))
}

fn blue_cheese_stack(
    assets: &AssetRegistry,
    next: &proto::ItemStack,
    exit_count: i32,
    sunlight: i32,
) -> Option<proto::ItemStack> {
    if exit_count <= 0 || sunlight >= 2 {
        return None;
    }
    let item = assets.item_by_code("cheese-blue-4slice")?;
    Some(proto::ItemStack {
        item_class: Some(1),
        item_id: item.item_id,
        stack_size: next.stack_size,
        attributes: None,
    })
}

fn shelf_sunlight(state: &crate::session::ServerState, pos: (i32, i32, i32)) -> i32 {
    let Some(assets) = state.assets.as_deref() else {
        return 0;
    };
    let top = state
        .world
        .rain_height_at(pos.0, pos.2)
        .unwrap_or(255)
        .min(255);
    for y in (pos.1 + 1)..=top {
        let id = crate::blocks::effective_block_id(state, (pos.0, y, pos.2));
        if assets
            .block(id)
            .map(|block| block.light_absorption.unwrap_or(0) > 0)
            .unwrap_or(false)
        {
            return 0;
        }
    }
    20
}

fn station_perish_rate(data: &StationData) -> f32 {
    if data.kind == StationKind::Barrel && data.sealed && data.barrel_recipe_code.is_some() {
        return 0.0;
    }
    if data.kind == StationKind::Crock {
        let sealed = data.meal_sealed;
        if sealed {
            if data.meal_recipe_code.is_some() {
                0.1
            } else {
                0.25
            }
        } else {
            0.85
        }
    } else {
        // Nested contents carry their own container modifier. The station
        // slot rate itself is 1.
        1.0
    }
}

fn tree_inventory(tree: &Tree, slot_count: usize) -> Vec<Option<proto::ItemStack>> {
    let mut out = vec![None; slot_count];
    let Some((_, Attr::Tree(slots))) = tree.iter().find(|(key, _)| key == "slots") else {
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

fn tree_int(tree: &Tree, key: &str) -> Option<i32> {
    tree.iter()
        .find_map(|(name, value)| match (name.as_str(), value) {
            (name, Attr::Int(value)) if name == key => Some(*value),
            _ => None,
        })
}

fn tree_float(tree: &Tree, key: &str) -> Option<f32> {
    treeattr::get_float_path(tree, key)
}

fn tree_double(tree: &Tree, key: &str) -> Option<f64> {
    tree.iter()
        .find_map(|(name, value)| match (name.as_str(), value) {
            (name, Attr::Double(value)) if name == key => Some(*value),
            _ => None,
        })
}

/// `BlockFacing.ALLFACES` order: north, east, south, west, up, down.
const BURN_FACINGS: [(i32, i32, i32); 6] = [
    (0, 0, -1),
    (1, 0, 0),
    (0, 0, 1),
    (-1, 0, 0),
    (0, 1, 0),
    (0, -1, 0),
];

/// Small xorshift stream for the pile burn tick (shuffle and spread rolls).
/// `BlockEntityCoalPile.MaxStackSize`.
pub const COAL_PILE_MAX_STACK: i32 = 16;
/// `BlockEntityCoalPile.DefaultTakeQuantity` and `BulkTakeQuantity`.
pub const COAL_PILE_TAKE_QUANTITY: i32 = 2;
/// `BlockEntityCoalPile.BurnHoursPerLayer`.
pub const COAL_PILE_BURN_HOURS_PER_LAYER: f32 = 4.0;

/// `BlockEntityCoalPile.Layers`: two items per layer, a single item still
/// shows one layer.
pub fn coal_pile_layers(data: &StationData) -> i32 {
    let size = data
        .inventory
        .first()
        .and_then(Option::as_ref)
        .and_then(|stack| stack.stack_size)
        .unwrap_or(0);
    if size == 1 {
        1
    } else {
        size / 2
    }
}

/// `ItemAttributes["cokeConversionRate"]` of the pile's item.
fn coal_pile_coke_rate(assets: &AssetRegistry, data: &StationData) -> f32 {
    data.inventory
        .first()
        .and_then(Option::as_ref)
        .and_then(|stack| block_attributes(assets, stack))
        .and_then(|attrs| attrs.get("cokeConversionRate").and_then(|v| v.as_f64()))
        .unwrap_or(0.0) as f32
}

/// `BlockEntityCoalPile.TestCokable`: a closed coke oven door beside the
/// pile, at least 12 viable edge/centre blocks and 8 viable corners in the
/// surrounding 3x3x3 cube, and a viable block directly above.
fn coke_oven_complete(
    state: &crate::session::ServerState,
    assets: &AssetRegistry,
    pos: (i32, i32, i32),
) -> bool {
    let block_at = |p: (i32, i32, i32)| assets.block(crate::blocks::effective_block_id(state, p));
    let viable = |p: (i32, i32, i32)| {
        block_at(p)
            .and_then(|block| block.attributes.as_deref())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            .and_then(|attrs| attrs.get("cokeOvenViable").and_then(|v| v.as_bool()))
            .unwrap_or(false)
    };
    let have_door = [(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0)]
        .iter()
        .any(|(dx, dy, dz)| {
            block_at((pos.0 + dx, pos.1 + dy, pos.2 + dz)).is_some_and(|block| {
                block.blockclass.as_deref() == Some("BlockCokeOvenDoor")
                    && block
                        .code
                        .as_deref()
                        .and_then(|code| code.split('-').nth(1))
                        == Some("closed")
            })
        });
    if !have_door {
        return false;
    }
    let mut centre = 0;
    let mut corner = 0;
    for dx in -1..=1 {
        for dy in -1..=1 {
            for dz in -1..=1 {
                if viable((pos.0 + dx, pos.1 + dy, pos.2 + dz)) {
                    if dx != 0 && dz != 0 {
                        corner += 1;
                    } else {
                        centre += 1;
                    }
                }
            }
        }
    }
    centre >= 12 && corner >= 8 && viable((pos.0, pos.1 + 1, pos.2))
}

struct BurnRng(u64);

impl BurnRng {
    fn new(hours: f64, pos: (i32, i32, i32)) -> Self {
        let seed = hours.to_bits()
            ^ ((pos.0 as u32 as u64) << 40)
            ^ ((pos.1 as u32 as u64) << 20)
            ^ (pos.2 as u32 as u64)
            ^ 0x9e37_79b9_7f4a_7c15;
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    /// `ArrayExtensions.Shuffle` (Fisher-Yates from the end).
    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = (self.next_u64() % (i as u64 + 1)) as usize;
            items.swap(i, j);
        }
    }
}

/// Blocks carrying a `Burning` entity behavior (fire, ground storage, pit
/// kilns) are skipped as fuel by `BEBehaviorBurning.TrySpreadTo`.
fn has_burning_behavior(
    state: &crate::session::ServerState,
    assets: &AssetRegistry,
    pos: (i32, i32, i32),
) -> bool {
    let id = crate::blocks::effective_block_id(state, pos);
    assets
        .block(id)
        .is_some_and(|block| crate::session::block_has_entity_behavior(block, "Burning"))
}

/// `CollectibleBehaviorGroundStorable` `burnHoursPerItem` of the first slot.
pub fn ground_storage_burn_hours(assets: &AssetRegistry, data: &StationData) -> f32 {
    let Some(stack) = data.inventory.first().and_then(|slot| slot.as_ref()) else {
        return 0.0;
    };
    let id = stack.item_id.unwrap_or(0);
    let behaviors = match stack.item_class.unwrap_or(1) {
        0 => assets.block(id).map(|block| block.behaviors.as_slice()),
        _ => assets.item(id).map(|item| item.behaviors.as_slice()),
    };
    behaviors
        .and_then(|behaviors| {
            behaviors
                .iter()
                .find(|behavior| behavior.code.as_deref() == Some("GroundStorable"))
        })
        .and_then(|behavior| behavior.attributes.as_deref())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|value| value.get("burnHoursPerItem").and_then(|value| value.as_f64()))
        .unwrap_or(0.0) as f32
}

/// `BlockEntityGroundStorage.CanIgnite`.
pub fn ground_storage_can_ignite(assets: &AssetRegistry, data: &StationData) -> bool {
    data.kind == StationKind::GroundStorage
        && ground_storage_burn_hours(assets, data) > 0.0
        && data
            .inventory
            .first()
            .and_then(|slot| slot.as_ref())
            .and_then(|stack| heating::combustible(assets, stack))
            .and_then(|props| props.burn_temperature)
            .unwrap_or(0)
            > 200
}

/// Idle `BEBehaviorBurning` attributes for a pile: not burning, fire and fuel
/// at the pile's own position.
fn push_idle_burning_behavior(tree: &mut Vec<(String, Attr)>, pos: (i32, i32, i32)) {
    tree.push(("remainingBurnDuration".to_string(), Attr::Float(0.0)));
    tree.push(("startDuration".to_string(), Attr::Float(0.0)));
    tree.push(("isBurning".to_string(), Attr::Bool(false)));
    for prefix in ["firepos", "fuelpos"] {
        tree.push((format!("{prefix}X"), Attr::Int(pos.0)));
        tree.push((format!("{prefix}Y"), Attr::Int(pos.1)));
        tree.push((format!("{prefix}Z"), Attr::Int(pos.2)));
    }
}

fn tree_bool(tree: &Tree, key: &str) -> Option<bool> {
    tree.iter()
        .find_map(|(name, value)| match (name.as_str(), value) {
            (name, Attr::Bool(value)) if name == key => Some(*value),
            _ => None,
        })
}

fn parse_station_pos(rest: &str) -> Option<(i32, i32, i32)> {
    if rest.contains('/') {
        let mut parts = rest.split('/');
        return Some((
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        ));
    }
    let mut parts = rest.split(',');
    Some((
        parts.next()?.trim().parse().ok()?,
        parts.next()?.trim().parse().ok()?,
        parts.next()?.trim().parse().ok()?,
    ))
}

fn block_id_for_code(assets: &AssetRegistry, code: &str) -> Option<i32> {
    assets.block_by_code(code).and_then(|block| block.block_id)
}

fn facing_from_code(code: &str) -> i32 {
    match code.rsplit('-').next().unwrap_or_default() {
        "north" => 0,
        "east" => 1,
        "south" => 2,
        "west" => 3,
        _ => 0,
    }
}

fn anvil_tier(code: &str) -> i32 {
    match code.rsplit('-').next().unwrap_or_default() {
        "copper" => 1,
        "tinbronze" | "bismuthbronze" | "blackbronze" => 2,
        "iron" | "meteoriciron" => 3,
        "steel" => 4,
        _ => 0,
    }
}

fn inventory_tree(inventory: &[Option<proto::ItemStack>]) -> Tree {
    let mut slots = Vec::new();
    for (index, stack) in inventory.iter().enumerate() {
        if let Some(stack) = stack {
            slots.push((
                index.to_string(),
                Attr::ItemStack(Some(treeattr::ItemStackAttr::from_proto(stack))),
            ));
        }
    }
    vec![
        ("qslots".to_string(), Attr::Int(inventory.len() as i32)),
        ("slots".to_string(), Attr::Tree(slots)),
    ]
}

fn write_dotnet_string(out: &mut Vec<u8>, value: &str) {
    // BinaryWriter.Write(string): 7-bit encoded UTF-8 byte length.
    let mut length = value.len();
    loop {
        let mut byte = (length & 0x7f) as u8;
        length >>= 7;
        if length != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if length == 0 {
            break;
        }
    }
    out.extend_from_slice(value.as_bytes());
}

/// `BlockEntityContainerOpen.ToBytes` payload used by packet 5000. The client
/// builds the dialog inventory directly from this tree before it asks the
/// server for subsequent updates.
pub fn container_open_data(
    title: &str,
    columns: u8,
    inventory: &[Option<proto::ItemStack>],
) -> Vec<u8> {
    let mut out = Vec::new();
    write_dotnet_string(&mut out, "BlockEntityInventory");
    write_dotnet_string(&mut out, title);
    out.push(columns.max(1));
    out.extend(treeattr::encode(&inventory_tree(inventory)));
    out
}

pub fn serialize_anvil_voxels(voxels: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 16 * 6 * 16 / 4];
    for (index, value) in voxels.iter().take(16 * 6 * 16).enumerate() {
        let bit = (index % 4) * 2;
        out[index / 4] |= (value & 3) << bit;
    }
    out
}

pub fn deserialize_anvil_voxels(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 16 * 6 * 16];
    for (index, value) in out.iter_mut().enumerate() {
        let byte = data.get(index / 4).copied().unwrap_or(0);
        *value = (byte >> ((index % 4) * 2)) & 3;
    }
    out
}

pub fn anvil_index(x: usize, y: usize, z: usize) -> usize {
    (x * 6 + y) * 16 + z
}

pub fn create_ingot_voxels(voxels: &mut [u8]) {
    for x in 0..7 {
        for y in 0..2 {
            for z in 0..3 {
                voxels[anvil_index(4 + x, y, 6 + z)] = 1;
            }
        }
    }
}

fn next_anvil_random(seed: &mut u64) -> f64 {
    // Small deterministic PRNG. The server is authoritative and immediately
    // serializes the result to clients, so only the distribution has to match
    // vanilla, not the exact sequence.
    let mut x = *seed;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *seed = x;
    (x.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11) as f64 / (1u64 << 53) as f64
}

/// `ItemIngot.CreateVoxelsFromIngot(..., isBlisterSteel: true)`: the base
/// ingot plus a partly metallic, partly slag upper layer.
pub fn create_blister_steel_voxels(voxels: &mut [u8], seed: u64) {
    create_ingot_voxels(voxels);
    let mut seed = seed | 1;
    for x in 0..7 {
        for y in 0..2 {
            for z in 0..3 {
                if next_anvil_random(&mut seed) < 0.5 {
                    voxels[anvil_index(4 + x, y + 1, 6 + z)] = 1;
                }
                if next_anvil_random(&mut seed) < 0.5 {
                    voxels[anvil_index(4 + x, y + 1, 6 + z)] = 2;
                }
            }
        }
    }
}

/// `ItemIronBloom.CreateVoxelsFromIronBloom`: ingot base plus a random
/// metal/slag bloom around it.
pub fn create_iron_bloom_voxels(voxels: &mut [u8], seed: u64) {
    create_ingot_voxels(voxels);
    let mut seed = seed | 1;
    let mut metal_voxels = 0i32;
    for x in 3..12usize {
        for y in 0..5usize {
            for z in 5..11usize {
                if y == 0 && voxels[anvil_index(x, y, z)] == 1 {
                    metal_voxels += 1;
                    continue;
                }
                let dist = ((x as i32 - 7).abs().saturating_sub(1)
                    + (z as i32 - 8).abs().saturating_sub(1)) as f32
                    + (y as f32 - 1.0).max(0.0);
                if (next_anvil_random(&mut seed) as f32)
                    < dist / 3.0 - 0.4 + (y as f32 - 1.5) / 4.0
                {
                    continue;
                }
                if next_anvil_random(&mut seed) as f32 > dist / 2.0 {
                    voxels[anvil_index(x, y, z)] = 1;
                    metal_voxels += 1;
                } else {
                    voxels[anvil_index(x, y, z)] = 2;
                }
            }
        }
    }
    let mut tries = 0;
    while metal_voxels < 42 && tries < 1000 {
        let value = (next_anvil_random(&mut seed) * (9 * 6) as f64) as usize;
        let x = value / 6 + 3;
        let z = value % 6 + 5;
        if voxels[anvil_index(x, 5, z)] != 1 {
            for y in (1..=5).rev() {
                voxels[anvil_index(x, y, z)] = voxels[anvil_index(x, y - 1, z)];
            }
            voxels[anvil_index(x, 0, z)] = 1;
            metal_voxels += 1;
        }
        tries += 1;
    }
}

pub fn add_ingot_voxels(voxels: &mut [u8]) -> i32 {
    let mut total = 0;
    for x in 0..7 {
        for z in 0..3 {
            let mut added = 0;
            for y in 0..6 {
                if added >= 2 {
                    break;
                }
                let index = anvil_index(4 + x, y, 6 + z);
                if voxels[index] == 0 {
                    voxels[index] = 1;
                    added += 1;
                    total += 1;
                }
            }
        }
    }
    total
}

pub fn rotate_anvil_voxels(voxels: &mut [u8], clockwise: bool) {
    let mut rotated = vec![0u8; 16 * 6 * 16];
    for x in 0..16 {
        for y in 0..6 {
            for z in 0..16 {
                let source = if clockwise {
                    anvil_index(16 - x - 1, y, z)
                } else {
                    anvil_index(x, y, 16 - z - 1)
                };
                rotated[anvil_index(z, y, x)] = voxels[source];
            }
        }
    }
    voxels.copy_from_slice(&rotated);
}

pub fn rotated_recipe_voxels(recipe: &[bool], rotation: i32) -> Vec<bool> {
    let mut current = recipe.to_vec();
    let steps = (rotation.max(0) / 90) % 4;
    for _ in 0..steps {
        let mut next = vec![false; 16 * 6 * 16];
        for x in 0..16 {
            for y in 0..6 {
                for z in 0..16 {
                    next[anvil_index(z, y, x)] = current[anvil_index(16 - x - 1, y, z)];
                }
            }
        }
        current = next;
    }
    current
}

pub fn anvil_matches_recipe(voxels: &[u8], recipe: &[bool], rotation: i32) -> bool {
    let expected = rotated_recipe_voxels(recipe, rotation);
    voxels
        .iter()
        .zip(expected.iter())
        .all(|(actual, wanted)| *actual == u8::from(*wanted))
}

pub fn anvil_has_metal(voxels: &[u8]) -> bool {
    voxels.iter().any(|value| *value == 1)
}

/// `BlockFacing.<face>.FaceWhenRotatedBy(0, yaw - PI, 0)` for the four upset
/// tool modes. Vanilla rotates the base facing with a Y rotation matrix and
/// picks the closest cardinal face, with ties resolved in N, E, S, W order.
pub fn anvil_face_for_tool_mode(tool_mode: i32, yaw: f32) -> (i32, i32) {
    let (base_x, base_z) = match tool_mode {
        2 => (1.0f32, 0.0f32),  // EAST
        3 => (0.0, 1.0),        // SOUTH
        4 => (-1.0, 0.0),       // WEST
        _ => (0.0, -1.0),       // NORTH (mode 1, Upset Up)
    };
    let angle = yaw - std::f32::consts::PI;
    let sin = angle.sin();
    let cos = angle.cos();
    let x = cos * base_x + sin * base_z;
    let z = -sin * base_x + cos * base_z;
    let mut best = (0, -1);
    let mut best_dot = f32::NEG_INFINITY;
    for (face_x, face_z) in [(0i32, -1i32), (1, 0), (0, 1), (-1, 0)] {
        let dot = x * face_x as f32 + z * face_z as f32;
        if dot > best_dot {
            best_dot = dot;
            best = (face_x, face_z);
        }
    }
    best
}

pub fn anvil_on_hit(voxels: &mut [u8], x: usize, y: usize, z: usize) {
    if y == 0 || y >= 6 || x >= 16 || z >= 16 || voxels[anvil_index(x, y, z)] != 1 {
        return;
    }
    let mut moved = 0;
    for dx in -1i32..=1 {
        for dz in -1i32..=1 {
            if dx == 0 && dz == 0 {
                continue;
            }
            let nx = x as i32 + dx;
            let nz = z as i32 + dz;
            if (0..16).contains(&nx) && (0..16).contains(&nz) {
                let index = anvil_index(nx as usize, y, nz as usize);
                if voxels[index] == 1
                    && move_voxel_downwards(voxels, nx as usize, y, nz as usize, None, 1)
                {
                    moved += 1;
                }
            }
        }
    }
    if voxels[anvil_index(x, y, z)] == 1
        && move_voxel_downwards(voxels, x, y, z, None, 1)
    {
        moved += 1;
    }
    if moved != 0 {
        return;
    }
    let mut empty_spot = None;
    for i in -1i32..=1 {
        for j in -1i32..=1 {
            if i == 0 && j == 0 {
                continue;
            }
            let x2 = x as i32 + 2 * i;
            let z2 = z as i32 + 2 * j;
            if !(0..16).contains(&x2) || !(0..16).contains(&z2) {
                continue;
            }
            let spot_empty = voxels[anvil_index(x2 as usize, y, z2 as usize)] == 0;
            let neighbor = anvil_index((x as i32 + i) as usize, y, (z as i32 + j) as usize);
            if voxels[neighbor] == 1 && spot_empty {
                voxels[neighbor] = 0;
                if y > 0 && voxels[anvil_index(x2 as usize, y - 1, z2 as usize)] == 0 {
                    voxels[anvil_index(x2 as usize, y - 1, z2 as usize)] = 1;
                } else {
                    voxels[anvil_index(x2 as usize, y, z2 as usize)] = 1;
                }
            } else if spot_empty {
                empty_spot = Some((x as i32 + i, z as i32 + j));
            }
        }
    }
    if let Some((ex, ez)) = empty_spot {
        if voxels[anvil_index(x, y, z)] == 1 {
            voxels[anvil_index(x, y, z)] = 0;
            if y > 0 && voxels[anvil_index(ex as usize, y - 1, ez as usize)] == 0 {
                voxels[anvil_index(ex as usize, y - 1, ez as usize)] = 1;
            } else {
                voxels[anvil_index(ex as usize, y, ez as usize)] = 1;
            }
        }
    }
}

pub fn anvil_on_upset(
    voxels: &mut [u8],
    x: usize,
    y: usize,
    z: usize,
    tool_mode: i32,
    yaw: f32,
) {
    if voxels[anvil_index(x, y, z)] != 1 || (y < 5 && voxels[anvil_index(x, y + 1, z)] != 0) {
        return;
    }
    let (dx, dz) = anvil_face_for_tool_mode(tool_mode, yaw);
    let (op_x, op_z) = (-dx, -dz);
    let nx = x as i32 + dx;
    let nz = z as i32 + dz;
    if !(0..16).contains(&nx) || !(0..16).contains(&nz) {
        return;
    }
    let nx = nx as usize;
    let nz = nz as usize;
    let source = anvil_index(x, y, z);
    if y > 0 {
        if voxels[anvil_index(nx, y, nz)] == 0 && voxels[anvil_index(nx, y - 1, nz)] != 0 {
            voxels[anvil_index(nx, y, nz)] = 1;
            voxels[source] = 0;
            return;
        }
        let op_x_pos = x as i32 + op_x;
        let op_z_pos = z as i32 + op_z;
        if (0..16).contains(&op_x_pos) && (0..16).contains(&op_z_pos) {
            if y + 1 < 6
                && voxels[anvil_index(nx, y + 1, nz)] == 0
                && voxels[anvil_index(nx, y, nz)] != 0
                && voxels[anvil_index(op_x_pos as usize, y, op_z_pos as usize)] == 0
            {
                voxels[anvil_index(nx, y + 1, nz)] = 1;
                voxels[source] = 0;
            } else if !move_voxel_downwards(voxels, x, y, z, Some((dx, dz)), 1) {
                move_voxel_downwards(voxels, x, y, z, Some((dx, dz)), 2);
            }
        }
    } else {
        let op_x_pos = x as i32 + op_x;
        let op_z_pos = z as i32 + op_z;
        if y + 1 < 6
            && (0..16).contains(&op_x_pos)
            && (0..16).contains(&op_z_pos)
            && voxels[anvil_index(nx, y + 1, nz)] == 0
            && voxels[anvil_index(nx, y, nz)] != 0
            && voxels[anvil_index(op_x_pos as usize, y, op_z_pos as usize)] == 0
        {
            voxels[anvil_index(nx, y + 1, nz)] = 1;
            voxels[source] = 0;
        }
    }
}

fn get_closest_bfs(
    voxels: &[u8],
    source_x: usize,
    source_y: usize,
    source_z: usize,
    towards: Option<(i32, i32)>,
    max_dist: i32,
) -> Option<(usize, usize, usize)> {
    // Vanilla seeds the queue with the source but does not mark it visited.
    // That detail matters: when no earlier candidate exists the BFS can find
    // the source column itself, which makes a hit move a voxel straight down.
    let mut queue = VecDeque::from([(source_x, source_y, source_z)]);
    let mut visited = HashSet::new();
    while let Some((x, y, z)) = queue.pop_front() {
        // BlockFacing.HORIZONTALS order: north, east, south, west.
        for (dx, dz) in [(0i32, -1i32), (1, 0), (0, 1), (-1, 0)] {
            let next_x = x as i32 + dx;
            let next_z = z as i32 + dz;
            if !(0..16).contains(&next_x) || !(0..16).contains(&next_z) {
                continue;
            }
            let next = (next_x as usize, y, next_z as usize);
            if !visited.insert(next) {
                continue;
            }
            let vector_x = next_x as f64 - source_x as f64;
            let vector_z = next_z as f64 - source_z as f64;
            let length = (vector_x * vector_x + vector_z * vector_z).sqrt();
            if length > max_dist as f64 {
                continue;
            }
            if let Some((face_x, face_z)) = towards {
                let face_length = ((face_x * face_x + face_z * face_z) as f64).sqrt();
                let dot = (face_x as f64 * vector_x + face_z as f64 * vector_z)
                    / (length * face_length).max(0.0001);
                if dot.clamp(-1.0, 1.0).acos().abs() >= 0.43633232 {
                    continue;
                }
            }
            let index = anvil_index(next_x as usize, y, next_z as usize);
            if voxels[index] == 0 {
                return Some(next);
            }
            if voxels[index] == 1 {
                queue.push_back(next);
            }
        }
    }
    None
}

fn move_voxel_downwards(
    voxels: &mut [u8],
    x: usize,
    mut y: usize,
    z: usize,
    towards: Option<(i32, i32)>,
    max_dist: i32,
) -> bool {
    let original_y = y;
    while y > 0 {
        y -= 1;
        let Some((spot_x, spot_y, spot_z)) =
            get_closest_bfs(voxels, x, y, z, towards, max_dist)
        else {
            continue;
        };
        voxels[anvil_index(x, original_y, z)] = 0;
        for fill_y in 0..=spot_y {
            let index = anvil_index(spot_x, fill_y, spot_z);
            if voxels[index] == 0 {
                voxels[index] = 1;
                return true;
            }
        }
        return true;
    }
    false
}

fn clear_anvil_workspace(anvil: &mut AnvilData) {
    anvil.work_item = None;
    anvil.voxels = vec![0; 16 * 6 * 16];
    anvil.selected_recipe_id = -1;
    anvil.rotation = 0;
    anvil.metal = None;
}

pub fn anvil_on_split(voxels: &mut [u8], x: usize, y: usize, z: usize) {
    if voxels[anvil_index(x, y, z)] == 2 {
        for dx in -1i32..=1 {
            for dz in -1i32..=1 {
                let nx = x as i32 + dx;
                let nz = z as i32 + dz;
                if (0..16).contains(&nx) && (0..16).contains(&nz) {
                    let index = anvil_index(nx as usize, y, nz as usize);
                    if voxels[index] == 2 {
                        voxels[index] = 0;
                    }
                }
            }
        }
    }
    voxels[anvil_index(x, y, z)] = 0;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelveWorkableMode {
    NotWorkable,
    TestSufficientVoxelsWorkable,
    FullyWorkable,
}

/// `IAnvilWorkable.GetHelveWorkableMode`: iron blooms are fully workable,
/// plate/blister-steel work items use the sufficient-voxels mode, and every
/// other work item (including plain ingots) cannot be worked by a helve hammer.
pub fn helve_workable_mode(
    work_item_code: &str,
    recipe_name: Option<&str>,
) -> HelveWorkableMode {
    let short = work_item_code.rsplit(':').next().unwrap_or(work_item_code);
    if short == "ironbloom" {
        return HelveWorkableMode::FullyWorkable;
    }
    let recipe = recipe_name.unwrap_or_default();
    let recipe = recipe.rsplit(':').next().unwrap_or(recipe);
    if recipe == "plate" || recipe == "blistersteel" {
        HelveWorkableMode::TestSufficientVoxelsWorkable
    } else {
        HelveWorkableMode::NotWorkable
    }
}

fn find_free_metal_voxel(voxels: &[u8], recipe: &[bool]) -> Option<(usize, usize, usize)> {
    for y in (0..6).rev() {
        for z in 0..16 {
            for x in 0..16 {
                let index = anvil_index(x, y, z);
                if !recipe.get(index).copied().unwrap_or(false) && voxels[index] == 1 {
                    return Some((x, y, z));
                }
            }
        }
    }
    None
}

/// `BlockEntityAnvil.OnHelveHammerHit`. Returns true when a voxel changed.
pub fn anvil_on_helve_hit(
    voxels: &mut [u8],
    recipe: &[bool],
    mode: HelveWorkableMode,
) -> bool {
    match mode {
        HelveWorkableMode::NotWorkable => false,
        HelveWorkableMode::TestSufficientVoxelsWorkable => {
            let usable = find_free_metal_voxel(voxels, recipe);
            for x in 0..16 {
                for z in 0..16 {
                    for y in 0..6 {
                        let index = anvil_index(x, y, z);
                        let require = recipe.get(index).copied().unwrap_or(false);
                        match voxels[index] {
                            2 => {
                                voxels[index] = 0;
                                return true;
                            }
                            0 if require && usable.is_some() => {
                                let (ux, uy, uz) = usable.unwrap();
                                voxels[index] = 1;
                                voxels[anvil_index(ux, uy, uz)] = 0;
                                return true;
                            }
                            _ => {}
                        }
                    }
                }
            }
            if let Some((ux, uy, uz)) = usable {
                voxels[anvil_index(ux, uy, uz)] = 0;
                return true;
            }
            false
        }
        HelveWorkableMode::FullyWorkable => {
            // Vanilla iterates layers top-down, then z, then x.
            for y in (0..6).rev() {
                for z in 0..16 {
                    for x in 0..16 {
                        let index = anvil_index(x, y, z);
                        let require = recipe.get(index).copied().unwrap_or(false);
                        let material = voxels[index];
                        if (!require || material != 1) && (require || material != 0) {
                            voxels[index] = if require && material == 0 { 1 } else { 0 };
                            return true;
                        }
                    }
                }
            }
            false
        }
    }
}

fn stack_can_work(state: &crate::session::ServerState, stack: &proto::ItemStack) -> bool {
    let hours = state.world.total_seconds() as f64 / 3600.0;
    let threshold = crate::food::collectible_attributes(
        match state.assets.as_deref() {
            Some(assets) => assets,
            None => return false,
        },
        stack,
    )
    .and_then(|attributes| {
        attributes
            .get("workableTemperature")
            .and_then(|value| value.as_f64())
            .map(|value| value as f32)
    })
    .or_else(|| {
        state
            .assets
            .as_deref()
            .map(|assets| crate::heating::melting_point(assets, stack) * 0.5)
    })
    .unwrap_or(0.0);
    crate::heating::stack_temperature(stack, hours) >= threshold
}

pub fn position_for(pos: (i32, i32, i32)) -> Position {
    Position {
        x: pos.0 as f64 + 0.5,
        y: pos.1 as f64 + 0.5,
        z: pos.2 as f64 + 0.5,
        yaw: 0.0,
        pitch: 0.0,
    }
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
    fn container_specs_use_the_typed_slot_counts() {
        let assets = registry();
        let normal = container_spec_with_type(
            &assets,
            "GenericTypedContainer",
            "chest-north",
            Some("normal-generic"),
        )
        .expect("normal chest");
        assert_eq!(normal.slots, 16);
        let golden = container_spec_with_type(
            &assets,
            "GenericTypedContainer",
            "chest-north",
            Some("golden"),
        )
        .expect("golden chest");
        assert_eq!(golden.slots, 4);
        let collapsed = container_spec_with_type(
            &assets,
            "GenericTypedContainer",
            "chest-north",
            Some("collapsed1"),
        )
        .expect("collapsed chest");
        assert_eq!(collapsed.slots, 8);
        assert!(collapsed.retrieve_only);

        let aged = container_spec_with_type(&assets, "Crate", "crate", Some("wood-aged"))
            .expect("aged crate");
        assert_eq!(aged.slots, 16);
        assert!(aged.direct);
        let ebony = container_spec_with_type(&assets, "Crate", "crate", Some("wood-ebony"))
            .expect("ebony crate");
        assert_eq!(ebony.slots, 25);
    }

    #[test]
    fn anvil_upset_uses_the_selected_tool_mode_direction() {
        // Yaw 0 looks north in Vintage Story; mode 1 (Upset Up) moves the
        // voxel south, mode 2 east->west, mode 3 north and mode 4 west->east.
        assert_eq!(anvil_face_for_tool_mode(1, 0.0), (0, 1));
        assert_eq!(anvil_face_for_tool_mode(2, 0.0), (-1, 0));
        assert_eq!(anvil_face_for_tool_mode(3, 0.0), (0, -1));
        assert_eq!(anvil_face_for_tool_mode(4, 0.0), (1, 0));

        let cases = [
            (1, (8usize, 9usize)),
            (2, (7, 8)),
            (3, (8, 7)),
            (4, (9, 8)),
        ];
        for (tool_mode, (target_x, target_z)) in cases {
            let mut voxels = vec![0u8; 16 * 6 * 16];
            // Support below the destination and the source voxel on layer 1.
            voxels[anvil_index(target_x, 0, target_z)] = 1;
            voxels[anvil_index(8, 1, 8)] = 1;
            anvil_on_upset(&mut voxels, 8, 1, 8, tool_mode, 0.0);
            assert_eq!(voxels[anvil_index(8, 1, 8)], 0, "mode {tool_mode} source");
            assert_eq!(
                voxels[anvil_index(target_x, 1, target_z)],
                1,
                "mode {tool_mode} target"
            );
        }
    }

    #[test]
    fn anvil_upset_moves_layer_five_even_when_the_upper_layer_is_out_of_range() {
        let mut voxels = vec![0u8; 16 * 6 * 16];
        // Source on the top layer with no room above. Vanilla still runs the
        // moveVoxelDownwards fallback because npos.Y < 6 fails inside the
        // branch rather than skipping the whole branch.
        voxels[anvil_index(8, 5, 8)] = 1;
        voxels[anvil_index(8, 0, 9)] = 1;
        anvil_on_upset(&mut voxels, 8, 5, 8, 1, 0.0);
        assert_eq!(voxels[anvil_index(8, 5, 8)], 0);
        assert_eq!(
            voxels
                .iter()
                .enumerate()
                .filter(|(_, value)| **value == 1)
                .count(),
            2,
            "the top-layer voxel must move down rather than vanish"
        );
    }

    #[test]
    fn anvil_voxel_rotation_supports_both_directions() {
        let mut voxels = vec![0u8; 16 * 6 * 16];
        voxels[anvil_index(1, 1, 2)] = 1;
        let mut clockwise = voxels.clone();
        rotate_anvil_voxels(&mut clockwise, true);
        let mut counter_clockwise = voxels.clone();
        rotate_anvil_voxels(&mut counter_clockwise, false);
        // BlockEntityAnvil.RotateWorkItem:
        // clockwise: rot[z,y,x] = voxels[16-x-1,y,z]
        // counter-clockwise: rot[z,y,x] = voxels[x,y,16-z-1]
        assert_eq!(clockwise[anvil_index(2, 1, 14)], 1);
        assert_eq!(counter_clockwise[anvil_index(13, 1, 1)], 1);
        assert_ne!(clockwise, counter_clockwise);
        let mut four = voxels.clone();
        for _ in 0..4 {
            rotate_anvil_voxels(&mut four, true);
        }
        assert_eq!(four, voxels, "four quarter turns must restore the work item");
    }

    #[test]
    fn anvil_hit_moves_a_blocked_layer_to_an_open_neighbour() {
        let mut voxels = vec![0u8; 16 * 6 * 16];
        // The hit voxel at layer 2 cannot move straight down because the cell
        // at layer 1 is occupied. Vanilla's moveVoxelDownwards BFS finds the
        // open horizontal neighbour below and moves metal there.
        voxels[anvil_index(8, 2, 8)] = 1;
        voxels[anvil_index(8, 1, 8)] = 1;
        anvil_on_hit(&mut voxels, 8, 2, 8);
        assert_eq!(
            voxels[anvil_index(8, 2, 8)],
            0,
            "the hit layer must drop instead of staying on layer 2"
        );
        assert_eq!(
            voxels.iter().filter(|voxel| **voxel == 1).count(),
            2,
            "the hit must move one voxel, not create or destroy metal"
        );
    }

    #[test]
    fn anvil_voxel_serialization_round_trips() {
        let mut voxels = vec![0u8; 16 * 6 * 16];
        create_ingot_voxels(&mut voxels);
        voxels[anvil_index(2, 4, 3)] = 2;
        let bytes = serialize_anvil_voxels(&voxels);
        assert_eq!(bytes.len(), 384);
        assert_eq!(deserialize_anvil_voxels(&bytes), voxels);
    }

    #[test]
    fn ingot_voxels_have_the_vanilla_count() {
        let mut voxels = vec![0u8; 16 * 6 * 16];
        create_ingot_voxels(&mut voxels);
        assert_eq!(voxels.iter().filter(|voxel| **voxel == 1).count(), 42);
        assert_eq!(add_ingot_voxels(&mut voxels), 42);
        assert_eq!(voxels.iter().filter(|voxel| **voxel == 1).count(), 84);
    }

    #[test]
    fn recipe_rotation_matches_the_anvil_rotation_semantics() {
        let mut recipe = vec![false; 16 * 6 * 16];
        recipe[anvil_index(0, 0, 0)] = true;
        let rotated = rotated_recipe_voxels(&recipe, 90);
        assert!(rotated[anvil_index(0, 0, 15)]);
        let rotated = rotated_recipe_voxels(&recipe, 180);
        assert!(rotated[anvil_index(15, 0, 15)]);
        let rotated = rotated_recipe_voxels(&recipe, 270);
        assert!(rotated[anvil_index(15, 0, 0)]);
    }

    #[test]
    fn firepit_crucible_smelts_an_ore_into_a_smelted_container() {
        let assets = registry();
        let cooking = CookingRecipes::from_assets(&assets).unwrap();
        let alloys = AlloyRecipes::from_assets(&assets).unwrap();
        let crucible = assets
            .block_by_code("crucible-blue-fired")
            .and_then(|block| block.block_id)
            .expect("fired crucible");
        let ore = assets
            .assets
            .items
            .iter()
            .find(|item| {
                item.combustible_props
                    .as_ref()
                    .and_then(|props| props.smelted_stack.as_ref())
                    .is_some()
                    && item
                        .combustible_props
                        .as_ref()
                        .and_then(|props| props.melting_point)
                        .unwrap_or(0)
                        > 0
            })
            .expect("smeltable ore");
        let mut data = StationData::new(StationKind::Firepit, 0);
        data.fuel_burn_time = 10_000.0;
        data.max_fuel_burn_time = 10_000.0;
        data.max_temperature = 2000;
        data.furnace_temperature = 2000.0;
        data.inventory[1] = Some(proto::ItemStack {
            item_class: Some(0),
            item_id: Some(crucible),
            stack_size: Some(1),
            attributes: None,
        });
        data.inventory[3] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: ore.item_id,
            stack_size: Some(2),
            attributes: None,
        });
        let mut smelted = false;
        for _ in 0..5000 {
            if step_firepit(&mut data, &assets, 10.0, 0.1, &cooking, &alloys) {
                smelted = true;
            }
            if data.inventory[2].is_some() {
                break;
            }
        }
        assert!(smelted);
        let output = data.inventory[2].as_ref().expect("molten output");
        assert_eq!(output.item_class, Some(0));
        let block = assets.block(output.item_id.unwrap()).expect("output block");
        assert_eq!(block.blockclass.as_deref(), Some("BlockSmeltedContainer"));
        let tree = output
            .attributes
            .as_deref()
            .and_then(|bytes| treeattr::decode(bytes).ok())
            .map(|(tree, _)| tree)
            .expect("output attributes");
        assert!(tree
            .iter()
            .any(|(key, value)| { key == "output" && matches!(value, Attr::ItemStack(Some(_))) }));
        assert!(tree.iter().any(|(key, value)| {
            key == "units" && matches!(value, Attr::Int(units) if *units > 0)
        }));
        assert!(data.inventory[1].is_none());
        assert!(data.inventory[3].is_none());
    }

    #[test]
    fn firepit_crucible_smelts_copper_bits() {
        let assets = registry();
        let cooking = CookingRecipes::from_assets(&assets).unwrap();
        let alloys = AlloyRecipes::from_assets(&assets).unwrap();
        let crucible = assets
            .block_by_code("crucible-blue-fired")
            .and_then(|block| block.block_id)
            .expect("fired crucible");
        // 20 bits = one copper ingot's worth of metal. Bars themselves cannot
        // enter the crucible: they are 0.5 m and the crucible only accepts
        // contents up to 0.125 x 0.25 x 0.125 m.
        let bits = assets
            .item_by_code("metalbit-copper")
            .expect("copper bits")
            .item_id
            .unwrap();
        let mut data = StationData::new(StationKind::Firepit, 0);
        data.fuel_burn_time = 10_000.0;
        data.max_fuel_burn_time = 10_000.0;
        data.max_temperature = 1300;
        data.furnace_temperature = 1300.0;
        data.inventory[1] = Some(proto::ItemStack {
            item_class: Some(0),
            item_id: Some(crucible),
            stack_size: Some(1),
            attributes: None,
        });
        data.inventory[3] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(bits),
            stack_size: Some(20),
            attributes: None,
        });
        let load = crucible_load(&assets, &data, &alloys).expect("copper bits must load");
        assert_eq!(load.units, 100);
        for _ in 0..20_000 {
            step_firepit(&mut data, &assets, 10.0, 0.1, &cooking, &alloys);
            if data.inventory[2].is_some() {
                break;
            }
        }
        let output = data.inventory[2]
            .as_ref()
            .expect("copper bits did not smelt");
        assert_eq!(output.item_class, Some(0));
        assert_eq!(
            assets
                .block(output.item_id.unwrap())
                .and_then(|block| block.blockclass.as_deref()),
            Some("BlockSmeltedContainer")
        );
    }

    #[test]
    fn firepit_crucible_heats_up_with_fuel_and_reports_hot_contents() {
        let assets = registry();
        let cooking = CookingRecipes::from_assets(&assets).unwrap();
        let alloys = AlloyRecipes::from_assets(&assets).unwrap();
        let crucible = assets
            .block_by_code("crucible-blue-fired")
            .unwrap()
            .block_id
            .unwrap();
        let bits = assets
            .item_by_code("metalbit-copper")
            .unwrap()
            .item_id
            .unwrap();
        let mut data = StationData::new(StationKind::Firepit, 0);
        data.fuel_burn_time = 10_000.0;
        data.max_fuel_burn_time = 10_000.0;
        data.max_temperature = 1300;
        data.furnace_temperature = 20.0;
        data.input_temperature = 20.0;
        data.inventory[1] = Some(proto::ItemStack {
            item_class: Some(0),
            item_id: Some(crucible),
            stack_size: Some(1),
            attributes: None,
        });
        data.inventory[3] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(bits),
            stack_size: Some(20),
            attributes: None,
        });
        let load = crucible_load(&assets, &data, &alloys);
        assert!(load.is_some(), "test crucible load must resolve");
        let mut max_input_temperature = 0.0f32;
        let mut max_crucible_temperature = 0.0f32;
        for _ in 0..20_000 {
            step_firepit(&mut data, &assets, 10.0, 0.1, &cooking, &alloys);
            max_input_temperature = max_input_temperature.max(data.input_temperature);
            if let Some(stack) = data.inventory[1].as_ref() {
                max_crucible_temperature =
                    max_crucible_temperature.max(heating::stack_temperature(stack, 10.0));
            }
            if data.inventory[2].is_some() {
                break;
            }
        }
        assert!(
            max_input_temperature > 1000.0,
            "crucible should heat toward the firepit temperature, got {max_input_temperature}"
        );
        assert!(
            max_crucible_temperature > 1000.0,
            "the crucible stack must carry its temperature for the GUI, got {max_crucible_temperature}"
        );
        assert!(
            data.inventory[2].is_some(),
            "copper bits should smelt once the crucible is hot enough"
        );
    }

    #[test]
    fn cold_firepit_does_not_auto_ignite_after_two_hours() {
        let assets = registry();
        let cooking = CookingRecipes::from_assets(&assets).unwrap();
        let alloys = AlloyRecipes::from_assets(&assets).unwrap();
        let charcoal = assets.item_by_code("charcoal").unwrap().item_id.unwrap();
        let mut data = StationData::new(StationKind::Firepit, 0);
        data.inventory[0] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(charcoal),
            stack_size: Some(4),
            attributes: None,
        });
        data.can_ignite_fuel = true;
        data.extinguished_hours = 100.0;

        // Three in-game hours after it went out, the smouldering flag must be
        // cleared instead of consuming fuel and igniting the firepit again.
        step_firepit(&mut data, &assets, 103.0, 0.1, &cooking, &alloys);
        assert_eq!(data.fuel_burn_time, 0.0);
        assert!(!data.can_ignite_fuel);
        assert_eq!(data.inventory[0].as_ref().unwrap().stack_size, Some(4));

        // A firepit that was already burning when its current piece ran out
        // must consume the next piece, even if the saved extinguished time is
        // older than two hours. This is the long-running-firepit case.
        data.can_ignite_fuel = true;
        data.fuel_burn_time = 0.05;
        data.max_fuel_burn_time = 0.05;
        data.max_temperature = 1300;
        data.extinguished_hours = 100.0;
        step_firepit(&mut data, &assets, 103.0, 0.1, &cooking, &alloys);
        assert!(data.can_ignite_fuel, "the next fuel must auto-ignite");
        assert!(data.fuel_burn_time > 0.0);
        assert_eq!(data.inventory[0].as_ref().unwrap().stack_size, Some(3));

        // A recently extinguished firepit still re-ignites from its embers,
        // matching BEFirepit.OnBurnTick.
        data.extinguished_hours = 103.0;
        data.can_ignite_fuel = true;
        step_firepit(&mut data, &assets, 103.1, 0.1, &cooking, &alloys);
        assert!(data.fuel_burn_time > 0.0);
        assert_eq!(data.inventory[0].as_ref().unwrap().stack_size, Some(3));
    }

    #[test]
    fn forge_heats_work_item_and_consumes_fuel() {
        let assets = registry();
        let ingot = assets
            .item_by_code("ingot-copper")
            .unwrap()
            .item_id
            .unwrap();
        let charcoal = assets.item_by_code("charcoal").unwrap().item_id.unwrap();
        let mut data = StationData::new(StationKind::Forge, 0);
        data.inventory[0] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(ingot),
            stack_size: Some(1),
            attributes: None,
        });
        data.inventory[1] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(charcoal),
            stack_size: Some(2),
            attributes: None,
        });
        data.forge_burning = true;
        data.forge_last_tick_hours = -1.0;
        step_forge(&mut data, &assets, 0.0);
        step_forge(&mut data, &assets, 1.0);
        let work = data.inventory[0].as_ref().unwrap();
        let temperature = heating::stack_temperature(work, 1.0);
        assert!(
            temperature > 700.0,
            "charcoal forge should heat copper toward 750 C, got {temperature}"
        );
        assert!(data.forge_burning);
        step_forge(&mut data, &assets, 2.0);
        assert_eq!(
            data.inventory[1]
                .as_ref()
                .and_then(|stack| stack.stack_size),
            Some(1),
            "one charcoal should be consumed after one hour at burn rate 0.5"
        );
    }

    #[test]
    fn forge_block_entity_nests_inventory_and_burning_fields() {
        let assets = registry();
        let manager = StationManager::new(Some(&assets));
        let pos = (1, 100, 1);
        let station = manager
            .ensure_block(pos, "Forge", "forge")
            .expect("forge station");
        {
            let mut data = station.data();
            data.inventory[0] = Some(proto::ItemStack {
                item_class: Some(1),
                item_id: assets.item_by_code("ingot-copper").unwrap().item_id,
                stack_size: Some(1),
                attributes: None,
            });
            data.inventory[1] = Some(proto::ItemStack {
                item_class: Some(1),
                item_id: assets.item_by_code("charcoal").unwrap().item_id,
                stack_size: Some(2),
                attributes: None,
            });
            data.forge_burning = true;
            data.forge_partial_fuel = 0.25;
            data.forge_last_tick_hours = 10.0;
        }
        let entity = manager
            .block_entity(pos, &assets, "forge")
            .expect("forge BE");
        let (tree, _) = treeattr::decode(entity.data.as_deref().unwrap()).unwrap();
        let inventory = tree
            .iter()
            .find_map(|(key, value)| (key == "inventory").then_some(value))
            .expect("inventory tree");
        let Attr::Tree(inventory) = inventory else {
            panic!("inventory is not a tree");
        };
        assert_eq!(tree_int(inventory, "qslots"), Some(2));
        assert_eq!(tree_int(&tree, "burning"), Some(1));
        assert!((tree_float(&tree, "partialFuelConsumed").unwrap() - 0.25).abs() < 0.001);
        assert!(tree.iter().any(|(key, _)| key == "contents"));
        let slots = inventory
            .iter()
            .find_map(|(key, value)| (key == "slots").then_some(value))
            .expect("slots tree");
        let Attr::Tree(slots) = slots else {
            panic!("slots is not a tree");
        };
        assert!(slots.iter().any(|(key, _)| key == "0"));
        assert!(slots.iter().any(|(key, _)| key == "1"));
    }

    #[test]
    fn station_inventory_ids_match_the_client_block_entities() {
        let manager = StationManager::new(None);
        let assets =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .expect("asset registry");
        manager.ensure_block((1, 2, 3), "Firepit", "firepit-extinct");
        manager.ensure_block((4, 5, 6), "Barrel", "barrel");
        manager.ensure_block((7, 8, 9), "Oven", "oven");
        assert_eq!(
            manager.inventory_id((1, 2, 3)).as_deref(),
            Some("smelting-1/2/3")
        );
        assert_eq!(
            manager.inventory_id((4, 5, 6)).as_deref(),
            Some("barrel-4, 5, 6")
        );
        assert_eq!(
            manager.inventory_id((7, 8, 9)).as_deref(),
            Some("oven-7, 8, 9")
        );
        let firepit = manager.station((1, 2, 3)).unwrap();
        assert_eq!(firepit.data().inventory.len(), 7);
        let _ = assets;
    }

    #[test]
    fn official_station_entity_is_adopted() {
        let manager = StationManager::new(None);
        let tree = vec![
            ("posx".to_string(), Attr::Int(4)),
            ("posy".to_string(), Attr::Int(100)),
            ("posz".to_string(), Attr::Int(5)),
            (
                "inventory".to_string(),
                Attr::Tree(vec![
                    ("qslots".to_string(), Attr::Int(7)),
                    (
                        "slots".to_string(),
                        Attr::Tree(vec![(
                            "1".to_string(),
                            Attr::ItemStack(Some(treeattr::ItemStackAttr {
                                class: 1,
                                id: 42,
                                size: 3,
                                attributes: Vec::new(),
                            })),
                        )]),
                    ),
                ]),
            ),
            ("furnaceTemperature".to_string(), Attr::Float(420.0)),
            ("fuelBurnTime".to_string(), Attr::Float(100.0)),
        ];
        let entity = proto::BlockEntity {
            classname: Some("Firepit".to_string()),
            pos_x: Some(4),
            pos_y: Some(100),
            pos_z: Some(5),
            data: Some(treeattr::encode(&tree)),
        };
        manager
            .adopt(
                (4, 100, 5),
                "Firepit",
                "firepit-extinct",
                &registry(),
                &entity,
            )
            .expect("adopted firepit");
        let station = manager.station((4, 100, 5)).unwrap();
        let data = station.data();
        assert_eq!(data.inventory[1].as_ref().unwrap().stack_size, Some(3));
        assert_eq!(data.furnace_temperature, 420.0);
        assert_eq!(data.fuel_burn_time, 100.0);
    }

    #[test]
    fn container_specs_and_inventory_ids_match_client_dialogs() {
        let assets = registry();
        let chest =
            container_spec(&assets, "GenericTypedContainer", "chest-north").expect("chest spec");
        assert_eq!(chest.inventory_class, "chest");
        assert_eq!(chest.slots, 16);
        assert_eq!(chest.columns, 4);
        let crate_spec = container_spec(&assets, "Crate", "crate").expect("crate spec");
        assert_eq!(crate_spec.inventory_class, "crate");
        assert_eq!(crate_spec.slots, 16);
        let manager = StationManager::new(Some(&assets));
        manager.ensure_container((1, 2, 3), &chest);
        assert_eq!(
            manager.inventory_id((1, 2, 3)).as_deref(),
            Some("chest-1, 2, 3")
        );
        assert_eq!(
            manager
                .resolve_inventory("chest-1, 2, 3")
                .map(|(pos, _)| pos),
            Some((1, 2, 3))
        );
        assert_eq!(manager.inventory((1, 2, 3)).unwrap().len(), 16);
    }

    #[test]
    fn container_open_payload_starts_with_the_binary_writer_strings() {
        let data = container_open_data("Chest", 4, &vec![None; 16]);
        // BinaryWriter.Write(string) = 7-bit byte length + UTF-8 bytes.
        assert_eq!(data[0], 20);
        assert_eq!(&data[1..21], b"BlockEntityInventory");
        assert_eq!(data[21], 5);
        assert_eq!(&data[22..27], b"Chest");
        assert_eq!(data[27], 4);
        assert!(data.len() > 28);
    }

    #[test]
    fn container_snapshot_round_trips_inventory_class_and_slots() {
        let assets = registry();
        let spec =
            container_spec(&assets, "GenericTypedContainer", "chest-north").expect("chest spec");
        let manager = StationManager::new(Some(&assets));
        manager.ensure_container((3, 4, 5), &spec);
        manager.set_inventory_slot(
            (3, 4, 5),
            2,
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(1),
                stack_size: Some(7),
                attributes: None,
            }),
        );
        let snapshot = manager.snapshot();
        let restored = StationManager::new(Some(&assets));
        restored.restore(&snapshot);
        let station = restored.station((3, 4, 5)).expect("restored container");
        let data = station.data();
        assert_eq!(data.kind, StationKind::Container);
        assert_eq!(data.inventory_class, "chest");
        assert_eq!(data.inventory.len(), 16);
        assert_eq!(data.inventory[2].as_ref().unwrap().stack_size, Some(7));
    }

    #[test]
    fn station_snapshot_restores_anvil_work_and_inventory() {
        let manager = StationManager::new(None);
        let pos = (1, 100, 2);
        manager.ensure_block(pos, "Anvil", "anvil-copper");
        manager.with_anvil(pos, |anvil| {
            create_ingot_voxels(&mut anvil.voxels);
            anvil.metal = Some("copper".to_string());
            anvil.work_item = Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(1),
                stack_size: Some(1),
                attributes: None,
            });
            anvil.selected_recipe_id = 7;
            anvil.rotation = 90;
        });
        let snapshot = manager.snapshot();
        assert_eq!(snapshot.len(), 1);
        let restored = StationManager::new(None);
        restored.restore(&snapshot);
        let anvil = restored.anvil(pos).expect("restored anvil");
        assert_eq!(anvil.selected_recipe_id, 7);
        assert_eq!(anvil.rotation, 90);
        assert!(anvil.work_item.is_some());
        assert_eq!(anvil.voxels.iter().filter(|voxel| **voxel == 1).count(), 42);
    }

    #[test]
    fn firepit_cooking_pot_produces_a_servable_meal() {
        let assets = registry();
        let (cooking, alloys) = (
            CookingRecipes::from_assets(&assets).unwrap_or_default(),
            AlloyRecipes::from_assets(&assets).unwrap_or_default(),
        );
        let pot = assets
            .block_by_code("claypot-blue-fired")
            .and_then(|block| block.block_id)
            .expect("clay pot");
        let water = assets
            .item_by_code("waterportion")
            .expect("water portion")
            .item_id
            .unwrap();
        let cabbage = assets
            .item_by_code("vegetable-cabbage")
            .expect("cabbage")
            .item_id
            .unwrap();
        let mut data = StationData::new(StationKind::Firepit, 0);
        data.fuel_burn_time = 10_000.0;
        data.max_fuel_burn_time = 10_000.0;
        data.max_temperature = 300;
        data.furnace_temperature = 300.0;
        data.inventory[1] = Some(proto::ItemStack {
            item_class: Some(0),
            item_id: Some(pot),
            stack_size: Some(1),
            attributes: None,
        });
        data.inventory[3] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(water),
            stack_size: Some(100),
            attributes: None,
        });
        data.inventory[4] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(cabbage),
            stack_size: Some(1),
            attributes: None,
        });
        for _ in 0..5000 {
            step_firepit(&mut data, &assets, 10.0, 0.1, &cooking, &alloys);
            if data.inventory[2].is_some() {
                break;
            }
        }
        let output = data.inventory[2].as_ref().expect("cooked pot");
        assert_eq!(output.item_class, Some(0));
        let code = assets
            .block(output.item_id.unwrap())
            .and_then(|block| block.code.as_deref())
            .unwrap();
        assert!(code.ends_with("-cooked"), "unexpected pot {code}");
        assert_eq!(
            crate::food::meal_recipe_code(output).as_deref(),
            Some("soup")
        );
        assert!(crate::food::meal_servings(output) >= 1.0);
        assert!(!crate::food::meal_contents(output).is_empty());
    }

    #[test]
    fn firepit_cooks_raw_meat_with_four_firewood() {
        let assets = registry();
        let (cooking, alloys) = (
            CookingRecipes::from_assets(&assets).unwrap_or_default(),
            AlloyRecipes::from_assets(&assets).unwrap_or_default(),
        );
        let raw = assets.item_by_code("redmeat-raw").unwrap().item_id.unwrap();
        let cooked = assets
            .item_by_code("redmeat-cooked")
            .unwrap()
            .item_id
            .unwrap();
        let firewood = assets.item_by_code("firewood").unwrap().item_id.unwrap();
        let mut data = StationData::new(StationKind::Firepit, 0);
        data.can_ignite_fuel = true;
        data.inventory[0] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(firewood),
            stack_size: Some(4),
            attributes: None,
        });
        data.inventory[1] = Some(proto::ItemStack {
            item_class: Some(1),
            item_id: Some(raw),
            stack_size: Some(1),
            attributes: None,
        });
        // Four firewood burn for 96 seconds; the converted melting duration
        // must let the meat finish well within that window.
        for _ in 0..600 {
            step_firepit(&mut data, &assets, 0.0, 0.1, &cooking, &alloys);
        }
        assert_eq!(
            data.inventory[2].as_ref().and_then(|stack| stack.item_id),
            Some(cooked)
        );
    }

    #[test]
    fn raw_cheese_becomes_blue_only_in_a_dark_open_room() {
        let assets = registry();
        let cheddar = assets
            .item_by_code("cheese-cheddar-4slice")
            .unwrap()
            .item_id
            .unwrap();
        let blue = assets
            .item_by_code("cheese-blue-4slice")
            .unwrap()
            .item_id
            .unwrap();
        let next = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(cheddar),
            stack_size: Some(1),
            attributes: None,
        };
        assert_eq!(
            blue_cheese_stack(&assets, &next, 1, 0).and_then(|stack| stack.item_id),
            Some(blue)
        );
        assert!(blue_cheese_stack(&assets, &next, 0, 0).is_none());
        assert!(blue_cheese_stack(&assets, &next, 1, 20).is_none());
    }

    #[test]
    fn shelf_ripens_raw_cheese() {
        let assets = registry();
        let manager = StationManager::new(Some(&assets));
        let pos = (0, 100, 0);
        manager.ensure_block(pos, "Shelf", "shelf");
        let raw = assets
            .item_by_code("rawcheese-salted")
            .unwrap()
            .item_id
            .unwrap();
        let cheddar = assets
            .item_by_code("cheese-cheddar-4slice")
            .unwrap()
            .item_id
            .unwrap();
        manager.set_inventory_slot(
            pos,
            0,
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(raw),
                stack_size: Some(1),
                attributes: None,
            }),
        );
        manager.tick_perishables(&assets, 400.0, 400.0);
        let inventory = manager.inventory(pos).unwrap();
        assert_eq!(
            inventory[0].as_ref().and_then(|stack| stack.item_id),
            Some(cheddar)
        );
    }

    #[test]
    fn oven_bakes_a_pie_and_preserves_its_contents() {
        let assets = registry();
        let manager = StationManager::new(Some(&assets));
        let pos = (0, 100, 0);
        manager.ensure_block(pos, "Oven", "oven");
        let raw = assets.block_by_code("pie-raw").unwrap().block_id.unwrap();
        let partbaked = assets
            .block_by_code("pie-partbaked")
            .unwrap()
            .block_id
            .unwrap();
        let perfect = assets
            .block_by_code("pie-perfect")
            .unwrap()
            .block_id
            .unwrap();
        let dough = assets.item_by_code("dough-spelt").unwrap().item_id.unwrap();
        let apple = assets
            .item_by_code("fruit-redapple")
            .unwrap()
            .item_id
            .unwrap();
        let mut pie = proto::ItemStack {
            item_class: Some(0),
            item_id: Some(raw),
            stack_size: Some(1),
            attributes: None,
        };
        crate::food::set_meal_contents(
            &mut pie,
            &[
                Some(proto::ItemStack {
                    item_class: Some(1),
                    item_id: Some(dough),
                    stack_size: Some(2),
                    attributes: None,
                }),
                Some(proto::ItemStack {
                    item_class: Some(1),
                    item_id: Some(apple),
                    stack_size: Some(2),
                    attributes: None,
                }),
                None,
                None,
                None,
                Some(proto::ItemStack {
                    item_class: Some(1),
                    item_id: Some(dough),
                    stack_size: Some(2),
                    attributes: None,
                }),
            ],
        );
        crate::food::set_pie_slice(&mut pie, 4, None, true);
        manager.set_inventory_slot(pos, 0, Some(pie));
        let wood = assets.item_by_code("firewood").unwrap().item_id.unwrap();
        manager.set_inventory_slot(
            pos,
            4,
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(wood),
                stack_size: Some(20),
                attributes: None,
            }),
        );
        assert!(manager.ignite_oven(pos, &assets));
        let world = World::load(
            &std::env::temp_dir().join(format!("vs-oven-pie-{}", std::process::id())),
            false,
        );
        let mut saw_partbaked = false;
        for step in 0..2_000 {
            manager.step(&world, &assets, 0.5);
            let current = manager
                .inventory(pos)
                .and_then(|inventory| inventory[0].as_ref().and_then(|stack| stack.item_id));
            if current == Some(partbaked) {
                saw_partbaked = true;
            }
            if current == Some(perfect) {
                break;
            }
        }
        let inventory = manager.inventory(pos).unwrap();
        let baked = inventory[0].as_ref().expect("baked pie");
        assert!(saw_partbaked, "pie skipped the partbaked stage");
        assert_eq!(baked.item_id, Some(perfect));
        let contents = crate::food::meal_contents(baked);
        assert_eq!(contents.len(), 6);
        assert_eq!(
            contents[0].as_ref().and_then(|stack| stack.stack_size),
            Some(2)
        );
        assert_eq!(
            contents[1].as_ref().and_then(|stack| stack.item_id),
            Some(apple)
        );
    }

    #[test]
    fn oven_bakes_dough_into_partbaked_bread() {
        let assets = registry();
        let manager = StationManager::new(Some(&assets));
        let pos = (0, 100, 0);
        manager.ensure_block(pos, "Oven", "oven");
        let dough = assets.item_by_code("dough-spelt").unwrap().item_id.unwrap();
        let wood = assets.item_by_code("firewood").unwrap().item_id.unwrap();
        let perfect = assets
            .item_by_code("bread-spelt-perfect")
            .unwrap()
            .item_id
            .unwrap();
        manager.set_inventory_slot(
            pos,
            0,
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(dough),
                stack_size: Some(1),
                attributes: None,
            }),
        );
        manager.set_inventory_slot(
            pos,
            4,
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(wood),
                stack_size: Some(20),
                attributes: None,
            }),
        );
        assert!(manager.ignite_oven(pos, &assets));
        let world = World::load(
            &std::env::temp_dir().join(format!("vs-oven-{}", std::process::id())),
            false,
        );
        let partbaked = assets
            .item_by_code("bread-spelt-partbaked")
            .unwrap()
            .item_id
            .unwrap();
        let mut saw_partbaked = false;
        for _ in 0..2_000 {
            manager.step(&world, &assets, 0.5);
            let current = manager
                .inventory(pos)
                .and_then(|inventory| inventory[0].as_ref().and_then(|stack| stack.item_id));
            if current == Some(partbaked) {
                saw_partbaked = true;
            }
            if current == Some(perfect) {
                break;
            }
        }
        let inventory = manager.inventory(pos).unwrap();
        assert!(saw_partbaked, "dough skipped the partbaked stage");
        assert_eq!(
            inventory[0].as_ref().and_then(|stack| stack.item_id),
            Some(perfect)
        );
    }

    #[test]
    fn barrel_cottage_cheese_recipe_layout() {
        let assets = registry();
        let recipes = BarrelRecipes::from_assets(&assets).unwrap();
        let milk = assets
            .item_by_code("curdledmilkportion")
            .unwrap()
            .item_id
            .unwrap();
        let salt = assets.item_by_code("salt").unwrap().item_id.unwrap();
        let inventory = vec![
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(salt),
                stack_size: Some(5),
                attributes: None,
            }),
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(milk),
                stack_size: Some(2500),
                attributes: None,
            }),
        ];
    }

    #[test]
    fn sealed_barrel_applies_a_timed_recipe() {
        let assets =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .expect("asset registry");
        let manager = StationManager::new(Some(&assets));
        let pos = (0, 100, 0);
        manager.ensure_block(pos, "Barrel", "barrel");
        let water_id = assets
            .item_by_code("waterportion")
            .unwrap()
            .item_id
            .unwrap();
        let borax_id = assets
            .item_by_code("powder-borax")
            .unwrap()
            .item_id
            .unwrap();
        manager.set_inventory_slot(
            pos,
            0,
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(borax_id),
                stack_size: Some(1),
                attributes: None,
            }),
        );
        manager.set_inventory_slot(
            pos,
            1,
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(water_id),
                stack_size: Some(200),
                attributes: None,
            }),
        );
        let dir = std::env::temp_dir().join(format!("vs-barrel-{}", std::process::id()));
        let world = World::load(&dir, false);
        world.set_time(0, 0);
        assert!(manager.seal_barrel(pos, &assets, 0.0));
        world.set_time(9 * 3600, 0);
        for _ in 0..20 {
            manager.step(&world, &assets, 0.5);
        }
        let inventory = manager.inventory(pos).unwrap();
        let output = inventory[0]
            .as_ref()
            .or_else(|| inventory[1].as_ref())
            .expect("barrel output");
        assert!(output.item_id.unwrap_or(0) > 0);
        let station = manager.station(pos).unwrap();
        assert!(!station.data().sealed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn firepit_smelts_raw_meat_into_cooked_meat() {
        let assets =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .expect("asset registry");
        let manager = StationManager::new(Some(&assets));
        let pos = (0, 100, 0);
        manager.ensure_block(pos, "Firepit", "firepit-extinct");
        let raw_id = assets.item_by_code("redmeat-raw").unwrap().item_id.unwrap();
        let cooked_id = assets
            .item_by_code("redmeat-cooked")
            .unwrap()
            .item_id
            .unwrap();
        let firewood_id = assets.item_by_code("firewood").unwrap().item_id.unwrap();
        // Simulate a firestarter: vanilla only auto-feeds after Ignitable.
        manager.with_station_data(pos, |data| data.can_ignite_fuel = true);
        manager.set_inventory_slot(
            pos,
            0,
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(firewood_id),
                stack_size: Some(4),
                attributes: None,
            }),
        );
        manager.set_inventory_slot(
            pos,
            1,
            Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(raw_id),
                stack_size: Some(1),
                attributes: None,
            }),
        );
        let world = World::load(
            &std::env::temp_dir().join(format!("vs-firepit-{}", std::process::id())),
            false,
        );
        for _ in 0..120 {
            manager.step(&world, &assets, 10.0);
        }
        let inventory = manager.inventory(pos).unwrap();
        assert_eq!(
            inventory[2].as_ref().and_then(|stack| stack.item_id),
            Some(cooked_id)
        );
    }
}
