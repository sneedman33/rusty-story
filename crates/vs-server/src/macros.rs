//! Vanilla server command macros (`ServerSystemMacros`, 1.22.7).
//!
//! Macros are stored in `servermacros.json` next to `serverconfig.json` with
//! the same PascalCase field names Newtonsoft uses, so an existing vanilla
//! macro file can be dropped in. The working macro is per caller and lives
//! only in memory, exactly like `wipMacroByPlayer`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use serde::{Deserialize, Serialize};

/// `Vintagestory.Server.ServerCommandMacro`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServerCommandMacro {
    #[serde(rename = "Privilege", default)]
    pub privilege: String,
    #[serde(rename = "Name", default)]
    pub name: String,
    #[serde(rename = "Commands", default)]
    pub commands: String,
    #[serde(rename = "CreatedByPlayerUid", default)]
    pub created_by_player_uid: Option<String>,
    #[serde(rename = "Syntax", default)]
    pub syntax: Option<String>,
    #[serde(rename = "Description", default)]
    pub description: Option<String>,
}

impl ServerCommandMacro {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn description(&self) -> &str {
        self.description.as_deref().unwrap_or("")
    }

    pub fn syntax(&self) -> &str {
        self.syntax.as_deref().unwrap_or("")
    }

    /// Replace `{{param0}}`-style placeholders? Vanilla documents `{{param0}}`
    /// in the help text but substitutes `{param1}` (1-based) in `OnMacro`.
    pub fn expand(&self, args: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for line in self.commands.split('\n') {
            let mut message = line.to_string();
            for (index, value) in args.iter().enumerate() {
                message = message.replace(&format!("{{param{}}}", index + 1), value);
            }
            message = strip_placeholders(&message);
            if !message.trim().is_empty() {
                out.push(message);
            }
        }
        out
    }
}

/// `Regex.Replace(message, "{param\\d+}", "")`.
fn strip_placeholders(message: &str) -> String {
    let bytes = message.as_bytes();
    let mut out = String::with_capacity(message.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'{' {
            let rest = &message[index + 1..];
            if let Some(close) = rest.find('}') {
                let inner = &rest[..close];
                if let Some(digits) = inner.strip_prefix("param") {
                    if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
                        index += 1 + close + 1;
                        continue;
                    }
                }
            }
        }
        let ch = message[index..].chars().next().expect("char boundary");
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

pub struct MacroRegistry {
    path: PathBuf,
    macros: RwLock<BTreeMap<String, ServerCommandMacro>>,
    wip: Mutex<BTreeMap<String, ServerCommandMacro>>,
}

impl MacroRegistry {
    /// Load `servermacros.json` from the config directory.
    pub fn load(config_path: &Path) -> Self {
        let path = config_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("servermacros.json");
        let mut macros = BTreeMap::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            match serde_json::from_str::<Vec<ServerCommandMacro>>(&text) {
                Ok(list) => {
                    for macro_def in list {
                        if !macro_def.name.is_empty() {
                            macros.insert(macro_def.name.clone(), macro_def);
                        }
                    }
                    tracing::info!("{} server macros loaded", macros.len());
                }
                Err(err) => tracing::error!("failed loading {path:?}: {err}"),
            }
        }
        Self {
            path,
            macros: RwLock::new(macros),
            wip: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self, name: &str) -> Option<ServerCommandMacro> {
        self.macros
            .read()
            .expect("macro lock")
            .get(name)
            .cloned()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.macros.read().expect("macro lock").contains_key(name)
    }

    pub fn list(&self) -> Vec<ServerCommandMacro> {
        self.macros.read().expect("macro lock").values().cloned().collect()
    }

    pub fn save_macro(&self, macro_def: ServerCommandMacro) {
        self.macros
            .write()
            .expect("macro lock")
            .insert(macro_def.name.clone(), macro_def);
        self.save();
    }

    pub fn delete(&self, name: &str) -> bool {
        let removed = self.macros.write().expect("macro lock").remove(name).is_some();
        if removed {
            self.save();
        }
        removed
    }

    pub fn wip(&self, key: &str) -> Option<ServerCommandMacro> {
        self.wip.lock().expect("macro wip lock").get(key).cloned()
    }

    pub fn wip_or_create(&self, key: &str) -> ServerCommandMacro {
        self.wip
            .lock()
            .expect("macro wip lock")
            .entry(key.to_string())
            .or_default()
            .clone()
    }

    pub fn set_wip(&self, key: &str, macro_def: ServerCommandMacro) {
        self.wip
            .lock()
            .expect("macro wip lock")
            .insert(key.to_string(), macro_def);
    }

    pub fn discard_wip(&self, key: &str) -> bool {
        self.wip.lock().expect("macro wip lock").remove(key).is_some()
    }

    /// `ServerSystemMacros.SaveMacros`: pretty JSON list of `Values`.
    pub fn save(&self) {
        let list: Vec<ServerCommandMacro> = self.list();
        let text = match serde_json::to_string_pretty(&list) {
            Ok(text) => text,
            Err(err) => {
                tracing::error!("failed serializing servermacros.json: {err}");
                return;
            }
        };
        if let Err(err) = std::fs::write(&self.path, text) {
            tracing::error!("failed writing {:?}: {err}", self.path);
        }
    }

    #[cfg(test)]
    pub fn set_path(&mut self, path: PathBuf) {
        self.path = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_expansion_matches_vanilla() {
        let mut macro_def = ServerCommandMacro::new();
        macro_def.commands = "giveitem {param1} {param2}\n/announce hi {param3}\ntp {param1} {param9}\n".into();
        let expanded = macro_def.expand(&["player".into(), "gear-rusty".into(), "5".into()]);
        assert_eq!(
            expanded,
            vec![
                "giveitem player gear-rusty",
                "/announce hi 5",
                "tp player "
            ]
        );
    }

    #[test]
    fn strip_placeholders_leaves_other_braces() {
        assert_eq!(strip_placeholders("a {param1} b {x} c"), "a  b {x} c");
        assert_eq!(strip_placeholders("{param12}"), "");
        assert_eq!(strip_placeholders("{paramx}"), "{paramx}");
    }

    #[test]
    fn macros_round_trip_through_json_file() {
        let dir = std::env::temp_dir().join(format!("vs-macros-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let registry = MacroRegistry::load(&dir.join("serverconfig.json"));
        let mut macro_def = ServerCommandMacro::new();
        macro_def.name = "welcome".into();
        macro_def.commands = "announce Welcome!\n".into();
        macro_def.privilege = "controlserver".into();
        macro_def.description = Some("greet".into());
        registry.save_macro(macro_def);
        assert!(registry.path().exists());

        let reloaded = MacroRegistry::load(&dir.join("serverconfig.json"));
        let loaded = reloaded.get("welcome").expect("macro");
        assert_eq!(loaded.commands, "announce Welcome!\n");
        assert_eq!(loaded.privilege, "controlserver");
        assert_eq!(loaded.description.as_deref(), Some("greet"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
