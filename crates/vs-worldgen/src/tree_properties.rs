//! Tree/shrub climate selection (`WgenTreeSupplier`).

use serde::Deserialize;

use crate::blocklayers::BlockRegistry;
use crate::climate::{
    descale_temperature, get_fertility, get_rain_fall, get_scaled_adjusted_temperature,
};
use crate::distributions::NatFloat;
use crate::noise::LcgRandom;
use crate::treegen::TreeGenConfig;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeGenPropertiesJson {
    pub trees_per_chunk: NatFloat,
    pub shrubs_per_chunk: NatFloat,
    pub vines_min_rain: f32,
    pub vines_min_temp: i32,
    #[serde(default)]
    pub treegens: Vec<TreeVariantJson>,
    #[serde(default)]
    pub shrubgens: Vec<TreeVariantJson>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeVariantJson {
    #[serde(rename = "Generator")]
    pub generator: String,
    #[serde(default)]
    #[serde(alias = "Weight")]
    pub weight: f32,
    #[serde(default)]
    pub habitat: Option<String>,
    #[serde(default = "default_min_size")]
    #[serde(alias = "MinSize")]
    pub min_size: f32,
    #[serde(default = "default_one_f32")]
    #[serde(alias = "MaxSize")]
    pub max_size: f32,
    #[serde(default = "default_half")]
    #[serde(alias = "SuitabilitySizeBonus")]
    pub suitability_size_bonus: f32,
    #[serde(default = "default_min_temp")]
    #[serde(alias = "MinTemp")]
    pub min_temp: i32,
    #[serde(default = "default_max_temp")]
    #[serde(alias = "MaxTemp")]
    pub max_temp: i32,
    #[serde(default)]
    #[serde(alias = "MinRain")]
    pub min_rain: i32,
    #[serde(default = "default_max_rain")]
    #[serde(alias = "MaxRain")]
    pub max_rain: i32,
    #[serde(default)]
    #[serde(alias = "MinFert")]
    pub min_fert: i32,
    #[serde(default = "default_max_rain")]
    #[serde(alias = "MaxFert")]
    pub max_fert: i32,
    #[serde(default)]
    #[serde(alias = "MinForest")]
    pub min_forest: i32,
    #[serde(default = "default_max_rain")]
    #[serde(alias = "MaxForest")]
    pub max_forest: i32,
    #[serde(default)]
    #[serde(alias = "MinHeight")]
    pub min_height: f32,
    #[serde(default = "default_one_f32")]
    #[serde(alias = "MaxHeight")]
    pub max_height: f32,
}

fn default_min_size() -> f32 {
    0.2
}
fn default_one_f32() -> f32 {
    1.0
}
fn default_half() -> f32 {
    0.5
}
fn default_min_temp() -> i32 {
    -40
}
fn default_max_temp() -> i32 {
    40
}
fn default_max_rain() -> i32 {
    255
}

#[derive(Debug, Clone)]
pub struct TreeVariant {
    pub generator: String,
    pub weight: f32,
    pub water: bool,
    pub min_size: f32,
    pub max_size: f32,
    pub suitability_size_bonus: f32,
    pub temp_mid: i32,
    pub temp_range: f32,
    pub rain_mid: i32,
    pub rain_range: f32,
    pub fert_mid: i32,
    pub fert_range: f32,
    pub forest_mid: i32,
    pub forest_range: f32,
    pub height_mid: f32,
    pub height_range: f32,
}

impl TreeVariant {
    fn from_json(value: &TreeVariantJson) -> Self {
        let temp_mid = (value.min_temp + value.max_temp) / 2;
        let mut temp_range = ((value.max_temp - value.min_temp) / 2) as f32;
        if temp_range == 0.0 {
            temp_range = 1.0;
        }
        let rain_mid = (value.min_rain + value.max_rain) / 2;
        let mut rain_range = ((value.max_rain - value.min_rain) / 2) as f32;
        if rain_range == 0.0 {
            rain_range = 1.0;
        }
        let fert_mid = (value.min_fert + value.max_fert) / 2;
        let mut fert_range = ((value.max_fert - value.min_fert) / 2) as f32;
        if fert_range == 0.0 {
            fert_range = 1.0;
        }
        let forest_mid = (value.min_forest + value.max_forest) / 2;
        let mut forest_range = ((value.max_forest - value.min_forest) / 2) as f32;
        if forest_range == 0.0 {
            forest_range = 1.0;
        }
        let height_mid = (value.min_height + value.max_height) as f32 / 2.0;
        let mut height_range = (value.max_height - value.min_height) as f32 / 2.0;
        if height_range == 0.0 {
            height_range = 1.0;
        }
        Self {
            generator: value.generator.clone(),
            weight: value.weight,
            water: value
                .habitat
                .as_deref()
                .map(|h| h.eq_ignore_ascii_case("Water"))
                .unwrap_or(false),
            min_size: value.min_size,
            max_size: value.max_size,
            suitability_size_bonus: value.suitability_size_bonus,
            temp_mid,
            temp_range,
            rain_mid,
            rain_range,
            fert_mid,
            fert_range,
            forest_mid,
            forest_range,
            height_mid,
            height_range,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TreeSupplier {
    pub trees_per_chunk: NatFloat,
    pub shrubs_per_chunk: NatFloat,
    pub vines_min_rain: f32,
    pub desc_vine_min_temp_rel: f32,
    pub tree_gens: Vec<TreeVariant>,
    pub shrub_gens: Vec<TreeVariant>,
    pub generators: Vec<TreeGenConfig>,
    pub map_size_y: i32,
}

#[derive(Debug, Clone)]
pub struct TreeGenInstance {
    pub generator_index: usize,
    pub size: f32,
    pub vines_growth_chance: f32,
    pub moss_growth_chance: f32,
}

impl TreeSupplier {
    pub fn vanilla(registry: &dyn BlockRegistry, map_size_y: i32) -> Self {
        let props: TreeGenPropertiesJson =
            serde_json::from_str(include_str!("../data/treengenproperties.json"))
                .expect("treegen properties");
        let treegen_value: serde_json::Value =
            serde_json::from_str(include_str!("../data/treegen.json")).expect("treegen json");
        let mut generators = Vec::new();
        if let Some(map) = treegen_value.as_object() {
            for (_code, value) in map {
                if let Some(config) = TreeGenConfig::from_json(value, registry) {
                    generators.push(config);
                }
            }
        }
        Self {
            trees_per_chunk: props.trees_per_chunk,
            shrubs_per_chunk: props.shrubs_per_chunk,
            vines_min_rain: props.vines_min_rain,
            desc_vine_min_temp_rel: descale_temperature(props.vines_min_temp as f32) as f32 / 255.0,
            tree_gens: props.treegens.iter().map(TreeVariant::from_json).collect(),
            shrub_gens: props.shrubgens.iter().map(TreeVariant::from_json).collect(),
            generators,
            map_size_y,
        }
    }

    pub fn generator_for_code(&self, code: &str) -> Option<usize> {
        self.generators.iter().position(|g| g.code == code)
    }

    pub fn get_random_tree<'b>(
        &self,
        rand: &mut LcgRandom,
        climate: i32,
        forest: i32,
        y: i32,
        underwater: bool,
    ) -> Option<TreeGenInstance> {
        self.get_random_gen(rand, &self.tree_gens, climate, forest, y, underwater)
    }

    pub fn get_random_shrub(
        &self,
        rand: &mut LcgRandom,
        climate: i32,
        forest: i32,
        y: i32,
    ) -> Option<TreeGenInstance> {
        self.get_random_gen(rand, &self.shrub_gens, climate, forest, y, false)
    }

    fn get_random_gen(
        &self,
        rand: &mut LcgRandom,
        gens: &[TreeVariant],
        climate: i32,
        forest: i32,
        y: i32,
        underwater: bool,
    ) -> Option<TreeGenInstance> {
        let rain = get_rain_fall((climate >> 8) & 0xFF, y);
        let temp = get_scaled_adjusted_temperature((climate >> 16) & 0xFF, y - 110);
        let height_rel = (y as f32 - 110.0) / (self.map_size_y as f32 - 110.0);
        let fertility = get_fertility(rain, temp as f32, height_rel);
        let mut distances: Vec<(usize, f32)> = Vec::new();
        let mut total = 0.0f32;
        for (index, variant) in gens.iter().enumerate() {
            if (underwater && !variant.water) || (!underwater && variant.water) {
                continue;
            }
            let fert_dist = (fertility - variant.fert_mid).abs() as f32 / variant.fert_range;
            let rain_dist = (rain - variant.rain_mid).abs() as f32 / variant.rain_range;
            let temp_dist = (temp - variant.temp_mid).abs() as f32 / variant.temp_range;
            let forest_dist = (forest - variant.forest_mid).abs() as f32 / variant.forest_range;
            let height_dist = (y as f32 / self.map_size_y as f32 - variant.height_mid).abs()
                / variant.height_range;
            let dist_sq = (1.2 * fert_dist * fert_dist - 1.0).max(0.0)
                + (1.2 * rain_dist * rain_dist - 1.0).max(0.0)
                + (1.2 * temp_dist * temp_dist - 1.0).max(0.0)
                + (1.2 * forest_dist * forest_dist - 1.0).max(0.0)
                + (1.2 * height_dist * height_dist - 1.0).max(0.0);
            if rand.next_double() < dist_sq as f64 {
                continue;
            }
            let distance = (1.0
                - (fert_dist + rain_dist + temp_dist + forest_dist + height_dist) / 5.0)
                .clamp(0.0, 1.0)
                * variant.weight
                / 100.0;
            distances.push((index, distance));
            total += distance;
        }
        // `DictionaryExtensions.Shuffle` orders the dictionary by
        // `IRandom.NextInt()` (no upper bound). `OrderBy` is a stable sort, so
        // the original variant order breaks ties.
        let mut shuffled: Vec<(usize, f32, u32)> = distances
            .into_iter()
            .map(|(index, distance)| (index, distance, rand.next_int31() as u32))
            .collect();
        shuffled.sort_by_key(|(_, _, key)| *key);
        let distances = shuffled;
        let mut rng = rand.next_double() * total as f64;
        for (index, distance, _) in distances {
            rng -= distance as f64;
            if rng <= 0.001 {
                let variant = &gens[index];
                let suitability_bonus =
                    (0.7 - distance).clamp(0.0, 0.7) / 0.7 * variant.suitability_size_bonus;
                let roll = rand.next_double() as f32;
                let size = variant.min_size
                    + roll * (variant.max_size - variant.min_size)
                    + suitability_bonus;
                if std::env::var("VS_TREE_TRACE").is_ok() {
                    eprintln!("  select variant={} weight={} distance={distance} bonus={suitability_bonus} roll={roll} size={size} min={} max={} fert={fertility} rain={rain} temp={temp} forest={forest}", variant.generator, variant.weight, variant.min_size, variant.max_size);
                }
                let descaled_temp = descale_temperature(temp as f32) as f32;
                let rain_val = ((rain as f32 / 255.0 - self.vines_min_rain)
                    / (1.0 - self.vines_min_rain))
                    .max(0.0);
                let temp_val = ((descaled_temp / 255.0 - self.desc_vine_min_temp_rel)
                    / (1.0 - self.desc_vine_min_temp_rel))
                    .max(0.0);
                let rain_val_moss = rain as f32 / 255.0;
                let temp_val_moss = descaled_temp / 255.0;
                let vines_growth_chance = 1.5 * rain_val * temp_val
                    + 0.5 * rain_val * ((temp_val + 0.33) / 1.33).clamp(0.0, 1.0);
                let moss_growth_chance = (2.25 * rain_val_moss - 0.5
                    + temp_val_moss.sqrt() * 3.0 * (0.5 - temp_val_moss).max(-0.5))
                .clamp(0.0, 1.0);
                let generator_index = self.generator_for_code(&variant.generator)?;
                return Some(TreeGenInstance {
                    generator_index,
                    size,
                    vines_growth_chance,
                    moss_growth_chance,
                });
            }
        }
        None
    }
}
