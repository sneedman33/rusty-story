//! Survival mechanics: hunger, nutrition, body temperature, wetness,
//! temporal stability and character-class traits.
//!
//! The state is authoritative on the server and mirrored into the player
//! entity's watched attributes, which is where the official client HUD reads
//! `hunger`, `bodyTemp`, `wetness`, `temporalStability`, `health` and `stats`.
//! Values are persisted in the writable `.vcdbs` per player uid.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use vs_proto as proto;

use crate::session::{self, ServerState};
use crate::treeattr::{self, Attr, Tree};
use crate::world::{PlayerHandle, Position};

pub const BASE_MAX_HEALTH: f32 = 15.0;
pub const DEFAULT_MAX_SATURATION: f32 = 1500.0;
/// Vanilla `lungCapacity` default and `EntityBehaviorBreathe` fallback.
pub const DEFAULT_MAX_OXYGEN: f32 = 40_000.0;
pub const NORMAL_BODY_TEMP: f32 = 37.0;
pub const INITIAL_BODY_TEMP: f32 = 41.0;
const SEA_LEVEL: i32 = 110;
const TAU: f64 = std::f64::consts::TAU;

// ---------------------------------------------------------------------------
// Character classes and traits
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct ClassCatalogFile {
    #[serde(default)]
    pub classes: Vec<CharacterClassDef>,
    #[serde(default)]
    pub traits: Vec<TraitDef>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CharacterClassDef {
    pub code: String,
    #[serde(default)]
    pub traits: Vec<String>,
    #[serde(default)]
    pub gear: Vec<GearDef>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GearDef {
    #[serde(rename = "type", default = "default_gear_type")]
    pub kind: i32,
    pub code: String,
}

fn default_gear_type() -> i32 {
    1
}

#[derive(Debug, Clone, Deserialize)]
pub struct TraitDef {
    pub code: String,
    #[serde(default)]
    pub attributes: HashMap<String, f64>,
}

#[derive(Debug, Clone, Default)]
pub struct ClassCatalog {
    classes: Vec<CharacterClassDef>,
    by_code: HashMap<String, usize>,
    traits: HashMap<String, TraitDef>,
}

impl ClassCatalog {
    pub fn load(path: &Path) -> Result<Self> {
        let readable = if path.is_file() {
            path.to_path_buf()
        } else if path.is_relative() {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(path)
        } else {
            path.to_path_buf()
        };
        let data = std::fs::read(&readable)
            .with_context(|| format!("read character classes {}", readable.display()))?;
        let file: ClassCatalogFile = serde_json::from_slice(&data)
            .with_context(|| format!("parse character classes {}", readable.display()))?;
        let mut by_code = HashMap::with_capacity(file.classes.len());
        for (index, class) in file.classes.iter().enumerate() {
            by_code.insert(class.code.clone(), index);
        }
        let traits = file
            .traits
            .into_iter()
            .map(|trait_def| (trait_def.code.clone(), trait_def))
            .collect::<HashMap<_, _>>();
        info!(
            "character catalog: {} classes, {} traits",
            file.classes.len(),
            traits.len()
        );
        Ok(Self {
            classes: file.classes,
            by_code,
            traits,
        })
    }

    pub fn class(&self, code: &str) -> Option<&CharacterClassDef> {
        self.by_code
            .get(code)
            .and_then(|index| self.classes.get(*index))
    }

    pub fn default_code(&self) -> &str {
        self.classes
            .first()
            .map(|class| class.code.as_str())
            .unwrap_or("commoner")
    }

    pub fn codes(&self) -> Vec<String> {
        self.classes
            .iter()
            .map(|class| class.code.clone())
            .collect()
    }

    /// Blended stat values. Vanilla starts every category at 1.0 and traits
    /// add their configured modifiers (WeightedSum).
    pub fn stats_for(&self, code: &str) -> HashMap<String, f32> {
        let mut stats = HashMap::new();
        let Some(class) = self.class(code) else {
            return stats;
        };
        for trait_code in &class.traits {
            let Some(trait_def) = self.traits.get(trait_code) else {
                continue;
            };
            for (category, value) in &trait_def.attributes {
                *stats.entry(category.clone()).or_insert(1.0) += *value as f32;
            }
        }
        stats
    }
}

fn item_static_json(state: &ServerState, stack: &proto::ItemStack) -> Option<serde_json::Value> {
    let assets = state.assets.as_ref()?;
    let text = match stack.item_class {
        Some(0) => assets
            .block(stack.item_id?)
            .and_then(|block| block.attributes.as_deref()),
        _ => assets
            .item(stack.item_id?)
            .and_then(|item| item.attributes.as_deref()),
    }?;
    serde_json::from_str(text).ok()
}

fn dress_slot(state: &ServerState, stack: &proto::ItemStack) -> Option<usize> {
    let category = item_static_json(state, stack)?
        .get("clothescategory")?
        .as_str()?
        .to_ascii_lowercase();
    match category.as_str() {
        "head" => Some(0),
        "shoulder" => Some(1),
        "upperbody" => Some(2),
        "lowerbody" => Some(3),
        "foot" => Some(4),
        "hand" => Some(5),
        "neck" => Some(6),
        "emblem" => Some(7),
        "face" => Some(8),
        "waist" => Some(9),
        "arm" => Some(10),
        "upperbodyover" => Some(11),
        "armorhead" => Some(12),
        "armorbody" => Some(13),
        "armorlegs" => Some(14),
        _ => None,
    }
}

/// Vanilla `ModSystemWearableStats.updateWearableStats`: blend every equipped
/// wearable's `statModifiers` into the class/trait stats and publish the
/// resulting `stats` tree plus `canEat` to the client.
pub fn refresh_wearable_stats(state: &ServerState, player: &PlayerHandle) {
    let base = player.class_stats();
    let mut totals = base.clone();
    let mut wearable: HashMap<String, f32> = HashMap::new();
    let mut can_eat = true;
    let walk_mul = base
        .get("armorWalkSpeedAffectedness")
        .copied()
        .unwrap_or(1.0);
    let inventory = player.inventory();
    for stack in inventory.character.iter().flatten() {
        let Some(attributes) = item_static_json(state, stack) else {
            continue;
        };
        let Some(modifiers) = attributes.get("statModifiers") else {
            continue;
        };
        let broken = !wearable_has_durability(state, stack);
        let mut add = |key: &str, value: f32| {
            if value == 0.0 {
                return;
            }
            let value = match key {
                "healingeffectivness" if broken => value.min(0.0),
                "hungerrate" if broken => value.max(0.0),
                "walkspeed" if broken && value > 0.0 => 0.0,
                "walkspeed" if value < 0.0 => value * walk_mul,
                "rangedWeaponsAcc" | "rangedWeaponsSpeed" if broken => value.min(0.0),
                _ => value,
            };
            if value != 0.0 {
                *wearable.entry(key.to_string()).or_insert(0.0) += value;
                *totals.entry(key.to_string()).or_insert(1.0) += value;
            }
        };
        add(
            "rangedWeaponsSpeed",
            modifiers
                .get("rangedWeaponsSpeed")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0) as f32,
        );
        add(
            "rangedWeaponsAcc",
            modifiers
                .get("rangedWeaponsAcc")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0) as f32,
        );
        add(
            "walkspeed",
            modifiers
                .get("walkSpeed")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0) as f32,
        );
        add(
            "healingeffectivness",
            modifiers
                .get("healingeffectivness")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0) as f32,
        );
        add(
            "hungerrate",
            modifiers
                .get("hungerrate")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0) as f32,
        );
        if modifiers
            .get("canEat")
            .and_then(serde_json::Value::as_bool)
            .is_some_and(|value| !value)
        {
            can_eat = false;
        }
    }
    let extra = player.extra_stat_mods();
    for (category, _, value) in &extra {
        *totals.entry(category.clone()).or_insert(1.0) += value;
    }
    player.set_effective_stats(totals.clone());
    player.update_attributes(|tree| {
        tree.retain(|(key, _)| key != "stats");
        let mut stats_tree: Tree = Vec::new();
        let mut categories: std::collections::BTreeSet<String> =
            total_stats_categories(&totals, &wearable);
        categories.extend(base.keys().cloned());
        categories.extend(extra.iter().map(|(category, _, _)| category.clone()));
        for category in categories {
            let base_value = 1.0f32;
            let trait_value = base.get(&category).copied().unwrap_or(1.0) - 1.0;
            let wearable_value = wearable.get(&category).copied().unwrap_or(0.0);
            let mut values = vec![
                ("base".to_string(), Attr::Float(base_value)),
                ("trait".to_string(), Attr::Float(trait_value)),
                ("wearablemod".to_string(), Attr::Float(wearable_value)),
            ];
            values.extend(
                extra
                    .iter()
                    .filter(|(cat, _, _)| *cat == category)
                    .map(|(_, code, value)| (code.clone(), Attr::Float(*value))),
            );
            stats_tree.push((category, Attr::Tree(values)));
        }
        tree.push(("stats".to_string(), Attr::Tree(stats_tree)));
        treeattr::set_bool_path(tree, "canEat", can_eat);
    });
}

fn total_stats_categories(
    totals: &HashMap<String, f32>,
    wearable: &HashMap<String, f32>,
) -> std::collections::BTreeSet<String> {
    totals.keys().chain(wearable.keys()).cloned().collect()
}

fn wearable_has_durability(state: &ServerState, stack: &proto::ItemStack) -> bool {
    let Some(item) = state
        .assets
        .as_ref()
        .and_then(|assets| assets.item(stack.item_id.unwrap_or(0)))
    else {
        return true;
    };
    let max = item.durability.unwrap_or(0);
    if max <= 1 {
        return true;
    }
    let current =
        treeattr::get_int_attribute(stack.attributes.as_deref().unwrap_or(&[]), "durability")
            .unwrap_or(max);
    current > 0
}

fn apply_class_gear(state: &ServerState, player: &PlayerHandle, class: &CharacterClassDef) -> bool {
    let Some(assets) = state.assets.as_ref() else {
        return false;
    };
    player.with_inventory(|inventory| {
        let mut changed = false;
        for slot in inventory.character.iter_mut().take(12) {
            *slot = None;
        }
        for gear in &class.gear {
            let id = if gear.kind == 0 {
                assets
                    .block_by_code(&gear.code)
                    .and_then(|block| block.block_id)
            } else {
                assets
                    .item_by_code(&gear.code)
                    .and_then(|item| item.item_id)
            };
            let Some(id) = id else {
                warn!(
                    "character class {} gear {} is not present in the asset registry",
                    class.code, gear.code
                );
                continue;
            };
            let stack = proto::ItemStack {
                item_class: Some(gear.kind),
                item_id: Some(id),
                stack_size: Some(1),
                attributes: None,
            };
            if let Some(slot) = dress_slot(state, &stack) {
                inventory.character[slot] = Some(stack);
            } else {
                let _ = session::add_to_inventory(state, inventory, stack);
            }
            changed = true;
        }
        changed
    })
}

/// Apply a character class: store its blended trait stats, adjust maximum
/// health and optionally equip the class clothing. Returns true when the
/// character inventory changed.
pub fn apply_character_class(
    state: &ServerState,
    player: &PlayerHandle,
    code: &str,
    initialize_gear: bool,
) -> bool {
    let Some(class) = state.classes.class(code) else {
        warn!(
            "player {} selected unknown character class '{}'",
            player.name, code
        );
        return false;
    };
    let stats = state.classes.stats_for(code);
    player.set_stats(stats.clone());

    // Replace the whole stats tree so changing class cannot leave stale trait
    // modifiers behind. Each category carries the vanilla base of 1.0 plus the
    // trait contribution.
    player.update_attributes(|tree| {
        tree.retain(|(key, _)| key != "stats");
        let mut stats_tree: Tree = Vec::with_capacity(stats.len());
        for (category, value) in &stats {
            stats_tree.push((
                category.clone(),
                Attr::Tree(vec![
                    ("base".to_string(), Attr::Float(1.0)),
                    ("trait".to_string(), Attr::Float(*value)),
                ]),
            ));
        }
        tree.push(("stats".to_string(), Attr::Tree(stats_tree)));
    });

    let extra = stats.get("maxhealthExtraPoints").copied().unwrap_or(1.0) - 1.0;
    let base_max = (state.config.player_health_points.max(1.0) + extra).max(1.0);
    let (base, max) = player.with_survival(|survival| {
        survival.base_max_health = base_max;
        (base_max, base_max + nutrient_health_bonus(survival))
    });
    player.set_max_health(base, max);

    let gear_changed = if initialize_gear {
        apply_class_gear(state, player, class)
    } else {
        false
    };

    // The class string itself is normally set by `set_skin`; make sure the
    // watched attributes also reflect the applied class on a fresh spawn.
    player.update_attributes(|tree| {
        treeattr::set_string_path(tree, "characterClass", &class.code);
    });
    refresh_wearable_stats(state, player);
    if let Some(frame) = player.attributes_frame() {
        player
            .outbound
            .push(crate::outbound::Outbound::Frame(frame));
    }
    gear_changed
}

fn nutrient_health_bonus(state: &SurvivalState) -> f32 {
    let max = state.max_saturation.max(1.0);
    2.5 * ((state.fruit_level
        + state.vegetable_level
        + state.protein_level
        + state.grain_level
        + state.dairy_level)
        / max)
}

// ---------------------------------------------------------------------------
// Persisted survival state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SurvivalState {
    pub saturation: f32,
    pub max_saturation: f32,
    pub fruit_level: f32,
    pub vegetable_level: f32,
    pub protein_level: f32,
    pub grain_level: f32,
    pub dairy_level: f32,
    pub saturation_loss_delay_fruit: f32,
    pub saturation_loss_delay_vegetable: f32,
    pub saturation_loss_delay_protein: f32,
    pub saturation_loss_delay_grain: f32,
    pub saturation_loss_delay_dairy: f32,
    pub body_temp: f32,
    pub wetness: f32,
    pub temporal_stability: f32,
    pub base_max_health: f32,
    /// Current health captured at disconnect/autosave. `None` for older saves
    /// and for dead players, which respawn at full health.
    #[serde(default)]
    pub health: Option<f32>,
    pub intoxication: f32,
    pub psychedelic: f32,
    /// Ambient air temperature of the last survival tick, used to keep the
    /// frost overlay off when the air is above freezing.
    pub ambient_temperature: f32,
    /// Vanilla watched attribute `onFire`; persisted across reconnects.
    #[serde(default)]
    pub on_fire: bool,
    /// Vanilla watched attribute tree `oxygen`.
    pub oxygen: f32,
    pub max_oxygen: f32,
    pub has_air: bool,

    #[serde(skip)]
    pub in_lava: bool,
    #[serde(skip)]
    pub fire_seconds: f32,
    #[serde(skip)]
    pub fire_damage_accum: f32,
    #[serde(skip)]
    pub starvation_seconds: f32,
    #[serde(skip)]
    pub freezing_seconds: f32,
    #[serde(skip)]
    pub frost_damage_cooldown: f32,
    #[serde(skip)]
    pub stability_damage_cooldown: f32,
    #[serde(skip)]
    pub last_move: Option<Instant>,
    #[serde(skip)]
    pub last_position: Option<Position>,
    #[serde(skip)]
    pub last_environment_check: Option<Instant>,
    /// `inEnclosedRoom` from `EntityBehaviorBodyTemperature`:
    /// `Room.ExitCount == 0 || SkylightCount < NonSkylightCount`.
    #[serde(skip)]
    pub sheltered: bool,
    /// `Room.ExitCount == 0`, used by the harsh-winters hunger penalty.
    #[serde(skip)]
    pub room_closed: bool,
    #[serde(skip)]
    pub in_water: bool,
    #[serde(skip)]
    pub near_heat: f32,
    /// `EntityBehaviorBreathe.breathAccum`: time until the next eye check.
    #[serde(skip)]
    pub breath_accum: f32,
    /// `EntityBehaviorBreathe.damageAccum`: time since the last suffocation hit.
    #[serde(skip)]
    pub suffocation_damage_accum: f32,
    #[serde(skip)]
    pub last_oxygen_tick: Option<Instant>,
    #[serde(skip)]
    pub fall_distance: f64,
    #[serde(skip)]
    pub fall_motion_y: f64,
    #[serde(skip)]
    pub last_y: f64,
    #[serde(skip)]
    pub last_position_version: Option<i32>,
    /// Previous survival-tick time, used for real-time timers.
    #[serde(skip)]
    pub last_tick: Option<Instant>,
    /// Vanilla `sprinterCounter`: 0-10, adjusted every ten seconds.
    #[serde(skip)]
    pub sprint_counter: i32,
    #[serde(skip)]
    pub sprint_timer: f32,
    #[serde(skip)]
    pub last_wearable_hours: Option<f64>,
    #[serde(skip)]
    stability_velocity: f32,
}

impl Default for SurvivalState {
    fn default() -> Self {
        Self {
            saturation: DEFAULT_MAX_SATURATION,
            max_saturation: DEFAULT_MAX_SATURATION,
            fruit_level: 0.0,
            vegetable_level: 0.0,
            protein_level: 0.0,
            grain_level: 0.0,
            dairy_level: 0.0,
            saturation_loss_delay_fruit: 0.0,
            saturation_loss_delay_vegetable: 0.0,
            saturation_loss_delay_protein: 0.0,
            saturation_loss_delay_grain: 0.0,
            saturation_loss_delay_dairy: 0.0,
            body_temp: INITIAL_BODY_TEMP,
            wetness: 0.0,
            temporal_stability: 1.0,
            base_max_health: BASE_MAX_HEALTH,
            health: None,
            intoxication: 0.0,
            psychedelic: 0.0,
            ambient_temperature: 20.0,
            on_fire: false,
            oxygen: DEFAULT_MAX_OXYGEN,
            max_oxygen: DEFAULT_MAX_OXYGEN,
            has_air: true,
            in_lava: false,
            fire_seconds: 0.0,
            fire_damage_accum: 0.0,
            starvation_seconds: 0.0,
            freezing_seconds: 0.0,
            frost_damage_cooldown: 0.0,
            stability_damage_cooldown: 0.0,
            last_move: None,
            last_position: None,
            last_environment_check: None,
            sheltered: false,
            room_closed: false,
            in_water: false,
            near_heat: 0.0,
            breath_accum: 0.0,
            suffocation_damage_accum: 0.0,
            last_oxygen_tick: None,
            fall_distance: 0.0,
            fall_motion_y: 0.0,
            last_y: f64::NAN,
            last_position_version: None,
            last_tick: None,
            sprint_counter: 0,
            sprint_timer: 0.0,
            last_wearable_hours: None,
            stability_velocity: 0.0,
        }
    }
}

impl SurvivalState {
    pub fn on_revive(&mut self) {
        self.saturation = self.max_saturation / 2.0;
        self.fruit_level /= 2.0;
        self.vegetable_level /= 2.0;
        self.protein_level /= 2.0;
        self.grain_level /= 2.0;
        self.dairy_level /= 2.0;
        self.saturation_loss_delay_fruit = 60.0;
        self.saturation_loss_delay_vegetable = 60.0;
        self.saturation_loss_delay_protein = 60.0;
        self.saturation_loss_delay_grain = 60.0;
        self.saturation_loss_delay_dairy = 60.0;
        self.wetness = 0.0;
        self.body_temp = INITIAL_BODY_TEMP;
        self.intoxication = 0.0;
        self.psychedelic = 0.0;
        self.starvation_seconds = 0.0;
        self.freezing_seconds = 0.0;
        self.frost_damage_cooldown = 0.0;
        self.stability_damage_cooldown = 0.0;
        // `EntityBehaviorBreathe.OnEntityRevive` only refills the lungs.
        self.oxygen = self.max_oxygen;
        self.fall_distance = 0.0;
        self.fall_motion_y = 0.0;
        self.last_y = f64::NAN;
        self.last_position_version = None;
        self.last_move = None;
        self.last_position = None;
        self.last_tick = None;
        self.sprint_counter = 0;
        self.sprint_timer = 0.0;
        self.last_wearable_hours = None;
    }

    pub(crate) fn apply_nutrition(&mut self, category: i32, satiety: f32, delay: f32) {
        let max = self.max_saturation.max(1.0);
        let full = self.saturation >= max;
        self.saturation = (self.saturation + satiety).min(max);
        if !full {
            let gain = satiety / 2.5;
            match category {
                0 => self.fruit_level = (self.fruit_level + gain).min(max),
                1 => self.vegetable_level = (self.vegetable_level + gain).min(max),
                2 => self.protein_level = (self.protein_level + gain).min(max),
                3 => self.grain_level = (self.grain_level + gain).min(max),
                4 => self.dairy_level = (self.dairy_level + gain).min(max),
                _ => {}
            }
        }
        match category {
            0 => self.saturation_loss_delay_fruit = self.saturation_loss_delay_fruit.max(delay),
            1 => {
                self.saturation_loss_delay_vegetable =
                    self.saturation_loss_delay_vegetable.max(delay)
            }
            2 => self.saturation_loss_delay_protein = self.saturation_loss_delay_protein.max(delay),
            3 => self.saturation_loss_delay_grain = self.saturation_loss_delay_grain.max(delay),
            4 => self.saturation_loss_delay_dairy = self.saturation_loss_delay_dairy.max(delay),
            _ => {}
        }
    }

    /// One second of hunger drain at `rate` (the vanilla multiplier). The
    /// vanilla 10-second cycle is split into ten 0.096 steps so saturation
    /// falls by 0.96/s and loss delays by 0.96/s.
    fn drain_saturation(&mut self, rate: f32) {
        let multiplier = 0.096 * rate.max(0.0);
        if self.saturation_loss_delay_fruit > 0.0 {
            self.saturation_loss_delay_fruit -= 10.0 * multiplier;
        } else {
            self.fruit_level = (self.fruit_level
                - (0.5f32.max(0.001 * self.fruit_level)) * multiplier * 0.25)
                .max(0.0);
        }
        if self.saturation_loss_delay_vegetable > 0.0 {
            self.saturation_loss_delay_vegetable -= 10.0 * multiplier;
        } else {
            self.vegetable_level = (self.vegetable_level
                - (0.5f32.max(0.001 * self.vegetable_level)) * multiplier * 0.25)
                .max(0.0);
        }
        if self.saturation_loss_delay_protein > 0.0 {
            self.saturation_loss_delay_protein -= 10.0 * multiplier;
        } else {
            self.protein_level = (self.protein_level
                - (0.5f32.max(0.001 * self.protein_level)) * multiplier * 0.25)
                .max(0.0);
        }
        if self.saturation_loss_delay_grain > 0.0 {
            self.saturation_loss_delay_grain -= 10.0 * multiplier;
        } else {
            self.grain_level = (self.grain_level
                - (0.5f32.max(0.001 * self.grain_level)) * multiplier * 0.25)
                .max(0.0);
        }
        if self.saturation_loss_delay_dairy > 0.0 {
            self.saturation_loss_delay_dairy -= 10.0 * multiplier;
        } else {
            self.dairy_level = (self.dairy_level
                - (0.5f32.max(0.001 * self.dairy_level)) * multiplier * 0.25 / 2.0)
                .max(0.0);
        }
        if self.saturation_loss_delay_fruit <= 0.0
            && self.saturation_loss_delay_vegetable <= 0.0
            && self.saturation_loss_delay_protein <= 0.0
            && self.saturation_loss_delay_grain <= 0.0
            && self.saturation_loss_delay_dairy <= 0.0
        {
            self.saturation = (self.saturation - multiplier * 10.0).max(0.0);
        }
    }

    /// Vanilla `EntityBehaviorHunger.ConsumeSaturation`: reduces saturation
    /// directly and does not touch the nutrient loss delays.
    pub(crate) fn consume_saturation(&mut self, amount: f32) {
        self.saturation = (self.saturation - amount.max(0.0)).max(0.0);
    }
}

// ---------------------------------------------------------------------------
// Food use
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct HeldItemUse {
    pub started: Instant,
    pub slot: i32,
    pub item_class: i32,
    pub item_id: i32,
}

// ---------------------------------------------------------------------------
// Weather, climate and temporal stability
// ---------------------------------------------------------------------------

fn mix_u64(mut value: u64) -> u64 {
    value ^= value >> 30;
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn unit_float(seed: i32, bucket: i64) -> f32 {
    let mixed = mix_u64((seed as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ bucket as u64);
    (mixed >> 11) as f32 / ((1u64 << 53) as f32)
}

/// Deterministic 6-hour weather blocks with smooth interpolation.
pub fn weather_intensity(total_seconds: i64, seed: i32) -> f32 {
    const BLOCK: i64 = 6 * 3600;
    let bucket = total_seconds.div_euclid(BLOCK);
    let phase = (total_seconds.rem_euclid(BLOCK) as f32) / BLOCK as f32;
    let a = unit_float(seed, bucket);
    let b = unit_float(seed, bucket + 1);
    let smooth = phase * phase * (3.0 - 2.0 * phase);
    let value = a + (b - a) * smooth;
    (value * value * 1.8).clamp(0.0, 1.0)
}

/// `SystemTemporalStability.stabilityNoise`: 4-octave 3D simplex seeded by the
/// world seed, sampled at one eightieth of the world coordinate.
fn stability_noise(seed: i32, x: f64, y: f64, z: f64) -> f32 {
    static NOISES: OnceLock<Mutex<HashMap<i32, vs_worldgen::noise::SimplexNoise>>> =
        OnceLock::new();
    let noises = NOISES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut noises = noises.lock().expect("stability noise cache");
    let noise = noises.entry(seed).or_insert_with(|| {
        vs_worldgen::noise::SimplexNoise::from_default_octaves(4, 0.1, 0.9, i64::from(seed))
    });
    noise.noise_3d(x / 80.0, y / 80.0, z / 80.0) as f32
}

/// One second of vanilla `EntityBehaviorTemporalStabilityAffected.OnGameTick`.
/// The server runs at 20 Hz, so the per-tick velocity blend `(target -
/// velocity) * deltaTime` leaves `0.95^20 = 0.358` of the difference after one
/// second. Stability gains `velocity / 200` per tick while rising and
/// `velocity / 800` while falling, i.e. `/ 10` and `/ 40` per second.
fn advance_stability(
    stability: f32,
    velocity: &mut f32,
    local_stability: f32,
    seconds: f32,
) -> f32 {
    // Vanilla runs this at the server entity-tick rate (~30 Hz):
    //   gain = v > 0 ? v / 200 : v / 800
    //   ownStability = clamp(ownStability + gain, 0, 1)
    //   v = (localStability - 1 - v) * deltaTime
    // The assignment (not `v +=`) keeps the velocity around
    // `deltaTime * (local - 1)`, so stability changes slowly. The server
    // ticks survival once per second, so replay 30 vanilla sub-ticks.
    let target = local_stability - 1.0;
    let mut own = stability;
    let mut v = *velocity;
    let ticks = (seconds * 30.0).round().clamp(1.0, 300.0) as usize;
    for _ in 0..ticks {
        let gain = if v > 0.0 { v / 200.0 } else { v / 800.0 };
        own = (own + gain).clamp(0.0, 1.0);
        v = (target - v) / 30.0;
    }
    *velocity = v;
    own
}

/// Vanilla-style local temporal stability, including storm suppression.
pub fn local_stability(seed: i32, x: f64, y: f64, z: f64, map_size_y: i32, storm: f32) -> f32 {
    let noise = stability_noise(seed, x, y, z);
    let noise = (noise * 1.2 + 0.1).clamp(-1.0, 2.0);
    let surface = (1.6 + noise).clamp(0.8, 1.5);
    let altitude = ((y.max(0.0) / SEA_LEVEL as f64).powi(2) as f32).clamp(0.0, 1.0);
    let mut value = noise + (surface - noise) * altitude;
    value -= ((SEA_LEVEL as f64 - y).max(0.0) / map_size_y.max(1) as f64) as f32 / 3.5;
    // Vanilla subtracts `1.5 * GetGlitchEffectExtraStrength()`. `storm` is
    // the active storm's glitch strength from `StormSystem`.
    value = (value - 1.5 * storm).clamp(0.0, 1.5);
    value
}

pub(crate) fn climate_at(state: &ServerState, position: Position) -> (f32, f32) {
    if let Some(sample) = state.world.climate_at(
        position.x.floor() as i32,
        position.y.floor() as i32,
        position.z.floor() as i32,
    ) {
        return (sample.worldgen_temperature, sample.rainfall);
    }
    // Captured replay worlds have no climate map. Use a mild temperate
    // latitude/altitude approximation so the survival HUD still works.
    let latitude = (position.z / 2_000_000.0).clamp(-1.0, 1.0) as f32;
    let altitude = ((position.y - 110.0) / 100.0).max(0.0) as f32;
    let temperature = 18.0 - latitude.abs() * 22.0 - altitude * 8.0;
    (temperature, 0.4)
}

pub(crate) fn effective_temperature(worldgen: f32, total_seconds: i64, harsh_winters: bool) -> f32 {
    let days = total_seconds as f64 / 86_400.0;
    let hour = total_seconds.rem_euclid(86_400) as f64 / 3600.0;
    let seasonal_amplitude = if harsh_winters { 9.0 } else { 4.0 };
    // YearRel 0 is January. The previous cosine had its maximum at day 0,
    // which made spring colder than winter. Vanilla peaks in July and is
    // coldest around January, so negate the cosine.
    let season = -(TAU * days / 108.0).cos() as f32 * seasonal_amplitude;
    let diurnal = (TAU * (hour - 14.0) / 24.0).cos() as f32 * 2.5;
    worldgen + season + diurnal
}

fn block_code(state: &ServerState, id: i32) -> Option<String> {
    state
        .assets
        .as_ref()
        .and_then(|assets| assets.block(id))
        .and_then(|block| block.code.clone())
}

fn block_is_water(state: &ServerState, id: i32) -> bool {
    block_code(state, id)
        .map(|code| {
            code.starts_with("water") || code.starts_with("saltwater") || code.starts_with("lava")
        })
        .unwrap_or(false)
}

fn block_is_lava(state: &ServerState, id: i32) -> bool {
    block_code(state, id)
        .map(|code| code.starts_with("lava"))
        .unwrap_or(false)
}

/// `IHeatSource.GetHeatStrength` resolved the way `Block.GetInterface` does:
/// the `HeatSource` block behavior first (which delegates to its block entity
/// when the block has an entity class), then a block entity that implements
/// `IHeatSource` itself. Returns `None` when the block is not a heat source.
pub(crate) fn block_heat_strength(state: &ServerState, id: i32, pos: (i32, i32, i32)) -> Option<f32> {
    let assets = state.assets.as_deref()?;
    let block = assets.block(id)?;
    let behavior = block.behaviors.iter().find(|behavior| {
        behavior
            .code
            .as_deref()
            .is_some_and(|code| code.eq_ignore_ascii_case("HeatSource"))
    });
    let entity_strength = || {
        state
            .stations
            .station(pos)
            .and_then(|station| block_entity_heat_strength(&station.data()))
    };
    if let Some(behavior) = behavior {
        let has_entity_class = block
            .entity_class
            .as_deref()
            .is_some_and(|class| !class.is_empty());
        if has_entity_class {
            if let Some(strength) = entity_strength() {
                return Some(strength);
            }
        }
        let static_strength = behavior
            .attributes
            .as_deref()
            .and_then(|attrs| serde_json::from_str::<serde_json::Value>(attrs).ok())
            .and_then(|attrs| {
                attrs
                    .get("heatStrength")
                    .or_else(|| attrs.get("heatstrength"))
                    .and_then(|value| value.as_f64())
            })
            .unwrap_or(0.0) as f32;
        return Some(static_strength);
    }
    entity_strength()
}

/// `GetHeatStrength` of the vanilla block entities that implement
/// `IHeatSource`.
fn block_entity_heat_strength(data: &crate::stations::StationData) -> Option<f32> {
    use crate::stations::StationKind;
    match data.kind {
        // BlockEntityFirepit: burning 10, smoldering 0.25.
        StationKind::Firepit => Some(if data.fuel_burn_time > 0.0 {
            10.0
        } else if data.can_ignite_fuel {
            0.25
        } else {
            0.0
        }),
        // BlockEntityOven: (ovenTemperature - 20) / (maxTemperature - 20) * 8.
        StationKind::Oven => {
            Some(((data.furnace_temperature - 20.0) / (OVEN_MAX_TEMPERATURE - 20.0) * 8.0).max(0.0))
        }
        StationKind::Forge => Some(if data.forge_burning { 7.0 } else { 0.0 }),
        StationKind::Bloomery => Some(if data.bloomery_burning { 7.0 } else { 0.0 }),
        StationKind::PitKiln => Some(if data.pitkiln_lit { 10.0 } else { 0.0 }),
        // BlockEntityCoalPile: 10 while burning outside a coke oven.
        StationKind::CoalPile => Some(if data.gs_burning && !data.pile_cokable {
            10.0
        } else {
            0.0
        }),
        // BlockEntityGroundStorage: `IsBurning ? 10 : 0`.
        StationKind::GroundStorage => Some(if data.gs_burning { 10.0 } else { 0.0 }),
        _ => None,
    }
}

/// `BlockEntityOven.maxTemperature`.
const OVEN_MAX_TEMPERATURE: f32 = 300.0;

/// `BlockPos.DistanceSqToNearerEdge`.
fn distance_sq_to_nearer_edge(pos: (i32, i32, i32), x: f64, y: f64, z: f64) -> f64 {
    let mut dx = x - f64::from(pos.0);
    let dy = y - f64::from(pos.1) - 0.75;
    let mut dz = z - f64::from(pos.2);
    if dx > 0.0 {
        dx = if dx <= 1.0 { 0.0 } else { dx - 1.0 };
    }
    if dz > 0.0 {
        dz = if dz <= 1.0 { 0.0 } else { dz - 1.0 };
    }
    dx * dx + dy * dy + dz * dz
}

/// Result of the 3-second environment scan.
struct Environment {
    in_enclosed_room: bool,
    room_closed: bool,
    in_water: bool,
    in_lava: bool,
    near_heat: f32,
}

fn environment(state: &ServerState, position: Position) -> Environment {
    let px = position.x.floor() as i32;
    let py = position.y.floor() as i32;
    let pz = position.z.floor() as i32;
    let feet = crate::blocks::effective_block_for(
        &state.world,
        state.assets.as_deref(),
        state.config.flat_world,
        state.config.ground_y,
        (px, py, pz),
    );
    let head = crate::blocks::effective_block_for(
        &state.world,
        state.assets.as_deref(),
        state.config.flat_world,
        state.config.ground_y,
        (px, py + 1, pz),
    );
    let in_water = block_is_water(state, feet) || block_is_water(state, head);
    let in_lava = block_is_lava(state, feet);
    // EntityBehaviorBodyTemperature.getNearHeatSourceStrength.
    let room = state.worldsim.room_for_position(state, (px, py, pz));
    let in_enclosed_room = room.exit_count == 0 || room.skylight_count < room.non_skylight_count;
    let proximity_power = if in_enclosed_room { 0.875 } else { 1.25 };
    let size = room.location_size();
    let (min, max) = if in_enclosed_room && size.0 >= 1 && size.1 >= 1 && size.2 >= 1 {
        (room.min, room.max)
    } else {
        ((px - 3, py - 3, pz - 3), (px + 3, py + 3, pz + 3))
    };
    let (hx, hy, hz) = (position.x, position.y + 0.9, position.z);
    let mut heat = 0.0f32;
    for x in min.0..=max.0 {
        for y in min.1.max(0)..=max.1 {
            for z in min.2..=max.2 {
                let pos = (x, y, z);
                let id = crate::blocks::effective_block_for(
                    &state.world,
                    state.assets.as_deref(),
                    state.config.flat_world,
                    state.config.ground_y,
                    pos,
                );
                let Some(strength) = block_heat_strength(state, id, pos) else {
                    continue;
                };
                let distance = distance_sq_to_nearer_edge(pos, hx, hy, hz).powf(proximity_power);
                let falloff = (9.0 / (8.0 + distance as f32)).min(1.0);
                heat += strength * falloff;
            }
        }
    }
    Environment {
        in_enclosed_room,
        room_closed: room.exit_count == 0,
        in_water,
        in_lava,
        near_heat: heat,
    }
}

fn clothing_stats(state: &ServerState, stack: &proto::ItemStack) -> (f32, f32) {
    static CACHE: OnceLock<Mutex<HashMap<(i32, i32), (f32, f32)>>> = OnceLock::new();
    let key = (stack.item_class.unwrap_or(-1), stack.item_id.unwrap_or(0));
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(value) = cache
        .lock()
        .expect("clothing cache lock")
        .get(&key)
        .copied()
    {
        return value;
    }
    let value = item_static_json(state, stack)
        .map(|json| {
            (
                json.get("warmth")
                    .and_then(|value| value.as_f64())
                    .unwrap_or(0.0) as f32,
                json.get("rainProtectionPerc")
                    .and_then(|value| value.as_f64())
                    .unwrap_or(0.0) as f32,
            )
        })
        .unwrap_or((0.0, 0.0));
    let mut cache = cache.lock().expect("clothing cache lock");
    if cache.len() > 4096 {
        cache.clear();
    }
    cache.insert(key, value);
    value
}

fn clothing(state: &ServerState, player: &PlayerHandle) -> (f32, f32) {
    let inventory = player.inventory();
    let mut warmth = 0.0;
    let mut head_rain_protection = 0.0;
    for (index, slot) in inventory.character.iter().enumerate() {
        let Some(stack) = slot else {
            continue;
        };
        // `updateWearableConditions` only counts non-armor wearables.
        if (12..=14).contains(&index) {
            continue;
        }
        let (item_warmth, rain_protection) = clothing_stats(state, stack);
        let condition = treeattr::get_float_path(
            &stack
                .attributes
                .as_deref()
                .and_then(|data| treeattr::decode(data).ok())
                .map(|(tree, _)| tree)
                .unwrap_or_default(),
            "condition",
        )
        .unwrap_or(1.0);
        // Vanilla `CollectibleBehaviorWearable.GetWarmth`.
        warmth += (condition * 2.0 * item_warmth).min(item_warmth);
        if index == 0 {
            head_rain_protection = rain_protection;
        }
    }
    (warmth.min(30.0), head_rain_protection.clamp(0.0, 1.0))
}

fn moving(player: &PlayerHandle) -> bool {
    // `EntityControls.TriesToMove` plus Jump/LeftMouseDown/RightMouseDown.
    (0..=4).any(|key| player.move_key(key)) || player.move_key(9) || player.move_key(10)
}

fn publish(player: &PlayerHandle, state: &SurvivalState, total_seconds: i64) {
    let hours = total_seconds as f64 / 3600.0;
    player.update_attributes_forcing(
        |tree| {
            tree.retain(|(key, _)| key != "hunger" && key != "bodyTemp");
            let mut hunger: Tree = Vec::with_capacity(16);
            hunger.push((
                "currentsaturation".to_string(),
                Attr::Float(state.saturation),
            ));
            hunger.push((
                "maxsaturation".to_string(),
                Attr::Float(state.max_saturation),
            ));
            hunger.push((
                "saturationlossdelayfruit".to_string(),
                Attr::Float(state.saturation_loss_delay_fruit.max(0.0)),
            ));
            hunger.push((
                "saturationlossdelayvegetable".to_string(),
                Attr::Float(state.saturation_loss_delay_vegetable.max(0.0)),
            ));
            hunger.push((
                "saturationlossdelayprotein".to_string(),
                Attr::Float(state.saturation_loss_delay_protein.max(0.0)),
            ));
            hunger.push((
                "saturationlossdelaygrain".to_string(),
                Attr::Float(state.saturation_loss_delay_grain.max(0.0)),
            ));
            hunger.push((
                "saturationlossdelaydairy".to_string(),
                Attr::Float(state.saturation_loss_delay_dairy.max(0.0)),
            ));
            hunger.push(("fruitLevel".to_string(), Attr::Float(state.fruit_level)));
            hunger.push((
                "vegetableLevel".to_string(),
                Attr::Float(state.vegetable_level),
            ));
            hunger.push(("proteinLevel".to_string(), Attr::Float(state.protein_level)));
            hunger.push(("grainLevel".to_string(), Attr::Float(state.grain_level)));
            hunger.push(("dairyLevel".to_string(), Attr::Float(state.dairy_level)));
            tree.push(("hunger".to_string(), Attr::Tree(hunger)));

            let mut body: Tree = Vec::with_capacity(5);
            body.push(("bodytemp".to_string(), Attr::Float(state.body_temp)));
            body.push((
                "nearHeatSourceStrength".to_string(),
                Attr::Float(state.near_heat),
            ));
            body.push(("bodyTempUpdateTotalHours".to_string(), Attr::Double(hours)));
            tree.push(("bodyTemp".to_string(), Attr::Tree(body)));

            treeattr::set_float_path(tree, "wetness", state.wetness);
            treeattr::set_double_path(tree, "lastWetnessUpdateTotalHours", hours);
            treeattr::set_double_path(tree, "temporalStability", state.temporal_stability as f64);
            // `EntityBehaviorBodyTemperature.updateBodyTemperature` publishes the
            // body-temperature component; the client multiplies it by the local
            // air temperature for the frost screen effect.
            let freezing_strength =
                ((NORMAL_BODY_TEMP - state.body_temp) / 4.0 - 0.5).clamp(0.0, 1.0);
            treeattr::set_float_path(tree, "freezingEffectStrength", freezing_strength);
            treeattr::set_float_path(tree, "intoxication", state.intoxication);
            treeattr::set_float_path(tree, "psychedelic", state.psychedelic);
        },
        &["temporalStability"],
    );
    if let Some(frame) = player.attributes_frame() {
        player
            .outbound
            .push(crate::outbound::Outbound::Frame(frame));
    }
}

/// Keep creative/spectator clients at full temporal stability. The client
/// also simulates stability locally from watched attributes, so resend the 1.0
/// value between the one-second survival ticks.
pub fn stabilize_creative(state: &ServerState) {
    for player in state.world.players() {
        if !player.is_ready() || !matches!(player.game_mode(), 2 | 3) {
            continue;
        }
        let mut survival = player.survival_state();
        if survival.temporal_stability != 1.0 || survival.stability_velocity != 0.0 {
            survival.temporal_stability = 1.0;
            survival.stability_velocity = 0.0;
            player.set_survival_state(survival);
        }
        player.update_attributes_forcing(
            |tree| {
                treeattr::set_double_path(tree, "temporalStability", 1.0);
            },
            &["temporalStability"],
        );
        if let Some(frame) = player.attributes_frame() {
            player
                .outbound
                .push(crate::outbound::Outbound::Frame(frame));
        }
    }
}

/// Apply a vanilla healing/poison effect. Positive totals heal, negative
/// totals poison; the total is split evenly over `ticks`.
pub fn add_active_effect(
    player: &PlayerHandle,
    total_amount: f32,
    ticks: i32,
    duration_seconds: f32,
) {
    player.add_active_effect(total_amount, ticks, duration_seconds);
    publish_active_effect_attributes(player);
}

/// Advance due effects, apply health/poison ticks and mirror the vanilla
/// `futureHealth`/`damageovertime-activeeffects` attributes to the client.
pub fn process_active_effects(state: &ServerState, player: &PlayerHandle, now: Instant) {
    if !player.alive.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let amount = player.tick_active_effects(now);
    if amount > 0.0 {
        player.heal(amount);
    } else if amount < 0.0 {
        session::apply_environmental_damage(state, player, "poison", -amount);
    }
    publish_active_effect_attributes(player);
}

fn publish_active_effect_attributes(player: &PlayerHandle) {
    let pending = player.pending_effect_total();
    let health = player.health_value();
    let bytes = player.active_effects_bytes();
    player.update_attributes(|tree| {
        treeattr::set_float_path(
            tree,
            "futureHealth",
            (health + pending.max(0.0)).max(health),
        );
        treeattr::set_float_path(
            tree,
            "healthChangeRate",
            if pending.abs() > 0.01 { pending } else { 0.0 },
        );
        treeattr::set_bytes_path(tree, "damageovertime-activeeffects", &bytes);
    });
    if let Some(frame) = player.attributes_frame() {
        player
            .outbound
            .push(crate::outbound::Outbound::Frame(frame));
    }
}

/// Republish the current survival attributes (used after revive or a command).
pub fn publish_now(player: &PlayerHandle, total_seconds: i64) {
    let state = player.survival_state();
    update_max_health(player, &state);
    publish(player, &state, total_seconds);
}

fn update_max_health(player: &PlayerHandle, state: &SurvivalState) {
    let base = state.base_max_health.max(1.0);
    let max = base + nutrient_health_bonus(state);
    if (player.max_health_value() - max).abs() > 0.01 {
        player.set_max_health(base, max);
    }
}

fn tick_player(state: &ServerState, player: &PlayerHandle, now: Instant, total_seconds: i64) {
    if !player.is_ready() || !player.alive.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let game_mode = player.game_mode();
    if game_mode == 2 || game_mode == 3 {
        // Creative/spectator players are immune to temporal instability. The
        // client also simulates its own stability from watched attributes, so
        // reset it every second instead of only once at 1.0.
        let mut survival = player.survival_state();
        survival.temporal_stability = 1.0;
        survival.stability_velocity = 0.0;
        survival.body_temp = NORMAL_BODY_TEMP;
        player.set_survival_state(survival);
        publish_now(player, total_seconds);
        return;
    }
    let position = player.position();
    let (sheltered, room_closed, in_water, near_heat) = {
        let mut survival = player.survival_state();
        let due = survival
            .last_environment_check
            .map_or(true, |last| now.duration_since(last).as_secs_f32() >= 3.0);
        if due {
            let environment = environment(state, position);
            survival.last_environment_check = Some(now);
            survival.sheltered = environment.in_enclosed_room;
            survival.room_closed = environment.room_closed;
            survival.in_water = environment.in_water;
            survival.in_lava = environment.in_lava;
            survival.near_heat = environment.near_heat;
            player.set_survival_state(survival.clone());
        }
        (
            survival.sheltered,
            survival.room_closed,
            survival.in_water,
            survival.near_heat,
        )
    };
    let rain_exposed = state
        .world
        .rain_height_at(position.x.floor() as i32, position.z.floor() as i32)
        .map(|height| f64::from(height) <= position.y)
        .unwrap_or(!sheltered);
    let climate_sample = state.climate().sample(state, position);
    let (ambient, rainfall) = (climate_sample.temperature, climate_sample.rainfall);
    let storm = state.storms.strength();
    let (warmth, head_rain_protection) = clothing(state, player);
    let map_y = state
        .world
        .official()
        .map(|official| official.map_size().1)
        .unwrap_or(256);
    let local_stability = if state.config.temporal_stability {
        local_stability(
            state.config.seed,
            position.x,
            position.y,
            position.z,
            map_y,
            storm,
        ) + state.rifts.stability_offset(state, &position)
    } else {
        1.0
    };
    // EntityBehaviorHunger: the resistcold penalty is waived in a room
    // without exits.
    let cold_hunger = if state.config.harsh_winters && ambient < 2.0 && !room_closed {
        (2.0 - ambient).clamp(0.0, 10.0) / 40.0
    } else {
        0.0
    };
    let hunger_rate = state.config.hunger_rate.max(0.0) * (player.stat("hungerrate") + cold_hunger);
    let mut survival_before = player.survival_state();
    let real_seconds = survival_before
        .last_tick
        .map(|last| now.duration_since(last).as_secs_f32())
        .unwrap_or(1.0)
        .clamp(0.0, 10.0);
    let time_scale = state
        .world
        .effective_time_scale(state.config.time_scale)
        .max(0) as f32;
    let game_seconds = real_seconds * time_scale;
    let game_speed = game_seconds / 30.0;
    let active_input = moving(player);
    if active_input {
        survival_before.last_move = Some(now);
    }
    let idle = survival_before
        .last_move
        .map_or(true, |last| now.duration_since(last).as_secs_f32() > 3.0);
    let sprinting = player.move_key(6) && (0..=3).any(|key| player.move_key(key));
    let total_hours = total_seconds as f64 / 3600.0;
    let wearable_hours_passed = survival_before.last_wearable_hours.and_then(|last| {
        let passed = total_hours - last;
        (passed >= 0.5 && passed < 24.0).then_some(passed)
    });
    if wearable_hours_passed.is_some() || survival_before.last_wearable_hours.is_none() {
        survival_before.last_wearable_hours = Some(total_hours);
    }
    survival_before.last_tick = Some(now);
    player.set_survival_state(survival_before);
    let calm = idle;
    let mut starvation_damage = 0.0;
    let mut frost_damage = 0.0;
    let mut stability_damage = 0.0;
    let mut fall_damage = 0.0;
    let mut fire_damage = 0.0;
    let was_on_fire = player.survival_state().on_fire;
    let (_, _, _, _, _, motion) = player.rotation_and_motion();
    let motion_y = motion.1;

    player.with_survival(|survival| {
        // `Entity.OnGameTick`: feet in lava re-ignites, non-lava liquid or a
        // 12 second timeout extinguishes, otherwise fire deals 0.5 hp/s.
        if survival.in_lava {
            survival.on_fire = true;
        }
        if survival.on_fire {
            let extinguish =
                !survival.in_lava && (survival.in_water || survival.fire_seconds > 12.0);
            if extinguish {
                survival.on_fire = false;
                survival.fire_seconds = 0.0;
                survival.fire_damage_accum = 0.0;
            } else {
                survival.fire_seconds += 1.0;
                survival.fire_damage_accum += 1.0;
                while survival.fire_damage_accum >= 1.0 {
                    survival.fire_damage_accum -= 1.0;
                    fire_damage += 0.5;
                }
            }
        }
        // Vanilla `EntityBehaviorHunger.OnGameTick`: 0.96 saturation per
        // game-second, a 1.5/s sprint surcharge, and a quarter rate after
        // three seconds without movement input.
        let sprint_surcharge = if sprinting { 1.5 / 0.96 } else { 0.0 };
        let idle_factor = if calm { 0.25 } else { 1.0 };
        survival
            .drain_saturation(hunger_rate * (1.0 + sprint_surcharge) * idle_factor * game_speed);
        if survival.saturation <= 0.0 {
            survival.starvation_seconds += real_seconds;
            if survival.starvation_seconds >= 6.0 {
                starvation_damage += 0.125;
                survival.starvation_seconds -= 6.0;
            }
        } else {
            survival.starvation_seconds = 0.0;
        }

        // Vanilla `EntityBehaviorHealth.ApplyRegenAndHunger`: regeneration is
        // proportional to saturation and consumes 75 saturation per hit point.
        if player.health_value() < player.max_health_value() {
            let health_regen_speed = state.config.health_regen_speed.max(0.0);
            let ratio =
                (survival.saturation / survival.max_saturation.max(1.0) / 0.75).clamp(0.0, 1.0);
            let regen = 0.000_333_333 * health_regen_speed * game_seconds * ratio;
            if regen > 0.0 {
                player.heal(regen);
                survival.consume_saturation(
                    75.0 * game_seconds * 0.000_333_333 * health_regen_speed * ratio,
                );
            }
        }

        // Vanilla `EntityBehaviorHunger.detox`: 0.005/s after the one-second
        // counter, scaled by the calendar speed.
        let detox_speed = if game_speed > 0.0 { game_speed } else { 1.0 };
        survival.intoxication = (survival.intoxication - 0.005 * detox_speed).max(0.0);
        survival.psychedelic = (survival.psychedelic - 0.005 * detox_speed).max(0.0);

        // Vanilla `sprinterCounter` is updated by the ten-second frostbite
        // check (only after three game hours below 33 C). Each step is +1
        // while sprinting, otherwise -1, clamped to 0..10. The check runs
        // before `updateBodyTemperature`, so it uses the previous hour count.
        survival.sprint_timer += real_seconds;
        if survival.freezing_seconds > 3.0 * 3600.0 && survival.sprint_timer > 10.0 {
            survival.sprint_timer = 0.0;
            if state.config.harsh_winters {
                frost_damage += 0.2;
            }
            if sprinting {
                survival.sprint_counter = (survival.sprint_counter + 1).min(10);
            } else {
                survival.sprint_counter = (survival.sprint_counter - 1).max(0);
            }
        }
        let sprint_bonus = survival.sprint_counter as f32 / 2.0;

        // Wetness from rain/swimming and drying near heat. Vanilla reduces
        // rain wetness to 5% below -1 C and exposes only unsheltered players.
        let rain_exposure = if !rain_exposed {
            0.0
        } else {
            rainfall * 0.06 * if ambient < -1.0 { 0.05 } else { 1.0 } * (1.0 - head_rain_protection)
        };
        let hours_passed = game_seconds / 3600.0;
        let drying = hours_passed * near_heat.clamp(1.0, 2.0);
        survival.wetness = (survival.wetness + rain_exposure + if in_water { 1.0 } else { 0.0 }
            - drying)
            .clamp(0.0, 1.0);

        // Body temperature.
        let wetness_debuff = (survival.wetness - 0.1).max(0.0) * 15.0;
        let here_temperature = ambient + warmth + sprint_bonus - wetness_debuff;
        let resistance = state.config.body_temp_resistance;
        let mut temp_diff = here_temperature - here_temperature.clamp(resistance, 50.0);
        if temp_diff == 0.0 {
            temp_diff = (here_temperature - resistance).max(0.0);
        }
        let ambient_change = (temp_diff / 6.0).clamp(-6.0, 6.0);
        let wind_chill = state
            .weather
            .wind_speed_at(state, position)
            .map(|wind| ((wind - 0.15) * 2.0).max(0.0))
            .unwrap_or(0.0);
        let mut temp_change = survival.near_heat
            + if sheltered {
                1.0
            } else {
                -wind_chill + ambient_change
            };
        if player.is_sleeping() {
            if sheltered {
                temp_change = (NORMAL_BODY_TEMP - survival.body_temp).clamp(-0.15, 0.15);
            } else if !rain_exposed {
                // GameMath.Clamp(Normal - Cur, 1, 1).
                temp_change += 1.0;
            }
        }
        if survival.on_fire {
            temp_change = temp_change.max(25.0);
        }
        if temp_change < -0.5 || temp_change > 0.0 {
            let change = if temp_change > 0.5 {
                temp_change * 2.0
            } else {
                temp_change
            };
            survival.body_temp = (survival.body_temp + change * hours_passed).clamp(31.0, 45.0);
        }
        if NORMAL_BODY_TEMP - survival.body_temp > 4.0 {
            survival.freezing_seconds += game_seconds;
        } else {
            survival.freezing_seconds = 0.0;
        }
        if survival.freezing_seconds <= 3.0 * 3600.0 {
            survival.frost_damage_cooldown = 0.0;
        }

        survival.ambient_temperature = ambient;

        // Temporal stability.
        if state.config.temporal_stability {
            survival.temporal_stability = advance_stability(
                survival.temporal_stability,
                &mut survival.stability_velocity,
                local_stability,
                real_seconds,
            );
            if survival.temporal_stability < 0.13 {
                survival.stability_damage_cooldown += 1.0;
                if survival.stability_damage_cooldown >= 4.0 {
                    survival.stability_damage_cooldown -= 4.0;
                    stability_damage += (0.15 - survival.temporal_stability).max(0.0);
                }
            } else {
                survival.stability_damage_cooldown = 0.0;
            }
        } else {
            survival.temporal_stability = 1.0;
        }

        // Port of `EntityBehaviorHealth.OnFallToGround`. Track the fall at
        // the survival tick rate, but use the position version to distinguish
        // a server teleport from a fast fall (a terminal-velocity tick can
        // easily drop more than eight blocks).
        let position_version = player
            .position_version
            .load(std::sync::atomic::Ordering::Relaxed);
        let teleported = survival
            .last_position_version
            .is_some_and(|version| version != position_version)
            || survival
                .last_position
                .map(|last| {
                    (last.x - position.x).abs() > 8.0
                        || (last.z - position.z).abs() > 8.0
                        || (last.y - position.y).abs() > 64.0
                })
                .unwrap_or(false);
        if survival.last_y.is_nan() || teleported {
            survival.fall_distance = 0.0;
            survival.fall_motion_y = 0.0;
        } else {
            let dropped = survival.last_y - position.y;
            if dropped > 0.001 && (motion_y < -0.12 || dropped > 0.75) {
                survival.fall_distance += dropped;
                if motion_y < 0.0 {
                    if survival.fall_motion_y >= 0.0 || motion_y < survival.fall_motion_y {
                        survival.fall_motion_y = motion_y;
                    }
                }
            }
            if motion_y > -0.05 && survival.fall_distance > 0.0 {
                let distance = survival.fall_distance;
                survival.fall_distance = 0.0;
                let fall_threshold = 3.5 * f64::from(player.stat("fallDamageThreshold").max(0.1));
                if !in_water && distance >= fall_threshold {
                    let mut damage = distance - fall_threshold;
                    // Vanilla uses the last negative Y motion before impact;
                    // fall back to the threshold when the client omits it.
                    let motion = if survival.fall_motion_y < -0.05 {
                        survival.fall_motion_y
                    } else {
                        -0.19
                    };
                    let expected = -0.041 * damage.powf(0.75) - 0.22;
                    let motion_loss = (0.0 - expected + motion).max(0.0);
                    damage -= 20.0 * motion_loss;
                    if damage > 0.0 {
                        damage *= f64::from(player.stat("fallDamageFactor").max(0.0));
                        fall_damage += damage;
                    }
                }
                survival.fall_motion_y = 0.0;
            }
        }
        if in_water {
            survival.fall_distance = 0.0;
            survival.fall_motion_y = 0.0;
        }
        survival.last_position_version = Some(position_version);
        survival.last_y = position.y;
        survival.last_position = Some(position);
        if active_input {
            survival.last_move = Some(now);
        }
        update_max_health(player, survival);
        publish(player, survival, total_seconds);
    });

    if let Some(hours_passed) = wearable_hours_passed {
        let moved_recently = active_input
            || player
                .survival_state()
                .last_move
                .is_some_and(|last| now.duration_since(last).as_secs_f32() <= 3.0);
        if moved_recently && wear_clothing_condition(state, player, hours_passed) {
            // `updateWearableConditions` only touches non-armor clothing.
        }
    }

    let on_fire = player.survival_state().on_fire;
    if on_fire != was_on_fire {
        player.update_attributes(|tree| {
            treeattr::set_bool_path(tree, "onFire", on_fire);
        });
    }
    if fire_damage > 0.0 {
        session::apply_environmental_damage(state, player, "fire", fire_damage);
    }
    if starvation_damage > 0.0 {
        session::apply_environmental_damage(state, player, "starvation", starvation_damage);
    }
    if frost_damage > 0.0 {
        session::apply_environmental_damage(state, player, "frost", frost_damage);
    }
    if stability_damage > 0.0 {
        session::apply_environmental_damage(
            state,
            player,
            "temporal instability",
            stability_damage,
        );
    }

    if fall_damage > 0.0 {
        session::apply_fall_damage(state, player, fall_damage as f32);
    }
    process_active_effects(state, player, now);
}

/// Vanilla `EntityBehaviorBodyTemperature.updateWearableConditions`: moving
/// players lose `hours/1296` condition from every non-armor wearable.
fn wear_clothing_condition(state: &ServerState, player: &PlayerHandle, hours_passed: f64) -> bool {
    let loss = -(hours_passed as f32) / 1296.0;
    if loss == 0.0 {
        return false;
    }
    let changed = player.with_inventory(|inventory| {
        let mut changed = false;
        for (index, slot) in inventory.character.iter_mut().enumerate() {
            if (12..=14).contains(&index) {
                continue;
            }
            let Some(stack) = slot.as_mut() else {
                continue;
            };
            let Some(attributes) = item_static_json(state, stack) else {
                continue;
            };
            if attributes.get("clothesCategory").is_none() && attributes.get("warmth").is_none() {
                continue;
            }
            let mut tree = stack
                .attributes
                .as_deref()
                .and_then(|data| treeattr::decode(data).ok())
                .map(|(tree, _)| tree)
                .unwrap_or_default();
            let condition = treeattr::get_float_path(&tree, "condition").unwrap_or(1.0);
            let next = (condition + loss).clamp(0.0, 1.0);
            if (next - condition).abs() <= f32::EPSILON {
                continue;
            }
            treeattr::set_float_path(&mut tree, "condition", next);
            stack.attributes = Some(treeattr::encode(&tree));
            changed = true;
        }
        changed
    });
    if changed {
        session::persist_inventory(state, player);
        session::queue_inventory_kind(state, player, "character");
    }
    changed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhysicalDamage {
    Blunt,
    Slashing,
    Piercing,
}

impl PhysicalDamage {
    pub fn from_code(code: &str) -> Option<Self> {
        match code.to_ascii_lowercase().as_str() {
            "bluntattack" | "blunt" => Some(Self::Blunt),
            "slashingattack" | "slashing" => Some(Self::Slashing),
            "piercingattack" | "piercing" => Some(Self::Piercing),
            _ => None,
        }
    }
}

/// Vanilla `ModSystemWearableStats.handleDamaged`: one randomly selected armor
/// slot protects the hit. If that slot has no armor, the matching clothing
/// slot loses condition instead.
pub fn apply_armor_damage(
    state: &ServerState,
    player: &PlayerHandle,
    damage: f32,
    damage_type: PhysicalDamage,
    damage_tier: i32,
) -> (f32, bool) {
    if damage <= 0.0 {
        return (damage, false);
    }
    // 20% head, 50% body, 30% legs, exactly like vanilla's successive rolls.
    let mut rnd = player.next_damage_random();
    let (armor_slot, attack_target) = if {
        rnd -= 0.2;
        rnd < 0.0
    } {
        (12usize, 0usize)
    } else if {
        rnd -= 0.5;
        rnd < 0.0
    } {
        (13, 1)
    } else {
        (14, 2)
    };

    let inventory = player.inventory();
    let armor = inventory.character.get(armor_slot).and_then(Option::as_ref);
    if let Some(stack) = armor {
        if let Some(attributes) = item_static_json(state, stack) {
            if let Some(protection) = attributes.get("protectionModifiers") {
                let max_durability = state
                    .assets
                    .as_ref()
                    .and_then(|assets| assets.item(stack.item_id.unwrap_or(0)))
                    .and_then(|item| item.durability)
                    .unwrap_or(0);
                let current = treeattr::get_int_attribute(
                    stack.attributes.as_deref().unwrap_or(&[]),
                    "durability",
                )
                .unwrap_or(max_durability);
                if max_durability <= 1 || current > 0 {
                    let mut flat = protection
                        .get("flatDamageReduction")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(0.0) as f32;
                    let mut relative = protection
                        .get("relativeProtection")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(0.0) as f32;
                    let protection_tier = protection
                        .get("protectionTier")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(0) as i32;
                    let high_tier_resistant = protection
                        .get("highDamageTierResistant")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    let flat_loss = protection
                        .get("perTierFlatDamageReductionLoss")
                        .and_then(serde_json::Value::as_array);
                    let relative_loss = protection
                        .get("perTierRelativeProtectionLoss")
                        .and_then(serde_json::Value::as_array);
                    for tier in 1..=damage_tier.max(0) {
                        let above = tier > protection_tier;
                        let index = usize::from(above).min(1);
                        let mut flat_step = flat_loss
                            .and_then(|values| values.get(index))
                            .and_then(serde_json::Value::as_f64)
                            .unwrap_or(0.0) as f32;
                        let mut relative_step = relative_loss
                            .and_then(|values| values.get(index))
                            .and_then(serde_json::Value::as_f64)
                            .unwrap_or(0.0) as f32;
                        if above && high_tier_resistant {
                            flat_step *= 0.5;
                            relative_step *= 0.5;
                        }
                        flat -= flat_step;
                        relative *= 1.0 - relative_step;
                    }
                    let reduced = (damage - flat).max(0.0) * (1.0 - relative.max(0.0));
                    let durability_loss =
                        0.5 + reduced * ((damage_tier - protection_tier) as f32 * 3.0).max(0.5);
                    // `CollectibleBehaviorWearable.OnDamageItem` scales armor
                    // wear by the `armorDurabilityLoss` stat before rounding.
                    let scaled = durability_loss * player.stat("armorDurabilityLoss").max(0.0);
                    let loss = scaled.floor() as i32
                        + i32::from(player.next_damage_random() < (scaled.fract() as f64));
                    let changed = player.with_inventory(|inventory| {
                        damage_wearable_slot(inventory, armor_slot, loss)
                    });
                    return (reduced, changed);
                }
            }
        }
    }

    // No armor in the rolled slot: vanilla picks a clothing slot from the same
    // attack target and applies condition damage.
    let targets: &[usize] = match attack_target {
        0 => &[0, 8, 6],
        1 => &[2, 11, 1, 10, 5],
        _ => &[3, 4],
    };
    let mut rnd = player.next_damage_random();
    let index = (rnd * targets.len() as f64).floor() as usize;
    let slot = targets[index.min(targets.len() - 1)];
    let multiplier = match damage_type {
        PhysicalDamage::Slashing => 1.0,
        PhysicalDamage::Piercing => 0.5,
        PhysicalDamage::Blunt => 0.25,
    };
    let changed = player.with_inventory(|inventory| {
        let Some(stack) = inventory.character.get_mut(slot).and_then(Option::as_mut) else {
            return false;
        };
        let mut tree = stack
            .attributes
            .as_deref()
            .and_then(|data| treeattr::decode(data).ok())
            .map(|(tree, _)| tree)
            .unwrap_or_default();
        let old = treeattr::get_float_path(&tree, "condition").unwrap_or(1.0);
        let new = (old - damage / 100.0 * multiplier).clamp(0.0, 1.0);
        if (new - old).abs() < f32::EPSILON {
            return false;
        }
        treeattr::set_float_path(&mut tree, "condition", new);
        stack.attributes = Some(treeattr::encode(&tree));
        true
    });
    (damage, changed)
}

fn damage_wearable_slot(
    inventory: &mut crate::world::PlayerInventory,
    slot: usize,
    amount: i32,
) -> bool {
    let Some(stack) = inventory.character.get_mut(slot) else {
        return false;
    };
    let Some(stack) = stack.as_mut() else {
        return false;
    };
    let current =
        treeattr::get_int_attribute(stack.attributes.as_deref().unwrap_or(&[]), "durability")
            .unwrap_or(i32::MAX);
    if current == i32::MAX || amount <= 0 {
        return false;
    }
    let next = current - amount;
    if next <= 0 {
        *inventory.character.get_mut(slot).unwrap() = None;
        return true;
    }
    if let Some(attributes) = treeattr::set_int_attribute(
        stack.attributes.as_deref().unwrap_or(&[]),
        "durability",
        next,
    ) {
        stack.attributes = Some(attributes);
        return true;
    }
    false
}

/// Tick all online players once. Called at 1 Hz from the server loop.
/// `Entity.Ignite()`: sets the watched `onFire` flag; the burn timer starts
/// when the flag turns on.
pub(crate) fn ignite_player(player: &PlayerHandle) {
    let mut started = false;
    player.with_survival(|survival| {
        if !survival.on_fire {
            survival.on_fire = true;
            survival.fire_seconds = 0.0;
            survival.fire_damage_accum = 0.0;
            started = true;
        }
    });
    if started {
        player.update_attributes(|tree| {
            treeattr::set_bool_path(tree, "onFire", true);
        });
    }
}

pub fn tick(state: &Arc<ServerState>) {
    if !state.config.survival_enabled {
        return;
    }
    let now = Instant::now();
    let total_seconds = state.world.total_seconds();
    for player in state.world.players() {
        tick_player(state, &player, now, total_seconds);
    }
}

// ---------------------------------------------------------------------------
// Underwater oxygen (`EntityBehaviorBreathe`)
// ---------------------------------------------------------------------------

/// One `EntityBehaviorBreathe.OnGameTick` step. Returns the suffocation damage
/// accrued during `dt` seconds.
fn step_oxygen(survival: &mut SurvivalState, has_air: bool, dt: f32) -> f32 {
    let mut damage = 0.0;
    if !has_air {
        survival.oxygen = (survival.oxygen - dt * 1000.0).max(0.0);
        if survival.oxygen <= 0.0 {
            survival.suffocation_damage_accum += dt;
            if survival.suffocation_damage_accum > 0.75 {
                // Vanilla resets `damageAccum` to zero, it does not subtract
                // the threshold.
                survival.suffocation_damage_accum = 0.0;
                damage = 0.5;
            }
        }
    } else if survival.oxygen < survival.max_oxygen {
        survival.oxygen = (survival.oxygen + dt * 10_000.0).min(survival.max_oxygen);
    }
    damage
}

fn player_eye_height(state: &ServerState, swimming: bool) -> f64 {
    let Some(assets) = state.assets.as_deref() else {
        return 1.7;
    };
    let Some(entity) = assets.entity_by_code("player") else {
        return 1.7;
    };
    let raw = if swimming {
        entity.swimming_eye_height.or(entity.eye_height)
    } else {
        entity.eye_height
    };
    raw.map(|value| f64::from(value) / 1024.0).unwrap_or(1.7)
}

fn block_asphyxiating(block: &proto::BlockType) -> bool {
    block
        .attributes
        .as_deref()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|value| {
            value
                .get("asphyxiating")
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(true)
}

/// `EntityBehaviorBreathe.Check`: the eye suffocates inside a solid block's
/// collision box (0.1 padding) or below a liquid surface.
fn has_air_at_eye(state: &ServerState, player: &PlayerHandle, survival: &SurvivalState) -> bool {
    let position = player.position();
    let eye_height = player_eye_height(state, survival.in_water);
    let eye_x = position.x;
    let eye_y = position.y + eye_height;
    let eye_z = position.z;
    let block_x = eye_x.floor() as i32;
    let block_y = eye_y.floor() as i32;
    let block_z = eye_z.floor() as i32;
    let id = crate::blocks::effective_block_for(
        &state.world,
        state.assets.as_deref(),
        state.config.flat_world,
        state.config.ground_y,
        (block_x, block_y, block_z),
    );
    let Some(assets) = state.assets.as_deref() else {
        return true;
    };
    let Some(block) = assets.block(id) else {
        return true;
    };

    if block_asphyxiating(block) {
        // Net cube coordinates are 1/10000 of a block. Vanilla shrinks each
        // collision box by 0.1 before testing the eye.
        const CUBE_SCALE: f64 = 10_000.0;
        const PADDING: f64 = 0.1;
        let local_x = eye_x - f64::from(block_x);
        let local_y = eye_y - f64::from(block_y);
        let local_z = eye_z - f64::from(block_z);
        for cube in &block.collision_boxes {
            let min_x = f64::from(cube.minx.unwrap_or(0)) / CUBE_SCALE + PADDING;
            let min_y = f64::from(cube.miny.unwrap_or(0)) / CUBE_SCALE + PADDING;
            let min_z = f64::from(cube.minz.unwrap_or(0)) / CUBE_SCALE + PADDING;
            let max_x = f64::from(cube.maxx.unwrap_or(0)) / CUBE_SCALE - PADDING;
            let max_y = f64::from(cube.maxy.unwrap_or(0)) / CUBE_SCALE - PADDING;
            let max_z = f64::from(cube.maxz.unwrap_or(0)) / CUBE_SCALE - PADDING;
            if local_x >= min_x
                && local_x <= max_x
                && local_y >= min_y
                && local_y <= max_y
                && local_z >= min_z
                && local_z <= max_z
            {
                return false;
            }
        }
    }

    // `Block.IsLiquid()` plus the vanilla surface test. `MatterState` 1 is
    // `EnumMatterState.Liquid`.
    if block.matter_state == Some(1) {
        let surface = f64::from(block.liquid_level.unwrap_or(0)) / 7.0;
        if surface > eye_y.rem_euclid(1.0) {
            return false;
        }
    }
    true
}

/// Mirror the oxygen tree into the player's watched attributes, which is what
/// the official client HUD reads.
fn publish_oxygen(player: &PlayerHandle, survival: &SurvivalState) {
    player.update_attributes(|tree| {
        tree.retain(|(key, _)| key != "oxygen");
        tree.push((
            "oxygen".to_string(),
            Attr::Tree(vec![
                ("maxoxygen".to_string(), Attr::Float(survival.max_oxygen)),
                (
                    "currentoxygen".to_string(),
                    Attr::Float(survival.oxygen),
                ),
                ("hasair".to_string(), Attr::Bool(survival.has_air)),
            ]),
        ));
    });
    if let Some(frame) = player.attributes_frame() {
        player
            .outbound
            .push(crate::outbound::Outbound::Frame(frame));
    }
}

/// Server tick of vanilla `EntityBehaviorBreathe` for every player. Runs at
/// the configured server tick rate so the 0.75 s damage cadence matches.
pub fn tick_oxygen(state: &Arc<ServerState>) {
    if !state.config.survival_enabled {
        return;
    }
    let now = Instant::now();
    let mut damages: Vec<(Arc<PlayerHandle>, f32)> = Vec::new();
    for player in state.world.players() {
        if !player.is_ready() || !player.alive.load(std::sync::atomic::Ordering::Acquire) {
            continue;
        }
        let mut survival = player.survival_state();
        let first = survival.last_oxygen_tick.is_none();
        let dt = survival
            .last_oxygen_tick
            .map(|last| now.duration_since(last).as_secs_f32())
            .unwrap_or(0.0)
            .clamp(0.0, 0.5);
        survival.last_oxygen_tick = Some(now);
        if first {
            // Vanilla randomizes `breathAccum` in `Initialize`, so new players
            // do not all run the eye check on the same tick.
            survival.breath_accum = crate::world::world_random() as f32;
        }
        if survival.max_oxygen <= 0.0 {
            survival.max_oxygen = state.config.lung_capacity.max(1) as f32;
            survival.oxygen = survival.max_oxygen;
            survival.has_air = true;
        }
        let line_before = (survival.oxygen / 1000.0).floor() as i32;
        let air_before = survival.has_air;

        if matches!(player.game_mode(), 2 | 3) {
            // Creative/spectator: `Check` forces HasAir and OnGameTick keeps
            // regenerating, without ever draining the lungs.
            survival.has_air = true;
        } else if dt > 0.0 {
            survival.breath_accum += dt;
            if survival.breath_accum > 1.0 {
                survival.breath_accum = 0.0;
                survival.has_air = has_air_at_eye(state, &player, &survival);
            }
        }
        if dt > 0.0 {
            let has_air = survival.has_air;
            let damage = step_oxygen(&mut survival, has_air, dt);
            if damage > 0.0 {
                damages.push((Arc::clone(&player), damage));
            }
        }

        let line_after = (survival.oxygen / 1000.0).floor() as i32;
        let publish = first || line_before != line_after || air_before != survival.has_air;
        player.set_survival_state(survival.clone());
        if publish {
            publish_oxygen(&player, &survival);
        }
    }
    for (player, damage) in damages {
        session::apply_environmental_damage(state, &player, "suffocation", damage);
    }
}

/// Traits granted by a class code (extra traits are currently empty).
pub fn traits_for_class(state: &ServerState, code: Option<&str>) -> Vec<String> {
    code.and_then(|code| state.classes.class(code))
        .map(|class| class.traits.clone())
        .unwrap_or_default()
}

/// Traits currently owned by an online player, read from the watched class.
pub fn player_traits(state: &ServerState, player: &PlayerHandle) -> Vec<String> {
    let class = player.attributes_string("characterClass");
    traits_for_class(state, class.as_deref())
}

pub fn class_summary(state: &ServerState, code: &str) -> String {
    let Some(class) = state.classes.class(code) else {
        return format!("unknown class '{code}'");
    };
    if class.traits.is_empty() {
        return format!("{} (no positive or negative traits)", class.code);
    }
    format!("{}: {}", class.code, class.traits.join(", "))
}

pub fn weather_report(state: &ServerState) -> String {
    let total = state.world.total_seconds();
    let weather = state
        .weather
        .weather_report(state)
        .map(|report| format!("{report} | "))
        .unwrap_or_default();
    let intensity = weather_intensity(total, state.config.seed);
    let storm = state.storms.strength();
    let position = state
        .world
        .players()
        .first()
        .map(|player| player.position());
    let climate = position
        .map(|position| climate_at(state, position))
        .unwrap_or((12.0, 0.4));
    format!(
        "{}rain intensity {:.0}% | worldgen rainfall {:.0}% | air {:.1} C | temporal storm {:.0}%",
        weather,
        intensity * 100.0,
        climate.1 * 100.0,
        effective_temperature(climate.0, total, state.config.harsh_winters),
        storm * 100.0
    )
}

pub fn survival_report(player: &PlayerHandle) -> String {
    let state = player.survival_state();
    format!(
        "class {} | satiety {:.0}/{:.0} | body {:.1} C | wetness {:.0}% | stability {:.0}% | stats: walk {:.0}% hunger {:.0}% melee {:.0}%",
        class_name(player),
        state.saturation,
        state.max_saturation,
        state.body_temp,
        state.wetness * 100.0,
        state.temporal_stability * 100.0,
        player.stat("walkspeed") * 100.0,
        player.stat("hungerrate") * 100.0,
        player.stat("meleeWeaponsDamage") * 100.0,
    )
}

fn class_name(player: &PlayerHandle) -> String {
    player
        .attributes_string("characterClass")
        .unwrap_or_else(|| "commoner".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::fixtures::Fixtures;
    use crate::metrics::Metrics;
    use crate::outbound::OutboundQueue;
    use crate::world::{PlayerInventory, World};
    use clap::Parser;

    fn test_state(tag: &str) -> (Arc<ServerState>, std::path::PathBuf) {
        let registry =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .expect("asset registry");
        let dir = std::env::temp_dir().join(format!("vs-survival-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        config.character_classes_file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/character-classes.json");
        config.survival_enabled = true;
        let world = Arc::new(World::load(&dir, false));
        let state = Arc::new(ServerState::new(
            config,
            Fixtures::default(),
            Some(Arc::new(registry)),
            world,
            Arc::new(Metrics::default()),
            None,
        ));
        (state, dir)
    }

    fn test_player(
        state: &Arc<ServerState>,
        client_id: i32,
        entity_id: i64,
        uid: &str,
    ) -> Arc<PlayerHandle> {
        let empty: Arc<[u8]> = Arc::from(Vec::<u8>::new());
        let handle = Arc::new(PlayerHandle::new(
            client_id,
            entity_id,
            format!("Player{client_id}"),
            uid.to_string(),
            Arc::new(OutboundQueue::new(1024 * 1024)),
            Arc::clone(&empty),
            Arc::clone(&empty),
            None,
            Position {
                x: 0.5,
                y: 101.0,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            PlayerInventory::new(),
            "player".to_string(),
            128,
            false,
        ));
        let tree: Tree = vec![
            (
                "health".to_string(),
                Attr::Tree(vec![
                    ("currenthealth".to_string(), Attr::Float(15.0)),
                    ("maxhealth".to_string(), Attr::Float(15.0)),
                    ("basemaxhealth".to_string(), Attr::Float(15.0)),
                    ("previousHealthValue".to_string(), Attr::Float(15.0)),
                ]),
            ),
            (
                "characterClass".to_string(),
                Attr::Str("commoner".to_string()),
            ),
        ];
        handle.set_entity_data(Some(treeattr::join_entity_data(entity_id, &tree, &[])));
        handle.mark_ready();
        state.world.add_player(Arc::clone(&handle));
        handle
    }

    #[test]
    fn catalog_loads_all_vanilla_classes() {
        let (state, dir) = test_state("catalog");
        assert_eq!(
            state.classes.codes(),
            vec![
                "commoner",
                "hunter",
                "malefactor",
                "clockmaker",
                "blackguard",
                "tailor"
            ]
        );
        let hunter = state.classes.stats_for("hunter");
        assert!((hunter["walkspeed"] - 1.1).abs() < 0.001);
        let blackguard = state.classes.stats_for("blackguard");
        assert!((blackguard["maxhealthExtraPoints"] - 6.0).abs() < 0.001);
        assert!((blackguard["hungerrate"] - 1.3).abs() < 0.001);
        assert!((blackguard["meleeWeaponsDamage"] - 1.3).abs() < 0.001);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn applying_a_class_sets_stats_health_and_gear() {
        let (state, dir) = test_state("class-apply");
        let player = test_player(&state, 1, 11, "class-uid");
        let gear_changed = apply_character_class(&state, &player, "blackguard", true);
        assert!(gear_changed);
        assert!((player.stat("hungerrate") - 1.3).abs() < 0.001);
        assert!((player.max_health_value() - 20.0).abs() < 0.001);
        assert!((player.health_value() - 20.0).abs() < 0.001);
        let inventory = player.inventory();
        let equipped = inventory
            .character
            .iter()
            .filter(|slot| slot.is_some())
            .count();
        assert_eq!(equipped, 5, "blackguard has five clothing pieces");
        assert_eq!(
            player.attributes_string("characterClass").as_deref(),
            Some("blackguard")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn eating_bread_consumes_one_and_raises_saturation() {
        let (state, dir) = test_state("eat");
        let player = test_player(&state, 1, 11, "eat-uid");
        let bread_id = state
            .assets
            .as_ref()
            .and_then(|assets| assets.item_by_code("bread-rye-perfect"))
            .and_then(|item| item.item_id)
            .expect("bread item");
        player.with_inventory(|inventory| {
            inventory.hotbar[0] = Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(bread_id),
                stack_size: Some(2),
                attributes: None,
            });
            inventory.active_slot = 0;
        });
        player.with_survival(|survival| {
            survival.saturation = 1000.0;
            survival.grain_level = 0.0;
        });
        let record = HeldItemUse {
            started: Instant::now(),
            slot: 0,
            item_class: 1,
            item_id: bread_id,
        };
        assert!(crate::food::finish_food_use(&state, &player, &record, 1.5));
        let survival = player.survival_state();
        assert!((survival.saturation - 1300.0).abs() < 0.01);
        assert!((survival.grain_level - 120.0).abs() < 0.01);
        assert_eq!(
            player.inventory().hotbar[0].as_ref().unwrap().stack_size,
            Some(1)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn eating_a_bowl_meal_consumes_servings_and_returns_the_bowl() {
        let (state, dir) = test_state("eat-meal");
        let player = test_player(&state, 1, 11, "meal-uid");
        let assets = state.assets.as_ref().expect("assets");
        let bowl = assets
            .block_by_code("bowl-blue-meal")
            .and_then(|block| block.block_id)
            .expect("meal bowl");
        let meat = assets
            .item_by_code("redmeat-cooked")
            .and_then(|item| item.item_id)
            .expect("cooked meat");
        let eaten_bowl = assets
            .block_by_code("bowl-blue-fired")
            .and_then(|block| block.block_id)
            .expect("empty bowl");
        let mut meal = proto::ItemStack {
            item_class: Some(0),
            item_id: Some(bowl),
            stack_size: Some(1),
            attributes: None,
        };
        crate::food::set_meal_contents(
            &mut meal,
            &[Some(proto::ItemStack {
                item_class: Some(1),
                item_id: Some(meat),
                stack_size: Some(2),
                attributes: None,
            })],
        );
        crate::food::set_meal_servings(&mut meal, 1.0);
        player.with_inventory(|inventory| {
            inventory.hotbar[0] = Some(meal);
        });
        player.with_survival(|survival| {
            survival.saturation = 0.0;
            survival.protein_level = 0.0;
        });
        let record = HeldItemUse {
            started: Instant::now(),
            slot: 0,
            item_class: 0,
            item_id: bowl,
        };
        assert!(crate::food::finish_food_use(&state, &player, &record, 1.5));
        let inventory = player.inventory();
        assert_eq!(
            inventory.hotbar[0].as_ref().and_then(|stack| stack.item_id),
            Some(eaten_bowl)
        );
        let survival = player.survival_state();
        assert!(survival.saturation > 0.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn eating_a_pie_slice_uses_pie_nutrition_and_removes_the_slice() {
        let (state, dir) = test_state("eat-pie");
        let player = test_player(&state, 1, 11, "pie-uid");
        let assets = state.assets.as_ref().expect("assets");
        let pie = assets
            .block_by_code("pie-perfect")
            .and_then(|block| block.block_id)
            .expect("pie");
        let dough = assets
            .item_by_code("dough-spelt")
            .and_then(|item| item.item_id)
            .expect("dough");
        let apple = assets
            .item_by_code("fruit-redapple")
            .and_then(|item| item.item_id)
            .expect("apple");
        let mut slice = proto::ItemStack {
            item_class: Some(0),
            item_id: Some(pie),
            stack_size: Some(1),
            attributes: None,
        };
        crate::food::set_meal_contents(
            &mut slice,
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
        crate::food::set_pie_slice(&mut slice, 1, Some(0.25), false);
        assert!(!crate::food::meal_nutrition(&state, &slice).is_empty());
        player.with_inventory(|inventory| {
            inventory.hotbar[0] = Some(slice);
        });
        player.with_survival(|survival| {
            survival.saturation = 0.0;
            survival.fruit_level = 0.0;
            survival.grain_level = 0.0;
        });
        let record = HeldItemUse {
            started: Instant::now(),
            slot: 0,
            item_class: 0,
            item_id: pie,
        };
        assert!(crate::food::finish_food_use(&state, &player, &record, 1.5));
        assert!(player.inventory().hotbar[0].is_none());
        assert!(player.survival_state().saturation > 0.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hunger_drain_and_revive_follow_vanilla_rates() {
        let mut survival = SurvivalState::default();
        survival.drain_saturation(1.0);
        assert!((survival.saturation - 1499.04).abs() < 0.01);
        survival.saturation = 0.0;
        survival.fruit_level = 100.0;
        survival.on_revive();
        assert!((survival.saturation - 750.0).abs() < 0.01);
        assert!((survival.fruit_level - 50.0).abs() < 0.01);
        assert!((survival.body_temp - INITIAL_BODY_TEMP).abs() < 0.01);
    }

    #[test]
    fn seasons_are_coldest_in_january_and_warmest_in_july() {
        let noon = |days: f64| (days * 86_400.0) as i64;
        let january = effective_temperature(4.0, noon(0.5), true);
        let may = effective_temperature(4.0, noon(36.5), true);
        let july = effective_temperature(4.0, noon(54.5), true);
        assert!(january < 0.0, "January should be freezing: {january}");
        assert!(may > 4.0, "May should be above the annual mean: {may}");
        assert!(july > may, "July should be warmer than May: {july} > {may}");
    }

    #[test]
    fn weather_and_stability_are_deterministic_and_bounded() {
        let a = weather_intensity(123_456, 7);
        let b = weather_intensity(123_456, 7);
        assert_eq!(a, b);
        assert!((0.0..=1.0).contains(&a));
        let stability = local_stability(7, 512_000.0, 158.0, 512_000.0, 256, 0.0);
        assert!((0.0..=1.5).contains(&stability));
        let storm = crate::storms::StormData::default();
        assert!(!storm.now_storm_active);
        assert_eq!(storm.next_storm_total_days, 5.0);
    }

    #[test]
    fn local_stability_matches_the_vanilla_assembly() {
        // Values computed with the shipped 1.22.7 `SimplexNoise` and the
        // vanilla `SystemTemporalStability.GetTemporalStability` formula.
        let seed = 1747390210;
        let samples = [
            (513322.3, 121.0, 512144.13, 1.0983236),
            (512000.0, 158.0, 512000.0, 1.5),
            (513579.0, 8.0, 511884.0, 0.7969517),
        ];
        for (x, y, z, expected) in samples {
            let value = local_stability(seed, x, y, z, 256, 0.0);
            assert!(
                (value - expected).abs() < 1e-4,
                "local stability at {x}/{y}/{z}: {value} != {expected}"
            );
        }
    }

    #[test]
    fn temporal_stability_drains_at_the_vanilla_rate() {
        // Vanilla's `v = (target - v) * deltaTime` keeps the change velocity
        // near `deltaTime * target`, so a fully unstable area drains ~0.0012/s
        // (about 14 minutes from full), not seconds.
        let mut velocity = 0.0;
        let mut stability = 1.0;
        for _ in 0..60 {
            stability = advance_stability(stability, &mut velocity, 0.0, 1.0);
        }
        assert!(
            stability > 0.9,
            "60 s in a fully unstable area drained too fast: {stability}"
        );
        for _ in 0..1200 {
            stability = advance_stability(stability, &mut velocity, 0.0, 1.0);
        }
        assert_eq!(stability, 0.0);

        // A typical mountain surface (local stability ~0.845) must drift only
        // slightly over a minute.
        let mut velocity = 0.0;
        let mut stability = 1.0;
        for _ in 0..60 {
            stability = advance_stability(stability, &mut velocity, 0.845, 1.0);
        }
        assert!(
            stability > 0.98,
            "surface stability drained too fast: {stability}"
        );
    }

    #[test]
    fn frost_effect_strength_follows_body_temperature() {
        let (state, dir) = test_state("frost-effect");
        let player = test_player(&state, 1, 11, "frost-uid");
        let mut survival = player.survival_state();
        survival.body_temp = 31.0;
        // Vanilla publishes the body-temperature component only; the client
        // multiplies it by the local air temperature for the frost overlay.
        player.set_survival_state(survival.clone());
        publish(&player, &survival, 0);
        assert_eq!(player.attribute_float("freezingEffectStrength"), Some(1.0));

        survival.body_temp = 37.0;
        player.set_survival_state(survival.clone());
        publish(&player, &survival, 0);
        assert_eq!(player.attribute_float("freezingEffectStrength"), Some(0.0));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn regeneration_scales_with_saturation_and_consumes_75_per_point() {
        let (state, dir) = test_state("regen");
        let player = test_player(&state, 1, 11, "regen-uid");
        player.set_health(10.0);
        player.with_survival(|survival| {
            survival.saturation = 1500.0;
            survival.body_temp = NORMAL_BODY_TEMP;
        });
        let before = player.survival_state().saturation;
        tick_player(&state, &player, Instant::now(), state.world.total_seconds());
        let after = player.survival_state().saturation;
        assert!(
            (player.health_value() - 10.01).abs() < 0.001,
            "30 game seconds at full saturation regenerate 0.01 hp"
        );
        // 0.75 saturation for regeneration + the idle hunger drain (0.24,
        // vanilla divides by four after three seconds without input).
        assert!(
            ((before - after) - 0.99).abs() < 0.01,
            "regeneration must consume 75 saturation per health point: lost {}",
            before - after
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detox_and_generation_stop_when_time_is_paused() {
        let (state, dir) = test_state("detox");
        let player = test_player(&state, 1, 11, "detox-uid");
        player.set_health(10.0);
        player.with_survival(|survival| {
            survival.saturation = 1500.0;
            survival.intoxication = 0.5;
            survival.psychedelic = 0.5;
        });
        state.world.set_time_paused(true);
        tick_player(&state, &player, Instant::now(), state.world.total_seconds());
        let survival = player.survival_state();
        assert!((survival.intoxication - 0.495).abs() < 0.001);
        assert!((survival.psychedelic - 0.495).abs() < 0.001);
        assert_eq!(player.health_value(), 10.0);
        assert_eq!(survival.saturation, 1500.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn survival_tick_drains_hunger_and_publishes_hud_attributes() {
        let (state, dir) = test_state("tick");
        let player = test_player(&state, 1, 11, "tick-uid");
        player.with_survival(|survival| survival.saturation = 1000.0);
        let before = player.survival_state().saturation;
        tick(&state);
        let after = player.survival_state().saturation;
        assert!(after < before, "hunger should drain: {before} -> {after}");
        assert!(after > 990.0, "one tick should be a small drain: {after}");
        let saturation = player
            .attribute_float("hunger/currentsaturation")
            .expect("published saturation");
        assert!((saturation - after).abs() < 0.001);
        assert!(player.attribute_float("temporalStability").is_some());
        assert!(player.attribute_float("bodyTemp/bodytemp").is_some());
        assert!(player.attribute_float("wetness").is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn high_falls_accumulate_and_deal_vanilla_fall_damage() {
        let (state, dir) = test_state("fall-damage");
        let player = test_player(&state, 1, 11, "fall-uid");
        player.set_game_mode(1);
        player.set_position(Position {
            x: 0.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        });
        player.set_rotation(0.0, 0.0, 0.0, 0.0, 0.0, (0.0, -20.0, 0.0));
        player.with_survival(|survival| {
            survival.last_y = 110.0;
            survival.last_position = None;
            survival.last_position_version = None;
            survival.fall_distance = 0.0;
            survival.fall_motion_y = 0.0;
        });
        let before = player.health_value();
        tick_player(&state, &player, Instant::now(), state.world.total_seconds());
        assert!(
            player.survival_state().fall_distance > 9.0,
            "the fall distance should accumulate: {}",
            player.survival_state().fall_distance
        );
        player.set_rotation(0.0, 0.0, 0.0, 0.0, 0.0, (0.0, 0.0, 0.0));
        tick_player(&state, &player, Instant::now(), state.world.total_seconds());
        assert!(
            player.health_value() < before,
            "landing after a ten-block fall should deal damage"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn creative_players_are_immune_to_temporal_instability() {
        let (state, dir) = test_state("creative-stability");
        let player = test_player(&state, 1, 11, "creative-uid");
        player.set_game_mode(2);
        player.with_survival(|survival| {
            survival.temporal_stability = 0.15;
            survival.stability_velocity = -4.0;
        });
        tick_player(&state, &player, Instant::now(), state.world.total_seconds());
        assert_eq!(player.survival_state().temporal_stability, 1.0);
        assert_eq!(
            player.attribute_float("temporalStability"),
            Some(1.0),
            "the client must receive stability 1 every tick"
        );
        assert_eq!(player.survival_state().stability_velocity, 0.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn survival_state_survives_world_save_and_load() {
        let dir = std::env::temp_dir().join(format!("vs-survival-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let world = World::load(&dir, false);
        let mut survival = SurvivalState::default();
        survival.saturation = 333.0;
        survival.body_temp = 34.5;
        survival.wetness = 0.75;
        survival.temporal_stability = 0.25;
        world.set_survival_state("persist-uid", survival);
        world.save().unwrap();
        drop(world);
        let loaded = World::load(&dir, false);
        let survival = loaded.survival_state("persist-uid").unwrap();
        assert!((survival.saturation - 333.0).abs() < 0.01);
        assert!((survival.body_temp - 34.5).abs() < 0.01);
        assert!((survival.wetness - 0.75).abs() < 0.01);
        assert!((survival.temporal_stability - 0.25).abs() < 0.01);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn lava_ignites_players_and_fire_deals_half_health_per_second() {
        let (state, dir) = test_state("lava-fire");
        let player = test_player(&state, 51, 1051, "lava-fire-uid");
        let assets = state.assets.as_ref().unwrap();
        let lava = assets
            .block_by_code("lava-still-7")
            .and_then(|block| block.block_id)
            .unwrap();
        state.world.set_liquid_block((0, 101, 0), lava);
        let before = player.health_value();
        for _ in 0..2 {
            tick_player(&state, &player, Instant::now(), state.world.total_seconds());
        }
        assert!(player.survival_state().on_fire, "player should be on fire");
        assert!(
            player.health_value() < before,
            "fire should deal damage ({} >= {})",
            player.health_value(),
            before
        );
        state.world.set_liquid_block((0, 101, 0), 0);
        // Force the cached environment check, then the 12 second timeout is
        // shortened by placing water at the player's feet.
        {
            let mut survival = player.survival_state();
            survival.last_environment_check = None;
            player.set_survival_state(survival);
        }
        state.world.set_liquid_block((0, 101, 0), water_id(assets));
        tick_player(&state, &player, Instant::now(), state.world.total_seconds());
        assert!(!player.survival_state().on_fire, "water should extinguish");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn water_id(assets: &vs_assets::AssetRegistry) -> i32 {
        assets
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .unwrap()
    }

    #[test]
    fn surface_temporal_stability_uses_the_vanilla_seeded_noise() {
        let value = local_stability(1921699228, 512000.0, 158.0, 512000.0, 256, 0.0);
        assert!(
            (1.0..=1.5).contains(&value),
            "surface stability should not drain at the spawn location: {value}"
        );
        assert_eq!(
            value,
            local_stability(1921699228, 512000.0, 158.0, 512000.0, 256, 0.0)
        );
    }

    #[test]
    fn temporal_stability_moves_at_the_vanilla_rate() {
        // A negative target drains slowly: one second at -0.5 loses <0.1%.
        let mut velocity = 0.0;
        let falling = advance_stability(1.0, &mut velocity, 0.5, 1.0);
        assert!(falling > 0.999 && falling < 1.0, "falling speed {falling}");
        // A positive target restores stability at velocity/200 per tick.
        let mut velocity = 0.0;
        let rising = advance_stability(0.5, &mut velocity, 1.45, 1.0);
        assert!((rising - 0.5021).abs() < 0.002, "rising speed {rising}");
    }

    #[test]
    fn nearer_edge_distance_matches_block_pos() {
        // Inside the block's horizontal footprint only the vertical offset
        // from y + 0.75 counts.
        assert_eq!(distance_sq_to_nearer_edge((0, 100, 0), 0.5, 100.75, 0.5), 0.0);
        // 2.5 blocks east of the near edge: dx = 3.5 - 1.
        let d = distance_sq_to_nearer_edge((0, 100, 0), 3.5, 100.75, 0.5);
        assert!((d - 6.25).abs() < 1e-9, "{d}");
        // West of the block the raw offset is used.
        let d = distance_sq_to_nearer_edge((0, 100, 0), -2.0, 100.75, 0.5);
        assert!((d - 4.0).abs() < 1e-9, "{d}");
    }

    #[test]
    fn heat_sources_use_vanilla_strengths() {
        let (state, dir) = test_state("heat-strengths");
        let assets = state.assets.as_deref().unwrap();
        let id = |code: &str| {
            assets
                .block_by_code(code)
                .and_then(|block| block.block_id)
                .unwrap_or_else(|| panic!("{code}"))
        };
        assert_eq!(block_heat_strength(&state, id("fire"), (0, 101, 0)), Some(10.0));
        assert_eq!(block_heat_strength(&state, id("ember"), (0, 101, 0)), Some(6.0));
        let torch = assets
            .block_by_code("torch-basic-lit-up")
            .and_then(|block| block.block_id);
        if let Some(torch) = torch {
            // Torches are light sources, not IHeatSource.
            assert_eq!(block_heat_strength(&state, torch, (0, 101, 0)), None);
        }
        assert_eq!(block_heat_strength(&state, id("rock-granite"), (0, 101, 0)), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn enclosed_room_widens_heat_search_and_uses_room_power() {
        let (state, dir) = test_state("heat-room");
        let assets = state.assets.as_deref().unwrap();
        let stone = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .unwrap();
        let fire = assets
            .block_by_code("fire")
            .and_then(|block| block.block_id)
            .unwrap();
        // 9x3x9 interior (x/z -4..=4, y 101..=103) closed by stone.
        for x in -5..=5 {
            for z in -5..=5 {
                state.world.set_block((x, 100, z), stone);
                state.world.set_block((x, 104, z), stone);
                if x.abs() == 5 || z.abs() == 5 {
                    for y in 101..=103 {
                        state.world.set_block((x, y, z), stone);
                    }
                }
            }
        }
        // Four blocks away: outside the open-air +-3 cube, inside the room.
        state.world.set_block((4, 101, 0), fire);
        let position = Position {
            x: 0.5,
            y: 101.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let env = environment(&state, position);
        assert!(env.in_enclosed_room);
        assert!(env.room_closed);
        let d = distance_sq_to_nearer_edge((4, 101, 0), 0.5, 101.9, 0.5).powf(0.875);
        let expected = 10.0 * (9.0 / (8.0 + d as f32)).min(1.0);
        assert!((env.near_heat - expected).abs() < 1e-4, "{} vs {expected}", env.near_heat);

        // Opening the roof makes every column skylit and adds exits: the
        // search falls back to the +-3 cube, which no longer reaches the fire.
        for x in -4..=4 {
            for z in -4..=4 {
                state.world.set_block((x, 104, z), 0);
            }
        }
        let env = environment(&state, position);
        assert!(!env.in_enclosed_room);
        assert_eq!(env.near_heat, 0.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn oxygen_drains_regenerates_and_suffocates_at_vanilla_rates() {
        let mut survival = SurvivalState::default();
        survival.max_oxygen = 40_000.0;
        survival.oxygen = 40_000.0;

        // `EntityBehaviorBreathe.OnGameTick`: 1000 oxygen/s underwater.
        assert_eq!(step_oxygen(&mut survival, false, 1.0), 0.0);
        assert!((survival.oxygen - 39_000.0).abs() < 0.01);
        // Regeneration is 10000 oxygen/s.
        assert_eq!(step_oxygen(&mut survival, true, 1.0), 0.0);
        assert!((survival.oxygen - 40_000.0).abs() < 0.01);

        // Once empty, 0.75 s of accumulated time deals one 0.5 hp hit.
        survival.oxygen = 0.0;
        survival.suffocation_damage_accum = 0.0;
        let tick = 1.0 / 30.0;
        let mut damage = 0.0;
        for _ in 0..22 {
            damage += step_oxygen(&mut survival, false, tick);
        }
        assert_eq!(damage, 0.0);
        damage += step_oxygen(&mut survival, false, tick);
        assert!((damage - 0.5).abs() < 1e-6);
        // The accumulator resets rather than keeping the remainder.
        damage = 0.0;
        for _ in 0..23 {
            damage += step_oxygen(&mut survival, false, tick);
        }
        assert!((damage - 0.5).abs() < 1e-6);
    }

    #[test]
    fn breath_check_uses_liquid_surface_and_asphyxiating_blocks() {
        let (state, dir) = test_state("breathe");
        let player = test_player(&state, 1, 11, "breathe");
        let survival = SurvivalState::default();
        // Flat ground is y=100; the player stands at 101 so the eye at 1.7 is
        // in block y=102.
        assert!(has_air_at_eye(&state, &player, &survival));

        let assets = state.assets.as_ref().expect("assets");
        let water = assets
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .expect("water block");
        state.world.set_block((0, 102, 0), water);
        assert!(!has_air_at_eye(&state, &player, &survival));

        state.world.set_block((0, 102, 0), 0);
        assert!(has_air_at_eye(&state, &player, &survival));

        let rock = assets
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .expect("granite block");
        state.world.set_block((0, 102, 0), rock);
        assert!(!has_air_at_eye(&state, &player, &survival));

        // Branchy leaves set `asphyxiating: false`; they cannot suffocate.
        state.world.set_block((0, 102, 0), 0);
        let leaves = assets
            .block_by_code("leavesbranchy-grown-birch")
            .and_then(|block| block.block_id)
            .expect("leaves block");
        state.world.set_block((0, 102, 0), leaves);
        assert!(has_air_at_eye(&state, &player, &survival));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn oxygen_tick_publishes_the_watched_tree_the_hud_reads() {
        let (state, dir) = test_state("oxygen-tick");
        let player = test_player(&state, 1, 11, "oxygen-tick");
        let assets = state.assets.as_ref().expect("assets");
        let water = assets
            .block_by_code("water-still-7")
            .and_then(|block| block.block_id)
            .expect("water block");
        state.world.set_block((0, 102, 0), water);

        let mut survival = player.survival_state();
        survival.max_oxygen = 40_000.0;
        survival.oxygen = 40_000.0;
        survival.breath_accum = 2.0;
        survival.last_oxygen_tick =
            Some(Instant::now() - std::time::Duration::from_millis(100));
        player.set_survival_state(survival);

        tick_oxygen(&state);

        let after = player.survival_state();
        assert!(!after.has_air, "the eye is inside a full water block");
        assert!(
            after.oxygen < 40_000.0,
            "oxygen should drain underwater: {}",
            after.oxygen
        );

        use prost::Message;
        let decode = |frame: Arc<[u8]>| proto::Server::decode(&frame[4..]).unwrap();
        let partial = decode(player.attributes_frame().expect("attributes frame"));
        assert_eq!(
            partial.id,
            Some(proto::server_id::ENTITY_ATTRIBUTE_UPDATE)
        );
        let update = partial.entity_attribute_update.unwrap();
        let oxygen = update
            .attributes
            .iter()
            .find(|attribute| attribute.path.as_deref() == Some("oxygen"))
            .and_then(|attribute| attribute.data.as_deref())
            .expect("oxygen update data");
        assert_eq!(oxygen[0], 6, "payload starts with the Tree attribute id");
        let (tree, _) = treeattr::decode(&oxygen[1..]).unwrap();
        assert_eq!(treeattr::get_float_path(&tree, "currentoxygen"), Some(after.oxygen));
        assert_eq!(treeattr::get_float_path(&tree, "maxoxygen"), Some(40_000.0));
        assert_eq!(
            tree.iter()
                .find(|(key, _)| key == "hasair")
                .and_then(|(_, value)| match value {
                    Attr::Bool(value) => Some(*value),
                    _ => None,
                }),
            Some(false)
        );

        std::fs::remove_dir_all(dir).unwrap();
    }
}
