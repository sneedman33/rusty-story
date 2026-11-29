//! Vanilla geologic-province map generation.

use std::collections::HashMap;

use serde::Deserialize;

use crate::noise::{NoiseBase, NormalizedSimplexNoise};

const GEO_PROV_MAP_SCALE: i32 = 64;
const GEO_PROV_MAP_PADDING: i32 = 3;
const REGION_SIZE: i32 = 512;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProvincesFile {
    variants: Vec<ProvinceJson>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProvinceJson {
    #[allow(dead_code)]
    code: String,
    #[serde(default)]
    weight: i32,
    #[serde(default)]
    rockstrata: HashMap<String, ProvinceRockStrataJson>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProvinceRockStrataJson {
    #[serde(default = "default_max_thickness")]
    max_thickness: f32,
}

fn default_max_thickness() -> f32 {
    99.0
}

#[derive(Debug, Clone, Copy)]
pub struct ProvinceRockStrata {
    /// Raw maximum thickness for Sedimentary, Metamorphic, Igneous, Volcanic.
    pub max_thickness: [f32; 4],
}

#[derive(Debug, Clone)]
pub struct Provinces {
    weights: Vec<i32>,
    weight_sum: i32,
    rock_strata: Vec<ProvinceRockStrata>,
    map_size_y: i32,
}

impl Provinces {
    pub fn vanilla(map_size_y: i32) -> Self {
        let file: ProvincesFile =
            serde_json::from_str(include_str!("../data/geologicprovinces.json"))
                .expect("geologic provinces JSON");
        let weights: Vec<i32> = file.variants.iter().map(|variant| variant.weight).collect();
        let weight_sum = weights.iter().sum();
        let rock_strata = file
            .variants
            .iter()
            .map(|variant| {
                // Vanilla only assigns `ScaledMaxThickness` for groups that
                // are present in a province. Missing groups keep the default
                // 0f (not the 99f default on `MaxThickness` itself).
                let mut max_thickness = [0.0f32; 4];
                for (index, name) in ["Sedimentary", "Metamorphic", "Igneous", "Volcanic"]
                    .iter()
                    .enumerate()
                {
                    if let Some(value) = variant.rockstrata.get(*name) {
                        max_thickness[index] = value.max_thickness;
                    }
                }
                ProvinceRockStrata { max_thickness }
            })
            .collect();
        Self {
            weights,
            weight_sum,
            rock_strata,
            map_size_y,
        }
    }

    pub fn rock_strata(&self, index: usize) -> Option<[f32; 4]> {
        let raw = self.rock_strata.get(index)?;
        let mul = self.map_size_y as f32 / 256.0;
        Some(raw.max_thickness.map(|value| value * mul))
    }

    pub fn len(&self) -> usize {
        self.weights.len()
    }

    pub fn is_empty(&self) -> bool {
        self.weights.is_empty()
    }
}

struct NoiseGeoProvince {
    base: NoiseBase,
    provinces: Provinces,
}

impl NoiseGeoProvince {
    fn new(seed: i64) -> Self {
        Self {
            base: NoiseBase::new(seed),
            provinces: Provinces::vanilla(256),
        }
    }

    fn get_index_at(&mut self, x: i32, z: i32) -> i32 {
        self.base.init_position_seed(x, z);
        let mut rand = self.base.next_int(self.provinces.weight_sum);
        for (index, weight) in self.provinces.weights.iter().enumerate() {
            rand -= *weight;
            if rand <= 0 {
                return index as i32;
            }
        }
        (self.provinces.weights.len().saturating_sub(1)) as i32
    }
}

pub struct GeoProvinceMapGenerator {
    noise: NoiseGeoProvince,
    noise_x: NormalizedSimplexNoise,
    noise_y: NormalizedSimplexNoise,
    wobble_intensity: f32,
}

impl GeoProvinceMapGenerator {
    pub fn new(seed: i64) -> Self {
        // GenMaps passes seed+3 to GetGeologicProvinceMapGen, which adds 5.
        let layer_seed = seed + 8;
        let wscale = 1.5f32 * GEO_PROV_MAP_SCALE as f32;
        let noise_x = NormalizedSimplexNoise::from_default_octaves(
            4,
            0.4 / wscale as f64,
            0.9,
            layer_seed + 2,
        );
        let noise_y = NormalizedSimplexNoise::from_default_octaves(
            4,
            0.4 / wscale as f64,
            0.9,
            layer_seed + 1_231_296,
        );
        Self {
            noise: NoiseGeoProvince::new(layer_seed),
            noise_x,
            noise_y,
            wobble_intensity: GEO_PROV_MAP_SCALE as f32 * 1.5,
        }
    }

    pub fn gen_layer(&mut self, x: i32, z: i32, size_x: i32, size_z: i32) -> Vec<i32> {
        let mut out = vec![0i32; (size_x * size_z) as usize];
        for zz in 0..size_z {
            for xx in 0..size_x {
                let offset_x = (self.wobble_intensity as f64
                    * self.noise_x.noise((x + xx) as f64, (z + zz) as f64))
                    as i32;
                let offset_y = (self.wobble_intensity as f64
                    * self.noise_y.noise((x + xx) as f64, (z + zz) as f64))
                    as i32;
                let final_x = (x + xx + offset_x) / GEO_PROV_MAP_SCALE;
                let final_z = (z + zz + offset_y) / GEO_PROV_MAP_SCALE;
                out[(zz * size_x + xx) as usize] = self.noise.get_index_at(final_x, final_z);
            }
        }
        out
    }
}

pub fn generate_geo_province_map(seed: i64, region_x: i32, region_z: i32) -> Vec<i32> {
    let mut generator = GeoProvinceMapGenerator::new(seed);
    let noise_size = REGION_SIZE / GEO_PROV_MAP_SCALE;
    let size = noise_size + 2 * GEO_PROV_MAP_PADDING;
    generator.gen_layer(
        region_x * noise_size - GEO_PROV_MAP_PADDING,
        region_z * noise_size - GEO_PROV_MAP_PADDING,
        size,
        size,
    )
}

#[cfg(test)]
mod tests {
    use super::Provinces;

    #[test]
    fn missing_rock_group_has_zero_scaled_thickness() {
        let provinces = Provinces::vanilla(256);
        // The vanilla "shield" province defines no Volcanic strata. Vanilla
        // leaves ScaledMaxThickness at 0 for missing groups; using the 99f
        // MaxThickness default produced spurious kimberlite/phyllite layers.
        let shield = provinces.rock_strata(1).expect("shield province");
        assert!(shield[0] > 0.0);
        assert_eq!(shield[3], 0.0);
    }
}
