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

    /// `Cuboidi.Contains(BlockPos)`: the max corner is exclusive, as in
    /// vanilla claims (`/land` areas and `BuildProtected` structure
    /// locations alike).
    pub fn contains(&self, pos: (i32, i32, i32)) -> bool {
        pos.0 >= self.x1
            && pos.0 < self.x2
            && pos.1 >= self.y1
            && pos.1 < self.y2
            && pos.2 >= self.z1
            && pos.2 < self.z2
    }

    /// `Cuboidi.Intersects`.
    pub fn intersects(&self, other: &Cuboid) -> bool {
        other.x2 > self.x1
            && other.x1 < self.x2
            && other.y2 > self.y1
            && other.y1 < self.y2
            && other.z2 > self.z1
            && other.z1 < self.z2
    }

    /// `Cuboidi.SizeXYZ`.
    pub fn volume(&self) -> i64 {
        let x = (self.x2 - self.x1).max(0) as i64;
        let y = (self.y2 - self.y1).max(0) as i64;
        let z = (self.z2 - self.z1).max(0) as i64;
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

/// `WorldMap.ServerLandClaim.LastKnownOwnerName`.
const SERVER_CLAIMANT: &str = "Server";

/// `ServerWorldMap.RegionSize`: 16 chunks of 32 blocks.
const REGION_SIZE: i32 = 512;

/// The parts of a player that `WorldMap.TestBlockAccess` reads.
#[derive(Debug, Clone)]
pub struct Accessor {
    pub uid: String,
    pub group_uids: Vec<i32>,
    /// 0 guest, 1 survival, 2 creative, 3 spectator.
    pub game_mode: i32,
    pub alive: bool,
    pub privilege_level: i32,
    /// `Privilege.buildblocks` (`build`).
    pub build: bool,
    /// `Privilege.useblock`.
    pub use_block: bool,
    pub build_everywhere: bool,
    pub use_everywhere: bool,
}

impl Accessor {
    pub fn of(player: &PlayerHandle, group_uids: Vec<i32>) -> Self {
        Self {
            uid: player.uid.clone(),
            group_uids,
            game_mode: player.game_mode(),
            alive: player.alive.load(std::sync::atomic::Ordering::Acquire),
            privilege_level: crate::roles::privilege_level(&player.role()),
            build: player_has_privilege(player, "build"),
            use_block: player_has_privilege(player, "useblock"),
            build_everywhere: player_has_privilege(player, "buildblockseverywhere"),
            use_everywhere: player_has_privilege(player, "useblockseverywhere"),
        }
    }

    /// `World.PlayerByUid`: the online player, else the saved role and game
    /// mode of a known offline one.
    pub fn of_uid(state: &ServerState, uid: &str) -> Option<Self> {
        let group_uids = state
            .groups
            .groups_for(uid)
            .iter()
            .map(|group| group.uid)
            .collect();
        if let Some(player) = state.world.player_by_uid(uid) {
            return Some(Self::of(&player, group_uids));
        }
        let role = state.world.role(uid)?;
        let privileges = crate::roles::privileges(&role).unwrap_or_default();
        let has = |name: &str| role == "admin" || privileges.iter().any(|p| p == name);
        Some(Self {
            uid: uid.to_string(),
            group_uids,
            game_mode: state.world.game_mode(uid).unwrap_or(1),
            alive: true,
            privilege_level: crate::roles::privilege_level(&role),
            build: has("build"),
            use_block: has("useblock"),
            build_everywhere: has("buildblockseverywhere"),
            use_everywhere: has("useblockseverywhere"),
        })
    }

    fn creative(&self) -> bool {
        self.game_mode == 2
    }
}

impl Claim {
    /// `LandClaim.TestPlayerAccess(...) != Denied`. Structure claims have no
    /// owner uid, so only creative players above their protection level, and
    /// explicitly permitted players or groups, get through.
    fn grants(&self, who: &Accessor, flag: u8) -> bool {
        if who.uid == self.owner_uid {
            return true;
        }
        if who.privilege_level > self.protection_level && who.creative() {
            return true;
        }
        if self
            .permitted
            .get(&who.uid)
            .is_some_and(|flags| flags & flag != 0)
        {
            return true;
        }
        who.group_uids.iter().any(|uid| {
            self.permitted_groups
                .get(uid)
                .is_some_and(|flags| flags & flag != 0)
        })
    }

    /// Whether `RebuildLandClaimPartitions` files this claim under region
    /// `(rx, rz)`.
    fn in_region(&self, rx: i32, rz: i32) -> bool {
        self.areas.iter().any(|area| {
            (area.x1 / REGION_SIZE..=area.x2 / REGION_SIZE).contains(&rx)
                && (area.z1 / REGION_SIZE..=area.z2 / REGION_SIZE).contains(&rz)
        })
    }
}

/// `WorldMap.GetBlockingLandClaimant`: the owner name of the claim that
/// denies `flag` at `pos`, if any. Players with a negative privilege level
/// are blocked by the server pseudo-claim anywhere in a region that holds a
/// claim.
pub fn blocking_claimant(
    claims: &[Claim],
    who: &Accessor,
    pos: (i32, i32, i32),
    flag: u8,
) -> Option<String> {
    let (rx, rz) = (pos.0 / REGION_SIZE, pos.2 / REGION_SIZE);
    let mut region_has_claims = false;
    for claim in claims {
        if !claim.in_region(rx, rz) {
            continue;
        }
        region_has_claims = true;
        if !claim.contains(pos) {
            continue;
        }
        let blocks = if flag == TRAVERSE {
            !claim.allow_traverse_everyone
                && !claim.allow_use_everyone
                && !claim.grants(who, TRAVERSE)
                && !claim.grants(who, USE)
        } else {
            !claim.grants(who, flag) && !(claim.allow_use_everyone && flag == USE)
        };
        if blocks {
            return Some(claim.owner_name.clone());
        }
    }
    (region_has_claims && who.privilege_level < 0).then(|| SERVER_CLAIMANT.to_string())
}

/// Claim part of `WorldMap.testBlockAccessInternal`: creative players with
/// `buildblockseverywhere` / `useblockseverywhere` ignore claims.
pub fn claim_blocks(
    claims: &[Claim],
    who: &Accessor,
    pos: (i32, i32, i32),
    flag: u8,
) -> Option<String> {
    let bypass = who.creative()
        && if flag == USE {
            who.use_everywhere
        } else {
            who.build_everywhere
        };
    if bypass {
        return None;
    }
    // `testBlockAccessInternal` treats every flag but `Use` as a build.
    let flag = if flag == USE { USE } else { BUILD_OR_BREAK };
    blocking_claimant(claims, who, pos, flag)
}

/// `BEBomb.HasPermissionToUse`: the first claim whose areas intersect the
/// blast cube decides whether the igniting player may set the bomb off.
pub fn bomb_permitted(
    claims: &[Claim],
    igniter: Option<&Accessor>,
    pos: (i32, i32, i32),
    blast_radius: f64,
) -> bool {
    let rad = blast_radius.ceil() as i32;
    let blast = Cuboid::new(
        (pos.0 - rad, pos.1 - rad, pos.2 - rad),
        (pos.0 + rad, pos.1 + rad, pos.2 + rad),
    );
    let Some(claim) = claims
        .iter()
        .find(|claim| claim.areas.iter().any(|area| area.intersects(&blast)))
    else {
        return true;
    };
    igniter.is_some_and(|who| claim.grants(who, BUILD_OR_BREAK))
}

/// A denied `WorldMap.TestBlockAccess`: the `EnumWorldAccessResponse` name
/// in lower case and the claimant it reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denied {
    pub response: &'static str,
    pub claimant: Option<String>,
}

impl Denied {
    /// Error code and lang parameter that `HandleBlockPlaceOrBreak` passes to
    /// `SendIngameError`; the client shows `ingameerror-<code>`.
    pub fn build_error(&self) -> (String, String) {
        match self.claimant.as_deref() {
            Some(claimant) if claimant.starts_with("custommessage-") => (
                format!(
                    "noprivilege-buildbreak-{}",
                    &claimant["custommessage-".len()..]
                ),
                claimant.to_string(),
            ),
            Some(claimant) => (
                format!("noprivilege-buildbreak-{}", self.response),
                claimant.to_string(),
            ),
            None => (
                format!("noprivilege-buildbreak-{}", self.response),
                "?".to_string(),
            ),
        }
    }
}

/// `WorldMap.TestBlockAccess` without mod event handlers.
pub fn test_block_access(
    claims: &[Claim],
    who: &Accessor,
    pos: (i32, i32, i32),
    flag: u8,
) -> Result<(), Denied> {
    let deny = |response, claimant: &str| {
        Err(Denied {
            response,
            claimant: Some(claimant.to_string()),
        })
    };
    if who.game_mode == 3 {
        return deny("inspectatormode", "custommessage-inspectatormode");
    }
    if !who.alive {
        return deny("playerdead", "custommessage-dead");
    }
    if flag == BUILD_OR_BREAK {
        if who.game_mode == 0 {
            return deny("inguestmode", "custommessage-inguestmode");
        }
        if !who.build {
            return deny("noprivilege", "custommessage-nobuildprivilege");
        }
    } else if !who.use_block {
        return deny("noprivilege", "custommessage-nouseprivilege");
    }
    match claim_blocks(claims, who, pos, flag) {
        Some(claimant) => Err(Denied {
            response: "landclaimed",
            claimant: Some(claimant),
        }),
        None => Ok(()),
    }
}

/// Whether the claims at `pos` let `player` do `flag` (claim part only).
pub fn can_access(
    claims: &[Claim],
    player: &PlayerHandle,
    group_uids: &[i32],
    pos: (i32, i32, i32),
    flag: u8,
) -> bool {
    claim_blocks(
        claims,
        &Accessor::of(player, group_uids.to_vec()),
        pos,
        flag,
    )
    .is_none()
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
    fn cuboids_are_max_exclusive_and_normalized() {
        let cuboid = Cuboid::new((5, 6, 7), (1, 2, 3));
        assert!(cuboid.contains((1, 2, 3)));
        assert!(cuboid.contains((4, 5, 6)));
        assert!(!cuboid.contains((5, 6, 7)));
        assert!(!cuboid.contains((4, 5, 7)));
        assert!(!cuboid.contains((0, 2, 3)));
        assert_eq!(cuboid.volume(), 4 * 4 * 4);
    }

    fn trader_claim() -> Claim {
        Claim {
            owner_uid: String::new(),
            owner_name: "Trader".to_string(),
            description: "Trader Perimeter".to_string(),
            protection_level: 10,
            areas: vec![Cuboid::new((1000, 100, 1000), (1020, 110, 1020))],
            allow_use_everyone: true,
            allow_traverse_everyone: true,
            ..Claim::default()
        }
    }

    fn survivor(privilege_level: i32) -> Accessor {
        Accessor {
            uid: "player".to_string(),
            group_uids: Vec::new(),
            game_mode: 1,
            alive: true,
            privilege_level,
            build: true,
            use_block: true,
            build_everywhere: true,
            use_everywhere: true,
        }
    }

    #[test]
    fn trader_outposts_cannot_be_broken_even_by_survival_admins() {
        let claims = [trader_claim()];
        let admin = survivor(99999);
        let inside = (1005, 105, 1005);
        let denied = test_block_access(&claims, &admin, inside, BUILD_OR_BREAK).unwrap_err();
        assert_eq!(denied.response, "landclaimed");
        assert_eq!(
            denied.build_error(),
            (
                "noprivilege-buildbreak-landclaimed".to_string(),
                "Trader".to_string()
            )
        );
        // Everyone may use and walk through the outpost.
        assert!(test_block_access(&claims, &admin, inside, USE).is_ok());
        // The max corner is outside, like vanilla's `Cuboidi`.
        assert!(test_block_access(&claims, &admin, (1020, 105, 1005), BUILD_OR_BREAK).is_ok());
    }

    #[test]
    fn creative_players_bypass_claims_like_vanilla() {
        let claims = [trader_claim()];
        let inside = (1005, 105, 1005);
        let mut creative = survivor(0);
        creative.game_mode = 2;
        // `buildblockseverywhere` in creative skips claims entirely.
        assert!(test_block_access(&claims, &creative, inside, BUILD_OR_BREAK).is_ok());
        // Without it, only a privilege level above the claim's protection
        // level helps.
        creative.build_everywhere = false;
        assert!(test_block_access(&claims, &creative, inside, BUILD_OR_BREAK).is_err());
        creative.privilege_level = 11;
        assert!(test_block_access(&claims, &creative, inside, BUILD_OR_BREAK).is_ok());
    }

    #[test]
    fn denials_use_vanilla_error_codes() {
        let claims = [trader_claim()];
        let pos = (0, 100, 0);
        let mut who = survivor(0);
        who.game_mode = 0;
        assert_eq!(
            test_block_access(&claims, &who, pos, BUILD_OR_BREAK)
                .unwrap_err()
                .build_error()
                .0,
            "noprivilege-buildbreak-inguestmode"
        );
        who.game_mode = 1;
        who.alive = false;
        assert_eq!(
            test_block_access(&claims, &who, pos, BUILD_OR_BREAK)
                .unwrap_err()
                .build_error()
                .0,
            "noprivilege-buildbreak-dead"
        );
        who.alive = true;
        who.build = false;
        assert_eq!(
            test_block_access(&claims, &who, pos, BUILD_OR_BREAK)
                .unwrap_err()
                .build_error()
                .0,
            "noprivilege-buildbreak-nobuildprivilege"
        );
    }

    #[test]
    fn story_claims_use_their_custom_message() {
        let mut claim = trader_claim();
        claim.owner_name = "custommessage-nadiya".to_string();
        let denied = test_block_access(&[claim], &survivor(0), (1005, 105, 1005), BUILD_OR_BREAK)
            .unwrap_err();
        assert_eq!(denied.build_error().0, "noprivilege-buildbreak-nadiya");
    }

    #[test]
    fn bombs_next_to_an_outpost_fizzle() {
        let claims = [trader_claim()];
        let player = survivor(99999);
        // Blast cube (radius 4) reaches one block into the claim.
        assert!(!bomb_permitted(
            &claims,
            Some(&player),
            (1023, 105, 1005),
            4.0
        ));
        // Just out of reach.
        assert!(bomb_permitted(
            &claims,
            Some(&player),
            (1024, 105, 1005),
            4.0
        ));
        let mut creative = player;
        creative.game_mode = 2;
        assert!(bomb_permitted(
            &claims,
            Some(&creative),
            (1023, 105, 1005),
            4.0
        ));
    }

    #[test]
    fn negative_privilege_players_are_blocked_in_claimed_regions() {
        let claims = [trader_claim()];
        let visitor = survivor(-1);
        // Same 512-block region as the claim, outside it.
        assert_eq!(
            blocking_claimant(&claims, &visitor, (700, 100, 700), BUILD_OR_BREAK),
            Some("Server".to_string())
        );
        // A region without claims.
        assert_eq!(
            blocking_claimant(&claims, &visitor, (5000, 100, 5000), BUILD_OR_BREAK),
            None
        );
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
