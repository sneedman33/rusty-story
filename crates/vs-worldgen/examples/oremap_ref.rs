use std::collections::HashMap;
use std::fs;
use vs_worldgen::oremap::{generate_ore_map, generate_vertical_distort};

fn read_csv(path: &str) -> Vec<i32> {
    fs::read_to_string(path)
        .unwrap()
        .trim()
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect()
}

fn main() {
    let seed = 1_747_390_210i64;
    let variants: serde_json::Value =
        serde_json::from_str(include_str!("../data/deposits.json")).unwrap();
    let mut params: HashMap<String, (f32, f32, f32)> = HashMap::new();
    for v in variants["variants"].as_array().unwrap() {
        if v["withOreMap"].as_bool().unwrap_or(false) {
            params.insert(
                v["code"].as_str().unwrap().to_string(),
                (
                    v["oreMapScale"].as_f64().unwrap_or(1.0) as f32,
                    v["oreMapContrast"].as_f64().unwrap_or(1.0) as f32,
                    v["oreMapSub"].as_f64().unwrap_or(0.0) as f32,
                ),
            );
        }
    }
    for (code, (scale, contrast, sub)) in params {
        let path = format!(
            "{}/tests/fixtures/ore/{}.csv",
            env!("CARGO_MANIFEST_DIR"),
            code
        );
        if !fs::metadata(&path).is_ok() {
            continue;
        }
        let expected = read_csv(&path);
        let ours = generate_ore_map(seed, &code, scale, contrast, sub, 1000, 1000);
        let mismatch = ours
            .iter()
            .zip(expected.iter())
            .filter(|(a, b)| a != b)
            .count();
        println!(
            "ore {code} mismatch {mismatch} first {:?}",
            ours.iter()
                .zip(expected.iter())
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .take(3)
                .collect::<Vec<_>>()
        );
    }
    for (name, seed_off) in [
        ("vertical_top_1000_1000", 28),
        ("vertical_bottom_1000_1000", 12),
    ] {
        let path = format!(
            "{}/tests/fixtures/ore/{}.csv",
            env!("CARGO_MANIFEST_DIR"),
            name
        );
        let expected = read_csv(&path);
        let ours = generate_vertical_distort(seed + seed_off, 1000, 1000);
        let mismatch = ours
            .iter()
            .zip(expected.iter())
            .filter(|(a, b)| a != b)
            .count();
        println!("{name} mismatch {mismatch}");
    }
}
