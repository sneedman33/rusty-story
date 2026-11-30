//! Vanilla 1.22.7 trader and villager trading.
//!
//! This ports the data side of `EntityTradingHumanoid`, `InventoryTrader`,
//! `TradeItem`/`ResolvedTradeItem`, `TradeProperties` and the vanilla
//! `TradeItem.Resolve` RNG order. The client runs the actual `GuiDialogTrader`;
//! the server owns the 41-slot trader inventory, stock, prices, money and the
//! transaction validation.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;
use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::ai::{NatFloat, Rng};
use crate::mobs::MobDefinition;
use crate::persistence::{SavedStack, SavedTradeItem, SavedTraderInventory};
use crate::treeattr::{self, Attr, Tree};

/// Vanilla `InventoryTrader` slot layout.
pub const SELLING_SLOTS: std::ops::Range<usize> = 0..16;
pub const BUYING_CART_SLOTS: std::ops::Range<usize> = 16..20;
pub const BUYING_SLOTS: std::ops::Range<usize> = 20..36;
pub const SELLING_CART_SLOTS: std::ops::Range<usize> = 36..40;
pub const MONEY_SLOT: usize = 40;

/// `GlobalConstants.IgnoredStackAttributes`.
pub const IGNORED_STACK_ATTRIBUTES: &[&str] = &[
    "temperature",
    "toolMode",
    "renderVariant",
    "transitionstate",
];

#[derive(Debug, Clone)]
pub struct TradeList {
    pub max_items: usize,
    pub items: Vec<TradeItem>,
}

#[derive(Debug, Clone)]
pub struct TradeItem {
    pub item_class: i32,
    pub code: String,
    pub stack_size: i32,
    pub attributes: Tree,
    pub price: NatFloat,
    pub stock: Option<NatFloat>,
    pub restock_hour_delay: f32,
    pub restock_quantity: f32,
    pub supply_demand_price_change_per_day: f32,
    pub supply_demand_price_change_per_purchase: f32,
}

#[derive(Debug, Clone)]
pub struct TradeProperties {
    pub money: NatFloat,
    pub buying: TradeList,
    pub selling: TradeList,
}

static TRADE_CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<TradeProperties>>>>> =
    OnceLock::new();

/// The three entity classes that inherit `EntityTradingHumanoid`.
pub fn is_trading_humanoid(def: &MobDefinition) -> bool {
    matches!(
        def.class.as_str(),
        "EntityTrader" | "EntityVillager" | "EntityTradingHumanoid"
    )
}

/// Load (and cache) the `tradePropsFile` / inline `tradeProps` for an entity.
pub fn trade_properties(def: &MobDefinition) -> Option<Arc<TradeProperties>> {
    let file = def
        .attributes
        .get("tradePropsFile")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            def.server_attributes
                .get("tradePropsFile")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    if let Some(file) = file.map(|file| {
        // Resolve `{type}`/`{gender}`/`{climate}` placeholders from the
        // entity's variant groups, like `AssetLocation` does for entity
        // attributes.
        let mut file = file;
        for (key, value) in &def.variants {
            file = file.replace(&format!("{{{key}}}"), value);
        }
        file
    }) {
        if file.contains('{') {
            return None;
        }
        let cache = TRADE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(cached) = cache.lock().expect("trade cache").get(&file) {
            return cached.clone();
        }
        let parsed = read_trade_file(&file)
            .and_then(|text| parse_trade_properties(&text))
            .map(Arc::new);
        cache
            .lock()
            .expect("trade cache")
            .insert(file, parsed.clone());
        return parsed;
    }
    def.attributes
        .get("tradeProps")
        .and_then(parse_inline_trade_properties)
        .map(Arc::new)
}

pub(crate) fn read_survival_config(relative: &str) -> Option<String> {
    read_trade_file(relative)
}

fn read_trade_file(relative: &str) -> Option<String> {
    let relative = relative
        .strip_prefix("game:")
        .or_else(|| relative.strip_prefix("survival:"))
        .unwrap_or(relative);
    let relative = relative.strip_prefix("survival/").unwrap_or(relative);
    // `EntityTradingHumanoid` resolves the asset with
    // `AssetLocation.WithPathAppendixOnce(".json")`.
    let relative = if PathBuf::from(relative).extension().is_none() {
        format!("{relative}.json")
    } else {
        relative.to_string()
    };
    let relative = relative.as_str();
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let roots = [
        PathBuf::from("data"),
        PathBuf::from("extracted-client/assets/survival"),
        PathBuf::from("extracted/assets/survival"),
        PathBuf::from("assets/survival"),
        manifest.join("data"),
        manifest.join("extracted-client/assets/survival"),
        manifest.join("extracted/assets/survival"),
        manifest.join("assets/survival"),
    ];
    for root in roots {
        let path = root.join(relative);
        if let Ok(text) = std::fs::read_to_string(&path) {
            return Some(text);
        }
    }
    // `data/tradelists` stores the vanilla `config/tradelists` directory
    // without the `config` prefix.
    if let Some(name) = PathBuf::from(relative)
        .file_name()
        .and_then(|name| name.to_str())
    {
        for root in [
            PathBuf::from("data/tradelists"),
            manifest.join("data/tradelists"),
        ] {
            let path = root.join(name);
            if let Ok(text) = std::fs::read_to_string(&path) {
                return Some(text);
            }
        }
    }
    None
}

pub fn parse_trade_properties(text: &str) -> Option<TradeProperties> {
    let value: Value = json5::from_str(text).ok()?;
    Some(TradeProperties {
        money: nat_float(value.get("money"), 0.0, 0.0),
        buying: parse_trade_list(value.get("buying")),
        selling: parse_trade_list(value.get("selling")),
    })
}

fn parse_inline_trade_properties(value: &Value) -> Option<TradeProperties> {
    if !value.is_object() {
        return None;
    }
    Some(TradeProperties {
        money: nat_float(value.get("money"), 0.0, 0.0),
        buying: parse_trade_list(value.get("buying")),
        selling: parse_trade_list(value.get("selling")),
    })
}

fn parse_trade_list(value: Option<&Value>) -> TradeList {
    let Some(value) = value else {
        return TradeList {
            max_items: 0,
            items: Vec::new(),
        };
    };
    let max_items = value
        .get("maxItems")
        .or_else(|| value.get("MaxItems"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let items = value
        .get("list")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(parse_trade_item).collect())
        .unwrap_or_default();
    TradeList { max_items, items }
}

fn parse_trade_item(value: &Value) -> Option<TradeItem> {
    let code = value
        .get("code")
        .and_then(Value::as_str)?
        .trim_start_matches("game:")
        .trim_start_matches("survival:")
        .to_string();
    let item_class = match value.get("type").and_then(Value::as_str).unwrap_or("item") {
        "block" => 0,
        _ => 1,
    };
    let stack_size = value
        .get("stacksize")
        .or_else(|| value.get("stackSize"))
        .and_then(Value::as_i64)
        .unwrap_or(1) as i32;
    let attributes = value
        .get("attributes")
        .map(json_to_attr)
        .unwrap_or_default();
    let restock = value.get("restock");
    Some(TradeItem {
        item_class,
        code,
        stack_size: stack_size.max(1),
        attributes,
        price: nat_float(value.get("price"), 1.0, 0.0),
        stock: value
            .get("stock")
            .map(|stock| nat_float(Some(stock), 0.0, 0.0)),
        restock_hour_delay: restock
            .and_then(|value| value.get("hourDelay"))
            .and_then(number)
            .unwrap_or(24.0) as f32,
        restock_quantity: restock
            .and_then(|value| value.get("quantity"))
            .and_then(number)
            .unwrap_or(1.0) as f32,
        supply_demand_price_change_per_day: value
            .get("supplyDemand")
            .and_then(|value| value.get("priceChangePerDay"))
            .and_then(number)
            .unwrap_or(0.1) as f32,
        supply_demand_price_change_per_purchase: value
            .get("supplyDemand")
            .and_then(|value| value.get("priceChangePerPurchase"))
            .and_then(number)
            .unwrap_or(0.1) as f32,
    })
}

fn nat_float(value: Option<&Value>, default_avg: f32, default_var: f32) -> NatFloat {
    NatFloat::from_json(value, default_avg, default_var)
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

/// `JsonObject.ToAttribute` for the subset used by trade lists.
pub fn json_to_attr(value: &Value) -> Tree {
    match value {
        Value::Object(object) => object
            .iter()
            .map(|(key, value)| (key.clone(), json_to_attr_value(value)))
            .collect(),
        _ => Vec::new(),
    }
}

fn json_to_attr_value(value: &Value) -> Attr {
    match value {
        Value::Object(object) => Attr::Tree(
            object
                .iter()
                .map(|(key, value)| (key.clone(), json_to_attr_value(value)))
                .collect(),
        ),
        Value::Array(values) => {
            if values.is_empty() {
                return Attr::TreeArray(Vec::new());
            }
            match &values[0] {
                Value::Bool(_) => {
                    Attr::BoolArray(values.iter().filter_map(Value::as_bool).collect())
                }
                Value::Number(_) => {
                    if values.iter().all(|value| value.as_i64().is_some()) {
                        Attr::IntArray(
                            values
                                .iter()
                                .filter_map(Value::as_i64)
                                .map(|v| v as i32)
                                .collect(),
                        )
                    } else if values.iter().all(|value| value.as_f64().is_some())
                        && values.iter().all(|value| value.as_i64().is_none())
                    {
                        Attr::DoubleArray(values.iter().filter_map(Value::as_f64).collect())
                    } else {
                        Attr::DoubleArray(values.iter().filter_map(Value::as_f64).collect())
                    }
                }
                Value::String(_) => Attr::StringArray(
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                ),
                _ => Attr::TreeArray(
                    values
                        .iter()
                        .map(|value| {
                            if let Value::Object(object) = value {
                                object
                                    .iter()
                                    .map(|(key, value)| (key.clone(), json_to_attr_value(value)))
                                    .collect()
                            } else {
                                Vec::new()
                            }
                        })
                        .collect(),
                ),
            }
        }
        Value::Bool(value) => Attr::Bool(*value),
        Value::String(value) => Attr::Str(value.clone()),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                if value >= i32::MIN as i64 && value <= i32::MAX as i64 {
                    Attr::Int(value as i32)
                } else {
                    Attr::Long(value)
                }
            } else {
                Attr::Double(number.as_f64().unwrap_or(0.0))
            }
        }
        Value::Null => Attr::Int(0),
    }
}

pub fn saved_stack_to_proto(stack: &SavedStack) -> proto::ItemStack {
    stack.into()
}

pub fn proto_to_saved(stack: &proto::ItemStack) -> SavedStack {
    SavedStack::from(stack)
}

pub fn item_stack_attr(stack: &proto::ItemStack) -> treeattr::ItemStackAttr {
    treeattr::ItemStackAttr {
        class: stack.item_class.unwrap_or(0),
        id: stack.item_id.unwrap_or(0),
        size: stack.stack_size.unwrap_or(0),
        attributes: stack
            .attributes
            .as_deref()
            .and_then(|data| treeattr::decode(data).ok().map(|(tree, _)| tree))
            .unwrap_or_default(),
    }
}

pub fn saved_stack_attr(stack: &SavedStack) -> treeattr::ItemStackAttr {
    let proto = saved_stack_to_proto(stack);
    item_stack_attr(&proto)
}

/// Encode `InventoryTrader.ToTreeAttributes` for the entity's watched
/// attributes and the packet 1234 sync.
pub fn inventory_to_tree(inventory: &SavedTraderInventory) -> Tree {
    let slots: Tree = inventory
        .slots
        .iter()
        .enumerate()
        .filter_map(|(index, stack)| {
            stack.as_ref().map(|stack| {
                (
                    index.to_string(),
                    Attr::ItemStack(Some(saved_stack_attr(stack))),
                )
            })
        })
        .collect();
    let trade_items: Tree = inventory
        .trade_items
        .iter()
        .enumerate()
        .filter_map(|(index, trade)| {
            let trade = trade.as_ref()?;
            // Vanilla `InventoryTrader.ToTreeAttributes` only writes trade
            // metadata for slots that still hold an item stack.
            inventory.slots.get(index)?.as_ref()?;
            Some((index.to_string(), Attr::Tree(trade_item_to_tree(trade))))
        })
        .collect();
    vec![
        (
            "qslots".to_string(),
            Attr::Int(SavedTraderInventory::SLOTS as i32),
        ),
        ("slots".to_string(), Attr::Tree(slots)),
        ("tradeItems".to_string(), Attr::Tree(trade_items)),
    ]
}

pub fn trade_item_to_tree(trade: &SavedTradeItem) -> Tree {
    let mut tree = vec![
        (
            "stack".to_string(),
            Attr::ItemStack(Some(saved_stack_attr(&trade.stack))),
        ),
        ("price".to_string(), Attr::Int(trade.price)),
        ("stock".to_string(), Attr::Int(trade.stock)),
        (
            "restockHourDelay".to_string(),
            Attr::Float(trade.restock_hour_delay),
        ),
        (
            "restockQuantity".to_string(),
            Attr::Float(trade.restock_quantity),
        ),
        (
            "supplyDemandPriceChangePerDay".to_string(),
            Attr::Float(trade.supply_demand_price_change_per_day),
        ),
        (
            "supplyDemandPriceChangePerPurchase".to_string(),
            Attr::Float(trade.supply_demand_price_change_per_purchase),
        ),
    ];
    if let Some(ignore) = &trade.attributes_to_ignore {
        tree.push(("attributesToIgnore".to_string(), Attr::Str(ignore.clone())));
    }
    tree
}

fn resolve_item(assets: &AssetRegistry, item: &TradeItem, rng: &mut Rng) -> Option<SavedTradeItem> {
    let id = if item.item_class == 0 {
        assets.block_by_code(&item.code)?.block_id?
    } else {
        assets.item_by_code(&item.code)?.item_id?
    };
    let mut attributes = item.attributes.clone();
    let mut ignored = Vec::new();
    attributes.retain(|(key, value)| {
        if matches!(value, Attr::Str(value) if value == "*") {
            ignored.push(key.clone());
            false
        } else {
            true
        }
    });
    let attributes = if attributes.is_empty() {
        None
    } else {
        Some(treeattr::encode(&attributes))
    };
    let stack = proto::ItemStack {
        item_class: Some(item.item_class),
        item_id: Some(id),
        stack_size: Some(item.stack_size),
        attributes,
    };
    let mut price = item.price;
    let price = (price.next_float(1.0, rng) as f64)
        .round_ties_even()
        .max(1.0) as i32;
    let stock = item
        .stock
        .map(|mut stock| (stock.next_float(1.0, rng) as f64).round_ties_even() as i32)
        .unwrap_or(0);
    let attributes_to_ignore = (!ignored.is_empty()).then(|| ignored.join(","));
    Some(SavedTradeItem {
        stack: proto_to_saved(&stack),
        attributes_to_ignore,
        price,
        stock,
        restock_hour_delay: item.restock_hour_delay,
        restock_quantity: item.restock_quantity,
        supply_demand_price_change_per_day: item.supply_demand_price_change_per_day,
        supply_demand_price_change_per_purchase: item.supply_demand_price_change_per_purchase,
    })
}

/// `EntityTradingHumanoid.RefreshBuyingSellingInventory` + `replaceTradeItems`.
pub fn refresh_inventory(
    properties: &TradeProperties,
    inventory: &mut SavedTraderInventory,
    refresh_chance: f32,
    assets: &AssetRegistry,
    rng: &mut Rng,
    allow_locator_maps: bool,
) {
    inventory.normalize();
    let buying_quantity = properties
        .buying
        .items
        .len()
        .min(properties.buying.max_items)
        .min(crate::trading::BUYING_SLOTS.len());
    let selling_quantity = properties
        .selling
        .items
        .len()
        .min(properties.selling.max_items)
        .min(crate::trading::SELLING_SLOTS.len());

    let mut ignored_for_duplicates = IGNORED_STACK_ATTRIBUTES.to_vec();
    ignored_for_duplicates.push("condition");
    let mut buying = properties.buying.items.clone();
    shuffle(&mut buying, rng);
    let mut selling = properties.selling.items.clone();
    shuffle(&mut selling, rng);

    let mut new_buy = Vec::new();
    for item in &buying {
        if new_buy.len() >= buying_quantity {
            break;
        }
        let Some(resolved) = resolve_item(assets, item, rng) else {
            continue;
        };
        let already = BUYING_SLOTS.clone().any(|index| {
            inventory.trade_items[index].as_ref().is_some_and(|trade| {
                trade.stock > 0
                    && stack_equals(
                        assets,
                        &saved_stack_to_proto(&resolved.stack),
                        &saved_stack_to_proto(&trade.stack),
                        &ignored_for_duplicates,
                    )
            })
        });
        if !already {
            new_buy.push(item.clone());
        }
    }

    let mut new_sell = Vec::new();
    for item in &selling {
        if new_sell.len() >= selling_quantity {
            break;
        }
        let Some(resolved) = resolve_item(assets, item, rng) else {
            continue;
        };
        let already = SELLING_SLOTS.clone().any(|index| {
            inventory.trade_items[index].as_ref().is_some_and(|trade| {
                trade.stock > 0
                    && stack_equals(
                        assets,
                        &saved_stack_to_proto(&resolved.stack),
                        &saved_stack_to_proto(&trade.stack),
                        &ignored_for_duplicates,
                    )
            })
        });
        if !already {
            new_sell.push(item.clone());
        }
    }

    replace_trade_items(
        &mut new_buy,
        inventory,
        BUYING_SLOTS.start,
        buying_quantity,
        refresh_chance,
        assets,
        rng,
        Direction::Buy,
        allow_locator_maps,
    );
    replace_trade_items(
        &mut new_sell,
        inventory,
        SELLING_SLOTS.start,
        selling_quantity,
        refresh_chance,
        assets,
        rng,
        Direction::Sell,
        allow_locator_maps,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Buy,
    Sell,
}

#[allow(clippy::too_many_arguments)]
fn replace_trade_items(
    new_items: &mut Vec<TradeItem>,
    inventory: &mut SavedTraderInventory,
    slot_offset: usize,
    quantity: usize,
    refresh_chance: f32,
    assets: &AssetRegistry,
    rng: &mut Rng,
    direction: Direction,
    allow_locator_maps: bool,
) {
    let mut refreshed = Vec::new();
    let mut i = 0usize;
    while i < quantity {
        if rng.next_double() > refresh_chance as f64 {
            i += 1;
            continue;
        }
        let Some(item) = new_items.pop() else {
            break;
        };
        if is_itradeable_collectible(assets, item.item_class, &item.code)
            && (!allow_locator_maps || !should_trade(assets, item.item_class, &item.code))
        {
            continue;
        }
        let Some(resolved) = resolve_item(assets, &item, rng) else {
            i += 1;
            continue;
        };
        let duplicate = (0..quantity)
            .take(16)
            .map(|index| slot_offset + index)
            .find(|index| {
                inventory.trade_items[*index]
                    .as_ref()
                    .is_some_and(|trade| trade.stock == 0)
                    && inventory.slots[*index].as_ref().is_some_and(|stack| {
                        stack_equals(
                            assets,
                            &saved_stack_to_proto(stack),
                            &saved_stack_to_proto(&resolved.stack),
                            IGNORED_STACK_ATTRIBUTES,
                        )
                    })
            });
        let slot = if let Some(slot) = duplicate {
            refreshed.push(slot);
            slot
        } else {
            let mut slot = slot_offset + i;
            while refreshed.contains(&slot) && slot < slot_offset + quantity {
                slot += 1;
            }
            if slot >= slot_offset + quantity {
                break;
            }
            refreshed.push(slot);
            slot
        };
        if resolved.stock > 0 {
            inventory.slots[slot] = Some(resolved.stack.clone());
            inventory.trade_items[slot] = Some(resolved);
        }
        let _ = direction;
        i += 1;
    }
}

fn shuffle<T>(items: &mut [T], rng: &mut Rng) {
    let mut n = items.len();
    while n > 1 {
        let k = rng.next_int(n as i32) as usize;
        n -= 1;
        items.swap(n, k);
    }
}

fn is_itradeable_collectible(assets: &AssetRegistry, class: i32, code: &str) -> bool {
    let Some(id) = (if class == 0 {
        assets.block_by_code(code).and_then(|block| block.block_id)
    } else {
        assets.item_by_code(code).and_then(|item| item.item_id)
    }) else {
        return false;
    };
    item_attributes_json(assets, class, id)
        .and_then(|value| value.get("locatorProps").cloned())
        .is_some()
}

fn should_trade(_assets: &AssetRegistry, _class: i32, _code: &str) -> bool {
    // The buyer-side stock check in `handle_trader_transaction` asks the
    // structure locator for a fresh location and fails the trade when none is
    // available. Official-save worlds can therefore offer the map; flat worlds
    // pass `allow_locator_maps=false` and skip it entirely.
    true
}

/// `ItemLocatorMap`'s `locatorProps.schematiccode`, if this stack is one.
pub fn locator_code(assets: &AssetRegistry, stack: &proto::ItemStack) -> Option<String> {
    let class = stack.item_class.unwrap_or(1);
    let id = stack.item_id.unwrap_or(0);
    item_attributes_json(assets, class, id)?
        .get("locatorProps")?
        .get("schematiccode")?
        .as_str()
        .map(str::to_string)
}

fn item_attributes_json(assets: &AssetRegistry, class: i32, id: i32) -> Option<Value> {
    let raw = if class == 0 {
        assets.block(id)?.attributes.clone()?
    } else {
        assets.item(id)?.attributes.clone()?
    };
    serde_json::from_str(&raw).ok()
}

/// Create a fresh trader inventory, including the money slot.
pub fn create_initial_inventory(
    assets: &AssetRegistry,
    def: &MobDefinition,
    rng: &mut Rng,
    allow_locator_maps: bool,
) -> Option<SavedTraderInventory> {
    let properties = trade_properties(def)?;
    let mut inventory = SavedTraderInventory::new_empty();
    refresh_inventory(
        &properties,
        &mut inventory,
        1.1,
        assets,
        rng,
        allow_locator_maps,
    );
    let mut money = properties.money;
    let units = money.next_float(1.0, rng) as i32;
    give_to_trader(assets, &mut inventory, units);
    Some(inventory)
}

/// `InventoryTrader.GetTraderAssets`.
pub fn trader_assets(assets: &AssetRegistry, inventory: &SavedTraderInventory) -> i32 {
    inventory.slots[MONEY_SLOT]
        .as_ref()
        .map(|stack| currency_value(assets, &saved_stack_to_proto(stack)) * stack.stack_size)
        .unwrap_or(0)
}

/// `InventoryTrader.CurrencyValuePerItem`.
pub fn currency_value(assets: &AssetRegistry, stack: &proto::ItemStack) -> i32 {
    let class = stack.item_class.unwrap_or(1);
    let id = stack.item_id.unwrap_or(0);
    let Some(value) = item_attributes_json(assets, class, id) else {
        return 0;
    };
    value
        .get("currency")
        .and_then(|currency| currency.get("value"))
        .and_then(Value::as_i64)
        .unwrap_or(0) as i32
}

pub fn gear_item_id(assets: &AssetRegistry) -> Option<i32> {
    assets.item_by_code("gear-rusty")?.item_id
}

pub fn gear_stack(assets: &AssetRegistry, units: i32) -> Option<proto::ItemStack> {
    Some(proto::ItemStack {
        item_class: Some(1),
        item_id: Some(gear_item_id(assets)?),
        stack_size: Some(units.max(0)),
        attributes: None,
    })
}

pub fn give_to_trader(assets: &AssetRegistry, inventory: &mut SavedTraderInventory, units: i32) {
    if units == 0 {
        return;
    }
    if let Some(existing) = &mut inventory.slots[MONEY_SLOT] {
        existing.stack_size += units;
        if existing.stack_size <= 0 {
            inventory.slots[MONEY_SLOT] = None;
        }
        return;
    }
    if units > 0 {
        if let Some(stack) = gear_stack(assets, units) {
            inventory.slots[MONEY_SLOT] = Some(proto_to_saved(&stack));
        }
    }
}

pub fn deduct_from_trader(inventory: &mut SavedTraderInventory, units: i32) {
    if let Some(stack) = &mut inventory.slots[MONEY_SLOT] {
        stack.stack_size -= units;
        if stack.stack_size <= 0 {
            inventory.slots[MONEY_SLOT] = None;
        }
    }
}

/// `InventoryTrader.GetTotalCost`: price × batch count in the buying cart.
pub fn total_cost(inventory: &SavedTraderInventory, assets: &AssetRegistry) -> i32 {
    let mut total = 0;
    for index in BUYING_CART_SLOTS {
        let (Some(stack), Some(trade)) = (&inventory.slots[index], &inventory.trade_items[index])
        else {
            continue;
        };
        let batch = trade.stack.stack_size.max(1);
        let count = stack.stack_size / batch;
        let _ = assets;
        total += trade.price * count;
    }
    total
}

/// `InventoryTrader.GetTotalGain`: price × batch count in the selling cart.
pub fn total_gain(inventory: &SavedTraderInventory, assets: &AssetRegistry) -> i32 {
    let mut total = 0;
    for index in SELLING_CART_SLOTS {
        let Some(stack) = &inventory.slots[index] else {
            continue;
        };
        let proto = saved_stack_to_proto(stack);
        let Some(trade) = buying_conditions_slot(inventory, assets, &proto) else {
            continue;
        };
        let batch = trade.stack.stack_size.max(1);
        total += trade.price * (stack.stack_size / batch);
    }
    total
}

/// `InventoryTrader.GetBuyingConditionsSlot`, returning the slot index.
pub fn buying_conditions_index(
    inventory: &SavedTraderInventory,
    assets: &AssetRegistry,
    for_stack: &proto::ItemStack,
) -> Option<usize> {
    for index in BUYING_SLOTS {
        let (Some(stack), Some(trade)) = (&inventory.slots[index], &inventory.trade_items[index])
        else {
            continue;
        };
        let stack = saved_stack_to_proto(stack);
        let mut ignored: Vec<&str> = IGNORED_STACK_ATTRIBUTES.iter().copied().collect();
        ignored.push("backpack");
        ignored.push("condition");
        let custom = trade.attributes_to_ignore.as_deref().unwrap_or("");
        let custom_parts: Vec<&str> = custom
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        ignored.extend(custom_parts);
        if (stack_equals(assets, &stack, for_stack, &ignored)
            || stack_satisfies(assets, &stack, for_stack))
            && is_reasonably_fresh(assets, for_stack)
        {
            return Some(index);
        }
    }
    None
}

/// `InventoryTrader.GetBuyingConditionsSlot`.
pub fn buying_conditions_slot<'a>(
    inventory: &'a SavedTraderInventory,
    assets: &AssetRegistry,
    for_stack: &proto::ItemStack,
) -> Option<&'a SavedTradeItem> {
    let index = buying_conditions_index(inventory, assets, for_stack)?;
    inventory.trade_items[index].as_ref()
}

/// `InventoryTrader.IsTraderInterestedIn`.
pub fn is_trader_interested_in(
    inventory: &SavedTraderInventory,
    assets: &AssetRegistry,
    stack: &proto::ItemStack,
) -> bool {
    buying_conditions_slot(inventory, assets, stack).is_some()
}

/// `CollectibleObject.IsReasonablyFresh`.
pub fn is_reasonably_fresh(assets: &AssetRegistry, stack: &proto::ItemStack) -> bool {
    let tree = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok().map(|(tree, _)| tree))
        .unwrap_or_default();
    let durability = tree
        .iter()
        .find(|(key, _)| key == "durability")
        .and_then(|(_, value)| match value {
            Attr::Int(value) => Some(*value),
            _ => None,
        });
    let max_durability = match stack.item_class {
        Some(0) => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.durability),
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.durability),
    }
    .unwrap_or(0);
    if max_durability > 1 {
        let remaining = durability.unwrap_or(max_durability);
        if remaining as f32 / (max_durability as f32) < 0.95 {
            return false;
        }
    } else if durability.is_some_and(|durability| durability <= 0) {
        return false;
    }
    let Some((_, Attr::Tree(transition))) = tree.iter().find(|(key, _)| key == "transitionstate")
    else {
        return true;
    };
    let fresh = transition
        .iter()
        .find(|(key, _)| key == "freshHours")
        .and_then(|(_, value)| match value {
            Attr::FloatArray(values) => Some(values.clone()),
            _ => None,
        });
    let transitioned = transition
        .iter()
        .find(|(key, _)| key == "transitionedHours")
        .and_then(|(_, value)| match value {
            Attr::FloatArray(values) => Some(values.clone()),
            _ => None,
        });
    let (Some(fresh), Some(transitioned)) = (fresh, transitioned) else {
        return true;
    };
    // `EnumTransitionType.Perish == 0`; the arrays are parallel. A stack is
    // reasonably fresh while the perish transition has used less than half of
    // its fresh window.
    for (index, fresh_hours) in fresh.iter().enumerate() {
        if let Some(transitioned_hours) = transitioned.get(index) {
            if *transitioned_hours > fresh_hours / 2.0 {
                return false;
            }
        }
    }
    true
}

/// Vanilla `ItemStack.Equals` on the IDs and attribute trees.
pub fn stack_equals(
    _assets: &AssetRegistry,
    left: &proto::ItemStack,
    right: &proto::ItemStack,
    ignore_attributes: &[&str],
) -> bool {
    if left.item_class.unwrap_or(0) != right.item_class.unwrap_or(0)
        || left.item_id.unwrap_or(0) != right.item_id.unwrap_or(0)
    {
        return false;
    }
    let left_tree = decode_attributes(left, ignore_attributes);
    let right_tree = decode_attributes(right, ignore_attributes);
    tree_equals(&left_tree, &right_tree)
}

/// Vanilla `ItemStack.Satisfies`: every attribute on the trade stack must be
/// present on the player stack.
pub fn stack_satisfies(
    _assets: &AssetRegistry,
    trade: &proto::ItemStack,
    player: &proto::ItemStack,
) -> bool {
    if trade.item_class.unwrap_or(0) != player.item_class.unwrap_or(0)
        || trade.item_id.unwrap_or(0) != player.item_id.unwrap_or(0)
    {
        return false;
    }
    tree_satisfies(
        &decode_attributes(trade, &[]),
        &decode_attributes(player, &[]),
    )
}

fn decode_attributes(stack: &proto::ItemStack, ignore: &[&str]) -> Tree {
    let mut tree = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok().map(|(tree, _)| tree))
        .unwrap_or_default();
    if !ignore.is_empty() {
        tree.retain(|(key, _)| !ignore.iter().any(|ignored| ignored == key));
    }
    tree
}

fn tree_equals(left: &Tree, right: &Tree) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().all(|(key, value)| {
        right
            .iter()
            .find(|(other, _)| other == key)
            .is_some_and(|(_, other)| attr_equals(value, other))
    })
}

fn tree_satisfies(subset: &Tree, superset: &Tree) -> bool {
    subset.iter().all(|(key, value)| {
        superset
            .iter()
            .find(|(other, _)| other == key)
            .is_some_and(|(_, other)| attr_satisfies(value, other))
    })
}

fn attr_equals(left: &Attr, right: &Attr) -> bool {
    match (left, right) {
        (Attr::Tree(left), Attr::Tree(right)) => tree_equals(left, right),
        (Attr::TreeArray(left), Attr::TreeArray(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| tree_equals(left, right))
        }
        _ => left == right,
    }
}

fn attr_satisfies(subset: &Attr, superset: &Attr) -> bool {
    match (subset, superset) {
        (Attr::Tree(subset), Attr::Tree(superset)) => tree_satisfies(subset, superset),
        (Attr::TreeArray(subset), Attr::TreeArray(superset)) => subset
            .iter()
            .all(|value| superset.iter().any(|other| tree_satisfies(value, other))),
        _ => subset == superset,
    }
}

/// One batch size in a trade slot; 1 for non-trade slots.
pub fn batch_size(inventory: &SavedTraderInventory, slot: usize) -> i32 {
    inventory
        .trade_items
        .get(slot)
        .and_then(Option::as_ref)
        .map(|trade| trade.stack.stack_size.max(1))
        .unwrap_or(1)
}

/// Add one batch from a selling slot to the buying cart.
pub fn add_to_buying_cart(
    inventory: &mut SavedTraderInventory,
    assets: &AssetRegistry,
    slot: usize,
) {
    let Some(trade) = inventory.trade_items[slot].clone() else {
        return;
    };
    let Some(selling_stack) = inventory.slots[slot].clone() else {
        return;
    };
    let max = max_stack_size(assets, &saved_stack_to_proto(&selling_stack));
    // Try to merge an existing batch stack first.
    for index in BUYING_CART_SLOTS {
        let Some(existing) = &mut inventory.slots[index] else {
            continue;
        };
        if stack_equals(
            assets,
            &saved_stack_to_proto(existing),
            &saved_stack_to_proto(&selling_stack),
            &[],
        ) && existing.stack_size + trade.stack.stack_size <= max
        {
            existing.stack_size += trade.stack.stack_size;
            if let Some(cart_trade) = &mut inventory.trade_items[index] {
                *cart_trade = trade;
            }
            return;
        }
    }
    for index in BUYING_CART_SLOTS {
        if inventory.slots[index].is_some() {
            continue;
        }
        inventory.slots[index] = Some(selling_stack);
        inventory.trade_items[index] = Some(trade);
        return;
    }
}

pub fn max_stack_size(assets: &AssetRegistry, stack: &proto::ItemStack) -> i32 {
    let size = match stack.item_class {
        Some(0) => assets
            .block(stack.item_id.unwrap_or(0))
            .and_then(|block| block.max_stack_size),
        _ => assets
            .item(stack.item_id.unwrap_or(0))
            .and_then(|item| item.max_stack_size),
    };
    size.unwrap_or(64).max(1)
}

/// `InventoryTrader.Close`: clear the buying cart and drop the selling cart
/// at the trader's position.
pub fn close_carts(inventory: &mut SavedTraderInventory) -> Vec<proto::ItemStack> {
    for index in BUYING_CART_SLOTS {
        inventory.slots[index] = None;
        inventory.trade_items[index] = None;
    }
    let mut dropped = Vec::new();
    for index in SELLING_CART_SLOTS {
        if let Some(stack) = inventory.slots[index].take() {
            dropped.push(saved_stack_to_proto(&stack));
        }
        inventory.trade_items[index] = None;
    }
    dropped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_trade_list_and_prices() {
        let text = r#"{
            money: { avg: 30, var: 6 },
            selling: {
                maxItems: 2,
                list: [
                    { code: "feather", type: "item", stacksize: 8,
                      price: { avg: 2, var: 0.5 }, stock: { avg: 8, var: 2 } },
                    { code: "clutter", type: "block", stacksize: 1,
                      attributes: { type: "tobias-lantern" },
                      price: { avg: 14, var: 3.5 }, stock: { avg: 1, var: 0.25 } }
                ]
            }
        }"#;
        let parsed = parse_trade_properties(text).expect("parse");
        assert_eq!(parsed.money.avg, 30.0);
        assert_eq!(parsed.selling.max_items, 2);
        assert_eq!(parsed.selling.items.len(), 2);
        assert_eq!(parsed.selling.items[0].stack_size, 8);
        assert_eq!(parsed.selling.items[1].item_class, 0);
        assert_eq!(
            parsed.selling.items[1].attributes[0],
            ("type".to_string(), Attr::Str("tobias-lantern".to_string()))
        );
    }

    #[test]
    fn ignores_global_stack_attributes() {
        let assets = test_assets();
        let mut left = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(1830),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&vec![
                ("temperature".to_string(), Attr::Tree(vec![])),
                ("durability".to_string(), Attr::Int(12)),
            ])),
        };
        let right = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(1830),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&vec![(
                "durability".to_string(),
                Attr::Int(12),
            )])),
        };
        assert!(stack_equals(
            &assets,
            &left,
            &right,
            IGNORED_STACK_ATTRIBUTES
        ));
        left.item_id = Some(1831);
        assert!(!stack_equals(&assets, &left, &right, &[]));
    }

    #[test]
    fn refreshes_a_real_trader_list() {
        let Some(assets) = ["../../data/serverassets.frame", "data/serverassets.frame"]
            .iter()
            .find_map(|path| AssetRegistry::load(std::path::Path::new(path)).ok())
        else {
            return;
        };
        let text = read_trade_file("config/tradelists/trader-commodities")
            .expect("checkout includes data/tradelists");
        let properties = parse_trade_properties(&text).expect("trader list");
        let mut inventory = SavedTraderInventory::new_empty();
        let mut rng = Rng::new(7);
        refresh_inventory(&properties, &mut inventory, 1.1, &assets, &mut rng, false);
        let stocked = inventory
            .trade_items
            .iter()
            .enumerate()
            .filter(|(index, trade)| {
                (SELLING_SLOTS.contains(index) || BUYING_SLOTS.contains(index))
                    && trade.as_ref().is_some_and(|trade| trade.stock > 0)
            })
            .count();
        assert!(stocked > 0, "trader should have buy/sell stock");
        for (index, trade) in inventory.trade_items.iter().enumerate() {
            let Some(trade) = trade else { continue };
            assert!(trade.price >= 1, "slot {index} price");
            assert!(trade.stack.stack_size >= 1, "slot {index} batch");
            if SELLING_SLOTS.contains(&index) {
                assert!(inventory.slots[index].is_some(), "selling slot {index}");
            }
        }
        give_to_trader(&assets, &mut inventory, 30);
        assert_eq!(trader_assets(&assets, &inventory), 30);
        deduct_from_trader(&mut inventory, 5);
        assert_eq!(trader_assets(&assets, &inventory), 25);
    }

    #[test]
    fn buying_and_selling_carts_use_batch_prices() {
        let Some(assets) = ["../../data/serverassets.frame", "data/serverassets.frame"]
            .iter()
            .find_map(|path| AssetRegistry::load(std::path::Path::new(path)).ok())
        else {
            return;
        };
        let text = read_trade_file("config/tradelists/trader-commodities").expect("trader list");
        let properties = parse_trade_properties(&text).expect("parse");
        let mut inventory = SavedTraderInventory::new_empty();
        let mut rng = Rng::new(11);
        refresh_inventory(&properties, &mut inventory, 1.1, &assets, &mut rng, false);
        let selling_index = SELLING_SLOTS
            .clone()
            .find(|index| inventory.trade_items[*index].is_some())
            .expect("stocked selling slot");
        let price = inventory.trade_items[selling_index].as_ref().unwrap().price;
        add_to_buying_cart(&mut inventory, &assets, selling_index);
        assert_eq!(total_cost(&inventory, &assets), price);
        add_to_buying_cart(&mut inventory, &assets, selling_index);
        assert_eq!(total_cost(&inventory, &assets), price * 2);
        assert_eq!(inventory.slots[BUYING_CART_SLOTS.start].is_some(), true);

        let buying_index = BUYING_SLOTS
            .clone()
            .find(|index| inventory.trade_items[*index].is_some())
            .expect("stocked buying slot");
        let buying_trade = inventory.trade_items[buying_index].clone().unwrap();
        inventory.slots[SELLING_CART_SLOTS.start] = Some(buying_trade.stack);
        assert_eq!(total_gain(&inventory, &assets), buying_trade.price);

        let dropped = close_carts(&mut inventory);
        assert_eq!(dropped.len(), 1);
        assert!(inventory.slots[BUYING_CART_SLOTS.start].is_none());
        assert!(inventory.slots[SELLING_CART_SLOTS.start].is_none());
    }

    #[test]
    fn locator_map_attributes_resolve_schematic_code() {
        let Some(assets) = ["../../data/serverassets.frame", "data/serverassets.frame"]
            .iter()
            .find_map(|path| AssetRegistry::load(std::path::Path::new(path)).ok())
        else {
            return;
        };
        let Some(item) = assets.item_by_code("locatormap-treasures") else {
            return;
        };
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: item.item_id,
            stack_size: Some(1),
            attributes: None,
        };
        assert_eq!(
            locator_code(&assets, &stack).as_deref(),
            Some("buriedtreasurechest")
        );
    }

    #[test]
    fn satisfies_ignores_extra_player_attributes() {
        let assets = test_assets();
        let trade = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(1830),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&vec![(
                "type".to_string(),
                Attr::Str("lantern".to_string()),
            )])),
        };
        let player = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(1830),
            stack_size: Some(1),
            attributes: Some(treeattr::encode(&vec![
                ("type".to_string(), Attr::Str("lantern".to_string())),
                ("durability".to_string(), Attr::Int(12)),
            ])),
        };
        assert!(stack_satisfies(&assets, &trade, &player));
    }

    fn test_assets() -> AssetRegistry {
        for path in [
            "../../data/minimal-assets.frame",
            "data/minimal-assets.frame",
        ] {
            if let Ok(assets) = AssetRegistry::load(std::path::Path::new(path)) {
                return assets;
            }
        }
        AssetRegistry::from_assets(proto::ServerAssets::default())
    }
}
