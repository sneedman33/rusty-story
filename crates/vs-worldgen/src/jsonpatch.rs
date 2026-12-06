//! Minimal port of vanilla's JSON patch system for worldgen assets.
//!
//! Vanilla ships patches under `assets/<domain>/patches/*.json` that modify
//! worldgen JSON based on the world configuration. The merged data files in
//! `data/` are already the default vanilla result, but non-default worlds need
//! the same patches applied at runtime.

use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchCondition {
    pub when: String,
    #[serde(default)]
    pub is_value: Option<Value>,
    #[serde(default)]
    pub use_value: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JsonPatch {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub op: String,
    pub file: String,
    #[serde(default)]
    pub from_path: Option<String>,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub condition: Option<PatchCondition>,
    #[serde(default)]
    pub value: Option<Value>,
}

fn default_true() -> bool {
    true
}

impl JsonPatch {
    /// Whether the patch's `condition` matches the supplied world config.
    pub fn applies(&self, world_config: &Map<String, Value>) -> Option<Value> {
        if !self.enabled {
            return None;
        }
        let Some(condition) = &self.condition else {
            return self.value.clone();
        };
        let configured = world_config.get(&condition.when)?;
        if condition.use_value {
            // Vanilla `WorldConfiguration` stores every value as a string.
            // Newtonsoft coerces "1.6"/"true" when the target field is typed;
            // serde_json needs the same coercion before typed deserialization.
            return Some(coerce_config_value(configured));
        }
        if let Some(expected) = &condition.is_value {
            let actual = value_to_string(configured);
            if !actual.eq_ignore_ascii_case(&value_to_string(expected)) {
                return None;
            }
        }
        self.value.clone()
    }
}

fn coerce_config_value(value: &Value) -> Value {
    let Value::String(text) = value else {
        return value.clone();
    };
    if let Ok(integer) = text.parse::<i64>() {
        return Value::Number(integer.into());
    }
    if let Ok(number) = text.parse::<f64>() {
        if let Some(number) = serde_json::Number::from_f64(number) {
            return Value::Number(number);
        }
    }
    match text.to_ascii_lowercase().as_str() {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => value.clone(),
    }
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Apply patches to a merged worldgen document.
///
/// `container` is the array key in the merged document (`variants` for
/// deposits, `patches` for block patches). `base_path` is the asset directory
/// the merged entries came from, e.g. `worldgen/deposits/`.
pub fn apply_merged_patches(
    root: &mut Value,
    container: &str,
    base_path: &str,
    patches: &[JsonPatch],
    world_config: &Map<String, Value>,
) -> usize {
    let mut applied = 0;
    for patch in patches {
        let Some(value) = patch.applies(world_config) else {
            continue;
        };
        let file = normalize_file(&patch.file);
        let base_dir = base_path.trim_end_matches('/');
        let root_file = format!("{base_dir}.json");
        if file == root_file {
            if apply_at(
                root,
                &patch.path,
                patch.op.as_str(),
                value,
                patch.from_path.as_deref(),
            ) {
                applied += 1;
            }
            continue;
        }
        let Some(stem) = file.strip_prefix(base_path) else {
            continue;
        };
        let Some(entries) = root.get_mut(container).and_then(Value::as_array_mut) else {
            continue;
        };
        let matching: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                let Some(entry_file) = entry.get("_file").and_then(Value::as_str) else {
                    return false;
                };
                if let Some(prefix) = stem.strip_suffix('*') {
                    entry_file.starts_with(prefix)
                } else {
                    entry_file == stem
                }
            })
            .map(|(index, _)| index)
            .collect();
        if matching.is_empty() {
            continue;
        }
        let wildcard = stem.ends_with('*');
        let (file_index, rest) = split_first_path(&patch.path);
        for (group_index, merged_index) in matching.iter().enumerate() {
            let target = entries.get_mut(*merged_index).unwrap();
            let relative_path = if wildcard {
                patch.path.as_str()
            } else {
                // `/0/triesPerChunk` addresses the first object from this
                // source file, not the first object in the merged array.
                let Some(file_index) = file_index else {
                    continue;
                };
                if group_index != file_index {
                    continue;
                }
                rest
            };
            let relative_path = if relative_path.is_empty() {
                String::new()
            } else if relative_path.starts_with('/') {
                relative_path.to_string()
            } else {
                format!("/{relative_path}")
            };
            if apply_at(
                target,
                &relative_path,
                patch.op.as_str(),
                value.clone(),
                patch.from_path.as_deref(),
            ) {
                applied += 1;
            }
        }
    }
    applied
}

fn normalize_file(file: &str) -> String {
    if let Some((_, rest)) = file.split_once(':') {
        rest.to_string()
    } else {
        file.to_string()
    }
}

fn split_first_path(path: &str) -> (Option<usize>, &str) {
    let Some(rest) = path.strip_prefix('/') else {
        return (None, path);
    };
    match rest.split_once('/') {
        Some((first, rest)) => (first.parse().ok(), rest),
        None => (rest.parse().ok(), ""),
    }
}

/// Apply a JSON-pointer-like path operation.
fn apply_at(root: &mut Value, path: &str, op: &str, value: Value, from_path: Option<&str>) -> bool {
    if path.is_empty() || path == "/" {
        match op {
            "replace" | "add" => {
                *root = value;
                return true;
            }
            _ => return false,
        }
    }
    let Some((parent_path, key)) = split_last(path) else {
        return false;
    };
    let from_value = if matches!(op, "copy" | "move") {
        let Some(from_path) = from_path else {
            return false;
        };
        let Some(value) = navigate(root, from_path).cloned() else {
            return false;
        };
        Some(value)
    } else {
        None
    };
    let Some(parent) = navigate_mut(root, &parent_path) else {
        return false;
    };
    match op {
        "replace" | "add" => set_child(parent, &key, value),
        "remove" => remove_child(parent, &key),
        "addmerge" => {
            let Some(target) = child_mut(parent, &key) else {
                return false;
            };
            merge(target, value);
            true
        }
        "addeach" => {
            let Some(target) = child_mut(parent, &key) else {
                return false;
            };
            match (target, value) {
                (Value::Array(target), Value::Array(values)) => {
                    target.extend(values);
                    true
                }
                (Value::Object(target), Value::Object(values)) => {
                    for (key, value) in values {
                        target.insert(key, value);
                    }
                    true
                }
                _ => false,
            }
        }
        "copy" | "move" => {
            let Some(from_value) = from_value else {
                return false;
            };
            let inserted = set_child(parent, &key, from_value);
            if op == "move" {
                if let Some(from_path) = from_path {
                    if let Some((from_parent, from_key)) = split_last(from_path) {
                        if let Some(from_parent) = navigate_mut(root, &from_parent) {
                            remove_child(from_parent, &from_key);
                        }
                    }
                }
            }
            inserted
        }
        _ => false,
    }
}

fn split_last(path: &str) -> Option<(String, String)> {
    let path = path.strip_prefix('/')?;
    if path.is_empty() {
        return None;
    }
    match path.rsplit_once('/') {
        Some((parent, key)) => Some((parent.to_string(), key.to_string())),
        None => Some((String::new(), path.to_string())),
    }
}

fn child_mut<'a>(parent: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    match parent {
        Value::Object(map) => map.get_mut(key),
        Value::Array(array) => array.get_mut(key.parse::<usize>().ok()?),
        _ => None,
    }
}

fn set_child(parent: &mut Value, key: &str, value: Value) -> bool {
    match parent {
        Value::Object(map) => {
            map.insert(key.to_string(), value);
            true
        }
        Value::Array(array) => {
            let Ok(index) = key.parse::<usize>() else {
                return false;
            };
            if index < array.len() {
                array[index] = value;
            } else if index == array.len() {
                array.push(value);
            } else {
                return false;
            }
            true
        }
        _ => false,
    }
}

fn remove_child(parent: &mut Value, key: &str) -> bool {
    match parent {
        Value::Object(map) => map.remove(key).is_some(),
        Value::Array(array) => {
            let Ok(index) = key.parse::<usize>() else {
                return false;
            };
            if index < array.len() {
                array.remove(index);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

fn merge(target: &mut Value, value: Value) {
    match (target, value) {
        (Value::Object(target), Value::Object(value)) => {
            for (key, value) in value {
                target.insert(key, value);
            }
        }
        (target, value) => *target = value,
    }
}

fn navigate<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        current = match current {
            Value::Object(map) => map.get(segment)?,
            Value::Array(array) => array.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

fn navigate_mut<'a>(root: &'a mut Value, path: &str) -> Option<&'a mut Value> {
    let mut current = root;
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        current = match current {
            Value::Object(map) => map.get_mut(segment)?,
            Value::Array(array) => array.get_mut(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}
