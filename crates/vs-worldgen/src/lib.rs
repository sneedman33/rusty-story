//! Deterministic Vintage Story 1.22.7 world generation.
//!
//! The module is a direct port of the vanilla server's map-layer and terrain
//! pipeline. It is intentionally independent of the network/asset crates so
//! the generated map regions can be compared byte-for-byte against an
//! official save in tests.

/// Debug switch from the environment, read once per call site. Plain
/// `std::env::var` takes the process-wide environment lock on every call,
/// and these checks sit inside per-block and per-column worldgen loops.
#[macro_export]
macro_rules! env_flag {
    ($name:literal) => {{
        static FLAG: ::std::sync::OnceLock<bool> = ::std::sync::OnceLock::new();
        *FLAG.get_or_init(|| ::std::env::var_os($name).is_some())
    }};
}

pub mod beach;
pub mod blocklayers;
pub mod caves;
pub mod chunk_overlay;
pub mod climate;
pub mod data;
pub mod debugmaps;
pub mod deposits;
pub mod devastation;
pub mod distortion;
pub mod distributions;
pub mod dungeonmeta;
pub mod dungeons;
pub mod fastmath;
pub mod forest;
pub mod forestfloor;
pub mod generator;
pub mod geology;
pub mod heightmap;
pub mod jsonpatch;
pub mod landforms;
pub mod noise;
pub mod ocean;
pub mod oremap;
pub mod patches;
pub mod ponds;
pub mod postprocess;
pub mod rivulets;
pub mod rockstrata;
pub mod schematic;
pub mod snow;
pub mod story;
pub mod storyforce;
pub mod storygen;
pub mod storyplace;
pub mod structuregen;
pub mod structures;
pub mod support_beams;
pub mod terrain;
pub mod terrain_noise;
pub mod tree_properties;
pub mod treegen;
pub mod upheaval;
pub mod vegetation;
pub mod villages;
pub mod weighted_map;

pub use beach::generate_beach_map;
pub use climate::{generate_climate_map, ClimateConfig};
pub use distortion::DistortionNoise;
pub use forest::generate_forest_map;
pub use forest::{generate_biome_map, generate_shrub_map};
pub use geology::generate_geo_province_map;
pub use landforms::generate_landform_map;
pub use ocean::generate_ocean_map;
pub use upheaval::generate_upheaval_map;
