//! Player groups and group chat.
//!
//! Mirrors the vanilla `PlayerGroup` model: a numeric id, owner uid, name,
//! membership levels (member/op/owner), invite-only or open joining, and a
//! short chat history. Groups persist through the `.vcdbs` server state with the rest of
//! the live state.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use vs_proto as proto;

use crate::outbound::Outbound;
use crate::packets;
use crate::session::ServerState;
use crate::world::PlayerHandle;

pub const MEMBERSHIP_NONE: i32 = 0;
pub const MEMBERSHIP_MEMBER: i32 = 1;
pub const MEMBERSHIP_OP: i32 = 2;
pub const MEMBERSHIP_OWNER: i32 = 3;
pub const MAX_GROUP_HISTORY: usize = 20;
pub const MAX_OWNED_GROUPS: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupMember {
    pub uid: String,
    pub name: String,
    pub level: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupChatEntry {
    pub message: String,
    pub chat_type: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupData {
    pub uid: i32,
    pub name: String,
    pub owner_uid: String,
    #[serde(default)]
    pub join_policy: String,
    #[serde(default)]
    pub members: Vec<GroupMember>,
    #[serde(default)]
    pub chat: Vec<GroupChatEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedGroups {
    #[serde(default = "default_next_uid")]
    pub next_uid: i32,
    #[serde(default)]
    pub groups: Vec<GroupData>,
}

fn default_next_uid() -> i32 {
    1
}

impl Default for SavedGroups {
    fn default() -> Self {
        Self {
            next_uid: 1,
            groups: Vec::new(),
        }
    }
}

#[derive(Default)]
pub struct GroupManager {
    data: Mutex<SavedGroups>,
    invites: Mutex<HashMap<String, i32>>,
    disband_requests: Mutex<HashMap<i32, i32>>,
    no_invites: Mutex<HashSet<String>>,
    history_size: usize,
    max_owned: usize,
}

impl GroupManager {
    pub fn new() -> Self {
        Self::new_with(MAX_GROUP_HISTORY, MAX_OWNED_GROUPS, 1)
    }

    pub fn new_with(history_size: usize, max_owned: usize, next_uid: i32) -> Self {
        let mut saved = SavedGroups::default();
        saved.next_uid = next_uid.max(1);
        Self {
            data: Mutex::new(saved),
            invites: Mutex::new(HashMap::new()),
            disband_requests: Mutex::new(HashMap::new()),
            no_invites: Mutex::new(HashSet::new()),
            history_size: history_size.max(1),
            max_owned: max_owned.max(1),
        }
    }

    pub fn snapshot(&self) -> SavedGroups {
        self.data.lock().expect("groups lock").clone()
    }

    pub fn restore(&self, mut saved: SavedGroups) {
        saved.groups.retain(|group| group.uid > 0);
        let max_uid = saved.groups.iter().map(|group| group.uid).max().unwrap_or(0);
        saved.next_uid = saved.next_uid.max(max_uid + 1).max(1);
        *self.data.lock().expect("groups lock") = saved;
    }

    pub fn group_count(&self) -> usize {
        self.data.lock().expect("groups lock").groups.len()
    }

    pub fn group_by_name(&self, name: &str) -> Option<GroupData> {
        let data = self.data.lock().expect("groups lock");
        data.groups
            .iter()
            .find(|group| group.name.eq_ignore_ascii_case(name))
            .cloned()
    }

    pub fn group_by_uid(&self, uid: i32) -> Option<GroupData> {
        self.data
            .lock()
            .expect("groups lock")
            .groups
            .iter()
            .find(|group| group.uid == uid)
            .cloned()
    }

    pub fn membership(&self, uid: i32, player_uid: &str) -> i32 {
        self.group_by_uid(uid)
            .and_then(|group| {
                group
                    .members
                    .iter()
                    .find(|member| member.uid == player_uid)
                    .map(|member| member.level)
            })
            .unwrap_or(MEMBERSHIP_NONE)
    }

    pub fn groups_for(&self, player_uid: &str) -> Vec<GroupData> {
        self.data
            .lock()
            .expect("groups lock")
            .groups
            .iter()
            .filter(|group| {
                group
                    .members
                    .iter()
                    .any(|member| member.uid == player_uid && member.level > 0)
            })
            .cloned()
            .collect()
    }

    pub fn create(
        &self,
        name: &str,
        owner_uid: &str,
        owner_name: &str,
    ) -> Result<GroupData, String> {
        if !valid_group_name(name) {
            return Err("Invalid group name, may only use letters, numbers and underscores".into());
        }
        let mut data = self.data.lock().expect("groups lock");
        if data
            .groups
            .iter()
            .any(|group| group.name.eq_ignore_ascii_case(name))
        {
            return Err("This group name already exists, please choose another name".into());
        }
        let owned = data
            .groups
            .iter()
            .filter(|group| group.owner_uid == owner_uid)
            .count();
        if owned >= self.max_owned {
            return Err(format!(
                "You already own {} groups, the maximum",
                self.max_owned
            ));
        }
        let uid = data.next_uid.max(1);
        data.next_uid = uid + 1;
        let group = GroupData {
            uid,
            name: name.to_string(),
            owner_uid: owner_uid.to_string(),
            join_policy: "inviteonly".to_string(),
            members: vec![GroupMember {
                uid: owner_uid.to_string(),
                name: owner_name.to_string(),
                level: MEMBERSHIP_OWNER,
            }],
            chat: Vec::new(),
        };
        data.groups.push(group.clone());
        Ok(group)
    }

    pub fn disband(&self, uid: i32) -> bool {
        let mut data = self.data.lock().expect("groups lock");
        let before = data.groups.len();
        data.groups.retain(|group| group.uid != uid);
        data.groups.len() != before
    }

    pub fn rename(&self, uid: i32, new_name: &str) -> Result<(), String> {
        if !valid_group_name(new_name) {
            return Err("Invalid group name, may only use letters, numbers and underscores".into());
        }
        let mut data = self.data.lock().expect("groups lock");
        if data
            .groups
            .iter()
            .any(|group| group.uid != uid && group.name.eq_ignore_ascii_case(new_name))
        {
            return Err("This group name already exists, please choose another name".into());
        }
        let Some(group) = data.groups.iter_mut().find(|group| group.uid == uid) else {
            return Err("No such group exists.".into());
        };
        group.name = new_name.to_string();
        Ok(())
    }

    pub fn set_join_policy(&self, uid: i32, policy: &str) -> Result<(), String> {
        if !matches!(policy, "inviteonly" | "everyone") {
            return Err("Join policy must be 'inviteonly' or 'everyone'".into());
        }
        let mut data = self.data.lock().expect("groups lock");
        let Some(group) = data.groups.iter_mut().find(|group| group.uid == uid) else {
            return Err("No such group exists.".into());
        };
        group.join_policy = policy.to_string();
        Ok(())
    }

    pub fn add_member(
        &self,
        uid: i32,
        player_uid: &str,
        player_name: &str,
        level: i32,
    ) -> Result<(), String> {
        if !(MEMBERSHIP_MEMBER..=MEMBERSHIP_OWNER).contains(&level) {
            return Err("Access must be 0..3".into());
        }
        let mut data = self.data.lock().expect("groups lock");
        let Some(group) = data.groups.iter_mut().find(|group| group.uid == uid) else {
            return Err("No such group exists.".into());
        };
        if let Some(member) = group
            .members
            .iter_mut()
            .find(|member| member.uid == player_uid)
        {
            member.level = level;
            member.name = player_name.to_string();
        } else {
            group.members.push(GroupMember {
                uid: player_uid.to_string(),
                name: player_name.to_string(),
                level,
            });
        }
        if level == MEMBERSHIP_OWNER {
            group.owner_uid = player_uid.to_string();
        }
        Ok(())
    }

    pub fn remove_member(&self, uid: i32, player_uid: &str) -> Result<bool, String> {
        let mut data = self.data.lock().expect("groups lock");
        let Some(index) = data.groups.iter().position(|group| group.uid == uid) else {
            return Err("No such group exists.".into());
        };
        let owner_removed = data.groups[index].owner_uid == player_uid;
        let before = data.groups[index].members.len();
        data.groups[index]
            .members
            .retain(|member| member.uid != player_uid);
        let removed = data.groups[index].members.len() != before;
        if removed && owner_removed {
            // Vanilla allows an owner to leave; keep the group usable by
            // promoting the first remaining op (then member) to owner.
            if let Some(next) = data.groups[index]
                .members
                .iter()
                .max_by_key(|member| member.level)
                .cloned()
            {
                data.groups[index].owner_uid = next.uid.clone();
                if let Some(member) = data.groups[index]
                    .members
                    .iter_mut()
                    .find(|member| member.uid == next.uid)
                {
                    member.level = MEMBERSHIP_OWNER;
                }
            } else {
                data.groups.remove(index);
            }
        }
        Ok(removed)
    }

    pub fn set_level(&self, uid: i32, player_uid: &str, level: i32) -> Result<(), String> {
        if !(MEMBERSHIP_MEMBER..=MEMBERSHIP_OP).contains(&level) {
            return Err("Access must be 1 (member) or 2 (op)".into());
        }
        let mut data = self.data.lock().expect("groups lock");
        let Some(group) = data.groups.iter_mut().find(|group| group.uid == uid) else {
            return Err("No such group exists.".into());
        };
        let Some(member) = group
            .members
            .iter_mut()
            .find(|member| member.uid == player_uid)
        else {
            return Err("That player is not a member of this group.".into());
        };
        member.level = level;
        Ok(())
    }

    pub fn invite(&self, target_uid: &str, group_uid: i32) {
        self.invites
            .lock()
            .expect("group invites lock")
            .insert(target_uid.to_string(), group_uid);
    }

    pub fn take_invite(&self, target_uid: &str, group_uid: i32) -> bool {
        let mut invites = self.invites.lock().expect("group invites lock");
        if invites.get(target_uid).copied() == Some(group_uid) {
            invites.remove(target_uid);
            true
        } else {
            false
        }
    }

    pub fn set_no_invites(&self, player_uid: &str, disabled: bool) {
        let mut no_invites = self.no_invites.lock().expect("group no-invite lock");
        if disabled {
            no_invites.insert(player_uid.to_string());
        } else {
            no_invites.remove(player_uid);
        }
    }

    pub fn accepts_invites(&self, player_uid: &str) -> bool {
        !self
            .no_invites
            .lock()
            .expect("group no-invite lock")
            .contains(player_uid)
    }

    pub fn request_disband(&self, client_id: i32, group_uid: i32) {
        self.disband_requests
            .lock()
            .expect("group disband lock")
            .insert(client_id, group_uid);
    }

    pub fn take_disband_request(&self, client_id: i32, group_uid: i32) -> bool {
        let mut requests = self.disband_requests.lock().expect("group disband lock");
        if requests.get(&client_id).copied() == Some(group_uid) {
            requests.remove(&client_id);
            true
        } else {
            false
        }
    }

    pub fn post_chat(
        &self,
        group_uid: i32,
        player_uid: &str,
        player_name: &str,
        text: &str,
    ) -> Result<(String, Vec<String>), String> {
        let mut data = self.data.lock().expect("groups lock");
        let Some(group) = data.groups.iter_mut().find(|group| group.uid == group_uid) else {
            return Err("No such group exists.".into());
        };
        if !group
            .members
            .iter()
            .any(|member| member.uid == player_uid && member.level > 0)
        {
            return Err("You are not a member of this group.".into());
        }
        let message = format!("<{player_name}> {text}");
        group.chat.push(GroupChatEntry {
            message: message.clone(),
            chat_type: 3,
        });
        if group.chat.len() > self.history_size {
            let excess = group.chat.len() - self.history_size;
            group.chat.drain(0..excess);
        }
        let members = group
            .members
            .iter()
            .filter(|member| member.level > 0)
            .map(|member| member.uid.clone())
            .collect();
        Ok((message, members))
    }
}

fn valid_group_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn group_packet(group: &GroupData, membership: i32) -> proto::PlayerGroup {
    proto::PlayerGroup {
        uid: Some(group.uid),
        owneruid: Some(group.owner_uid.clone()),
        name: Some(group.name.clone()),
        chathistory: group
            .chat
            .iter()
            .map(|entry| proto::ChatLine {
                message: Some(entry.message.clone()),
                groupid: Some(group.uid as u32),
                chat_type: Some(entry.chat_type),
                data: None,
            })
            .collect(),
        createdbyprivatemessage: None,
        membership: Some(membership),
    }
}

/// Vanilla `ServerySystemPlayerGroups.GotoGroup`: switch the client's active
/// group chat after a create/join/accept.
pub fn send_goto_group(state: &ServerState, player: &PlayerHandle, group_uid: i32) {
    let frame: std::sync::Arc<[u8]> = packets::frame(
        &packets::goto_group(group_uid),
        state.config.compress_packets(),
    )
    .into();
    player.outbound.push(Outbound::Frame(frame));
}

/// Send the full group list (`ServerId_PlayerGroups`) to one player.
pub fn send_groups(state: &ServerState, player: &PlayerHandle) {
    let groups = state.groups.groups_for(&player.uid);
    let packet = proto::Server {
        id: Some(proto::server_id::PLAYER_GROUPS),
        player_groups: Some(proto::PlayerGroups {
            groups: groups
                .iter()
                .map(|group| {
                    let level = group
                        .members
                        .iter()
                        .find(|member| member.uid == player.uid)
                        .map(|member| member.level)
                        .unwrap_or(0);
                    group_packet(group, level)
                })
                .collect(),
        }),
        ..Default::default()
    };
    let frame: std::sync::Arc<[u8]> =
        packets::frame(&packet, state.config.compress_packets()).into();
    player.outbound.push(Outbound::Frame(frame));
}

/// Send one group (`ServerId_PlayerGroup`) to each member currently online.
pub fn sync_group(state: &ServerState, group_uid: i32) {
    let Some(group) = state.groups.group_by_uid(group_uid) else {
        for player in state.world.players() {
            send_groups(state, &player);
        }
        return;
    };
    for player in state.world.players() {
        let level = group
            .members
            .iter()
            .find(|member| member.uid == player.uid)
            .map(|member| member.level)
            .unwrap_or(0);
        if level > 0 {
            let packet = proto::Server {
                id: Some(proto::server_id::PLAYER_GROUP),
                player_group: Some(group_packet(&group, level)),
                ..Default::default()
            };
            let frame: std::sync::Arc<[u8]> =
                packets::frame(&packet, state.config.compress_packets()).into();
            player.outbound.push(Outbound::Frame(frame));
        } else {
            send_groups(state, &player);
        }
    }
}

/// Deliver a group chat message to online members.
pub fn broadcast_group_chat(
    state: &ServerState,
    group_uid: i32,
    sender_uid: &str,
    sender_name: &str,
    text: &str,
) -> Result<(), String> {
    let (message, members) = state
        .groups
        .post_chat(group_uid, sender_uid, sender_name, text)?;
    let members: HashSet<String> = members.into_iter().collect();
    for player in state.world.players() {
        if !members.contains(&player.uid) {
            continue;
        }
        let chat_type = if player.uid == sender_uid { 2 } else { 3 };
        let frame: std::sync::Arc<[u8]> = packets::frame(
            &packets::chat_line(&message, group_uid, chat_type),
            state.config.compress_packets(),
        )
        .into();
        player.outbound.push(Outbound::Frame(frame));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_joins_and_chats_in_a_group() {
        let manager = GroupManager::new();
        let group = manager
            .create("smiths", "owner-uid", "Owner")
            .expect("create group");
        assert_eq!(group.uid, 1);
        assert_eq!(manager.membership(group.uid, "owner-uid"), MEMBERSHIP_OWNER);
        manager
            .add_member(group.uid, "member-uid", "Member", MEMBERSHIP_MEMBER)
            .unwrap();
        assert_eq!(
            manager.membership(group.uid, "member-uid"),
            MEMBERSHIP_MEMBER
        );
        let (message, members) = manager
            .post_chat(group.uid, "member-uid", "Member", "hello")
            .unwrap();
        assert_eq!(message, "<Member> hello");
        assert_eq!(members.len(), 2);
        assert_eq!(manager.groups_for("member-uid").len(), 1);
    }

    #[test]
    fn renaming_and_leaving_keep_the_group_usable() {
        let manager = GroupManager::new();
        let group = manager.create("farm", "owner-uid", "Owner").unwrap();
        manager
            .add_member(group.uid, "member-uid", "Member", MEMBERSHIP_MEMBER)
            .unwrap();
        manager.rename(group.uid, "farm2").unwrap();
        assert_eq!(manager.group_by_name("farm2").unwrap().uid, group.uid);
        assert!(manager.remove_member(group.uid, "owner-uid").unwrap());
        let group = manager.group_by_uid(group.uid).unwrap();
        assert_eq!(group.owner_uid, "member-uid");
        assert_eq!(manager.membership(group.uid, "member-uid"), MEMBERSHIP_OWNER);
    }

    #[test]
    fn snapshot_round_trips_group_ids() {
        let manager = GroupManager::new();
        manager.create("one", "owner", "Owner").unwrap();
        manager.create("two", "owner", "Owner").unwrap();
        let saved = manager.snapshot();
        let restored = GroupManager::new();
        restored.restore(saved);
        assert_eq!(restored.group_count(), 2);
        assert_eq!(restored.create("three", "owner", "Owner").unwrap().uid, 3);
    }
}
