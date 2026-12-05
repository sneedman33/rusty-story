//! Vanilla 1.22.7 `VariablesModSystem`: activity/dialogue variables.
//!
//! Global, per-player and per-group variables live in `VariableData`, which
//! is stored as `SaveGame.StoreData["dialogueData"]` and sent to each joining
//! player on the `variable` network channel. Entity scoped variables live in
//! the entity's watched `variables` tree and are handled by the mob runtime.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use prost::Message;

use crate::outbound::Outbound;
use crate::packets;

/// Network channel id of vanilla's `variable` channel (1.22.7 handshake).
pub const VARIABLE_CHANNEL: i32 = 14;

/// `EnumActivityVariableScope`.
pub const SCOPE_ENTITY: i32 = 0;
pub const SCOPE_GROUP: i32 = 1;
pub const SCOPE_PLAYER: i32 = 2;
pub const SCOPE_GLOBAL: i32 = 3;
pub const SCOPE_ENTITY_PLAYER: i32 = 4;

/// `EntityVariables`.
#[derive(Clone, PartialEq, Message)]
pub struct EntityVariables {
    #[prost(map = "string, string", tag = "1")]
    pub variables: HashMap<String, String>,
}

/// `VariableData`.
#[derive(Clone, PartialEq, Message)]
pub struct VariableData {
    #[prost(message, optional, tag = "1")]
    pub global_variables: Option<EntityVariables>,
    #[prost(map = "string, message", tag = "2")]
    pub player_variables: HashMap<String, EntityVariables>,
    #[prost(map = "string, message", tag = "4")]
    pub group_variables: HashMap<String, EntityVariables>,
}

pub struct VariablesSystem {
    data: Mutex<VariableData>,
}

impl VariablesSystem {
    /// `Event_SaveGameLoaded`: `GetData("dialogueData", new VariableData())`.
    pub fn new(saved: Option<Vec<u8>>) -> Self {
        let data = saved
            .and_then(|bytes| VariableData::decode(bytes.as_slice()).ok())
            .unwrap_or_default();
        Self {
            data: Mutex::new(data),
        }
    }

    /// `Event_GameWorldSave`.
    pub fn encode(&self) -> Vec<u8> {
        let data = self.data.lock().expect("variables lock");
        let mut copy = data.clone();
        copy.global_variables.get_or_insert_with(Default::default);
        copy.encode_to_vec()
    }

    pub fn global(&self, name: &str) -> Option<String> {
        let data = self.data.lock().expect("variables lock");
        data.global_variables
            .as_ref()
            .and_then(|vars| vars.variables.get(name).cloned())
    }

    pub fn set_global(&self, name: &str, value: String) {
        let mut data = self.data.lock().expect("variables lock");
        data.global_variables
            .get_or_insert_with(Default::default)
            .variables
            .insert(name.to_string(), value);
    }

    pub fn group(&self, group_code: &str, name: &str) -> Option<String> {
        let data = self.data.lock().expect("variables lock");
        data.group_variables
            .get(group_code)
            .and_then(|vars| vars.variables.get(name).cloned())
    }

    pub fn set_group(&self, group_code: &str, name: &str, value: String) {
        let mut data = self.data.lock().expect("variables lock");
        data.group_variables
            .entry(group_code.to_string())
            .or_default()
            .variables
            .insert(name.to_string(), value);
    }

    pub fn player(&self, uid: &str, name: &str) -> Option<String> {
        let data = self.data.lock().expect("variables lock");
        data.player_variables
            .get(uid)
            .and_then(|vars| vars.variables.get(name).cloned())
    }

    /// `SetPlayerVariable`.
    pub fn set_player(&self, uid: &str, name: &str, value: String) {
        let mut data = self.data.lock().expect("variables lock");
        data.player_variables
            .entry(uid.to_string())
            .or_default()
            .variables
            .insert(name.to_string(), value);
    }

    /// `/debug clearvariables`.
    pub fn clear(&self) {
        *self.data.lock().expect("variables lock") = VariableData {
            global_variables: Some(EntityVariables::default()),
            ..Default::default()
        };
    }

    /// `Event_PlayerJoin`: send the whole `VariableData` to the player.
    pub fn send_join_packet(&self, compress: bool, player: &crate::world::PlayerHandle) {
        let frame: Arc<[u8]> = packets::frame(
            &packets::custom_packet(VARIABLE_CHANNEL, 0, self.encode()),
            compress,
        )
        .into();
        player.outbound.push(Outbound::Frame(frame));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_data_round_trips_through_dialogue_data() {
        let system = VariablesSystem::new(None);
        system.set_global("tempstorm", "1".to_string());
        system.set_group("village1", "notaggressive", "0".to_string());
        system.set_player("uid", "characterclass", "hunter".to_string());
        let restored = VariablesSystem::new(Some(system.encode()));
        assert_eq!(restored.global("tempstorm").as_deref(), Some("1"));
        assert_eq!(
            restored.group("village1", "notaggressive").as_deref(),
            Some("0")
        );
        assert_eq!(
            restored.player("uid", "characterclass").as_deref(),
            Some("hunter")
        );
        restored.clear();
        assert_eq!(restored.global("tempstorm"), None);
    }
}
