//! Vanilla `WaypointMapLayer`: player map markers, death waypoints and the
//! `worldmap` custom channel.
//!
//! Waypoints are serialized with ProtoBuf.NET as a root `List<Waypoint>`
//! (repeated field 1) into `SaveGame.StoreData["playerMapMarkers_v2"]`.
//! The client receives the same list through `MapLayerUpdate` on channel 28.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use prost::Message;
use serde::{Deserialize, Serialize};
use vs_proto as proto;

use crate::outbound::Outbound;
use crate::packets;
use crate::session::ServerState;
use crate::world::PlayerHandle;

/// Network channel id of `worldmap` in the official 1.22.7 NetworkChannels.
pub const WORLDMAP_CHANNEL: i32 = 28;
/// `WorldMapManager.StartServerSide` registers MapLayerUpdate first,
/// OnViewChangedPacket second and OnMapToggle third.
pub const MAP_LAYER_UPDATE_MESSAGE: i32 = 0;
pub const ON_VIEW_CHANGED_MESSAGE: i32 = 1;
pub const ON_MAP_TOGGLE_MESSAGE: i32 = 2;
/// Map layer registry code from `RegisterDefaultMapLayers`.
pub const WAYPOINT_LAYER: &str = "waypoints";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WaypointPosition {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Waypoint {
    #[serde(default)]
    pub position: WaypointPosition,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub color: i32,
    #[serde(default = "default_icon")]
    pub icon: String,
    #[serde(default)]
    pub show_in_world: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub owning_player_uid: String,
    #[serde(default = "default_group_id")]
    pub owning_player_group_id: i32,
    #[serde(default)]
    pub temporary: bool,
    #[serde(default)]
    pub guid: String,
}

fn default_icon() -> String {
    "circle".to_string()
}

fn default_group_id() -> i32 {
    -1
}

impl Default for Waypoint {
    fn default() -> Self {
        Self {
            position: WaypointPosition::default(),
            title: String::new(),
            text: String::new(),
            color: 0,
            icon: default_icon(),
            show_in_world: false,
            pinned: false,
            owning_player_uid: String::new(),
            owning_player_group_id: -1,
            temporary: false,
            guid: uuid::Uuid::new_v4().to_string(),
        }
    }
}

impl Waypoint {
    pub fn new(owner: &str, position: (f64, f64, f64), title: &str, color: i32) -> Self {
        Self {
            position: WaypointPosition {
                x: position.0,
                y: position.1,
                z: position.2,
            },
            title: title.to_string(),
            color,
            owning_player_uid: owner.to_string(),
            guid: uuid::Uuid::new_v4().to_string(),
            ..Self::default()
        }
    }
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
struct WaypointProto {
    #[prost(int32, optional, tag = "1")]
    color: Option<i32>,
    #[prost(string, optional, tag = "2")]
    icon: Option<String>,
    #[prost(int32, optional, tag = "3")]
    owning_player_group_id: Option<i32>,
    #[prost(string, optional, tag = "4")]
    owning_player_uid: Option<String>,
    #[prost(bool, optional, tag = "5")]
    pinned: Option<bool>,
    #[prost(message, optional, tag = "6")]
    position: Option<Vec3Proto>,
    #[prost(bool, optional, tag = "7")]
    show_in_world: Option<bool>,
    #[prost(bool, optional, tag = "8")]
    temporary: Option<bool>,
    #[prost(string, optional, tag = "9")]
    text: Option<String>,
    #[prost(string, optional, tag = "10")]
    title: Option<String>,
    #[prost(string, optional, tag = "11")]
    guid: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct WaypointListProto {
    #[prost(message, repeated, tag = "1")]
    items: Vec<WaypointProto>,
}

impl From<&Waypoint> for WaypointProto {
    fn from(waypoint: &Waypoint) -> Self {
        Self {
            color: (waypoint.color != 0).then_some(waypoint.color),
            icon: (!waypoint.icon.is_empty()).then(|| waypoint.icon.clone()),
            owning_player_group_id: (waypoint.owning_player_group_id != 0)
                .then_some(waypoint.owning_player_group_id),
            owning_player_uid: (!waypoint.owning_player_uid.is_empty())
                .then(|| waypoint.owning_player_uid.clone()),
            pinned: waypoint.pinned.then_some(true),
            position: Some(Vec3Proto {
                x: (waypoint.position.x != 0.0).then_some(waypoint.position.x),
                y: (waypoint.position.y != 0.0).then_some(waypoint.position.y),
                z: (waypoint.position.z != 0.0).then_some(waypoint.position.z),
            }),
            show_in_world: waypoint.show_in_world.then_some(true),
            temporary: waypoint.temporary.then_some(true),
            text: (!waypoint.text.is_empty()).then(|| waypoint.text.clone()),
            title: (!waypoint.title.is_empty()).then(|| waypoint.title.clone()),
            guid: (!waypoint.guid.is_empty()).then(|| waypoint.guid.clone()),
        }
    }
}

impl From<WaypointProto> for Waypoint {
    fn from(value: WaypointProto) -> Self {
        let position = value.position.unwrap_or_default();
        Self {
            position: WaypointPosition {
                x: position.x.unwrap_or(0.0),
                y: position.y.unwrap_or(0.0),
                z: position.z.unwrap_or(0.0),
            },
            title: value.title.unwrap_or_default(),
            text: value.text.unwrap_or_default(),
            color: value.color.unwrap_or(0),
            icon: value.icon.unwrap_or_else(default_icon),
            show_in_world: value.show_in_world.unwrap_or(false),
            pinned: value.pinned.unwrap_or(false),
            owning_player_uid: value.owning_player_uid.unwrap_or_default(),
            owning_player_group_id: value.owning_player_group_id.unwrap_or(-1),
            temporary: value.temporary.unwrap_or(false),
            guid: value
                .guid
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        }
    }
}

pub fn encode_list(waypoints: &[Waypoint]) -> Vec<u8> {
    WaypointListProto {
        items: waypoints.iter().map(WaypointProto::from).collect(),
    }
    .encode_to_vec()
}

pub fn decode_list(data: &[u8]) -> Result<Vec<Waypoint>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let list = WaypointListProto::decode(data).context("decode playerMapMarkers_v2")?;
    Ok(list.items.into_iter().map(Waypoint::from).collect())
}

/// Read the pre-1.20 `playerMapMarkers` JSON representation.
pub fn decode_legacy_json(data: &[u8]) -> Result<Vec<Waypoint>> {
    let value: serde_json::Value =
        serde_json::from_slice(data).context("parse legacy playerMapMarkers")?;
    let Some(array) = value.as_array() else {
        return Ok(Vec::new());
    };
    let mut result = Vec::with_capacity(array.len());
    for entry in array {
        let Some(object) = entry.as_object() else {
            continue;
        };
        let field = |name: &str| {
            object
                .get(name)
                .or_else(|| object.get(&name.to_lowercase()))
        };
        let position = field("Position").or_else(|| field("position"));
        let coordinate = |name: &str| {
            position
                .and_then(|value| value.get(name))
                .or_else(|| position.and_then(|value| value.get(&name.to_lowercase())))
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0)
        };
        let string = |name: &str| {
            field(name)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let text = string("Text");
        let title = {
            let title = string("Title");
            if title.is_empty() && !text.is_empty() {
                text.clone()
            } else {
                title
            }
        };
        result.push(Waypoint {
            position: WaypointPosition {
                x: coordinate("X"),
                y: coordinate("Y"),
                z: coordinate("Z"),
            },
            title,
            text,
            color: field("Color")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0) as i32,
            icon: {
                let icon = string("Icon");
                if icon.is_empty() {
                    default_icon()
                } else {
                    icon
                }
            },
            show_in_world: field("ShowInWorld")
                .or_else(|| field("showInWorld"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            pinned: field("Pinned")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            owning_player_uid: string("OwningPlayerUid"),
            owning_player_group_id: field("OwningPlayerGroupId")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(-1) as i32,
            temporary: field("Temporary")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            guid: {
                let guid = string("Guid");
                if guid.is_empty() {
                    uuid::Uuid::new_v4().to_string()
                } else {
                    guid
                }
            },
        });
    }
    Ok(result)
}

#[derive(Clone, PartialEq, Message)]
struct MapLayerDataProto {
    // ProtoBuf.NET `ImplicitFields.AllPublic` orders members alphabetically:
    // Data is field 1 and ForMapLayer is field 2.
    #[prost(bytes = "vec", optional, tag = "1")]
    data: Option<Vec<u8>>,
    #[prost(string, optional, tag = "2")]
    for_map_layer: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct MapLayerUpdateProto {
    #[prost(message, repeated, tag = "1")]
    maplayers: Vec<MapLayerDataProto>,
}

/// Send the visible waypoint list in the same `MapLayerUpdate` the vanilla
/// `WaypointMapLayer.ResendWaypoints` uses.
pub fn send_to_player(state: &ServerState, player: &PlayerHandle) {
    let groups: HashSet<i32> = state
        .groups
        .groups_for(&player.uid)
        .into_iter()
        .map(|group| group.uid)
        .collect();
    let visible: Vec<Waypoint> = state
        .world
        .waypoints()
        .into_iter()
        .filter(|waypoint| {
            waypoint.owning_player_uid == player.uid
                || groups.contains(&waypoint.owning_player_group_id)
        })
        .collect();
    let payload = map_layer_payload(WAYPOINT_LAYER, encode_list(&visible));
    let frame: Arc<[u8]> = packets::frame(
        &packets::custom_packet(WORLDMAP_CHANNEL, MAP_LAYER_UPDATE_MESSAGE, payload),
        state.config.compress_packets(),
    )
    .into();
    player.outbound.push(Outbound::Frame(frame));
}

/// Encode one `MapLayerUpdate` message carrying `data` for `for_map_layer`.
pub fn map_layer_payload(for_map_layer: &str, data: Vec<u8>) -> Vec<u8> {
    MapLayerUpdateProto {
        maplayers: vec![MapLayerDataProto {
            data: Some(data),
            for_map_layer: Some(for_map_layer.to_string()),
        }],
    }
    .encode_to_vec()
}

/// The `OnViewChanged` packet is only a trigger to resend client-side map
/// layers; waypoints are not spatially culled by vanilla.
pub fn resend(state: &ServerState, player: &PlayerHandle) {
    send_to_player(state, player);
}

#[derive(Default)]
pub struct WaypointManager {
    waypoints: RwLock<Vec<Waypoint>>,
    death_waypointing: RwLock<HashMap<String, bool>>,
}

impl WaypointManager {
    pub fn snapshot(&self) -> Vec<Waypoint> {
        self.waypoints.read().expect("waypoints lock").clone()
    }

    pub fn replace(&self, waypoints: Vec<Waypoint>) {
        *self.waypoints.write().expect("waypoints lock") = waypoints;
    }

    pub fn add(&self, waypoint: Waypoint) -> usize {
        let mut waypoints = self.waypoints.write().expect("waypoints lock");
        let owner = waypoint.owning_player_uid.clone();
        waypoints.push(waypoint);
        waypoints
            .iter()
            .filter(|waypoint| waypoint.owning_player_uid == owner)
            .count()
            .saturating_sub(1)
    }

    pub fn own(&self, uid: &str) -> Vec<Waypoint> {
        self.waypoints
            .read()
            .expect("waypoints lock")
            .iter()
            .filter(|waypoint| waypoint.owning_player_uid == uid)
            .cloned()
            .collect()
    }

    pub fn remove_own(&self, uid: &str, index: usize) -> Option<Waypoint> {
        let mut waypoints = self.waypoints.write().expect("waypoints lock");
        let positions: Vec<usize> = waypoints
            .iter()
            .enumerate()
            .filter(|(_, waypoint)| waypoint.owning_player_uid == uid)
            .map(|(index, _)| index)
            .collect();
        let position = *positions.get(index)?;
        Some(waypoints.remove(position))
    }

    pub fn modify_own(&self, uid: &str, index: usize, mutate: impl FnOnce(&mut Waypoint)) -> bool {
        let mut waypoints = self.waypoints.write().expect("waypoints lock");
        let Some(waypoint) = waypoints
            .iter_mut()
            .filter(|waypoint| waypoint.owning_player_uid == uid)
            .nth(index)
        else {
            return false;
        };
        mutate(waypoint);
        true
    }

    pub fn remove_owned_title(&self, uid: &str, title: &str) {
        self.waypoints
            .write()
            .expect("waypoints lock")
            .retain(|waypoint| waypoint.owning_player_uid != uid || waypoint.title != title);
    }

    pub fn death_setting(&self, uid: &str) -> Option<bool> {
        self.death_waypointing
            .read()
            .expect("death waypoint lock")
            .get(uid)
            .copied()
    }

    pub fn set_death_setting(&self, uid: &str, value: bool) {
        self.death_waypointing
            .write()
            .expect("death waypoint lock")
            .insert(uid.to_string(), value);
    }

    pub fn death_settings(&self) -> HashMap<String, bool> {
        self.death_waypointing
            .read()
            .expect("death waypoint lock")
            .clone()
    }

    pub fn replace_death_settings(&self, settings: HashMap<String, bool>) {
        *self.death_waypointing.write().expect("death waypoint lock") = settings;
    }
}

pub fn death_waypoint_enabled(state: &ServerState, uid: &str, default: bool) -> bool {
    state.world.death_waypointing(uid).unwrap_or(default)
}

/// The vanilla death marker: grey gravestone pin titled "You died here", with
/// any previous death marker for the same player removed first.
pub fn add_death_waypoint(state: &ServerState, player: &PlayerHandle, position: (f64, f64, f64)) {
    if !state.config.allow_map
        || !state.config.allow_deathwaypointing
        || !death_waypoint_enabled(state, &player.uid, true)
    {
        return;
    }
    state
        .world
        .remove_waypoints_with_title(&player.uid, "You died here");
    let mut waypoint = Waypoint::new(&player.uid, position, "You died here", 0xFFC8C8C8u32 as i32);
    waypoint.icon = "gravestone".to_string();
    waypoint.pinned = true;
    state.world.add_waypoint(waypoint);
    state.world.mark_dirty();
    resend(state, player);
}

pub fn encode_bool_moddata(value: bool) -> Vec<u8> {
    // ProtoBuf.NET `Serializer.Serialize(bool)` writes field 1.
    vec![0x08, u8::from(value)]
}

pub fn decode_bool_moddata(data: &[u8]) -> Option<bool> {
    if data.len() < 2 || data[0] != 0x08 {
        return None;
    }
    Some(data[1] != 0)
}

pub fn encode_layers_for_test(waypoints: &[Waypoint]) -> Vec<u8> {
    MapLayerUpdateProto {
        maplayers: vec![MapLayerDataProto {
            data: Some(encode_list(waypoints)),
            for_map_layer: Some(WAYPOINT_LAYER.to_string()),
        }],
    }
    .encode_to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_bytes(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn protobuf_round_trip_matches_vanilla_field_layout() {
        let waypoint = Waypoint {
            position: WaypointPosition {
                x: 1.25,
                y: 64.5,
                z: -3.75,
            },
            title: "Home".to_string(),
            color: 0xFF112233u32 as i32,
            icon: "circle".to_string(),
            pinned: true,
            owning_player_uid: "uid-1".to_string(),
            guid: "11111111-2222-3333-4444-555555555555".to_string(),
            ..Waypoint::default()
        };
        let bytes = encode_list(&[waypoint.clone()]);
        // Exact output of SysVintagestory's ProtoBuf.NET serializer for the
        // same list/waypoint (see WaypointMapLayer's playerMapMarkers_v2).
        let expected = hex_bytes(
            "0A7008B3C4C4F8FFFFFFFFFF011206636972636C6518FFFFFFFFFFFFFFFFFF0122057569642D312801321B09000000000000F43F110000000000205040190000000000000EC05204486F6D655A2431313131313131312D323232322D333333332D343434342D353535353535353535353535",
        );
        assert_eq!(bytes, expected);
        let decoded = decode_list(&bytes).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].title, "Home");
        assert_eq!(decoded[0].owning_player_group_id, -1);
        assert_eq!(decoded[0].position.y, 64.5);
    }

    #[test]
    fn map_layer_update_matches_vanilla_protobuf_layout() {
        let payload = MapLayerUpdateProto {
            maplayers: vec![MapLayerDataProto {
                data: Some(vec![1, 2, 3]),
                for_map_layer: Some("waypoints".to_string()),
            }],
        }
        .encode_to_vec();
        assert_eq!(
            payload,
            vec![
                0x0A, 0x10, 0x0A, 0x03, 0x01, 0x02, 0x03, 0x12, 0x09, b'w', b'a', b'y', b'p', b'o',
                b'i', b'n', b't', b's',
            ]
        );
    }

    #[test]
    fn legacy_json_and_death_setting_codecs() {
        let json = br#"[{"Position":{"X":1.0,"Y":2.0,"Z":3.0},"Title":"Old","Color":-1,"Icon":"circle","Pinned":true,"OwningPlayerUid":"u"}]"#;
        let waypoints = decode_legacy_json(json).unwrap();
        assert_eq!(waypoints[0].title, "Old");
        assert_eq!(waypoints[0].position.z, 3.0);
        assert_eq!(decode_bool_moddata(&encode_bool_moddata(true)), Some(true));
        assert_eq!(
            decode_bool_moddata(&encode_bool_moddata(false)),
            Some(false)
        );
    }
}
