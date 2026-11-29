use serde_json::Value;
use vs_worldgen::deposits::DepositsFile;
use vs_worldgen::jsonpatch::{apply_merged_patches, JsonPatch};

fn load_patches(dir: &str, out: &mut Vec<JsonPatch>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            load_patches(path.to_str().unwrap(), out);
        } else if path.extension().and_then(|v| v.to_str()) == Some("json") {
            let text = std::fs::read_to_string(&path).unwrap();
            match serde_json::from_str::<Vec<JsonPatch>>(&text) {
                Ok(patches) => out.extend(patches),
                Err(err) => eprintln!("skip {}: {err}", path.display()),
            }
        }
    }
}

fn main() {
    let mut root: Value = serde_json::from_str(include_str!("../data/deposits.json")).unwrap();
    // Pretend this is the unpatched asset value so the patch engine is
    // exercised rather than reading an already-baked default.
    if let Some(variants) = root.get_mut("variants").and_then(Value::as_array_mut) {
        for variant in variants {
            if variant.get("code").and_then(Value::as_str) == Some("surfacecopper") {
                variant["triesPerChunk"] = Value::from(0.2);
            }
        }
    }
    let mut patches = Vec::new();
    load_patches(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets/survival/patches"),
        &mut patches,
    );
    load_patches(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets/game/patches"),
        &mut patches,
    );
    let mut config = serde_json::Map::new();
    config.insert("surfaceCopperDeposits".into(), Value::from(0.12));
    config.insert("surfaceTinDeposits".into(), Value::from(0.007));
    config.insert("globalDepositSpawnRate".into(), Value::from(1));
    config.insert("globalForestation".into(), Value::from(0));
    for p in &patches {
        if p.file.contains("nativecopper") || p.file.contains("cassiterite") {
            eprintln!(
                "patch file={} path={} op={} value={:?} cond={:?}",
                p.file, p.path, p.op, p.value, p.condition
            );
        }
    }
    let applied = apply_merged_patches(
        &mut root,
        "variants",
        "worldgen/deposits/",
        &patches,
        &config,
    );
    let deposits: DepositsFile = serde_json::from_value(root).unwrap();

    let expected: Vec<(String, bool, f32, f32, f32, f32)> =
        std::fs::read_to_string("/tmp/opencode/vswgen4/depositparams.txt")
            .unwrap()
            .lines()
            .filter_map(|line| {
                let p: Vec<&str> = line.split('\t').collect();
                if p.len() < 7 {
                    return None;
                }
                Some((
                    p[0].to_string(),
                    p[1] == "True",
                    p[2].parse().unwrap(),
                    p[3].parse().unwrap(),
                    p[4].parse().unwrap(),
                    p[5].parse().unwrap(),
                ))
            })
            .collect();
    let mut mismatches = 0;
    let mut checked = 0;
    for (index, variant) in deposits.variants.iter().enumerate() {
        let Some(want) = expected.get(index) else {
            continue;
        };
        checked += 1;
        let got = (
            variant.with_ore_map,
            variant.ore_map_scale,
            variant.ore_map_contrast,
            variant.ore_map_sub,
            variant.tries_per_chunk,
        );
        if variant.code != want.0
            || got.0 != want.1
            || (got.1 - want.2).abs() > 1e-6
            || (got.2 - want.3).abs() > 1e-6
            || (got.3 - want.4).abs() > 1e-6
            || (got.4 - want.5).abs() > 1e-6
        {
            if mismatches < 20 {
                println!(
                    "index {index} code={:?}/{:?} got={got:?} want=({},{},{},{},{})",
                    variant.code, want.0, want.1, want.2, want.3, want.4, want.5
                );
            }
            mismatches += 1;
        }
    }
    println!(
        "patches loaded={} applied={applied} variants checked={checked} mismatches={mismatches}",
        patches.len()
    );
}
