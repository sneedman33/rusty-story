use vs_worldgen::landforms::generate_landform_map;

#[test]
fn landform_map_matches_official_region_1000_1000() {
    let map = generate_landform_map(1_747_390_210, 256, 1.0, 1000, 1000);
    let expected: Vec<i32> = include_str!("fixtures/landform_1000_1000.csv")
        .trim()
        .split(',')
        .map(|value| value.parse().expect("landform fixture integer"))
        .collect();
    assert_eq!(map.len(), expected.len());
    assert_eq!(map, expected, "landform map must match the official save");
}
