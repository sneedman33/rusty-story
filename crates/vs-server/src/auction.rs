//! Vanilla 1.22.7 auction house (`ModSystemAuction`).
//!
//! The client protocol is protobuf-net with implicit public field numbers.
//! `AuctionActionPacket` is decoded here; `AuctionlistPacket`,
//! `AuctionActionResponsePacket` and `DebtPacket` are encoded manually. The
//! official `auctionsData` `SaveGame.StoreData` blob is also read and written
//! byte-compatibly.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, RwLock};

use serde::{Deserialize, Serialize};
use vs_proto as proto;

use crate::treeattr::{self, Attr};

pub const AUCTION_CHANNEL: i32 = 12;
pub const LIST_MESSAGE: i32 = 1;
pub const RESPONSE_MESSAGE: i32 = 2;
pub const DEBT_MESSAGE: i32 = 3;

pub const PRICE_MAX: i32 = 10_000;
pub const DURATION_WEEKS_MIN: i32 = 5;
pub const DURATION_WEEKS_MAX: i32 = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuctionAction {
    EnterAuctionHouse = 0,
    LeaveAuctionHouse = 1,
    PurchaseAuction = 2,
    RetrieveAuction = 3,
    PlaceAuction = 4,
}

impl AuctionAction {
    pub fn from_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::EnterAuctionHouse),
            1 => Some(Self::LeaveAuctionHouse),
            2 => Some(Self::PurchaseAuction),
            3 => Some(Self::RetrieveAuction),
            4 => Some(Self::PlaceAuction),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AuctionConfig {
    pub enabled: bool,
    pub delivery_price_mul: f32,
    pub duration_weeks_mul: i32,
    pub sales_cut_rate: f32,
    pub max_auctions_per_player: usize,
}

impl Default for AuctionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            delivery_price_mul: 1.0,
            duration_weeks_mul: 5,
            sales_cut_rate: 0.1,
            max_auctions_per_player: 100,
        }
    }
}

impl AuctionConfig {
    /// `ModSystemAuction.loadPricingConfig` reads these from the world config
    /// tree (`camelCase` keys). The official 1.22.7 default world config only
    /// contains `auctionHouse`, so the others normally stay at their defaults.
    pub fn from_world_config(bytes: &[u8]) -> Self {
        let Ok((tree, _)) = treeattr::decode(bytes) else {
            return Self::default();
        };
        let bool_at = |key: &str| {
            tree.iter().find_map(|(name, value)| {
                (name == key).then(|| match value {
                    Attr::Bool(value) => *value,
                    Attr::Int(value) => *value != 0,
                    _ => false,
                })
            })
        };
        let number_at = |key: &str| {
            tree.iter().find_map(|(name, value)| {
                (name == key).then(|| match value {
                    Attr::Float(value) => *value as f64,
                    Attr::Double(value) => *value,
                    Attr::Int(value) => *value as f64,
                    _ => 0.0,
                })
            })
        };
        Self {
            enabled: bool_at("auctionHouse").unwrap_or(true),
            delivery_price_mul: number_at("auctionHouseDeliveryPriceMul").unwrap_or(1.0) as f32,
            duration_weeks_mul: number_at("auctionHouseDurationWeeksMul").unwrap_or(5.0) as i32,
            sales_cut_rate: number_at("auctionHouseSalesCutRate").unwrap_or(0.1) as f32,
            max_auctions_per_player: number_at("maxAuctionsPerPlayer").unwrap_or(100.0).max(1.0)
                as usize,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuctionData {
    pub auctions: Vec<SavedAuction>,
    pub next_auction_id: i64,
    pub debt_to_trader_by_player: HashMap<String, f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedAuction {
    pub auction_id: i64,
    /// Raw `ItemStack.ToBytes` payload stored in `Auction.ItemStackSerialized`.
    pub item_stack_bytes: Vec<u8>,
    #[serde(skip)]
    pub item_stack: Option<proto::ItemStack>,
    pub price: i32,
    pub trader_cut: i32,
    pub posted_total_hours: f64,
    pub expire_total_hours: f64,
    pub src_auctioneer_entity_pos: [f64; 3],
    pub src_auctioneer_entity_id: i64,
    pub seller_uid: Option<String>,
    pub seller_name: Option<String>,
    pub seller_entity_id: i64,
    pub buyer_uid: Option<String>,
    pub buyer_name: Option<String>,
    pub retrievable_total_hours: f64,
    pub dst_auctioneer_entity_pos: [f64; 3],
    pub dst_auctioneer_entity_id: i64,
    pub state: i32,
    pub money_collected: bool,
    pub with_delivery: bool,
}

impl Default for SavedAuction {
    fn default() -> Self {
        Self {
            auction_id: 0,
            item_stack_bytes: Vec::new(),
            item_stack: None,
            price: 0,
            trader_cut: 0,
            posted_total_hours: 0.0,
            expire_total_hours: 0.0,
            src_auctioneer_entity_pos: [0.0; 3],
            src_auctioneer_entity_id: 0,
            seller_uid: None,
            seller_name: None,
            seller_entity_id: 0,
            buyer_uid: None,
            buyer_name: None,
            retrievable_total_hours: 0.0,
            dst_auctioneer_entity_pos: [0.0; 3],
            dst_auctioneer_entity_id: 0,
            state: 0,
            money_collected: false,
            with_delivery: false,
        }
    }
}

pub const STATE_ACTIVE: i32 = 0;
pub const STATE_SOLD: i32 = 1;
pub const STATE_SOLD_RETRIEVED: i32 = 2;
pub const STATE_EXPIRED: i32 = 3;

#[derive(Debug, Clone)]
pub struct AuctionActionPacket {
    pub action: AuctionAction,
    pub auction_id: i64,
    pub at_auctioneer_entity_id: i64,
    pub duration_weeks: i32,
    pub price: i32,
    pub with_delivery: bool,
}

#[derive(Debug, Clone)]
pub struct PurchaseOutcome {
    pub auction: SavedAuction,
    pub total_cost: i32,
    pub trader_credit: i32,
}

#[derive(Debug, Clone)]
pub struct RetrieveOutcome {
    pub item_stack: Option<proto::ItemStack>,
    pub gears: Option<i32>,
    pub updated: Option<SavedAuction>,
    pub removed: Option<i64>,
}

pub struct AuctionSystem {
    data: RwLock<AuctionData>,
    /// `createAuctionSlotByPlayer`: one temporary slot per player while the
    /// auction house GUI is open. It is dropped on close/disconnect.
    slots: Mutex<HashMap<String, Option<proto::ItemStack>>>,
    /// Players with an open auction-house GUI; used for list broadcasts.
    open_players: Mutex<HashSet<String>>,
    pub config: AuctionConfig,
}

impl AuctionSystem {
    pub fn new(saved: Option<&[u8]>, config: AuctionConfig) -> Self {
        let data = saved.map(decode_auctions_data).unwrap_or_default();
        Self {
            data: RwLock::new(data),
            slots: Mutex::new(HashMap::new()),
            open_players: Mutex::new(HashSet::new()),
            config,
        }
    }

    pub fn remap_to_server(&self, official: &crate::official::OfficialWorld) {
        let mut data = self.data.write().expect("auction data lock");
        for auction in &mut data.auctions {
            remap_auction_item(auction, official, false);
        }
    }

    pub fn encode_for_save(&self, official: &crate::official::OfficialWorld) -> Vec<u8> {
        let mut data = self.data.read().expect("auction data lock").clone();
        for auction in &mut data.auctions {
            remap_auction_item(auction, official, true);
        }
        encode_auctions_data(&data)
    }

    pub fn data_clone(&self) -> AuctionData {
        self.data.read().expect("auction data lock").clone()
    }

    pub fn restore_data(&self, mut data: AuctionData) {
        if data.next_auction_id == 0 {
            data.next_auction_id = data
                .auctions
                .iter()
                .map(|auction| auction.auction_id)
                .max()
                .unwrap_or(0);
        }
        *self.data.write().expect("auction data lock") = data;
    }

    pub fn all(&self) -> Vec<SavedAuction> {
        self.data
            .read()
            .expect("auction data lock")
            .auctions
            .clone()
    }

    pub fn debt(&self, uid: &str) -> f32 {
        self.data
            .read()
            .expect("auction data lock")
            .debt_to_trader_by_player
            .get(uid)
            .copied()
            .unwrap_or(0.0)
    }

    pub fn enter(&self, uid: &str) {
        self.slots
            .lock()
            .expect("auction slot lock")
            .entry(uid.to_string())
            .or_insert(None);
        self.open_players
            .lock()
            .expect("auction open lock")
            .insert(uid.to_string());
    }

    pub fn leave(&self, uid: &str) -> Option<proto::ItemStack> {
        self.open_players
            .lock()
            .expect("auction open lock")
            .remove(uid);
        self.slots
            .lock()
            .expect("auction slot lock")
            .remove(uid)
            .flatten()
    }

    #[allow(dead_code)]
    pub fn is_open(&self, uid: &str) -> bool {
        self.open_players
            .lock()
            .expect("auction open lock")
            .contains(uid)
    }

    pub fn open_players(&self) -> Vec<String> {
        self.open_players
            .lock()
            .expect("auction open lock")
            .iter()
            .cloned()
            .collect()
    }

    pub fn slot(&self, uid: &str) -> Option<proto::ItemStack> {
        self.slots
            .lock()
            .expect("auction slot lock")
            .get(uid)
            .cloned()
            .flatten()
    }

    pub fn take_slot(&self, uid: &str) -> Option<proto::ItemStack> {
        self.slots
            .lock()
            .expect("auction slot lock")
            .get_mut(uid)
            .and_then(Option::take)
    }

    pub fn set_slot(&self, uid: &str, stack: Option<proto::ItemStack>) {
        let mut slots = self.slots.lock().expect("auction slot lock");
        let slot = slots.entry(uid.to_string()).or_insert(None);
        *slot = stack
            .filter(|stack| stack.item_id.unwrap_or(0) > 0 && stack.stack_size.unwrap_or(0) > 0);
    }

    /// Number of active/expired auctions the player sells plus sold auctions
    /// they bought (`GetAuctionsForLimitFrom`).
    pub fn auctions_for_player(&self, uid: &str) -> usize {
        self.data
            .read()
            .expect("auction data lock")
            .auctions
            .iter()
            .filter(|auction| {
                auction.seller_uid.as_deref() == Some(uid) && auction.state != STATE_SOLD
                    || auction.state == STATE_SOLD && auction.buyer_uid.as_deref() == Some(uid)
            })
            .count()
    }

    pub fn delivery_costs_by_distance(&self, source: [f64; 3], destination: [f64; 3]) -> i32 {
        let distance = ((source[0] - destination[0]).powi(2)
            + (source[1] - destination[1]).powi(2)
            + (source[2] - destination[2]).powi(2))
        .sqrt();
        (3.5 * ((distance - 200.0) / 10_000.0 + 1.0).ln()
            * f64::from(self.config.delivery_price_mul))
        .ceil() as i32
    }

    pub fn place(
        &self,
        now_hours: f64,
        seller_uid: &str,
        seller_name: &str,
        seller_entity_id: i64,
        auctioneer_pos: [f64; 3],
        auctioneer_entity_id: i64,
        stack: proto::ItemStack,
        price: i32,
        duration_weeks: i32,
    ) -> Result<(SavedAuction, i32), &'static str> {
        if stack.item_id.unwrap_or(0) <= 0 || stack.stack_size.unwrap_or(0) <= 0 {
            return Err("notenoughitems");
        }
        if self.auctions_for_player(seller_uid) >= self.config.max_auctions_per_player {
            return Err("toomanyauctions");
        }
        if price < 1 {
            return Err("atleast1gear");
        }
        if price > PRICE_MAX {
            return Err("lessthan10000gears");
        }
        let weeks = duration_weeks.clamp(DURATION_WEEKS_MIN, DURATION_WEEKS_MAX);
        let deposit = weeks / self.config.duration_weeks_mul.max(1);
        let mut data = self.data.write().expect("auction data lock");
        let debt = data
            .debt_to_trader_by_player
            .get(seller_uid)
            .copied()
            .unwrap_or(0.0);
        let trader_cut_gears = price as f32 * self.config.sales_cut_rate + debt;
        data.debt_to_trader_by_player.insert(
            seller_uid.to_string(),
            trader_cut_gears - trader_cut_gears.trunc(),
        );
        let id = {
            data.next_auction_id = data.next_auction_id.saturating_add(1).max(1);
            data.next_auction_id
        };
        let auction = SavedAuction {
            auction_id: id,
            item_stack_bytes: item_stack_bytes(&stack),
            item_stack: Some(stack),
            price,
            trader_cut: trader_cut_gears as i32,
            posted_total_hours: now_hours,
            expire_total_hours: now_hours + f64::from(weeks) * 7.0 * 24.0,
            src_auctioneer_entity_pos: auctioneer_pos,
            src_auctioneer_entity_id: auctioneer_entity_id,
            seller_uid: Some(seller_uid.to_string()),
            seller_name: Some(seller_name.to_string()),
            seller_entity_id,
            buyer_uid: None,
            buyer_name: None,
            retrievable_total_hours: 0.0,
            dst_auctioneer_entity_pos: auctioneer_pos,
            dst_auctioneer_entity_id: auctioneer_entity_id,
            state: STATE_ACTIVE,
            money_collected: false,
            with_delivery: false,
        };
        data.auctions.push(auction.clone());
        Ok((auction, deposit))
    }

    pub fn purchase(
        &self,
        now_hours: f64,
        buyer_uid: &str,
        buyer_name: &str,
        player_assets: i32,
        auctioneer_pos: [f64; 3],
        auctioneer_entity_id: i64,
        auction_id: i64,
        with_delivery: bool,
    ) -> Result<PurchaseOutcome, &'static str> {
        let mut data = self.data.write().expect("auction data lock");
        let Some(auction) = data
            .auctions
            .iter_mut()
            .find(|auction| auction.auction_id == auction_id)
        else {
            return Err("nosuchauction");
        };
        if auction.seller_uid.as_deref() == Some(buyer_uid) {
            return Err("ownauction");
        }
        if auction.buyer_name.is_some() || auction.state != STATE_ACTIVE {
            return Err("alreadypurchased");
        }
        let delivery = if with_delivery {
            self.delivery_costs_by_distance(auctioneer_pos, auction.src_auctioneer_entity_pos)
        } else {
            0
        };
        let total_cost = auction.price + delivery;
        if player_assets < total_cost || total_cost < 0 {
            return Err("notenoughgears");
        }
        let trader_credit =
            (auction.price as f32 * self.config.sales_cut_rate + delivery as f32) as i32;
        auction.buyer_name = Some(buyer_name.to_string());
        auction.buyer_uid = Some(buyer_uid.to_string());
        auction.with_delivery = with_delivery;
        auction.retrievable_total_hours = now_hours + 1.0 + f64::from(3 * delivery);
        auction.dst_auctioneer_entity_id = if with_delivery {
            auctioneer_entity_id
        } else {
            auction.src_auctioneer_entity_id
        };
        auction.dst_auctioneer_entity_pos = if with_delivery {
            auctioneer_pos
        } else {
            auction.src_auctioneer_entity_pos
        };
        auction.state = STATE_SOLD;
        Ok(PurchaseOutcome {
            auction: auction.clone(),
            total_cost,
            trader_credit,
        })
    }

    pub fn retrieve(
        &self,
        now_hours: f64,
        req_uid: &str,
        req_pos: [f64; 3],
        at_auctioneer_entity_id: i64,
        auction_id: i64,
    ) -> Result<RetrieveOutcome, &'static str> {
        let mut data = self.data.write().expect("auction data lock");
        let Some(index) = data
            .auctions
            .iter()
            .position(|auction| auction.auction_id == auction_id)
        else {
            return Err("nosuchauction");
        };
        let mut auction = data.auctions[index].clone();
        if auction.buyer_uid.as_deref() == Some(req_uid) {
            if auction.retrievable_total_hours > now_hours {
                return Err("notyetretrievable");
            }
            if auction.state == STATE_SOLD_RETRIEVED {
                return Err("alreadyretrieved");
            }
            if auction.state == STATE_EXPIRED || auction.state == STATE_ACTIVE {
                auction.state = STATE_SOLD;
                auction.retrievable_total_hours = now_hours + 6.0;
                data.auctions[index] = auction.clone();
                return Ok(RetrieveOutcome {
                    item_stack: None,
                    gears: None,
                    updated: Some(auction),
                    removed: None,
                });
            }
            if !auction.with_delivery
                && auction.src_auctioneer_entity_id != at_auctioneer_entity_id
                && distance(auction.src_auctioneer_entity_pos, req_pos) > 100.0
            {
                return Err("wrongtrader");
            }
            auction.state = STATE_SOLD_RETRIEVED;
            let removed = auction.money_collected;
            if removed {
                data.auctions.remove(index);
            } else {
                data.auctions[index] = auction.clone();
            }
            return Ok(RetrieveOutcome {
                item_stack: auction
                    .item_stack
                    .clone()
                    .or_else(|| item_stack_from_bytes(&auction.item_stack_bytes)),
                gears: None,
                updated: (!removed).then_some(auction),
                removed: removed.then_some(auction_id),
            });
        }
        if auction.seller_uid.as_deref() == Some(req_uid) {
            if auction.state == STATE_ACTIVE {
                auction.state = STATE_EXPIRED;
                auction.retrievable_total_hours = now_hours + 6.0;
                data.auctions[index] = auction.clone();
                return Ok(RetrieveOutcome {
                    item_stack: None,
                    gears: None,
                    updated: Some(auction),
                    removed: None,
                });
            }
            if auction.retrievable_total_hours > now_hours {
                return Err("notyetretrievable");
            }
            match auction.state {
                STATE_EXPIRED => {
                    data.auctions.remove(index);
                    Ok(RetrieveOutcome {
                        item_stack: auction
                            .item_stack
                            .clone()
                            .or_else(|| item_stack_from_bytes(&auction.item_stack_bytes)),
                        gears: None,
                        updated: None,
                        removed: Some(auction_id),
                    })
                }
                STATE_SOLD | STATE_SOLD_RETRIEVED => {
                    if auction.money_collected {
                        return Err("moneyalreadycollected");
                    }
                    let removed = auction.state == STATE_SOLD_RETRIEVED;
                    auction.money_collected = true;
                    if removed {
                        data.auctions.remove(index);
                    } else {
                        data.auctions[index] = auction.clone();
                    }
                    Ok(RetrieveOutcome {
                        item_stack: None,
                        gears: Some(auction.price - auction.trader_cut),
                        updated: (!removed).then_some(auction),
                        removed: removed.then_some(auction_id),
                    })
                }
                _ => Err("codingerror"),
            }
        } else {
            Err("notyouritem")
        }
    }

    /// `TickAuctions`: active auctions become expired after their end time.
    pub fn tick(&self, now_hours: f64) -> Vec<SavedAuction> {
        let mut data = self.data.write().expect("auction data lock");
        let mut updated = Vec::new();
        for auction in &mut data.auctions {
            if auction.state == STATE_ACTIVE && auction.expire_total_hours < now_hours {
                auction.state = STATE_EXPIRED;
                updated.push(auction.clone());
            }
        }
        updated
    }
}

fn remap_auction_item(
    auction: &mut SavedAuction,
    official: &crate::official::OfficialWorld,
    to_save: bool,
) {
    let Some(stack) = item_stack_from_bytes(&auction.item_stack_bytes) else {
        return;
    };
    let mut attr = treeattr::ItemStackAttr {
        class: stack.item_class.unwrap_or(1),
        id: stack.item_id.unwrap_or(0),
        size: stack.stack_size.unwrap_or(0),
        attributes: stack
            .attributes
            .as_deref()
            .and_then(|data| treeattr::decode(data).ok().map(|(tree, _)| tree))
            .unwrap_or_default(),
    };
    if to_save {
        official.remap_item_stack_to_save(&mut attr);
    } else {
        official.remap_item_stack_to_server(&mut attr);
    }
    let stack = attr.to_proto();
    auction.item_stack_bytes = item_stack_bytes(&stack);
    auction.item_stack = Some(stack);
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

// ---------------------------------------------------------------------------
// ItemStack.ToBytes / FromBytes (class:int32, id:int32, size:int32, tree).

pub fn item_stack_bytes(stack: &proto::ItemStack) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&stack.item_class.unwrap_or(1).to_le_bytes());
    out.extend_from_slice(&stack.item_id.unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&stack.stack_size.unwrap_or(0).to_le_bytes());
    let tree = stack
        .attributes
        .as_deref()
        .and_then(|data| treeattr::decode(data).ok().map(|(tree, _)| tree))
        .unwrap_or_default();
    out.extend_from_slice(&treeattr::encode(&tree));
    out
}

pub fn item_stack_from_bytes(data: &[u8]) -> Option<proto::ItemStack> {
    if data.len() < 12 {
        return None;
    }
    let class = i32::from_le_bytes(data[0..4].try_into().ok()?);
    let id = i32::from_le_bytes(data[4..8].try_into().ok()?);
    let size = i32::from_le_bytes(data[8..12].try_into().ok()?);
    let attributes = treeattr::decode(&data[12..]).ok().map(|(tree, _)| {
        if tree.is_empty() {
            None
        } else {
            Some(treeattr::encode(&tree))
        }
    })?;
    Some(proto::ItemStack {
        item_class: Some(class),
        item_id: Some(id),
        stack_size: Some(size),
        attributes,
    })
}

// ---------------------------------------------------------------------------
// protobuf-net wire format helpers.

fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn push_tag(out: &mut Vec<u8>, field: u32, wire: u8) {
    push_varint(out, (u64::from(field) << 3) | u64::from(wire));
}

fn push_varint_field(out: &mut Vec<u8>, field: u32, value: i64) {
    push_tag(out, field, 0);
    push_varint(out, value as u64);
}

fn push_bool_field(out: &mut Vec<u8>, field: u32, value: bool) {
    if value {
        push_varint_field(out, field, 1);
    }
}

fn push_bytes_field(out: &mut Vec<u8>, field: u32, value: &[u8]) {
    push_tag(out, field, 2);
    push_varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

fn push_string_field(out: &mut Vec<u8>, field: u32, value: &str) {
    if !value.is_empty() {
        push_bytes_field(out, field, value.as_bytes());
    }
}

fn push_fixed64_field(out: &mut Vec<u8>, field: u32, value: f64) {
    push_tag(out, field, 1);
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_fixed32_field(out: &mut Vec<u8>, field: u32, value: f32) {
    push_tag(out, field, 5);
    out.extend_from_slice(&value.to_le_bytes());
}

fn vec3_message(value: [f64; 3]) -> Vec<u8> {
    let mut message = Vec::new();
    if value[0] != 0.0 {
        push_fixed64_field(&mut message, 1, value[0]);
    }
    if value[1] != 0.0 {
        push_fixed64_field(&mut message, 2, value[1]);
    }
    if value[2] != 0.0 {
        push_fixed64_field(&mut message, 3, value[2]);
    }
    message
}

struct WireReader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> WireReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        let mut shift = 0;
        while self.offset < self.data.len() {
            let byte = self.data[self.offset];
            self.offset += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
            if shift >= 70 {
                return None;
            }
        }
        None
    }

    fn next(&mut self) -> Option<(u32, u8, WireValue<'a>)> {
        if self.offset >= self.data.len() {
            return None;
        }
        let key = self.varint()?;
        let field = (key >> 3) as u32;
        let wire = (key & 7) as u8;
        let value = match wire {
            0 => WireValue::Varint(self.varint()?),
            1 => {
                let bytes = self.data.get(self.offset..self.offset + 8)?;
                self.offset += 8;
                WireValue::Fixed64(u64::from_le_bytes(bytes.try_into().ok()?))
            }
            2 => {
                let len = self.varint()? as usize;
                let bytes = self.data.get(self.offset..self.offset + len)?;
                self.offset += len;
                WireValue::Bytes(bytes)
            }
            5 => {
                let bytes = self.data.get(self.offset..self.offset + 4)?;
                self.offset += 4;
                WireValue::Fixed32(u32::from_le_bytes(bytes.try_into().ok()?))
            }
            _ => return None,
        };
        Some((field, wire, value))
    }
}

enum WireValue<'a> {
    Varint(u64),
    Fixed64(u64),
    Fixed32(u32),
    Bytes(&'a [u8]),
}

fn parse_vec3(data: &[u8]) -> [f64; 3] {
    let mut out = [0.0; 3];
    let mut reader = WireReader::new(data);
    while let Some((field, _, value)) = reader.next() {
        if let WireValue::Fixed64(value) = value {
            if (1..=3).contains(&field) {
                out[field as usize - 1] = f64::from_bits(value);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Public packet codec.

pub fn decode_action(data: &[u8]) -> Option<AuctionActionPacket> {
    let mut packet = AuctionActionPacket {
        action: AuctionAction::EnterAuctionHouse,
        auction_id: 0,
        at_auctioneer_entity_id: 0,
        duration_weeks: 0,
        price: 0,
        with_delivery: false,
    };
    let mut reader = WireReader::new(data);
    while let Some((field, _, value)) = reader.next() {
        match (field, value) {
            (1, WireValue::Varint(value)) => packet.action = AuctionAction::from_i32(value as i32)?,
            (2, WireValue::Varint(value)) => packet.at_auctioneer_entity_id = value as i64,
            (3, WireValue::Varint(value)) => packet.auction_id = value as i64,
            (4, WireValue::Varint(value)) => packet.duration_weeks = value as i32,
            (5, WireValue::Varint(value)) => packet.price = value as i32,
            (6, WireValue::Varint(value)) => packet.with_delivery = value != 0,
            _ => {}
        }
    }
    Some(packet)
}

#[cfg(test)]
pub fn encode_action(packet: &AuctionActionPacket) -> Vec<u8> {
    let mut out = Vec::new();
    if packet.action != AuctionAction::EnterAuctionHouse {
        push_varint_field(&mut out, 1, packet.action as i64);
    }
    if packet.at_auctioneer_entity_id != 0 {
        push_varint_field(&mut out, 2, packet.at_auctioneer_entity_id);
    }
    if packet.auction_id != 0 {
        push_varint_field(&mut out, 3, packet.auction_id);
    }
    if packet.duration_weeks != 0 {
        push_varint_field(&mut out, 4, i64::from(packet.duration_weeks));
    }
    if packet.price != 0 {
        push_varint_field(&mut out, 5, i64::from(packet.price));
    }
    push_bool_field(&mut out, 6, packet.with_delivery);
    out
}

pub fn encode_response(
    action: AuctionAction,
    auction_id: i64,
    at_auctioneer_entity_id: i64,
    error_code: Option<&str>,
    money_received: bool,
    price: i32,
) -> Vec<u8> {
    let mut out = Vec::new();
    if action != AuctionAction::EnterAuctionHouse {
        push_varint_field(&mut out, 1, action as i64);
    }
    if at_auctioneer_entity_id != 0 {
        push_varint_field(&mut out, 2, at_auctioneer_entity_id);
    }
    if auction_id != 0 {
        push_varint_field(&mut out, 3, auction_id);
    }
    if let Some(error_code) = error_code.filter(|code| !code.is_empty()) {
        push_string_field(&mut out, 4, error_code);
    }
    push_bool_field(&mut out, 5, money_received);
    if price != 0 {
        push_varint_field(&mut out, 6, i64::from(price));
    }
    out
}

pub fn encode_debt(debt: f32) -> Vec<u8> {
    let mut out = Vec::new();
    if debt != 0.0 {
        push_fixed32_field(&mut out, 1, debt);
    }
    out
}

pub fn encode_list(
    auctions: Option<&[SavedAuction]>,
    removed: Option<&[i64]>,
    full_update: bool,
    trader_debt: f32,
) -> Vec<u8> {
    let mut out = Vec::new();
    push_bool_field(&mut out, 1, full_update);
    for auction in auctions.unwrap_or(&[]) {
        push_bytes_field(&mut out, 2, &encode_auction(auction));
    }
    if let Some(removed) = removed.filter(|removed| !removed.is_empty()) {
        // protobuf-net writes `long[]` repeated fields unpacked.
        for id in removed {
            push_varint_field(&mut out, 3, *id);
        }
    }
    if trader_debt != 0.0 {
        push_fixed32_field(&mut out, 4, trader_debt);
    }
    out
}

pub fn encode_auction(auction: &SavedAuction) -> Vec<u8> {
    let mut out = Vec::new();
    if auction.auction_id != 0 {
        push_varint_field(&mut out, 1, auction.auction_id);
    }
    if !auction.item_stack_bytes.is_empty() {
        push_bytes_field(&mut out, 2, &auction.item_stack_bytes);
    }
    if auction.price != 0 {
        push_varint_field(&mut out, 3, i64::from(auction.price));
    }
    if auction.trader_cut != 0 {
        push_varint_field(&mut out, 4, i64::from(auction.trader_cut));
    }
    if auction.posted_total_hours != 0.0 {
        push_fixed64_field(&mut out, 5, auction.posted_total_hours);
    }
    if auction.expire_total_hours != 0.0 {
        push_fixed64_field(&mut out, 6, auction.expire_total_hours);
    }
    push_bytes_field(
        &mut out,
        7,
        &vec3_message(auction.src_auctioneer_entity_pos),
    );
    if auction.src_auctioneer_entity_id != 0 {
        push_varint_field(&mut out, 8, auction.src_auctioneer_entity_id);
    }
    if let Some(uid) = &auction.seller_uid {
        push_string_field(&mut out, 9, uid);
    }
    if let Some(name) = &auction.seller_name {
        push_string_field(&mut out, 10, name);
    }
    if auction.seller_entity_id != 0 {
        push_varint_field(&mut out, 11, auction.seller_entity_id);
    }
    if let Some(uid) = &auction.buyer_uid {
        push_string_field(&mut out, 12, uid);
    }
    if let Some(name) = &auction.buyer_name {
        push_string_field(&mut out, 13, name);
    }
    if auction.retrievable_total_hours != 0.0 {
        push_fixed64_field(&mut out, 14, auction.retrievable_total_hours);
    }
    push_bytes_field(
        &mut out,
        15,
        &vec3_message(auction.dst_auctioneer_entity_pos),
    );
    if auction.dst_auctioneer_entity_id != 0 {
        push_varint_field(&mut out, 16, auction.dst_auctioneer_entity_id);
    }
    if auction.state != 0 {
        push_varint_field(&mut out, 17, i64::from(auction.state));
    }
    push_bool_field(&mut out, 18, auction.money_collected);
    push_bool_field(&mut out, 19, auction.with_delivery);
    out
}

pub fn decode_auction(data: &[u8]) -> Option<SavedAuction> {
    let mut auction = SavedAuction::default();
    let mut reader = WireReader::new(data);
    while let Some((field, _, value)) = reader.next() {
        match (field, value) {
            (1, WireValue::Varint(value)) => auction.auction_id = value as i64,
            (2, WireValue::Bytes(bytes)) => {
                auction.item_stack_bytes = bytes.to_vec();
                auction.item_stack = item_stack_from_bytes(bytes);
            }
            (3, WireValue::Varint(value)) => auction.price = value as i32,
            (4, WireValue::Varint(value)) => auction.trader_cut = value as i32,
            (5, WireValue::Fixed64(value)) => auction.posted_total_hours = f64::from_bits(value),
            (6, WireValue::Fixed64(value)) => auction.expire_total_hours = f64::from_bits(value),
            (7, WireValue::Bytes(bytes)) => auction.src_auctioneer_entity_pos = parse_vec3(bytes),
            (8, WireValue::Varint(value)) => auction.src_auctioneer_entity_id = value as i64,
            (9, WireValue::Bytes(bytes)) => {
                auction.seller_uid = String::from_utf8(bytes.to_vec()).ok()
            }
            (10, WireValue::Bytes(bytes)) => {
                auction.seller_name = String::from_utf8(bytes.to_vec()).ok()
            }
            (11, WireValue::Varint(value)) => auction.seller_entity_id = value as i64,
            (12, WireValue::Bytes(bytes)) => {
                auction.buyer_uid = String::from_utf8(bytes.to_vec()).ok()
            }
            (13, WireValue::Bytes(bytes)) => {
                auction.buyer_name = String::from_utf8(bytes.to_vec()).ok()
            }
            (14, WireValue::Fixed64(value)) => {
                auction.retrievable_total_hours = f64::from_bits(value)
            }
            (15, WireValue::Bytes(bytes)) => auction.dst_auctioneer_entity_pos = parse_vec3(bytes),
            (16, WireValue::Varint(value)) => auction.dst_auctioneer_entity_id = value as i64,
            (17, WireValue::Varint(value)) => auction.state = value as i32,
            (18, WireValue::Varint(value)) => auction.money_collected = value != 0,
            (19, WireValue::Varint(value)) => auction.with_delivery = value != 0,
            _ => {}
        }
    }
    Some(auction)
}

pub fn encode_auctions_data(data: &AuctionData) -> Vec<u8> {
    let mut out = Vec::new();
    for auction in &data.auctions {
        let mut entry = Vec::new();
        push_varint_field(&mut entry, 1, auction.auction_id);
        push_bytes_field(&mut entry, 2, &encode_auction(auction));
        push_bytes_field(&mut out, 1, &entry);
    }
    if data.next_auction_id != 0 {
        push_varint_field(&mut out, 2, data.next_auction_id);
    }
    for (uid, debt) in &data.debt_to_trader_by_player {
        let mut entry = Vec::new();
        push_string_field(&mut entry, 1, uid);
        if *debt != 0.0 {
            push_fixed32_field(&mut entry, 2, *debt);
        }
        push_bytes_field(&mut out, 3, &entry);
    }
    out
}

pub fn decode_auctions_data(data: &[u8]) -> AuctionData {
    let mut out = AuctionData::default();
    let mut reader = WireReader::new(data);
    while let Some((field, _, value)) = reader.next() {
        match (field, value) {
            (1, WireValue::Bytes(bytes)) => {
                let mut entry = WireReader::new(bytes);
                let mut key = 0i64;
                let mut auction = None;
                while let Some((field, _, value)) = entry.next() {
                    match (field, value) {
                        (1, WireValue::Varint(value)) => key = value as i64,
                        (2, WireValue::Bytes(bytes)) => auction = decode_auction(bytes),
                        _ => {}
                    }
                }
                if let Some(mut auction) = auction {
                    if auction.auction_id == 0 {
                        auction.auction_id = key;
                    }
                    out.auctions.push(auction);
                }
            }
            (2, WireValue::Varint(value)) => out.next_auction_id = value as i64,
            (3, WireValue::Bytes(bytes)) => {
                let mut entry = WireReader::new(bytes);
                let mut uid = String::new();
                let mut debt = 0.0f32;
                while let Some((field, _, value)) = entry.next() {
                    match (field, value) {
                        (1, WireValue::Bytes(bytes)) => {
                            uid = String::from_utf8(bytes.to_vec()).unwrap_or_default()
                        }
                        (2, WireValue::Fixed32(value)) => debt = f32::from_bits(value),
                        _ => {}
                    }
                }
                if !uid.is_empty() {
                    out.debt_to_trader_by_player.insert(uid, debt);
                }
            }
            _ => {}
        }
    }
    if out.next_auction_id == 0 {
        out.next_auction_id = out
            .auctions
            .iter()
            .map(|auction| auction.auction_id)
            .max()
            .unwrap_or(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(id: i32) -> proto::ItemStack {
        proto::ItemStack {
            item_class: Some(1),
            item_id: Some(id),
            stack_size: Some(1),
            attributes: None,
        }
    }

    #[test]
    fn decodes_the_vanilla_action_wire_format() {
        // PurchaseAuction, at auctioneer 123, auction 7, 5 weeks, 999 gears,
        // with delivery.
        let bytes = [
            0x08, 0x02, 0x10, 0x7b, 0x18, 0x07, 0x20, 0x05, 0x28, 0xe7, 0x07, 0x30, 0x01,
        ];
        let packet = decode_action(&bytes).expect("action");
        assert_eq!(packet.action, AuctionAction::PurchaseAuction);
        assert_eq!(packet.at_auctioneer_entity_id, 123);
        assert_eq!(packet.auction_id, 7);
        assert_eq!(packet.duration_weeks, 5);
        assert_eq!(packet.price, 999);
        assert!(packet.with_delivery);
        assert_eq!(encode_action(&packet), bytes);
    }

    #[test]
    fn encodes_response_and_debt_like_protobuf_net() {
        let bytes = encode_response(AuctionAction::PurchaseAuction, 7, 123, Some("x"), true, 999);
        assert_eq!(
            bytes,
            [0x08, 0x02, 0x10, 0x7b, 0x18, 0x07, 0x22, 0x01, 0x78, 0x28, 0x01, 0x30, 0xe7, 0x07]
        );
        assert_eq!(encode_debt(0.5), [0x0d, 0x00, 0x00, 0x00, 0x3f]);
        assert_eq!(encode_debt(0.0), Vec::<u8>::new());
    }

    #[test]
    fn encodes_empty_and_removed_auction_lists() {
        assert_eq!(encode_list(None, None, true, 0.0), [0x08, 0x01]);
        assert_eq!(
            encode_list(None, Some(&[9, 10]), false, 0.0),
            [0x18, 0x09, 0x18, 0x0a]
        );
    }

    #[test]
    fn auction_data_round_trips_and_reads_the_vanilla_blob() {
        let mut data = AuctionData {
            next_auction_id: 8,
            ..AuctionData::default()
        };
        data.auctions.push(SavedAuction {
            auction_id: 7,
            item_stack_bytes: item_stack_bytes(&stack(1830)),
            item_stack: Some(stack(1830)),
            price: 999,
            trader_cut: 99,
            posted_total_hours: 1.5,
            expire_total_hours: 2.5,
            src_auctioneer_entity_pos: [1.0, 2.0, 3.0],
            src_auctioneer_entity_id: 123,
            seller_uid: Some("uid".to_string()),
            seller_name: Some("name".to_string()),
            seller_entity_id: 11,
            buyer_uid: Some("b".to_string()),
            buyer_name: Some("bn".to_string()),
            retrievable_total_hours: 3.5,
            dst_auctioneer_entity_pos: [4.0, 5.0, 6.0],
            dst_auctioneer_entity_id: 124,
            state: STATE_ACTIVE,
            money_collected: true,
            with_delivery: false,
        });
        data.debt_to_trader_by_player
            .insert("uid".to_string(), 0.25);
        let bytes = encode_auctions_data(&data);
        let decoded = decode_auctions_data(&bytes);
        assert_eq!(decoded.auctions.len(), 1);
        assert_eq!(decoded.next_auction_id, 8);
        assert_eq!(decoded.debt_to_trader_by_player["uid"], 0.25);
        assert_eq!(decoded.auctions[0].price, 999);
        assert_eq!(
            decoded.auctions[0].src_auctioneer_entity_pos,
            [1.0, 2.0, 3.0]
        );

        // Exact bytes emitted by protobuf-net for the same one-auction state.
        let vanilla = hex_to_vec(
            "0a 8c 01 08 07 12 87 01 08 07 12 0d 01 00 00 00 26 07 00 00 01 00 00 00 00 18 e7 07 20 63 29 00 00 00 00 00 00 f8 3f 31 00 00 00 00 00 00 04 40 3a 1b 09 00 00 00 00 00 00 f0 3f 11 00 00 00 00 00 00 00 40 19 00 00 00 00 00 00 08 40 40 7b 4a 03 75 69 64 52 04 6e 61 6d 65 58 0b 62 01 62 6a 02 62 6e 71 00 00 00 00 00 00 0c 40 7a 1b 09 00 00 00 00 00 00 10 40 11 00 00 00 00 00 00 14 40 19 00 00 00 00 00 00 18 40 80 01 7c 90 01 01 10 08",
        );
        let decoded = decode_auctions_data(&vanilla);
        assert_eq!(decoded.auctions.len(), 1);
        assert_eq!(decoded.next_auction_id, 8);
        assert_eq!(decoded.auctions[0].auction_id, 7);
        assert_eq!(decoded.auctions[0].seller_uid.as_deref(), Some("uid"));
    }

    #[test]
    fn auction_lifecycle_places_purchases_and_retrieves() {
        let system = AuctionSystem::new(None, AuctionConfig::default());
        let (auction, deposit) = system
            .place(
                10.0,
                "seller",
                "Seller",
                11,
                [0.0; 3],
                1,
                stack(1830),
                100,
                5,
            )
            .unwrap();
        assert_eq!(deposit, 1);
        assert_eq!(auction.state, STATE_ACTIVE);
        let outcome = system
            .purchase(
                20.0,
                "buyer",
                "Buyer",
                100,
                [10.0; 3],
                1,
                auction.auction_id,
                false,
            )
            .unwrap();
        assert_eq!(outcome.total_cost, 100);
        let retrieved = system
            .retrieve(30.0, "buyer", [10.0; 3], 1, auction.auction_id)
            .unwrap();
        assert!(retrieved.item_stack.is_some());
        let funds = system
            .retrieve(30.0, "seller", [0.0; 3], 1, auction.auction_id)
            .unwrap();
        assert_eq!(funds.gears, Some(90));
    }

    fn hex_to_vec(text: &str) -> Vec<u8> {
        text.split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect()
    }
}
