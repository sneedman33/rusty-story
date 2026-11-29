use std::path::Path;

use vs_worldgen::storygen::{generate_story_locations, WorldGenStoryStructuresConfigJson};

fn main() {
    let text = std::fs::read_to_string(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets/survival/worldgen/storystructures.json"),
    )
    .unwrap();
    let config: WorldGenStoryStructuresConfigJson = json5::from_str(&text).unwrap();
    let locations = generate_story_locations(
        &config,
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets")),
        1747390210,
        1024000,
        1024000,
        110,
    );
    for location in locations {
        println!(
            "{} center={:?} location={:?} skip={:?}",
            location.code, location.center, location.location, location.skip_generation_flags
        );
    }
}
