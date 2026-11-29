use vs_worldgen::climate::{generate_climate_map, ClimateConfig};
use vs_worldgen::landforms::generate_landform_map;
use vs_worldgen::ocean::generate_ocean_map;
use vs_worldgen::terrain::{generate_chunk_heights, TerrainMaps};
use vs_worldgen::upheaval::generate_upheaval_map;

fn config_for(seed: i64) -> ClimateConfig {
    ClimateConfig::realistic(seed, 1_024_000, 100_000, "temperate")
}

fn fixture(name: &str) -> Vec<u16> {
    name.trim()
        .split(',')
        .map(|value| value.parse().expect("height fixture integer"))
        .collect()
}

// The reference height map is the official server's GenTerra output for this
// chunk. Block layers are validated separately in `blocklayers_reference`.
#[test]
fn terrain_heightmap_matches_official_chunk_16000_16000() {
    let seed = 1_747_390_210;
    let config = ClimateConfig::realistic(seed, 1_024_000, 100_000, "temperate");
    let maps = TerrainMaps {
        climate: generate_climate_map(&config_for(seed), 1000, 1000),
        landform: generate_landform_map(seed, 256, 1.0, 1000, 1000),
        ocean: generate_ocean_map(seed, 1_024_000, 1_024_000, 0.975, 5.0, 1000, 1000),
        upheaval: generate_upheaval_map(seed, 0.3, 1000, 1000),
    };
    let heights = generate_chunk_heights(seed, 256, &maps, 16000, 16000);
    let expected = fixture(include_str!("fixtures/terrain_16000_16000.csv"));
    let mismatches: Vec<(usize, u16, u16)> = heights
        .terrain
        .iter()
        .zip(expected.iter())
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, (a, b))| (i, *a, *b))
        .collect();
    let mut hist = std::collections::BTreeMap::new();
    for (_, a, b) in &mismatches {
        *hist.entry(*b as i32 - *a as i32).or_insert(0) += 1;
    }
    eprintln!(
        "mismatches {} hist {:?} first {:?}",
        mismatches.len(),
        hist,
        &mismatches[..mismatches.len().min(30)]
    );
    assert_eq!(
        heights.terrain, expected,
        "terrain height map must match the official save"
    );
}
