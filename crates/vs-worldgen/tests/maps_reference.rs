use vs_worldgen::beach::generate_beach_map;
use vs_worldgen::climate::{generate_climate_map, ClimateConfig};
use vs_worldgen::forest::{generate_biome_map, generate_forest_map, generate_shrub_map};
use vs_worldgen::upheaval::generate_upheaval_map;

fn fixture(name: &str) -> Vec<i32> {
    let path = format!("{}/tests/fixtures/{}", env!("CARGO_MANIFEST_DIR"), name);
    std::fs::read_to_string(path)
        .expect("map fixture")
        .trim()
        .split(',')
        .map(|value| value.parse().expect("map fixture integer"))
        .collect()
}

fn seed() -> i64 {
    1_747_390_210
}

#[test]
fn upheaval_map_matches_official_region() {
    let ours = generate_upheaval_map(seed(), 0.3, 1000, 1000);
    assert_eq!(ours, fixture("upheaval_1000_1000.csv"));
}

#[test]
fn forest_shrub_and_biome_maps_match_official_region() {
    let config = ClimateConfig::realistic(seed(), 1_024_000, 100_000, "temperate");
    let climate = generate_climate_map(&config, 1000, 1000);
    assert_eq!(
        generate_forest_map(seed(), 1000, 1000, &climate),
        fixture("forest_1000_1000.csv")
    );
    assert_eq!(
        generate_shrub_map(seed(), 1000, 1000, &climate),
        fixture("shrub_1000_1000.csv")
    );
    assert_eq!(
        generate_biome_map(seed(), 1000, 1000, &climate),
        fixture("biome_1000_1000.csv")
    );
}

#[test]
fn beach_map_matches_official_region() {
    assert_eq!(
        generate_beach_map(seed(), 1000, 1000),
        fixture("beach_1000_1000.csv")
    );
}
