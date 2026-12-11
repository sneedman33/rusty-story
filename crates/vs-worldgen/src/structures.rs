//! Vanilla `worldgen/structures.json` configuration parsing.
//!
//! The actual placement pass (`GenStructures`) is not ported yet, but the
//! configuration and schematic-path matching are needed by both structures and
//! story structures.

use std::collections::HashMap;

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldGenStructuresConfigJson {
    #[serde(default = "default_one")]
    pub chance_multiplier: f32,
    #[serde(default)]
    pub structures: Vec<WorldGenStructureJson>,
    #[serde(default)]
    pub schematic_y_offsets: HashMap<String, i32>,
    #[serde(default)]
    pub rocktype_remap_groups: HashMap<String, HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldGenStructureJson {
    pub code: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default = "default_chance")]
    pub chance: f32,
    #[serde(default)]
    pub min_group_distance: i32,
    #[serde(default = "default_min_temp")]
    pub min_temp: f32,
    #[serde(default = "default_max_temp")]
    pub max_temp: f32,
    #[serde(default)]
    pub min_rain: f32,
    #[serde(default = "default_one")]
    pub max_rain: f32,
    #[serde(default)]
    pub min_forest: f32,
    #[serde(default = "default_one")]
    pub max_forest: f32,
    #[serde(default)]
    pub placement: String,
    #[serde(default)]
    pub schematics: Vec<String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub offset_y: Option<i32>,
    #[serde(default)]
    pub depth: Option<serde_json::Value>,
    #[serde(default)]
    pub rock_type_remap_group: Option<String>,
    #[serde(default)]
    pub replace_with_rock_type: HashMap<String, String>,
    #[serde(default)]
    pub inside_block_codes: Vec<String>,
    #[serde(default)]
    pub replace_with_blocklayers: Vec<String>,
    #[serde(default)]
    pub post_pass: bool,
    #[serde(default)]
    pub suppress_trees: bool,
    #[serde(default)]
    pub suppress_waterfalls: bool,
    #[serde(default)]
    pub build_protected: bool,
    #[serde(default)]
    pub build_protection_desc: Option<String>,
    #[serde(default)]
    pub build_protection_name: Option<String>,
    #[serde(default = "default_true")]
    pub allow_use_everyone: bool,
    #[serde(default = "default_true")]
    pub allow_traverse_everyone: bool,
    #[serde(default = "default_protection_level")]
    pub protection_level: i32,
    #[serde(default)]
    pub min_spawn_distance: i32,
    /// Newtonsoft matches property names case-insensitively; the story
    /// configs spell these two in PascalCase.
    #[serde(default, alias = "StoryMaxFromCenter")]
    pub story_max_from_center: i32,
    #[serde(default, alias = "StoryLocationMaxAmount")]
    pub story_location_max_amount: Option<i32>,
    #[serde(default = "default_max_y_diff")]
    pub max_y_diff: i32,
    #[serde(default = "default_max_below_sealevel")]
    pub max_below_sealevel: i32,
}

fn default_one() -> f32 {
    1.0
}
fn default_true() -> bool {
    true
}
fn default_protection_level() -> i32 {
    10
}
fn default_chance() -> f32 {
    0.05
}
fn default_min_temp() -> f32 {
    -30.0
}
fn default_max_temp() -> f32 {
    40.0
}
fn default_max_y_diff() -> i32 {
    3
}
fn default_max_below_sealevel() -> i32 {
    20
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructurePlacement {
    SurfaceRuin,
    Surface,
    Underwater,
    Underground,
    ShallowWater,
    Unknown,
}

impl WorldGenStructureJson {
    pub fn placement(&self) -> StructurePlacement {
        match self.placement.to_ascii_lowercase().as_str() {
            // `EnumStructurePlacement.SurfaceRuin` is the zero/default value;
            // entries without a "placement" field use it.
            "" | "surfaceruin" | "surface_ruin" => StructurePlacement::SurfaceRuin,
            "surface" => StructurePlacement::Surface,
            "underwater" => StructurePlacement::Underwater,
            "underground" => StructurePlacement::Underground,
            "shallowwater" | "shallow_water" => StructurePlacement::ShallowWater,
            _ => StructurePlacement::SurfaceRuin,
        }
    }

    /// Whether the schematic path pattern matches a concrete asset path.
    pub fn schematic_matches(pattern: &str, path: &str) -> bool {
        wildcard_match(pattern, path)
    }

    /// Expand a schematic pattern against a list of concrete asset paths.
    pub fn matching_schematics<'a>(
        pattern: &str,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Vec<&'a str> {
        paths
            .into_iter()
            .filter(|path| Self::schematic_matches(pattern, path))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_placement_defaults_to_surface_ruin() {
        let structure: WorldGenStructureJson =
            serde_json::from_str(r#"{"code":"ruin","schematics":["surface/housetiny/tiny1"]}"#)
                .unwrap();
        assert_eq!(structure.placement(), StructurePlacement::SurfaceRuin);
    }

    #[test]
    fn parses_vanilla_structures() {
        let Ok(text) = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../extracted/assets/survival/worldgen/structures.json"),
        ) else {
            return;
        };
        let config: WorldGenStructuresConfigJson = json5::from_str(&text).unwrap();
        assert!(!config.structures.is_empty());
        let lakes = config
            .structures
            .iter()
            .find(|structure| structure.code == "lakes")
            .unwrap();
        assert_eq!(lakes.placement(), StructurePlacement::Underground);
        assert!((lakes.chance - 1.3).abs() < 1e-6);
        assert_eq!(lakes.schematics, vec!["underground/lakes/*"]);
        assert!(WorldGenStructureJson::schematic_matches(
            "underground/lakes/*",
            "underground/lakes/small8.json"
        ));
        let traders: Vec<_> = config
            .structures
            .iter()
            .filter(|structure| structure.code.starts_with("trader"))
            .collect();
        assert!(!traders.is_empty());
        for trader in traders {
            assert!(trader.build_protected, "{} not protected", trader.code);
            assert_eq!(trader.build_protection_name.as_deref(), Some("Trader"));
            assert_eq!(trader.protection_level, 10);
        }
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (pb, tb) = (pattern.as_bytes(), text.as_bytes());
    let mut star = None;
    let mut matched = 0usize;
    while ti < tb.len() {
        if pi < pb.len() && (pb[pi] == b'?' || pb[pi] == tb[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pb.len() && pb[pi] == b'*' {
            star = Some(pi);
            matched = ti;
            pi += 1;
        } else if let Some(star_pos) = star {
            pi = star_pos + 1;
            matched += 1;
            ti = matched;
        } else {
            return false;
        }
    }
    while pi < pb.len() && pb[pi] == b'*' {
        pi += 1;
    }
    pi == pb.len()
}

/// Old-code remaps from `game/config/remaps.json`.
#[derive(Debug, Clone, Default)]
pub struct SchematicRemaps {
    pub blocks: HashMap<String, String>,
    pub items: HashMap<String, String>,
}

/// Parse the `/bir remapq <new> <old>` and `/iir ...` commands used by
/// vanilla's `RemapperAssistant`. Codes are stored without a domain because
/// `BlockSchematic.Remap` matches `AssetLocation.Path`.
pub fn load_schematic_remaps(assets_root: &std::path::Path) -> SchematicRemaps {
    let path = assets_root.join("game/config/remaps.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        return SchematicRemaps::default();
    };
    let Ok(value) = json5::from_str::<serde_json::Value>(&text) else {
        return SchematicRemaps::default();
    };
    let mut remaps = SchematicRemaps::default();
    let Some(groups) = value.as_object() else {
        return remaps;
    };
    for commands in groups.values() {
        let Some(commands) = commands.as_array() else {
            continue;
        };
        for command in commands {
            let Some(command) = command.as_str() else {
                continue;
            };
            let parts: Vec<&str> = command.split_whitespace().collect();
            match parts.as_slice() {
                ["/bir", _kind, new_code, old_code, ..] => {
                    remaps
                        .blocks
                        .insert((*old_code).to_string(), (*new_code).to_string());
                }
                ["/iir", _kind, new_code, old_code, ..] => {
                    remaps
                        .items
                        .insert((*old_code).to_string(), (*new_code).to_string());
                }
                ["/bir", new_code, old_code, ..] => {
                    remaps
                        .blocks
                        .insert((*old_code).to_string(), (*new_code).to_string());
                }
                ["/iir", new_code, old_code, ..] => {
                    remaps
                        .items
                        .insert((*old_code).to_string(), (*new_code).to_string());
                }
                _ => {}
            }
        }
    }
    remaps
}

/// Load all schematics matching a vanilla structure pattern from an extracted
/// asset tree. Patterns may end in `*`; otherwise the path is loaded directly.
pub fn load_structure_schematics(
    assets_root: &std::path::Path,
    pattern: &str,
) -> std::io::Result<Vec<(String, crate::schematic::BlockSchematic)>> {
    load_structure_schematics_with(assets_root, pattern, |code| {
        crate::schematic::is_fluid_code(code)
    })
}

/// Registry-aware schematic loader. `is_fluid` must answer
/// `Block.ForFluidsLayer` for an asset location (with or without domain).
fn collect_schematic_files(
    dir: &std::path::Path,
    base: &std::path::Path,
    is_fluid: impl Fn(&str) -> bool + Copy,
    out: &mut Vec<(String, crate::schematic::BlockSchematic)>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    // `PathOrigin.ScanAssetFolderRecursive` visits every subdirectory first,
    // then the files in the current directory. Preserve raw readdir order
    // within each group; structure selection depends on the resulting index.
    let mut directories = Vec::new();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            directories.push(path);
        } else {
            files.push(path);
        }
    }
    for path in directories {
        collect_schematic_files(&path, base, is_fluid, out);
    }
    for path in files {
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let rel = path
            .strip_prefix(base)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(schematic) = crate::schematic::BlockSchematic::from_json_with(&text, is_fluid)
            {
                out.push((rel, schematic));
            }
        }
    }
}

pub fn load_structure_schematics_with(
    assets_root: &std::path::Path,
    pattern: &str,
    is_fluid: impl Fn(&str) -> bool + Copy,
) -> std::io::Result<Vec<(String, crate::schematic::BlockSchematic)>> {
    let mut out = Vec::new();
    for domain in ["game", "survival"] {
        let base = assets_root.join(domain).join("worldgen").join("schematics");
        if !base.is_dir() {
            continue;
        }
        if let Some(prefix) = pattern.strip_suffix('*') {
            let dir = base.join(prefix);
            collect_schematic_files(&dir, &base, is_fluid, &mut out);
        } else {
            let path = base.join(format!("{pattern}.json"));
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(schematic) =
                    crate::schematic::BlockSchematic::from_json_with(&text, is_fluid)
                {
                    // Vanilla's `AssetLocation.GetNameWithDomain()`
                    // includes the `.json` suffix in generated-structure codes.
                    out.push((format!("{pattern}.json"), schematic));
                }
            }
        }
    }
    // Vanilla `Assets.GetManyInCategory` enumerates the directory in the
    // platform's raw readdir order. Keep that order; structure selection uses
    // the schematic index, so sorting would change generated worlds.
    Ok(out)
}

#[cfg(test)]
mod schematic_loader_tests {
    use super::*;

    #[test]
    fn loads_all_underground_lakes_schematics() {
        let root = std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../extracted/assets"
        ));
        if !root.is_dir() {
            return;
        }
        let loaded = load_structure_schematics(root, "underground/lakes/*").unwrap();
        assert!(loaded.len() >= 10, "loaded {} schematics", loaded.len());
        assert!(loaded.iter().any(|(path, _)| path.contains("small10.json")));
    }
}
