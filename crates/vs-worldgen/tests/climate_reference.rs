use vs_worldgen::climate::{generate_climate_map, ClimateConfig};

#[test]
fn climate_matches_official_region_1000_1000() {
    let config = ClimateConfig::realistic(1_747_390_210, 1_024_000, 100_000, "temperate");
    let map = generate_climate_map(&config, 1000, 1000);
    let expected: Vec<i32> = include_str!("fixtures/climate_1000_1000.csv")
        .trim()
        .split(',')
        .map(|value| value.parse().expect("climate fixture integer"))
        .collect();
    assert_eq!(map.len(), expected.len());
    assert_eq!(map, expected, "climate map must match the official save");
}
