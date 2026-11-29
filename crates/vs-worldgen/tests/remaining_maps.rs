use vs_worldgen::geology::generate_geo_province_map;
use vs_worldgen::ocean::generate_ocean_map;

fn fixture(name: &str) -> Vec<i32> {
    name.trim()
        .split(',')
        .map(|value| value.parse().expect("fixture integer"))
        .collect()
}

#[test]
fn geo_province_map_matches_official_region_1000_1000() {
    let map = generate_geo_province_map(1_747_390_210, 1000, 1000);
    assert_eq!(
        map,
        fixture(include_str!("fixtures/geo_1000_1000.csv")),
        "geologic province map must match the official save"
    );
}

#[test]
fn ocean_map_matches_official_region_1000_1000() {
    let map = generate_ocean_map(1_747_390_210, 1_024_000, 1_024_000, 0.975, 5.0, 1000, 1000);
    assert_eq!(
        map,
        fixture(include_str!("fixtures/ocean_1000_1000.csv")),
        "ocean map must match the official save"
    );
}

#[test]
fn forest_map_matches_official_region_1000_1000() {
    use vs_worldgen::climate::{generate_climate_map, ClimateConfig};
    let config = ClimateConfig::realistic(1_747_390_210, 1_024_000, 100_000, "temperate");
    let climate = generate_climate_map(&config, 1000, 1000);
    let map = vs_worldgen::forest::generate_forest_map(1_747_390_210, 1000, 1000, &climate);
    assert_eq!(
        map,
        fixture(include_str!("fixtures/forest_1000_1000.csv")),
        "forest map must match the official save"
    );
}

#[test]
fn landform_terrain_data_and_weights_initialize() {
    use vs_worldgen::landforms::{generate_landform_map, Landforms};
    use vs_worldgen::weighted_map::LerpedWeightedIndex2DMap;
    let landforms = Landforms::vanilla(256);
    assert!(landforms.variant_count() > landforms.base_count());
    for index in 0..landforms.variant_count() {
        assert!(
            landforms.terrain_octaves(index).len() >= 9,
            "landform {index} octaves"
        );
        assert!(
            landforms.terrain_octave_thresholds(index).len() >= 9,
            "landform {index} thresholds"
        );
        assert_eq!(
            landforms.terrain_y_thresholds(index).len(),
            256,
            "landform {index} y thresholds"
        );
    }
    let map = generate_landform_map(1_747_390_210, 256, 1.0, 1000, 1000);
    let weighted = LerpedWeightedIndex2DMap::new(&map, 40, 3, 4, 4);
    let mut weights = vec![0.0f32; landforms.variant_count()];
    weighted.weights_at(0.0, 0.0, &mut weights);
    let sum: f32 = weights.iter().sum();
    assert!((sum - 1.0).abs() < 0.01, "weights sum {sum}");
}
