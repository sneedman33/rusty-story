//! Prospecting pick: density sampling, node search, ore-map readings and the
//! vanilla `oremap` custom channel.
//!
//! Density readings use the same `GenDeposits` metadata and saved
//! `MapRegion.OreMaps` as vanilla. The reading is persisted per player under
//! `SaveGame.StoreData["oreMapMarkers-<uid>"]` as a ProtoBuf.NET
//! `List<PropickReading>`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use prost::Message;
use vs_proto as proto;

use crate::outbound::Outbound;
use crate::packets;
use crate::session::ServerState;
use crate::world::PlayerHandle;
use crate::worldgen::ServerBlockRegistry;
use vs_worldgen::climate::ClimateConfig;
use vs_worldgen::blocklayers::{ChunkColumn, Map2D};
use vs_worldgen::deposits::DepositGenerator;
use vs_worldgen::geology::Provinces;
use vs_worldgen::noise::LcgRandom;
use vs_worldgen::rockstrata::RockStrataGenerator;

/// Vanilla `ProPickWorkSpace` generators: a `GenRockStrataNew`, a
/// `GenDeposits` and that deposit generator's `chunkRand`, which
/// `GeneratePartial` advances without ever position-seeding it on this path.
struct PropickGenerators {
    deposits: DepositGenerator,
    rock_strata: RockStrataGenerator,
    provinces: Provinces,
    chunk_rand: LcgRandom,
    map_size_y: i32,
}

pub const OREMAP_CHANNEL: i32 = 26;
pub const PROSPECTING_META_MESSAGE: i32 = 1;
pub const DELETE_READING_MESSAGE: i32 = 2;
pub const ORE_MAP_LAYER: &str = "ores";

const MENTION_THRESHOLD: f64 = 0.002;
const ORE_MATERIAL: i32 = 7;
const STONE_MATERIAL: i32 = 6;
const REGION_SIZE: i32 = 512;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OreReading {
    pub deposit_code: String,
    pub total_factor: f64,
    pub parts_per_thousand: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PropickReading {
    pub position: Vec3,
    pub ore_readings: Vec<(String, OreReading)>,
    pub guid: String,
}

impl PropickReading {
    /// `PropickReading.ToHumanReadable` with the server's English strings.
    pub fn to_human_readable(&self, page_codes: &HashMap<String, String>) -> String {
        let names = [
            "Very poor",
            "Poor",
            "Decent",
            "High",
            "Very high",
            "Ultra high",
        ];
        let mut readouts: Vec<(f64, String)> = Vec::new();
        let mut trace: Vec<String> = Vec::new();
        for (code, reading) in &self.ore_readings {
            if reading.deposit_code == "unknown" {
                readouts.push((1.0, format!("Unknown ore {code}")));
            } else if reading.total_factor > 0.025 {
                let index = (reading.total_factor * 7.5).clamp(0.0, 5.0) as usize;
                let page = page_codes
                    .get(code)
                    .cloned()
                    .unwrap_or_else(|| code.clone());
                readouts.push((
                    reading.total_factor,
                    format!(
                        "{} <a href=\"handbook://{}\">{}</a> <font color=\"#CCe0cfbb\"> ({}‰)</font>",
                        names[index],
                        page,
                        ore_name(code),
                        format_compact(reading.parts_per_thousand)
                    ),
                ));
            } else if reading.total_factor > MENTION_THRESHOLD {
                trace.push(code.clone());
            }
        }
        readouts.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut out = format!(
            "Found {} traces of ore in this area (<a href=\"handbook://gamemechanicinfo-prospecting\">guide</a>):",
            readouts.len()
        );
        for (_, line) in readouts {
            out.push('\n');
            out.push_str(&line);
        }
        if !trace.is_empty() {
            let links = trace
                .into_iter()
                .map(|code| {
                    let page = page_codes
                        .get(&code)
                        .cloned()
                        .unwrap_or_else(|| code.clone());
                    format!("<a href=\"handbook://{}\">{}</a>", page, ore_name(&code))
                })
                .collect::<Vec<_>>()
                .join(", ");
            out.push('\n');
            out.push_str(&format!("Miniscule amounts of {links}"));
        }
        out
    }
}

fn format_compact(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn ore_name(code: &str) -> String {
    match code {
        "halite" => "Halite",
        "lignite" => "Lignite",
        "quartz" => "Quartz",
        "olivine" => "Olivine",
        "olivine_peridot" => "Peridot",
        "corundum" => "Corundum",
        "lapislazuli" | "lapis" => "Lapis lazuli",
        "flint" => "Flint",
        "nativecopper" => "Native copper",
        "bituminouscoal" => "Bituminous coal",
        "limonite" => "Limonite",
        "galena" => "Galena",
        "cassiterite" => "Cassiterite",
        "emerald" => "Emerald",
        "diamond" => "Diamond",
        "peridot" => "Peridot",
        "chromite" => "Chromite",
        "platinum" => "Platinum",
        "ilmenite" => "Ilmenite",
        "sphalerite" => "Sphalerite",
        "alum" => "Alum",
        "gold" => "Gold",
        "silver" => "Silver",
        "bismuthinite" => "Bismuthinite",
        "magnetite" => "Magnetite",
        "hematite" => "Hematite",
        "malachite" => "Malachite",
        "pentlandite" => "Pentlandite",
        "uranium" => "Uranium",
        "wolframite" => "Wolframite",
        "rhodochrosite" => "Rhodochrosite",
        "anthracite" => "Anthracite",
        "borax" => "Borax",
        "cinnabar" => "Cinnabar",
        "sylvite" => "Sylvite",
        "fluorite" => "Fluorite",
        "graphite" => "Graphite",
        "kernite" => "Kernite",
        "phosphorite" => "Phosphorite",
        "quartz_nativegold" => "Native gold in quartz",
        "quartz_nativesilver" => "Native silver in quartz",
        "galena_nativesilver" => "Native silver in galena",
        "sulfur" => "Sulfur",
        _ => code,
    }
    .to_string()
}

#[derive(Clone, PartialEq, Message)]
struct Vec3Proto {
    #[prost(double, optional, tag = "1")]
    x: Option<f64>,
    #[prost(double, optional, tag = "2")]
    y: Option<f64>,
    #[prost(double, optional, tag = "3")]
    z: Option<f64>,
}

#[derive(Clone, PartialEq, Message)]
struct OreReadingProto {
    #[prost(string, optional, tag = "1")]
    deposit_code: Option<String>,
    #[prost(double, optional, tag = "2")]
    total_factor: Option<f64>,
    #[prost(double, optional, tag = "3")]
    parts_per_thousand: Option<f64>,
}

#[derive(Clone, PartialEq, Message)]
struct OreMapEntryProto {
    #[prost(string, optional, tag = "1")]
    key: Option<String>,
    #[prost(message, optional, tag = "2")]
    value: Option<OreReadingProto>,
}

#[derive(Clone, PartialEq, Message)]
struct PropickReadingProto {
    #[prost(message, optional, tag = "1")]
    position: Option<Vec3Proto>,
    #[prost(message, repeated, tag = "2")]
    ore_readings: Vec<OreMapEntryProto>,
    #[prost(string, optional, tag = "3")]
    guid: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ReadingListProto {
    #[prost(message, repeated, tag = "1")]
    readings: Vec<PropickReadingProto>,
}

#[derive(Clone, PartialEq, Message)]
struct MetaEntryProto {
    #[prost(string, optional, tag = "1")]
    key: Option<String>,
    #[prost(string, optional, tag = "2")]
    value: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct MetadataProto {
    #[prost(message, repeated, tag = "1")]
    page_codes: Vec<MetaEntryProto>,
}

#[derive(Clone, PartialEq, Message)]
struct DeleteReadingProto {
    #[prost(int32, optional, tag = "1")]
    index: Option<i32>,
}

impl From<&PropickReading> for PropickReadingProto {
    fn from(reading: &PropickReading) -> Self {
        Self {
            position: Some(Vec3Proto {
                x: (reading.position.x != 0.0).then_some(reading.position.x),
                y: (reading.position.y != 0.0).then_some(reading.position.y),
                z: (reading.position.z != 0.0).then_some(reading.position.z),
            }),
            ore_readings: reading
                .ore_readings
                .iter()
                .map(|(key, value)| OreMapEntryProto {
                    key: Some(key.clone()),
                    value: Some(OreReadingProto {
                        deposit_code: (!value.deposit_code.is_empty())
                            .then(|| value.deposit_code.clone()),
                        total_factor: (value.total_factor != 0.0).then_some(value.total_factor),
                        parts_per_thousand: (value.parts_per_thousand != 0.0)
                            .then_some(value.parts_per_thousand),
                    }),
                })
                .collect(),
            guid: (!reading.guid.is_empty()).then(|| reading.guid.clone()),
        }
    }
}

impl From<PropickReadingProto> for PropickReading {
    fn from(value: PropickReadingProto) -> Self {
        let position = value.position.unwrap_or_default();
        Self {
            position: Vec3 {
                x: position.x.unwrap_or(0.0),
                y: position.y.unwrap_or(0.0),
                z: position.z.unwrap_or(0.0),
            },
            ore_readings: value
                .ore_readings
                .into_iter()
                .filter_map(|entry| {
                    let key = entry.key?;
                    let reading = entry.value.unwrap_or_default();
                    Some((
                        key,
                        OreReading {
                            deposit_code: reading.deposit_code.unwrap_or_default(),
                            total_factor: reading.total_factor.unwrap_or(0.0),
                            parts_per_thousand: reading.parts_per_thousand.unwrap_or(0.0),
                        },
                    ))
                })
                .collect(),
            guid: value.guid.unwrap_or_default(),
        }
    }
}

pub fn encode_list(readings: &[PropickReading]) -> Vec<u8> {
    ReadingListProto {
        readings: readings.iter().map(PropickReadingProto::from).collect(),
    }
    .encode_to_vec()
}

pub fn decode_list(data: &[u8]) -> Vec<PropickReading> {
    if data.is_empty() {
        return Vec::new();
    }
    ReadingListProto::decode(data)
        .map(|list| {
            list.readings
                .into_iter()
                .map(PropickReading::from)
                .collect()
        })
        .unwrap_or_default()
}

fn encode_metadata(page_codes: &HashMap<String, String>) -> Vec<u8> {
    MetadataProto {
        page_codes: page_codes
            .iter()
            .map(|(key, value)| MetaEntryProto {
                key: Some(key.clone()),
                value: Some(value.clone()),
            })
            .collect(),
    }
    .encode_to_vec()
}

pub fn decode_delete(data: &[u8]) -> Option<usize> {
    DeleteReadingProto::decode(data)
        .ok()
        .and_then(|packet| packet.index)
        .filter(|index| *index >= 0)
        .map(|index| index as usize)
}

pub struct ProspectingWorkspace {
    generator: Mutex<Option<PropickGenerators>>,
    page_codes: RwLock<HashMap<String, String>>,
    readings: RwLock<HashMap<String, Vec<PropickReading>>>,
}

impl Default for ProspectingWorkspace {
    fn default() -> Self {
        Self {
            generator: Mutex::new(None),
            page_codes: RwLock::new(HashMap::new()),
            readings: RwLock::new(HashMap::new()),
        }
    }
}

impl ProspectingWorkspace {
    fn ensure_generator(&self, state: &ServerState) {
        // Hold the slot while building so a burst of joins cannot construct
        // several identical generators.
        let mut slot = self.generator.lock().expect("prospecting generator lock");
        if slot.is_some() {
            return;
        }
        let Some(assets) = state.assets.as_ref() else {
            return;
        };
        let registry = ServerBlockRegistry::new(Arc::clone(assets));
        let deposits = vs_worldgen::data::deposits();
        let climate = ClimateConfig::realistic(
            i64::from(state.config.seed),
            state.config.map_size_z,
            state.config.polar_equator_distance,
            &state.config.starting_climate,
        );
        let generator = DepositGenerator::new(
            &deposits,
            i64::from(state.config.seed),
            state.config.map_size_y,
            &registry,
            climate,
        );
        let pages = generator.propick_page_codes();
        let default_rock = registry_id(&registry, "rock-granite");
        let rock_strata = RockStrataGenerator::new(
            &vs_worldgen::data::rock_strata(),
            i64::from(state.config.seed),
            state.config.map_size_y,
            default_rock,
            &registry,
        );
        *slot = Some(PropickGenerators {
            deposits: generator,
            rock_strata,
            provinces: Provinces::vanilla(state.config.map_size_y),
            chunk_rand: LcgRandom::new(i64::from(state.config.seed)),
            map_size_y: state.config.map_size_y,
        });
        *self.page_codes.write().expect("prospecting pages lock") = pages;
    }

    fn load_player(&self, state: &ServerState, uid: &str) -> Vec<PropickReading> {
        if let Some(readings) = self
            .readings
            .read()
            .expect("prospecting readings lock")
            .get(uid)
        {
            return readings.clone();
        }
        let data = state
            .world
            .official()
            .and_then(|official| official.mod_data(&format!("oreMapMarkers-{uid}")));
        let readings = data.as_deref().map(decode_list).unwrap_or_default();
        self.readings
            .write()
            .expect("prospecting readings lock")
            .insert(uid.to_string(), readings.clone());
        readings
    }

    pub fn snapshot(&self) -> HashMap<String, Vec<PropickReading>> {
        self.readings
            .read()
            .expect("prospecting readings lock")
            .clone()
    }

    pub fn add_reading(&self, state: &ServerState, uid: &str, reading: PropickReading) {
        self.load_player(state, uid);
        if let Some(readings) = self
            .readings
            .write()
            .expect("prospecting readings lock")
            .get_mut(uid)
        {
            readings.push(reading);
        }
    }

    pub fn delete_reading(&self, state: &ServerState, uid: &str, index: usize) -> bool {
        self.load_player(state, uid);
        let mut readings = self.readings.write().expect("prospecting readings lock");
        let Some(list) = readings.get_mut(uid) else {
            return false;
        };
        if index >= list.len() {
            return false;
        }
        list.remove(index);
        true
    }

    pub fn send_metadata(&self, state: &ServerState, player: &PlayerHandle) {
        self.ensure_generator(state);
        let pages = self
            .page_codes
            .read()
            .expect("prospecting pages lock")
            .clone();
        let frame: Arc<[u8]> = packets::frame(
            &packets::custom_packet(
                OREMAP_CHANNEL,
                PROSPECTING_META_MESSAGE,
                encode_metadata(&pages),
            ),
            state.config.compress_packets(),
        )
        .into();
        player.outbound.push(Outbound::Frame(frame));
    }

    pub fn send_map_layer(&self, state: &ServerState, player: &PlayerHandle) {
        let readings = self.load_player(state, &player.uid);
        let payload = crate::waypoints::map_layer_payload(ORE_MAP_LAYER, encode_list(&readings));
        let frame: Arc<[u8]> = packets::frame(
            &packets::custom_packet(
                crate::waypoints::WORLDMAP_CHANNEL,
                crate::waypoints::MAP_LAYER_UPDATE_MESSAGE,
                payload,
            ),
            state.config.compress_packets(),
        )
        .into();
        player.outbound.push(Outbound::Frame(frame));
    }

    fn generate_reading(&self, state: &ServerState, pos: (i32, i32, i32)) -> PropickReading {
        self.ensure_generator(state);
        let terrain_y = state
            .world
            .terrain_height_at(pos.0, pos.2)
            .unwrap_or(pos.1)
            .max(1);
        let mut ore_readings = Vec::new();
        let region = match state.world.official().and_then(|official| {
            official.region_generation(pos.0.div_euclid(REGION_SIZE), pos.2.div_euclid(REGION_SIZE))
        }) {
            Some(region) => region,
            None => {
                return PropickReading {
                    position: Vec3 {
                        x: f64::from(pos.0),
                        y: f64::from(terrain_y),
                        z: f64::from(pos.2),
                    },
                    ..Default::default()
                };
            }
        };
        let lx = pos.0.rem_euclid(REGION_SIZE);
        let lz = pos.2.rem_euclid(REGION_SIZE);
        let mut codes: Vec<&String> = region.ore_maps.keys().collect();
        codes.sort();
        let mut generator = self.generator.lock().expect("prospecting generator lock");
        let Some(generator) = generator.as_mut() else {
            return PropickReading::default();
        };
        let column = rock_column(state, generator, &region, pos);
        let generator = &mut generator.deposits;
        for code in codes {
            let Some(map) = region.ore_maps.get(code) else {
                continue;
            };
            let ore_dist = sample_region_map(map, lx, lz);
            if let Some((ppt, total)) =
                generator.propick_reading(code, terrain_y, ore_dist, &column)
            {
                if total > 0.0 {
                    ore_readings.push((
                        code.clone(),
                        OreReading {
                            // Vanilla leaves `DepositCode` null for normal
                            // readings; only other mods use the "unknown" tag.
                            deposit_code: String::new(),
                            total_factor: total,
                            parts_per_thousand: ppt,
                        },
                    ));
                }
            }
        }
        PropickReading {
            position: Vec3 {
                x: f64::from(pos.0),
                y: f64::from(terrain_y),
                z: f64::from(pos.2),
            },
            ore_readings,
            guid: String::new(),
        }
    }
}

fn registry_id(registry: &ServerBlockRegistry, code: &str) -> i32 {
    use vs_worldgen::blocklayers::BlockRegistry;
    registry.id(code).unwrap_or(0)
}

/// `ProPickWorkSpace.GetRockColumn`: regenerate the column from worldgen
/// data alone. A dummy chunk column is filled with the default rock up to
/// the worldgen terrain height, `GenRockStrataNew.genBlockColumn` assigns
/// the strata for this one column, and `GenDeposits.GeneratePartial` adds
/// the deposits seeded in this chunk only (dx = dz = 0). Caves, soil and
/// player edits never appear in the reading.
fn rock_column(
    state: &ServerState,
    generators: &mut PropickGenerators,
    region: &crate::official::SavedRegionGeneration,
    pos: (i32, i32, i32),
) -> Vec<i32> {
    let chunk_x = pos.0.div_euclid(32);
    let chunk_z = pos.2.div_euclid(32);
    let lx = pos.0.rem_euclid(32);
    let lz = pos.2.rem_euclid(32);
    let region_xz = (pos.0.div_euclid(REGION_SIZE), pos.2.div_euclid(REGION_SIZE));
    let map_size_y = generators.map_size_y;
    let mut column = ChunkColumn::new(map_size_y);
    // The dummy chunks share the real map chunk, so every heightmap entry
    // is the saved one even though only one column gets blocks.
    for z in 0..32 {
        for x in 0..32 {
            let wx = chunk_x * 32 + x;
            let wz = chunk_z * 32 + z;
            let index = (z * 32 + x) as usize;
            column.terrain_height[index] = state
                .world
                .terrain_height_at(wx, wz)
                .unwrap_or(0)
                .clamp(0, map_size_y - 1) as u16;
            column.rain_height[index] = state
                .world
                .rain_height_at(wx, wz)
                .unwrap_or(0)
                .clamp(0, map_size_y - 1) as u16;
        }
    }
    let surface_y = i32::from(column.terrain_height[(lz * 32 + lx) as usize]);
    let rock = generators.rock_strata.default_rock_id;
    for y in 0..surface_y {
        column.set_block(lx, y, lz, rock);
    }
    if let (Some(geo), Some(strata)) = (
        region.geologic_province.as_ref(),
        crate::worldgen::GenWorker::saved_strata_maps(region),
    ) {
        let inner = (geo.size - geo.top_left_padding - geo.bottom_right_padding).max(1);
        if geo.data.len() == (geo.size * geo.size) as usize {
            let geo_map = Map2D::new(
                &geo.data,
                geo.size as usize,
                geo.top_left_padding as usize,
                inner as usize,
            );
            generators.rock_strata.apply_column(
                chunk_x,
                chunk_z,
                &generators.provinces,
                geo_map,
                &strata,
                &mut column,
                lx,
                lz,
            );
        }
    }
    let (ore, top, bottom) = crate::worldgen::GenWorker::saved_ore_maps(region);
    generators
        .deposits
        .set_saved_region_data(region_xz, &ore, top, bottom);
    if let Some(climate) = region.climate.as_ref() {
        generators
            .deposits
            .set_climate_map(region_xz, climate.data.clone());
    }
    if let Some(assets) = state.assets.as_ref() {
        let registry = ServerBlockRegistry::new(Arc::clone(assets));
        let rain = HashMap::from([((chunk_x, chunk_z), column.rain_height.clone())]);
        generators.deposits.generate_partial(
            chunk_x,
            chunk_z,
            0,
            0,
            &mut column,
            &registry,
            region_xz,
            &rain,
            &mut generators.chunk_rand,
        );
    }
    (0..surface_y).map(|y| column.get_block(lx, y, lz)).collect()
}

fn sample_region_map(map: &crate::official::SavedRegionMap, lx: i32, lz: i32) -> i32 {
    let inner = map.size - map.top_left_padding - map.bottom_right_padding;
    if inner <= 1 || map.size <= 2 || map.data.is_empty() {
        return 0;
    }
    let x = (lx as f32 / REGION_SIZE as f32) * inner as f32;
    let z = (lz as f32 / REGION_SIZE as f32) * inner as f32;
    let ix = x.floor() as i32;
    let iz = z.floor() as i32;
    let fx = x - ix as f32;
    let fz = z - iz as f32;
    let index = (iz + map.top_left_padding) * map.size + ix + map.top_left_padding;
    if index < 0 || index + map.size + 1 >= map.data.len() as i32 {
        return 0;
    }
    let index = index as usize;
    let size = map.size as usize;
    let lerp = |a: i32, b: i32, t: f32| a as f32 + (b - a) as f32 * t;
    let channel = |mask: i32| -> i32 {
        let top = lerp(map.data[index] & mask, map.data[index + 1] & mask, fx);
        let bottom = lerp(
            map.data[index + size] & mask,
            map.data[index + size + 1] & mask,
            fx,
        );
        (top + (bottom - top) * fz) as i32 & mask
    };
    channel(255) | channel(0xFF00) | channel(0xFF0000)
}

#[derive(Clone, Copy, Debug)]
pub struct ProbeAction {
    pub mode: i32,
}

pub fn is_propick(state: &ServerState, stack: &proto::ItemStack) -> bool {
    if stack.item_class != Some(1) {
        return false;
    }
    state
        .assets
        .as_ref()
        .and_then(|assets| assets.item(stack.item_id.unwrap_or(0)))
        .and_then(|item| item.item_class.as_deref())
        == Some("ItemProspectingPick")
}

fn block_propickable(state: &ServerState, block_id: i32) -> bool {
    state
        .assets
        .as_ref()
        .and_then(|assets| assets.block(block_id))
        .and_then(|block| block.attributes.as_deref())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|value| {
            value
                .get("propickable")
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(false)
}

pub fn tool_mode(state: &ServerState, stack: &proto::ItemStack) -> i32 {
    let radius = state.config.propick_node_search_radius;
    let max = if radius > 0 { 1 } else { 0 };
    let mode = stack
        .attributes
        .as_deref()
        .and_then(|data| crate::treeattr::get_int_attribute(data, "toolMode"))
        .unwrap_or(0);
    mode.clamp(0, max)
}

/// Durability cost of breaking any block while holding a prospecting pick.
/// Vanilla charges 2 in node-search mode and 1 otherwise, even when the block
/// is not propickable.
pub fn held_pick_damage(state: &ServerState, player: &PlayerHandle) -> Option<i32> {
    let stack = player.inventory().active_stack().cloned()?;
    if !is_propick(state, &stack) {
        return None;
    }
    Some(
        if tool_mode(state, &stack) == 1 && state.config.propick_node_search_radius > 0 {
            2
        } else {
            1
        },
    )
}

pub fn probe_action(
    state: &ServerState,
    player: &PlayerHandle,
    block_id: i32,
) -> Option<ProbeAction> {
    let stack = player.inventory().active_stack().cloned()?;
    if !is_propick(state, &stack) || !block_propickable(state, block_id) {
        return None;
    }
    Some(ProbeAction {
        mode: tool_mode(state, &stack),
    })
}

fn print_reading(state: &ServerState, player: &PlayerHandle, reading: &PropickReading) {
    let text = reading.to_human_readable(
        &state
            .prospecting
            .page_codes
            .read()
            .expect("prospecting pages lock"),
    );
    chat(state, player, &text);
}

fn chat(state: &ServerState, player: &PlayerHandle, message: &str) {
    // `GlobalConstants.InfoLogChatGroup`, `EnumChatType.Notification`.
    let frame: Arc<[u8]> = packets::frame(
        &packets::chat_line(message, -6, 4),
        state.config.compress_packets(),
    )
    .into();
    player.outbound.push(Outbound::Frame(frame));
}

fn probe_positions(stack: &proto::ItemStack) -> Vec<i32> {
    let Some(attributes) = stack.attributes.as_deref() else {
        return Vec::new();
    };
    let Ok((tree, _)) = crate::treeattr::decode(attributes) else {
        return Vec::new();
    };
    tree.iter()
        .find_map(|(key, value)| match (key.as_str(), value) {
            ("probePositions", crate::treeattr::Attr::IntArray(values)) => Some(values.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

fn set_probe_positions(stack: &mut proto::ItemStack, positions: &[i32]) -> bool {
    let mut tree = stack
        .attributes
        .as_deref()
        .and_then(|data| crate::treeattr::decode(data).ok())
        .map(|(tree, _)| tree)
        .unwrap_or_default();
    let changed = match tree.iter().find(|(key, _)| key == "probePositions") {
        Some((_, crate::treeattr::Attr::IntArray(old))) => old != positions,
        _ => !positions.is_empty(),
    };
    if !changed {
        return false;
    }
    if let Some((_, value)) = tree.iter_mut().find(|(key, _)| key == "probePositions") {
        *value = crate::treeattr::Attr::IntArray(positions.to_vec());
    } else {
        tree.push((
            "probePositions".to_string(),
            crate::treeattr::Attr::IntArray(positions.to_vec()),
        ));
    }
    stack.attributes = Some(crate::treeattr::encode(&tree));
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeProgress {
    Need(i32),
    SampleTooFar,
    Complete,
}

/// `ItemProspectingPick` density-mode sample bookkeeping. `positions` is a flat
/// `x, y, z` list; the current position is appended before distances are
/// measured, exactly like vanilla.
fn advance_probe(positions: &mut Vec<i32>, pos: (i32, i32, i32)) -> ProbeProgress {
    positions.extend_from_slice(&[pos.0, pos.1, pos.2]);
    let mut required = 2.0f32;
    let mut index = 0usize;
    while index + 2 < positions.len() {
        let x = positions[index];
        let y = positions[index + 1];
        let z = positions[index + 2];
        let mut mindist = 99.0f32;
        let mut next = index + 3;
        while next + 2 < positions.len() {
            let dx = x - positions[next];
            let dy = y - positions[next + 1];
            let dz = z - positions[next + 2];
            mindist = mindist.min(((dx * dx + dy * dy + dz * dz) as f32).sqrt());
            next += 3;
        }
        if index + 3 < positions.len() {
            required -= (mindist * mindist).clamp(3.0, 16.0) / 16.0;
            if mindist > 20.0 {
                *positions = vec![pos.0, pos.1, pos.2];
                return ProbeProgress::SampleTooFar;
            }
        }
        index += 3;
    }
    if required > 0.0 {
        ProbeProgress::Need(required.ceil() as i32)
    } else {
        ProbeProgress::Complete
    }
}

/// Finish a propick break. The block has already been removed. Returns whether
/// the active held stack changed.
pub fn complete_break(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    action: ProbeAction,
    creative: bool,
) -> bool {
    if action.mode == 1 && state.config.propick_node_search_radius > 0 {
        probe_node(state, player, pos, state.config.propick_node_search_radius);
        return false;
    }
    if creative {
        let reading = state.prospecting.generate_reading(state, pos);
        print_reading(state, player, &reading);
        state.prospecting.add_reading(state, &player.uid, reading);
        state.world.mark_dirty();
        return false;
    }

    let Some(stack) = player.inventory().active_stack().cloned() else {
        return false;
    };
    let mut positions = probe_positions(&stack);
    if positions.is_empty() {
        positions.extend_from_slice(&[pos.0, pos.1, pos.2]);
        let changed = player.with_inventory(|inventory| {
            inventory
                .active_stack_mut()
                .is_some_and(|stack| set_probe_positions(stack, &positions))
        });
        chat(state, player, "Ok, need 2 more samples");
        return changed;
    }

    match advance_probe(&mut positions, pos) {
        ProbeProgress::SampleTooFar => {
            let changed = player.with_inventory(|inventory| {
                inventory
                    .active_stack_mut()
                    .is_some_and(|stack| set_probe_positions(stack, &positions))
            });
            chat(
                state,
                player,
                "Sample too far away from initial reading. Sampling around this point now, need 2 more samples.",
            );
            return changed;
        }
        ProbeProgress::Need(need) => {
            chat(
                state,
                player,
                &if need > 1 {
                    format!("Ok need {need} more samples")
                } else {
                    "Ok need one more sample".to_string()
                },
            );
            let changed = player.with_inventory(|inventory| {
                inventory
                    .active_stack_mut()
                    .is_some_and(|stack| set_probe_positions(stack, &positions))
            });
            return changed;
        }
        ProbeProgress::Complete => {}
    }

    let start = (positions[0], positions[1], positions[2]);
    let reading = state.prospecting.generate_reading(state, start);
    print_reading(state, player, &reading);
    state.prospecting.add_reading(state, &player.uid, reading);
    state.world.mark_dirty();
    let changed = player.with_inventory(|inventory| {
        inventory
            .active_stack_mut()
            .is_some_and(|stack| set_probe_positions(stack, &[]))
    });
    changed
}

/// Turn an ore block code into the `ore-<type>` lang key used by the node
/// search. Codes are `ore-<grade>-<type>-<rock>` for graded ores (grades
/// `poor`, `medium`, `rich`, `bountiful`, `low`, `high`) and
/// `ore-<type>-<rock>` for ungraded ores.
fn ore_key_from_code(code: &str) -> Option<String> {
    let rest = code.strip_prefix("ore-")?;
    let mut parts: Vec<&str> = rest.split('-').collect();
    if matches!(
        parts.first(),
        Some(&"poor" | &"medium" | &"rich" | &"bountiful" | &"low" | &"high")
    ) {
        parts.remove(0);
    }
    if parts.len() < 2 {
        return None;
    }
    Some(format!("ore-{}", parts[..parts.len() - 1].join("-")))
}

fn probe_node(state: &ServerState, player: &PlayerHandle, pos: (i32, i32, i32), radius: i32) {
    let Some(assets) = state.assets.as_deref() else {
        return;
    };
    let mut found: HashMap<String, i32> = HashMap::new();
    let map_y = state.config.map_size_y.max(1);
    for y in (pos.1 - radius).max(0)..=(pos.1 + radius).min(map_y - 1) {
        for z in pos.2 - radius..=pos.2 + radius {
            for x in pos.0 - radius..=pos.0 + radius {
                let id = crate::blocks::effective_block_id(state, (x, y, z));
                let Some(block) = assets.block(id) else {
                    continue;
                };
                if block.block_material != Some(ORE_MATERIAL) {
                    continue;
                }
                let Some(code) = block.code.as_deref() else {
                    continue;
                };
                let Some(key) = ore_key_from_code(code) else {
                    continue;
                };
                *found.entry(key).or_insert(0) += 1;
            }
        }
    }
    if found.is_empty() {
        chat(state, player, "No ore node nearby");
        return;
    }
    let mut entries: Vec<(String, i32)> = found.into_iter().collect();
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    chat(state, player, "Found the following ore nodes");
    for (code, count) in entries {
        let key = code.strip_prefix("ore-").unwrap_or(&code);
        let amount = if count < 10 {
            "Trace amounts"
        } else if count < 20 {
            "Small amounts"
        } else if count < 40 {
            "Medium amounts"
        } else if count < 80 {
            "Large amounts"
        } else if count < 160 {
            "Very large amounts"
        } else {
            "Huge amounts"
        };
        chat(state, player, &format!("{}: {amount}", ore_name(key)));
    }
}

pub fn material_suppresses_drops(state: &ServerState, block_id: i32) -> bool {
    state
        .assets
        .as_ref()
        .and_then(|assets| assets.block(block_id))
        .and_then(|block| block.block_material)
        .is_some_and(|material| material == ORE_MATERIAL || material == STONE_MATERIAL)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vs_worldgen::blocklayers::BlockRegistry;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn sample_reading() -> PropickReading {
        PropickReading {
            position: Vec3 {
                x: 100.0,
                y: 110.0,
                z: -30.0,
            },
            ore_readings: vec![(
                "cassiterite".to_string(),
                OreReading {
                    deposit_code: String::new(),
                    total_factor: 0.5,
                    parts_per_thousand: 1.25,
                },
            )],
            guid: String::new(),
        }
    }

    #[test]
    fn propick_reading_matches_protobuf_net_bytes() {
        // Expected bytes generated with the shipped 1.22.7 protobuf-net
        // assembly and Vintagestory.GameContent.PropickReading.
        let expected = "0a1b090000000000005940110000000000805b40190000000000003ec0\
12210a0b6361737369746572697465121211000000000000e03f19000000000000f43f";
        assert_eq!(
            hex(&encode_list(&[sample_reading()])),
            format!("0a40{expected}")
        );
    }

    #[test]
    fn empty_readings_match_protobuf_net_bytes() {
        assert_eq!(hex(&encode_list(&[])), "");
        assert_eq!(hex(&encode_list(&[PropickReading::default()])), "0a020a00");
    }

    #[test]
    fn propick_reading_list_round_trips() {
        let readings = vec![sample_reading(), PropickReading::default()];
        assert_eq!(decode_list(&encode_list(&readings)), readings);
    }

    #[test]
    fn prospecting_metadata_matches_protobuf_net_bytes() {
        let mut pages = HashMap::new();
        pages.insert(
            "cassiterite".to_string(),
            "item-nugget-cassiterite".to_string(),
        );
        // Single-entry dictionary; ProtoBuf.NET writes key tag 1 and value tag 2.
        assert_eq!(
            hex(&encode_metadata(&pages)),
            "0a260a0b636173736974657269746512176974656d2d6e75676765742d6361737369746572697465"
        );
    }

    #[test]
    fn delete_reading_packet_matches_protobuf_net_bytes() {
        assert_eq!(decode_delete(&[0x08, 0x03]), Some(3));
        assert_eq!(decode_delete(&[]), None);
    }

    #[test]
    fn three_spread_samples_complete_a_reading() {
        let mut positions = Vec::new();
        assert_eq!(
            advance_probe(&mut positions, (0, 100, 0)),
            ProbeProgress::Need(2)
        );
        assert_eq!(
            advance_probe(&mut positions, (8, 100, 0)),
            ProbeProgress::Need(1)
        );
        assert_eq!(
            advance_probe(&mut positions, (0, 100, 8)),
            ProbeProgress::Complete
        );
    }

    #[test]
    fn samples_too_close_need_more_probes() {
        let mut positions = Vec::new();
        assert_eq!(
            advance_probe(&mut positions, (0, 100, 0)),
            ProbeProgress::Need(2)
        );
        assert_eq!(
            advance_probe(&mut positions, (1, 100, 0)),
            ProbeProgress::Need(2)
        );
        assert_eq!(
            advance_probe(&mut positions, (2, 100, 0)),
            ProbeProgress::Need(2)
        );
    }

    #[test]
    fn distant_sample_resets_to_the_current_block() {
        let mut positions = Vec::new();
        assert_eq!(
            advance_probe(&mut positions, (0, 100, 0)),
            ProbeProgress::Need(2)
        );
        assert_eq!(
            advance_probe(&mut positions, (40, 100, 0)),
            ProbeProgress::SampleTooFar
        );
        assert_eq!(positions, vec![40, 100, 0]);
    }

    #[test]
    fn human_readable_uses_vanilla_thresholds_and_title() {
        let mut pages = HashMap::new();
        pages.insert(
            "cassiterite".to_string(),
            "item-nugget-cassiterite".to_string(),
        );
        let reading = sample_reading();
        let text = reading.to_human_readable(&pages);
        assert!(text.starts_with("Found 1 traces of ore in this area"));
        assert!(
            text.contains("High <a href=\"handbook://item-nugget-cassiterite\">Cassiterite</a>")
        );
        assert!(text.contains("(1.25‰)"));
    }

    #[test]
    fn ore_map_sampling_matches_get_unpadded_color_lerped() {
        // Expected values from the shipped IntDataMap2D with Size=4,
        // TopLeftPadding=0 and BottomRightPadding=1.
        let map = crate::official::SavedRegionMap {
            data: vec![
                0x00112233, 0x00445566, 0x00778899, 0x00AABBCC, 0x00123456, 0x006789AB, 0x00CDEF01,
                0x00234567, 0x0089ABCD, 0x00EF0123, 0x00456789, 0x00ABCDEF, 0x00010203, 0x00405060,
                0x00708090, 0x00A0B0C0,
            ],
            size: 4,
            top_left_padding: 0,
            bottom_right_padding: 1,
        };
        assert_eq!(sample_region_map(&map, 0, 0), 0x00112233);
        assert_eq!(sample_region_map(&map, 256, 384), 0x0089415E);
        assert_eq!(sample_region_map(&map, 511, 256), 0x006789AA);
    }

    #[test]
    fn ore_keys_match_the_vanilla_variant_type() {
        assert_eq!(
            ore_key_from_code("ore-poor-cassiterite-granite").as_deref(),
            Some("ore-cassiterite")
        );
        assert_eq!(
            ore_key_from_code("ore-high-diamond-kimberlite").as_deref(),
            Some("ore-diamond")
        );
        assert_eq!(
            ore_key_from_code("ore-alum-chalk").as_deref(),
            Some("ore-alum")
        );
        assert_eq!(
            ore_key_from_code("ore-quartz_nativegold-granite").as_deref(),
            Some("ore-quartz_nativegold")
        );
        assert_eq!(ore_key_from_code("rock-granite"), None);
    }

    #[test]
    fn density_reading_uses_the_ported_deposit_metadata() {
        let assets =
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .expect("server assets");
        let registry = ServerBlockRegistry::new(Arc::new(assets));
        let deposits = vs_worldgen::data::deposits();
        let climate = ClimateConfig::realistic(12_345, 256, 100_000, "temperate");
        let mut generator = DepositGenerator::new(&deposits, 12_345, 256, &registry, climate);
        let pages = generator.propick_page_codes();
        assert_eq!(
            pages.get("cassiterite").map(String::as_str),
            Some("item-nugget-cassiterite")
        );
        let granite = registry.id("rock-granite").expect("granite block");
        let column = vec![granite; 120];
        let (ppt, total) = generator
            .propick_reading("cassiterite", 120, 0xFF, &column)
            .expect("cassiterite variant");
        assert!(total > 0.9, "rock fraction {total}");
        assert!(ppt > 0.0, "parts per thousand {ppt}");
        assert_eq!(
            generator.propick_reading("cassiterite", 120, 0, &column),
            Some((0.0, 0.0))
        );

        // Child deposits count their parent's ore blocks and inherit the
        // parent's y range (`ChildDepositGenerator.GetYMinMax`).
        // The last `silver` variant belongs to the quartz parent, so its
        // bearing blocks are quartz ore blocks (the saved `silver` ore map is
        // the galena child's map, a vanilla first-wins quirk).
        let quartz_ore = registry.id("ore-quartz-granite").expect("quartz ore block");
        let child_column = vec![quartz_ore; 120];
        let (_, child_total) = generator
            .propick_reading("silver", 120, 0xFF, &child_column)
            .expect("native silver child variant");
        assert!(child_total > 0.0, "child rock fraction {child_total}");
    }

    #[test]
    fn trace_amounts_are_listed_after_the_title() {
        let mut reading = sample_reading();
        reading.ore_readings[0].1.total_factor = 0.005;
        let text = reading.to_human_readable(&HashMap::new());
        assert!(text.starts_with("Found 0 traces of ore in this area"));
        assert!(text.contains("Miniscule amounts of"));
        assert!(text.contains("Cassiterite"));
    }
}
