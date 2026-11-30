//! Server-side `EntityDressedHumanoid` outfit generation.
//!
//! The client crashes in `HumanoidOutfits.Outfit2Shapes` when a dressed
//! humanoid is sent without `outfitcodes`/`outfitslots`. Vanilla generates
//! these once on the server and then synchronises them as watched attributes.
//! This module ports the weighted selection from `HumanoidOutfits` and keeps
//! the result in the saved mob behavior.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde::Deserialize;
use serde_json::Value;

use crate::ai::Rng;
use crate::mobs::MobDefinition;

static CONFIG_CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<OutfitFile>>>>> = OnceLock::new();

#[derive(Deserialize)]
struct OutfitFile {
    #[serde(default)]
    variants: HashMap<String, OutfitVariant>,
    #[serde(default, alias = "bySlot", alias = "BySlot")]
    byslot: Vec<OutfitSlot>,
}

#[derive(Deserialize)]
struct OutfitVariant {
    #[serde(default = "unit_weight")]
    weight: f64,
}

#[derive(Deserialize)]
struct OutfitSlot {
    code: String,
    #[serde(default)]
    variants: Vec<String>,
}

fn unit_weight() -> f64 {
    1.0
}

/// A resolved outfit ready for `outfitcodes`/`outfitslots`.
#[derive(Debug, Clone, Default)]
pub(crate) struct GeneratedOutfit {
    pub slots: Vec<String>,
    pub codes: Vec<String>,
    pub version: i32,
}

/// True when this entity is an `EntityDressedHumanoid` variant that needs
/// outfit watched attributes.
pub(crate) fn is_dressed_humanoid(def: &MobDefinition) -> bool {
    matches!(
        def.class.as_str(),
        "EntityDressedHumanoid" | "EntityVillager" | "EntityTradingHumanoid"
    ) || attribute(def, "outfitConfigFileName")
        .and_then(Value::as_str)
        .is_some()
}

/// Generate an outfit using the same weighted slot selection as vanilla.
///
/// Returns an empty outfit (but still a valid version) when the config file is
/// missing, so the client never receives null outfit arrays.
pub(crate) fn generate<F>(def: &MobDefinition, mut next: F) -> Option<GeneratedOutfit>
where
    F: FnMut() -> f64,
{
    let configured = attribute(def, "outfitConfigFileName")?.as_str()?;
    let version = attribute(def, "outfitversion")
        .and_then(Value::as_i64)
        .unwrap_or(0) as i32;
    let filename = expand_gender(configured, &def.code);
    let Some(file) = load_file(&filename) else {
        return Some(GeneratedOutfit {
            version,
            ..GeneratedOutfit::default()
        });
    };
    let overrides = partial_overrides(def);
    let mut outfit = GeneratedOutfit {
        version,
        ..GeneratedOutfit::default()
    };
    for slot in &file.byslot {
        let code = if let Some(weighted) = overrides.get(&slot.code) {
            // An explicitly empty override list means "do not dress this slot".
            choose_weighted(weighted, &mut next)
        } else {
            let variants: Vec<(String, f64)> = slot
                .variants
                .iter()
                .map(|code| {
                    let weight = file
                        .variants
                        .get(code)
                        .map(|variant| variant.weight)
                        .unwrap_or(1.0);
                    (code.clone(), weight)
                })
                .collect();
            choose_weighted(&variants, &mut next)
        };
        if let Some(code) = code {
            outfit.slots.push(slot.code.clone());
            outfit.codes.push(code);
        }
    }
    Some(outfit)
}

fn load_file(filename: &str) -> Option<Arc<OutfitFile>> {
    let cache = CONFIG_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(cached) = cache
        .lock()
        .expect("outfit cache lock")
        .get(filename)
        .cloned()
    {
        return cached;
    }
    let parsed = crate::trading::read_survival_config(&format!("config/{filename}"))
        .and_then(|text| {
            serde_json::from_str::<OutfitFile>(&text)
                .or_else(|_| json5::from_str::<OutfitFile>(&text))
                .ok()
        })
        .map(Arc::new);
    cache
        .lock()
        .expect("outfit cache lock")
        .insert(filename.to_string(), parsed.clone());
    parsed
}

fn partial_overrides(def: &MobDefinition) -> HashMap<String, Vec<(String, f64)>> {
    let Some(overrides) = attribute(def, "partialRandomOutfits").and_then(Value::as_object) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for (slot, entries) in overrides {
        let Some(entries) = entries.as_array() else {
            continue;
        };
        let mut weighted = Vec::new();
        for entry in entries {
            let code = entry
                .get("Code")
                .or_else(|| entry.get("code"))
                .and_then(Value::as_str);
            let Some(code) = code else {
                continue;
            };
            let weight = entry
                .get("Weight")
                .or_else(|| entry.get("weight"))
                .and_then(Value::as_f64)
                .unwrap_or(1.0);
            weighted.push((code.to_string(), weight));
        }
        out.insert(slot.clone(), weighted);
    }
    out
}

fn choose_weighted<F>(entries: &[(String, f64)], next: &mut F) -> Option<String>
where
    F: FnMut() -> f64,
{
    if entries.is_empty() {
        return None;
    }
    let total: f64 = entries.iter().map(|(_, weight)| weight.max(0.0)).sum();
    let mut roll = next() * total;
    for (code, weight) in entries {
        roll -= weight.max(0.0);
        if roll <= 0.0 {
            return Some(code.clone());
        }
    }
    entries.last().map(|(code, _)| code.clone())
}

fn expand_gender(configured: &str, code: &str) -> String {
    if !configured.contains("{gender}") {
        return configured.to_string();
    }
    let gender = code
        .split('-')
        .find(|part| *part == "male" || *part == "female")
        .unwrap_or("male");
    configured.replace("{gender}", gender)
}

fn attribute<'a>(def: &'a MobDefinition, key: &str) -> Option<&'a Value> {
    let attributes = def.attributes.as_object()?;
    attributes.get(key).or_else(|| {
        attributes
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gender_placeholder_uses_entity_variant() {
        assert_eq!(
            expand_gender("villageraccessories-{gender}", "villager-nadiya-female-baker-beata"),
            "villageraccessories-female"
        );
        assert_eq!(
            expand_gender("villageraccessories-{gender}", "villager-nadiya-male-guard-piotr"),
            "villageraccessories-male"
        );
        assert_eq!(
            expand_gender("traderaccessories-male", "trader-male-luxuries-cold"),
            "traderaccessories-male"
        );
    }

    #[test]
    fn weighted_selection_keeps_codes_in_range() {
        let mut rng = Rng::new(7);
        let entries = vec![
            ("nothing".to_string(), 10.0),
            ("hat".to_string(), 1.0),
        ];
        for _ in 0..100 {
            let picked = choose_weighted(&entries, &mut || rng.next_double()).expect("pick");
            assert!(picked == "nothing" || picked == "hat");
        }
        assert_eq!(choose_weighted(&[], &mut || rng.next_double()), None);
    }

    #[test]
    fn json5_outfit_configs_load() {
        assert!(load_file("villageraccessories-tobias").is_some());
        assert!(load_file("traderaccessories-male").is_some());
        assert!(load_file("does-not-exist").is_none());
    }

    #[test]
    fn trader_configs_load_and_generate_nonempty_outfits() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/entity-ai.json");
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let definitions: Vec<Value> = serde_json::from_str(&text).expect("entity-ai");
        let def: MobDefinition = serde_json::from_value(
            definitions
                .into_iter()
                .find(|entry| {
                    entry.get("code").and_then(Value::as_str)
                        == Some("trader-male-luxuries-temperate")
                })
                .expect("trader definition"),
        )
        .expect("definition");
        let mut rng = Rng::new(11);
        let outfit = generate(&def, || rng.next_double()).expect("outfit");
        assert_eq!(outfit.version, 1);
        assert!(!outfit.codes.is_empty());
        assert_eq!(outfit.codes.len(), outfit.slots.len());
        assert!(!outfit.slots.iter().any(|slot| slot.is_empty()));
    }
}
