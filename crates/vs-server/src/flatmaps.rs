//! Vanilla `GenMaps` for the flat world. Vanilla registers `GenMaps` for
//! the `superflat` world type as well as `standard`, so a superflat world
//! still has real climate, forest, bush, landform, geologic province and
//! ocean maps in every map region, and the server samples its climate from
//! them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use vs_proto as proto;
use vs_worldgen::climate::ClimateConfig;
use vs_worldgen::generator::{GeneratorBlockIds, GeneratorConfig, RegionMaps};

use crate::config::Config;
use crate::official::ClimateSample;

const REGION_BLOCKS: i32 = 512;
const MAX_CACHED_REGIONS: usize = 64;

pub struct FlatRegionMaps {
    config: GeneratorConfig,
    regions: Mutex<HashMap<(i32, i32), Arc<RegionMaps>>>,
}

impl FlatRegionMaps {
    pub fn new(config: &Config) -> Self {
        let seed = config.seed as i64;
        let mut climate = ClimateConfig::realistic(
            seed,
            config.map_size_z,
            config.polar_equator_distance,
            &config.starting_climate,
        );
        climate.global_temperature = config.global_temperature;
        climate.geologic_activity = config.geologic_activity;
        Self {
            config: GeneratorConfig {
                seed,
                map_size_x: config.map_size_x,
                map_size_y: config.map_size_y,
                map_size_z: config.map_size_z,
                sea_level: config.sea_level,
                climate,
                landform_scale: config.landform_scale,
                landcover: config.landcover,
                oceanscale: config.oceanscale,
                upheavel_commonness: config.upheavel_commonness,
                region_x: (config.spawn_x as i32).div_euclid(REGION_BLOCKS),
                region_z: (config.spawn_z as i32).div_euclid(REGION_BLOCKS),
                // Only the region maps are generated; no terrain is built.
                block_ids: GeneratorBlockIds {
                    mantle: 0,
                    rock: 0,
                    water: 0,
                    salt_water: 0,
                    lake_ice: 0,
                    basalt: 0,
                    lava: 0,
                    sludgy_gravel: 0,
                    boiling_water: 0,
                },
            },
            regions: Mutex::new(HashMap::new()),
        }
    }

    /// `GenMaps.OnMapRegionGen` for one region.
    pub fn region(&self, region_x: i32, region_z: i32) -> Arc<RegionMaps> {
        if let Some(maps) = self
            .regions
            .lock()
            .expect("flat region maps")
            .get(&(region_x, region_z))
        {
            return Arc::clone(maps);
        }
        let maps = Arc::new(RegionMaps::generate_for(&self.config, region_x, region_z));
        let mut regions = self.regions.lock().expect("flat region maps");
        if regions.len() >= MAX_CACHED_REGIONS {
            regions.clear();
        }
        regions.insert((region_x, region_z), Arc::clone(&maps));
        maps
    }

    /// The `MapRegion` packet for one region.
    pub fn map_region(&self, region_x: i32, region_z: i32) -> proto::MapRegion {
        let maps = self.region(region_x, region_z);
        let int_map = |data: &[i32], size: i32, pad: i32, bottom: i32| proto::IntMap {
            data: data.to_vec(),
            size: Some(size),
            top_left_padding: Some(pad),
            bottom_right_padding: Some(bottom),
        };
        proto::MapRegion {
            region_x: Some(region_x),
            region_z: Some(region_z),
            landform_map: Some(int_map(&maps.landform, 40, 4, 4)),
            forest_map: Some(int_map(&maps.forest, 17, 0, 1)),
            climate_map: Some(int_map(&maps.climate, 20, 2, 2)),
            geologic_province_map: Some(int_map(&maps.geo, 14, 3, 3)),
            generated_structures: Vec::new(),
            // The client always deserializes this dictionary; empty bytes are
            // a valid empty map, null would throw in ClientMapRegion.UpdateFromPacket.
            moddata: Some(Vec::new()),
            ocean_map: Some(int_map(&maps.ocean, 26, 5, 5)),
        }
    }

    pub fn climate_at(&self, x: i32, y: i32, z: i32) -> Option<ClimateSample> {
        let maps = self.region(x.div_euclid(REGION_BLOCKS), z.div_euclid(REGION_BLOCKS));
        crate::official::sample_climate_map(&maps.climate, 20, 2, 2, x, y, z)
    }

    pub fn forest_at(&self, x: i32, z: i32) -> Option<f32> {
        let maps = self.region(x.div_euclid(REGION_BLOCKS), z.div_euclid(REGION_BLOCKS));
        crate::official::sample_density_map(&maps.forest, 17, 0, 1, x, z)
    }

    pub fn shrub_at(&self, x: i32, z: i32) -> Option<f32> {
        let maps = self.region(x.div_euclid(REGION_BLOCKS), z.div_euclid(REGION_BLOCKS));
        crate::official::sample_density_map(&maps.shrub, 33, 0, 1, x, z)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_regions_carry_generated_climate() {
        use clap::Parser;
        let config = Config::parse_from(["vs-server"]);
        let maps = FlatRegionMaps::new(&config);
        let x = config.spawn_x as i32;
        let z = config.spawn_z as i32;
        let region = maps.map_region(x.div_euclid(REGION_BLOCKS), z.div_euclid(REGION_BLOCKS));
        let climate = region.climate_map.expect("climate map");
        assert_eq!(climate.data.len(), 20 * 20);
        assert!(climate.data.iter().any(|value| *value != 0));
        let sample = maps.climate_at(x, 110, z).expect("climate");
        assert!((-20.0..=40.0).contains(&sample.worldgen_temperature));
        assert!(maps.forest_at(x, z).is_some());
    }
}
