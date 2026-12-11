//! Vanilla `ServerConfig.Roles` (`PlayerRole[]`) import.
//!
//! Vanilla ships its role table in `serverconfig.json`; this server keeps its
//! built-in roles and layers imported roles on top. A role's `Privileges`
//! list becomes authoritative for that code, so `/role set` and every
//! privilege check see exactly what the vanilla config declares.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use serde::Deserialize;

#[derive(Clone, Debug)]
pub struct RoleDef {
    /// Code as written in the config, e.g. `suplayer`.
    pub code: String,
    pub name: String,
    pub privilege_level: i32,
    pub privileges: Vec<String>,
    pub default_game_mode: i32,
    pub auto_grant: bool,
    pub land_claim_allowance: i32,
    pub land_claim_max_areas: i32,
    pub color: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RoleJson {
    #[serde(alias = "code")]
    code: String,
    #[serde(default, alias = "name")]
    name: Option<String>,
    #[serde(default, alias = "privilegeLevel")]
    privilege_level: Option<i32>,
    #[serde(default, alias = "privileges")]
    privileges: Option<Vec<String>>,
    #[serde(default, alias = "defaultGameMode")]
    default_game_mode: Option<serde_json::Value>,
    #[serde(default, alias = "autoGrant")]
    auto_grant: Option<bool>,
    #[serde(default, alias = "landClaimAllowance")]
    land_claim_allowance: Option<i32>,
    #[serde(default, alias = "landClaimMaxAreas")]
    land_claim_max_areas: Option<i32>,
    #[serde(default, alias = "color")]
    color: Option<serde_json::Value>,
}

fn registry() -> &'static RwLock<HashMap<String, RoleDef>> {
    static REGISTRY: OnceLock<RwLock<HashMap<String, RoleDef>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Install the vanilla `Roles` array. Replaces any previously imported roles;
/// built-in roles remain as fallbacks for codes the config does not declare.
pub fn install(value: &serde_json::Value) -> Result<usize, String> {
    let array = value
        .as_array()
        .ok_or_else(|| "Roles must be an array".to_string())?;
    let mut parsed = HashMap::new();
    for (index, item) in array.iter().enumerate() {
        let role: RoleJson =
            serde_json::from_value(item.clone()).map_err(|err| format!("Roles[{index}]: {err}"))?;
        if role.code.is_empty() {
            return Err(format!("Roles[{index}]: empty Code"));
        }
        let key = role.code.to_ascii_lowercase();
        parsed.insert(
            key,
            RoleDef {
                name: role.name.unwrap_or_else(|| role.code.clone()),
                privilege_level: role.privilege_level.unwrap_or(0),
                privileges: role.privileges.unwrap_or_default(),
                default_game_mode: role
                    .default_game_mode
                    .as_ref()
                    .and_then(game_mode_id)
                    .unwrap_or(1),
                auto_grant: role.auto_grant.unwrap_or(false),
                land_claim_allowance: role.land_claim_allowance.unwrap_or(-1),
                land_claim_max_areas: role.land_claim_max_areas.unwrap_or(3),
                color: role.color,
                code: role.code,
            },
        );
    }
    *registry().write().expect("role registry lock") = parsed;
    Ok(array.len())
}

fn game_mode_id(value: &serde_json::Value) -> Option<i32> {
    if let Some(number) = value.as_i64() {
        return Some(number as i32);
    }
    let name = value.as_str()?.to_ascii_lowercase();
    match name.as_str() {
        "guest" => Some(0),
        "survival" => Some(1),
        "creative" => Some(2),
        "spectator" => Some(3),
        _ => None,
    }
}

/// Case-insensitive lookup of an imported role code.
pub fn canonical(code: &str) -> Option<String> {
    registry()
        .read()
        .expect("role registry lock")
        .get(&code.to_ascii_lowercase())
        .map(|role| role.code.clone())
}

pub fn definition(code: &str) -> Option<RoleDef> {
    registry()
        .read()
        .expect("role registry lock")
        .get(&code.to_ascii_lowercase())
        .cloned()
}

/// Vanilla 1.22.7 default role privilege levels, plus the server's aliases.
pub const DEFAULT_PRIVILEGE_LEVELS: [(&str, i32); 14] = [
    ("suvisitor", -1),
    ("crvisitor", -1),
    ("limitedsuplayer", -1),
    ("limitedcrplayer", -1),
    ("suplayer", 0),
    ("survival", 0),
    ("crplayer", 100),
    ("creative", 100),
    ("sumod", 200),
    ("moderator", 200),
    ("crmod", 500),
    ("admin", 99999),
    ("server", 9999),
    ("spectator", 5),
];

/// `PlayerRole.PrivilegeLevel`: the imported role's level, else the vanilla
/// default for the code. `guest` is -1; unknown codes are 0.
pub fn privilege_level(code: &str) -> i32 {
    if let Some(role) = definition(code) {
        return role.privilege_level;
    }
    let code = code.to_ascii_lowercase();
    if code == "guest" {
        return -1;
    }
    DEFAULT_PRIVILEGE_LEVELS
        .iter()
        .find(|(name, _)| *name == code)
        .map_or(0, |(_, level)| *level)
}

pub fn privileges(code: &str) -> Option<Vec<String>> {
    definition(code).map(|role| {
        let mut privileges = role.privileges;
        privileges.sort();
        privileges.dedup();
        privileges
    })
}

/// Imported role codes, in config order.
pub fn extra_codes() -> Vec<String> {
    registry()
        .read()
        .expect("role registry lock")
        .values()
        .map(|role| role.code.clone())
        .collect()
}

#[cfg(test)]
pub fn reset() {
    registry().write().expect("role registry lock").clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pascal_case_roles_and_privileges() {
        reset();
        let value = serde_json::json!([
            {
                "Code": "builder",
                "Name": "Builder",
                "PrivilegeLevel": 50,
                "Privileges": ["chat", "move", "build", "landclaim"],
                "DefaultGameMode": "Creative",
                "LandClaimAllowance": 400000,
                "LandClaimMaxAreas": 5
            }
        ]);
        assert_eq!(install(&value).unwrap(), 1);
        assert_eq!(canonical("BUILDER").as_deref(), Some("builder"));
        assert_eq!(
            privileges("builder").unwrap(),
            vec!["build", "chat", "landclaim", "move"]
        );
        let role = definition("builder").unwrap();
        assert_eq!(role.default_game_mode, 2);
        assert_eq!(role.land_claim_max_areas, 5);
        reset();
    }

    #[test]
    fn malformed_roles_are_rejected() {
        reset();
        assert!(install(&serde_json::json!({"Code": "x"})).is_err());
        assert!(install(&serde_json::json!([{"Name": "no code"}])).is_err());
        reset();
    }
}
