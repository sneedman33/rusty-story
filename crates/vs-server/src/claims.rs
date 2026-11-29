//! Land claims, claim permissions and the `/land` command state.
//!
//! Claims are stored in the writable `.vcdbs` and mirrored to clients through the
//! vanilla `LandClaims` packet. Protection follows the vanilla access flags:
//! `BuildOrBreak = 1`, `Use = 2`, `Traverse = 4`.

use std::collections::HashMap;
use std::sync::Mutex;

use prost::Message;
use serde::{Deserialize, Serialize};
use vs_proto as proto;

use crate::commands::player_has_privilege;
use crate::session::ServerState;
use crate::world::PlayerHandle;

pub const BUILD_OR_BREAK: u8 = 1;
pub const USE: u8 = 2;
pub const TRAVERSE: u8 = 4;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Cuboid {
    pub x1: i32,
    pub y1: i32,
    pub z1: i32,
    pub x2: i32,
    pub y2: i32,
    pub z2: i32,
}

impl Cuboid {
    pub fn new(a: (i32, i32, i32), b: (i32, i32, i32)) -> Self {
        Self {
            x1: a.0.min(b.0),
            y1: a.1.min(b.1),
            z1: a.2.min(b.2),
            x2: a.0.max(b.0),
            y2: a.1.max(b.1),
            z2: a.2.max(b.2),
        }
    }

    pub fn contains(&self, pos: (i32, i32, i32)) -> bool {
        pos.0 >= self.x1
            && pos.0 <= self.x2
            && pos.1 >= self.y1
            && pos.1 <= self.y2
            && pos.2 >= self.z1
            && pos.2 <= self.z2
    }

    pub fn volume(&self) -> i64 {
        let x = (self.x2 - self.x1 + 1).max(0) as i64;
        let y = (self.y2 - self.y1 + 1).max(0) as i64;
        let z = (self.z2 - self.z1 + 1).max(0) as i64;
        x * y * z
    }

    fn to_net(&self) -> NetCuboid {
        NetCuboid {
            x1: self.x1,
            y1: self.y1,
            z1: self.z1,
            x2: self.x2,
            y2: self.y2,
            z2: self.z2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Claim {
    #[serde(default)]
    pub owner_uid: String,
    #[serde(default)]
    pub owner_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_protection")]
    pub protection_level: i32,
    #[serde(default)]
    pub areas: Vec<Cuboid>,
    #[serde(default)]
    pub permitted: HashMap<String, u8>,
    #[serde(default)]
    pub permitted_names: HashMap<String, String>,
    /// Group uid -> access flags.
    #[serde(default)]
    pub permitted_groups: HashMap<i32, u8>,
    #[serde(default)]
    pub allow_use_everyone: bool,
    #[serde(default)]
    pub allow_traverse_everyone: bool,
}

fn default_protection() -> i32 {
    1
}

impl Claim {
    pub fn contains(&self, pos: (i32, i32, i32)) -> bool {
        self.areas.iter().any(|area| area.contains(pos))
    }

    pub fn volume(&self) -> i64 {
        self.areas.iter().map(Cuboid::volume).sum()
    }

    pub fn to_net_bytes(&self) -> Vec<u8> {
        let net = NetClaim {
            areas: self.areas.iter().map(Cuboid::to_net).collect(),
            protection_level: self.protection_level,
            owned_by_entity_id: 0,
            owner_uid: self.owner_uid.clone(),
            owner_group_uid: 0,
            owner_name: self.owner_name.clone(),
            description: self.description.clone(),
            permitted_group_ids: self
                .permitted_groups
                .iter()
                .map(|(&uid, &flags)| (uid, i32::from(flags)))
                .collect(),
            allow_use_everyone: self.allow_use_everyone,
            allow_traverse_everyone: self.allow_traverse_everyone,
        };
        net.encode_to_vec()
    }
}

#[derive(Debug, Clone)]
pub struct PendingClaim {
    pub claim: Claim,
    pub start: Option<(i32, i32, i32)>,
    pub end: Option<(i32, i32, i32)>,
    pub is_new: bool,
    pub original_index: Option<usize>,
}

#[derive(Default)]
pub struct ClaimPending {
    pending: Mutex<HashMap<String, PendingClaim>>,
}

impl ClaimPending {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin(&self, player: &PlayerHandle) -> PendingClaim {
        let claim = Claim {
            owner_uid: player.uid.clone(),
            owner_name: player.name.clone(),
            protection_level: 1,
            ..Claim::default()
        };
        let pending = PendingClaim {
            claim,
            start: None,
            end: None,
            is_new: true,
            original_index: None,
        };
        self.pending
            .lock()
            .expect("claim pending lock")
            .insert(player.uid.clone(), pending.clone());
        pending
    }

    pub fn get(&self, uid: &str) -> Option<PendingClaim> {
        self.pending
            .lock()
            .expect("claim pending lock")
            .get(uid)
            .cloned()
    }

    pub fn put(&self, uid: &str, pending: PendingClaim) {
        self.pending
            .lock()
            .expect("claim pending lock")
            .insert(uid.to_string(), pending);
    }

    pub fn remove(&self, uid: &str) -> Option<PendingClaim> {
        self.pending.lock().expect("claim pending lock").remove(uid)
    }
}

pub fn access_flags(name: &str) -> Option<u8> {
    match name.to_ascii_lowercase().as_str() {
        "use" => Some(USE | TRAVERSE),
        "traverse" => Some(TRAVERSE),
        "all" | "build" | "break" => Some(BUILD_OR_BREAK | USE | TRAVERSE),
        "none" => Some(0),
        _ => None,
    }
}

/// Vanilla-style access check. Admins/`controlserver` bypass claims.
pub fn can_access(
    enabled: bool,
    claims: &[Claim],
    player: &PlayerHandle,
    group_uids: &[i32],
    pos: (i32, i32, i32),
    flag: u8,
) -> bool {
    if !enabled || player_has_privilege(player, "controlserver") {
        return true;
    }
    let Some(claim) = claims.iter().find(|claim| claim.contains(pos)) else {
        return true;
    };
    if claim.owner_uid == player.uid || claim.protection_level <= 0 {
        return true;
    }
    if flag & USE != 0 && claim.allow_use_everyone {
        return true;
    }
    if flag & TRAVERSE != 0 && claim.allow_traverse_everyone {
        return true;
    }
    let permitted = claim.permitted.get(&player.uid).copied().unwrap_or(0);
    if permitted & flag != 0 {
        return true;
    }
    group_uids.iter().any(|uid| {
        claim
            .permitted_groups
            .get(uid)
            .copied()
            .unwrap_or(0)
            & flag
            != 0
    })
}

pub fn packet(claims: &[Claim]) -> proto::LandClaims {
    proto::LandClaims {
        allclaims: claims
            .iter()
            .map(|claim| proto::LandClaim {
                data: Some(claim.to_net_bytes()),
            })
            .collect(),
        addclaims: Vec::new(),
    }
}

pub fn broadcast_packet(state: &ServerState) {
    let claims = state.world.all_claims();
    let packet = crate::packets::land_claims(packet(&claims));
    state.world.broadcast(&packet, None);
}

pub fn claim_count(state: &ServerState, uid: &str) -> usize {
    state
        .world
        .all_claims()
        .iter()
        .filter(|claim| claim.owner_uid == uid)
        .count()
}

pub fn owned_claims(state: &ServerState, uid: &str) -> Vec<(usize, Claim)> {
    state
        .world
        .all_claims()
        .into_iter()
        .enumerate()
        .filter(|(_, claim)| claim.owner_uid == uid)
        .collect()
}

#[derive(Clone, PartialEq, Message)]
struct NetCuboid {
    #[prost(int32, tag = "1")]
    x1: i32,
    #[prost(int32, tag = "2")]
    y1: i32,
    #[prost(int32, tag = "3")]
    z1: i32,
    #[prost(int32, tag = "4")]
    x2: i32,
    #[prost(int32, tag = "5")]
    y2: i32,
    #[prost(int32, tag = "6")]
    z2: i32,
}

#[derive(Clone, PartialEq, Message)]
struct NetClaim {
    #[prost(message, repeated, tag = "1")]
    areas: Vec<NetCuboid>,
    #[prost(int32, tag = "2")]
    protection_level: i32,
    #[prost(int64, tag = "3")]
    owned_by_entity_id: i64,
    #[prost(string, tag = "4")]
    owner_uid: String,
    #[prost(uint32, tag = "5")]
    owner_group_uid: u32,
    #[prost(string, tag = "6")]
    owner_name: String,
    #[prost(string, tag = "7")]
    description: String,
    #[prost(map = "int32, int32", tag = "8")]
    permitted_group_ids: HashMap<i32, i32>,
    #[prost(bool, tag = "11")]
    allow_use_everyone: bool,
    #[prost(bool, tag = "12")]
    allow_traverse_everyone: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(a: (i32, i32, i32), b: (i32, i32, i32)) -> Claim {
        Claim {
            owner_uid: "owner".to_string(),
            owner_name: "Owner".to_string(),
            protection_level: 1,
            areas: vec![Cuboid::new(a, b)],
            ..Claim::default()
        }
    }

    #[test]
    fn cuboids_are_inclusive_and_normalized() {
        let cuboid = Cuboid::new((5, 6, 7), (1, 2, 3));
        assert!(cuboid.contains((1, 2, 3)));
        assert!(cuboid.contains((5, 6, 7)));
        assert!(!cuboid.contains((0, 2, 3)));
        assert_eq!(cuboid.volume(), 5 * 5 * 5);
    }

    #[test]
    fn claim_packet_round_trips_protobuf_fields() {
        let claim = claim((1, 2, 3), (4, 5, 6));
        let bytes = claim.to_net_bytes();
        let decoded = NetClaim::decode(bytes.as_slice()).expect("decode claim");
        assert_eq!(decoded.areas.len(), 1);
        assert_eq!(decoded.owner_uid, "owner");
        assert_eq!(decoded.owner_name, "Owner");
        assert_eq!(decoded.protection_level, 1);
    }

    #[test]
    fn access_flags_are_parsed_like_vanilla() {
        assert_eq!(access_flags("use"), Some(USE | TRAVERSE));
        assert_eq!(access_flags("traverse"), Some(TRAVERSE));
        assert_eq!(access_flags("all"), Some(BUILD_OR_BREAK | USE | TRAVERSE));
        assert_eq!(access_flags("bogus"), None);
    }
}
