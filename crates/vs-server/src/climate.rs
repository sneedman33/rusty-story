//! Vanilla 1.22.7 climate sampling for a specific calendar time.
//!
//! `ServerWorldMap.GetClimateAt` returns worldgen temperature/rainfall and
//! then raises `OnGetClimate`. Two mod systems modify the result:
//!
//! * `ModTemperature` applies latitude-based seasonal variation, the day/night
//!   swing and two seeded simplex noises.
//! * `WeatherSystemBase` replaces rainfall with the precipitation-noise value.
//!
//! Snow accumulation, snow/ice melting, crops, body temperature and shelf
//! ripening all call `GetClimateAt`, so this module mirrors the complete chain
//! instead of using the previous fixed 108-day approximation.

use vs_worldgen::climate::{ClimateConfig, NoiseClimateRealistic};
use vs_worldgen::noise::SimplexNoise;

use crate::config::Config;
use crate::session::ServerState;
use crate::treeattr::{self, Attr, Tree};

/// `ModTemperature` global weather seasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeasonOverride {
    Spring,
    Summer,
    Fall,
    Winter,
}

impl SeasonOverride {
    fn rel(self) -> f32 {
        match self {
            SeasonOverride::Spring => 0.33,
            SeasonOverride::Summer => 0.6,
            SeasonOverride::Fall => 0.77,
            SeasonOverride::Winter => 0.05,
        }
    }

    pub fn from_config(value: &str) -> Option<Self> {
        match value {
            "spring" => Some(Self::Spring),
            "summer" => Some(Self::Summer),
            "fall" => Some(Self::Fall),
            "winter" => Some(Self::Winter),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ClimateSample {
    /// Seasonal/day-night temperature in degrees Celsius.
    pub temperature: f32,
    /// Weather-noise rainfall, 0..1.
    pub rainfall: f32,
    /// Yearly-average worldgen temperature in degrees Celsius.
    pub worldgen_temperature: f32,
    /// Yearly-average worldgen rainfall, 0..1.
    pub worldgen_rainfall: f32,
    /// `GameMath.Clamp(RainCloudness, 0, 1)`.
    pub rain_cloud_overlay: f32,
}

/// Per-world climate constants and the seeded noises used by
/// `ModTemperature` and `WeatherSystemBase`.
#[derive(Debug)]
pub struct WorldClimate {
    pub seed: i64,
    pub days_per_year: f64,
    pub hours_per_day: f64,
    pub sea_level: i32,
    pub map_size_y: i32,
    pub snow_accum: bool,
    pub season_override: Option<SeasonOverride>,
    latitude: Option<NoiseClimateRealistic>,
    yearly_temperature_noise: SimplexNoise,
    daily_temperature_noise: SimplexNoise,
    precipitation_noise: SimplexNoise,
    precipitation_noise_sub: SimplexNoise,
}

impl WorldClimate {
    pub fn new(config: &Config, official: Option<&crate::official::OfficialWorld>) -> Self {
        let mut days_per_month = 9.0f64;
        let mut world_climate = "realistic".to_string();
        let mut starting_climate = config.starting_climate.clone();
        let mut polar_equator_distance = config.polar_equator_distance;
        let mut seasons = None;
        let mut snow_accum = true;
        let mut sea_level = config.sea_level;
        let mut hours_per_day = 24.0f64;

        if let Some(official) = official {
            let info = official.info();
            hours_per_day = f64::from(info.hours_per_day.max(1.0));
            if let Ok((tree, _)) = treeattr::decode(&info.world_config) {
                // WorldConfiguration is embedded as a nested `worldConfiguration`
                // tree in the save's WorldConfig attribute.
                let tree = nested_world_configuration(&tree);
                if let Some(value) = tree_i32(&tree, "daysPerMonth") {
                    if value > 0 {
                        days_per_month = f64::from(value);
                    }
                }
                if let Some(value) = tree_str(&tree, "worldClimate") {
                    world_climate = value;
                }
                if let Some(value) = tree_str(&tree, "startingClimate") {
                    starting_climate = value;
                }
                if let Some(value) = tree_i32(&tree, "polarEquatorDistance") {
                    if value > 0 {
                        polar_equator_distance = value;
                    }
                }
                if let Some(value) = tree_str(&tree, "seasons") {
                    seasons = SeasonOverride::from_config(&value);
                }
                if let Some(value) = tree_bool(&tree, "snowAccum") {
                    snow_accum = value;
                }
                if let Some(value) = tree_i32(&tree, "seaLevel") {
                    sea_level = value;
                }
            }
        }

        let seed = i64::from(config.seed);
        let latitude = (world_climate == "realistic").then(|| {
            NoiseClimateRealistic::new(&ClimateConfig::realistic(
                seed,
                config.map_size_z,
                polar_equator_distance,
                &starting_climate,
            ))
        });

        Self {
            seed,
            days_per_year: days_per_month * 12.0,
            hours_per_day,
            sea_level,
            map_size_y: config.map_size_y,
            snow_accum,
            season_override: seasons,
            latitude,
            yearly_temperature_noise: SimplexNoise::from_default_octaves(
                3,
                0.001,
                0.95,
                seed + 12109,
            ),
            daily_temperature_noise: SimplexNoise::from_default_octaves(3, 1.0, 0.95, seed + 128109),
            precipitation_noise: SimplexNoise::from_default_octaves(
                4,
                1.0 / 150.0,
                0.95,
                seed - 18971121,
            ),
            precipitation_noise_sub: SimplexNoise::from_default_octaves(
                3,
                1.0 / 750.0,
                0.95,
                seed - 1717121,
            ),
        }
    }

    /// `GameCalendar.TotalDays` from total game seconds.
    pub fn total_days(&self, total_seconds: i64) -> f64 {
        total_seconds as f64 / (self.hours_per_day * 3600.0)
    }

    /// `GenMaps.getLatitude` for a world Z coordinate.
    pub fn latitude(&self, z: f64) -> f64 {
        self.latitude
            .as_ref()
            .map(|latitude| latitude.latitude(z))
            .unwrap_or(0.5)
    }

    /// `ModTemperature.updateTemperature`.
    fn mod_temperature(
        &self,
        worldgen_temperature: f32,
        worldgen_rainfall: f32,
        z: f64,
        total_days: f64,
    ) -> f32 {
        let year_rel = total_days / self.days_per_year % 1.0;
        let hour_of_day = total_days % 1.0 * self.hours_per_day;
        let latitude = self.latitude(z);
        let seasonal_amplitude = latitude.abs() * 65.0;
        let mut temperature = f64::from(worldgen_temperature) - seasonal_amplitude / 2.0;

        if let Some(season) = self.season_override {
            // Vanilla takes the float overload for an explicit season override.
            let distance = smootherstep_f32(
                (cyclic_value_distance_f32(0.5, season.rel() * 12.0, 12.0) / 6.0).abs(),
            );
            temperature += seasonal_amplitude * f64::from(distance);
        } else if latitude > 0.0 {
            let distance = smootherstep_f64(
                (cyclic_value_distance_f64(0.5, year_rel * 12.0, 12.0) / 6.0).abs(),
            );
            temperature += seasonal_amplitude * distance;
        } else {
            let distance = smootherstep_f64(
                (cyclic_value_distance_f64(6.5, year_rel * 12.0, 12.0) / 6.0).abs(),
            );
            temperature += seasonal_amplitude * distance;
        }

        let diurnal_amplitude = 18.0 - worldgen_rainfall * 13.0;
        let distance_to_6am =
            smoothstep_f64((cyclic_value_distance_f64(4.0, hour_of_day, 24.0) / 12.0).abs());
        temperature += (distance_to_6am - 0.5) * f64::from(diurnal_amplitude);
        temperature += self.yearly_temperature_noise.noise(total_days, 0.0) * 3.0;
        temperature += self.daily_temperature_noise.noise(total_days, 0.0);
        temperature as f32
    }

    /// `WeatherSystemBase.GetRainCloudness`.
    fn rain_cloudness(
        &self,
        worldgen_rainfall: f32,
        x: f64,
        z: f64,
        total_days: f64,
        override_precipitation: Option<f32>,
    ) -> f32 {
        if let Some(value) = override_precipitation {
            return value + 0.5;
        }
        let offset = ((worldgen_rainfall - 0.6) * 2.0).clamp(-1.0, 1.0);
        self.precipitation_noise_at(x, z, total_days, offset)
    }

    /// `WeatherSystemBase.getPrecipNoise`.
    fn precipitation_noise_at(&self, x: f64, z: f64, total_days: f64, wgen_rain: f32) -> f32 {
        let base = self.precipitation_noise.noise_3d(
            x / 9.0 / 2.0 + total_days * 18.0,
            z / 9.0 / 2.0,
            total_days * 4.0,
        ) * 1.6;
        let sub = self.precipitation_noise_sub.noise_3d(
            x / 4.0 / 2.0 + total_days * 24.0,
            z / 4.0 / 2.0,
            total_days * 6.0,
        ) * 5.0
            - 1.0
            - f64::from(wgen_rain);
        (base - sub.clamp(0.0, 1.0) + f64::from(wgen_rain)).max(0.0) as f32
    }

    pub fn sample_at_days(
        &self,
        state: &ServerState,
        position: crate::world::Position,
        total_days: f64,
    ) -> ClimateSample {
        let (worldgen_temperature, worldgen_rainfall) =
            crate::survival::climate_at(state, position);
        let temperature = self.mod_temperature(
            worldgen_temperature,
            worldgen_rainfall,
            position.z,
            total_days,
        );
        let rain_cloudness = self.rain_cloudness(
            worldgen_rainfall,
            position.x + 0.5,
            position.z + 0.5,
            total_days,
            state.weather.precipitation_override(),
        );
        let mut sample = ClimateSample {
            temperature,
            rainfall: (rain_cloudness - 0.5).clamp(0.0, 1.0),
            worldgen_temperature,
            worldgen_rainfall,
            rain_cloud_overlay: rain_cloudness.clamp(0.0, 1.0),
        };
        if state.world.devastation_effects() {
            if let Some((cx, _, cz)) = state.world.deva_location(0) {
                devastation_attenuate(&mut sample, position, (cx, cz));
            }
        }
        sample
    }

    pub fn sample(&self, state: &ServerState, position: crate::world::Position) -> ClimateSample {
        self.sample_at_days(state, position, self.total_days(state.world.total_seconds()))
    }

    /// `WeatherSystemBase.GetPrecipitation`.
    pub fn precipitation_at(
        &self,
        state: &ServerState,
        position: crate::world::Position,
    ) -> f32 {
        self.sample(state, position).rainfall
    }
}

impl ServerState {
    pub fn climate(&self) -> &WorldClimate {
        &self.climate
    }
}

fn nested_world_configuration<'a>(tree: &'a Tree) -> std::borrow::Cow<'a, Tree> {
    match tree_attr(tree, "worldConfiguration") {
        Some(Attr::Tree(inner)) => std::borrow::Cow::Borrowed(inner),
        _ => std::borrow::Cow::Borrowed(tree),
    }
}

fn tree_attr<'a>(tree: &'a Tree, key: &str) -> Option<&'a Attr> {
    tree.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn tree_str(tree: &Tree, key: &str) -> Option<String> {
    match tree_attr(tree, key)? {
        Attr::Str(value) => Some(value.clone()),
        _ => None,
    }
}

fn tree_i32(tree: &Tree, key: &str) -> Option<i32> {
    match tree_attr(tree, key)? {
        Attr::Int(value) => Some(*value),
        Attr::Float(value) => Some(*value as i32),
        Attr::Double(value) => Some(*value as i32),
        Attr::Str(value) => value.parse().ok(),
        _ => None,
    }
}

fn tree_bool(tree: &Tree, key: &str) -> Option<bool> {
    match tree_attr(tree, key)? {
        Attr::Bool(value) => Some(*value),
        Attr::Int(value) => Some(*value != 0),
        Attr::Str(value) => match value.to_ascii_lowercase().as_str() {
            "true" | "1" | "on" | "yes" => Some(true),
            "false" | "0" | "off" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

#[inline]
fn cyclic_value_distance_f32(start: f32, end: f32, period: f32) -> f32 {
    ((end - start) % period + period * 1.5) % period - period / 2.0
}

#[inline]
fn cyclic_value_distance_f64(start: f64, end: f64, period: f64) -> f64 {
    ((end - start) % period + period * 1.5) % period - period / 2.0
}

#[inline]
fn smoothstep_f64(x: f64) -> f64 {
    x * x * (3.0 - 2.0 * x)
}

#[inline]
fn smootherstep_f32(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

#[inline]
fn smootherstep_f64(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

/// Lazily built `WorldClimate` for call sites that only have a `ServerState`.
/// `ModSystemDevastationEffects.Event_OnGetClimate`: dry, mild weather
/// within ~870 blocks of the devastation centre.
fn devastation_attenuate(
    sample: &mut ClimateSample,
    position: crate::world::Position,
    (cx, cz): (f64, f64),
) {
    let dx = cx - position.x.floor();
    let dz = cz - position.z.floor();
    let rangeness = (dx * dx + dz * dz) as f32 / 624_100.0;
    if f64::from(rangeness) >= 1.1 {
        return;
    }
    let attenuate = (1.1 - rangeness).max(0.0) * 1.7;
    sample.rainfall = (sample.rainfall - attenuate).max(0.0);
    sample.rain_cloud_overlay = (sample.rain_cloud_overlay - attenuate).max(0.0);
    sample.temperature += (17.0 - sample.temperature) * attenuate.clamp(0.0, 1.0);
}

pub fn get(state: &ServerState) -> &WorldClimate {
    state.climate()
}

/// Cheap helper for tests and call sites without a `ServerState` reference.
pub fn make_for_config(config: &Config, official: Option<&crate::official::OfficialWorld>) -> WorldClimate {
    WorldClimate::new(config, official)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devastation_dries_and_tempers_climate_near_the_centre() {
        let at = |x: f64| crate::world::Position {
            x,
            y: 110.0,
            z: 0.0,
            yaw: 0.0,
            pitch: 0.0,
        };
        let base = ClimateSample {
            temperature: -10.0,
            rainfall: 0.8,
            worldgen_temperature: -10.0,
            worldgen_rainfall: 0.5,
            rain_cloud_overlay: 0.9,
        };
        let mut centre = base.clone();
        devastation_attenuate(&mut centre, at(0.0), (0.0, 0.0));
        assert_eq!(centre.rainfall, 0.0);
        assert_eq!(centre.rain_cloud_overlay, 0.0);
        assert_eq!(centre.temperature, 17.0);
        let mut far = base.clone();
        devastation_attenuate(&mut far, at(900.0), (0.0, 0.0));
        assert_eq!(far.rainfall, base.rainfall);
        assert_eq!(far.temperature, base.temperature);
        // rangeness 0.81 -> attenuate 0.493.
        let mut edge = base.clone();
        devastation_attenuate(&mut edge, at(710.0), (0.0, 0.0));
        let attenuate = (1.1f32 - 504_100.0 / 624_100.0) * 1.7;
        assert!((edge.rainfall - (0.8 - attenuate)).abs() < 1e-6);
        assert!((edge.temperature - (-10.0 + 27.0 * attenuate)).abs() < 1e-4);
    }

    fn config() -> Config {
        // Config::default is not exposed in all builds; parse the empty CLI
        // form the same way the server does.
        use clap::Parser;
        Config::try_parse_from(["vs-server"]).expect("default config")
    }

    #[test]
    fn temperature_matches_vanilla_mod_temperature_formula() {
        let mut config = config();
        config.seed = 12345;
        config.starting_climate = "temperate".to_string();
        let climate = WorldClimate::new(&config, None);
        // A worldgen temp of 4 C in January at z=0 (near equator).
        let january = climate.mod_temperature(4.0, 0.4, 0.0, 0.5);
        let july = climate.mod_temperature(4.0, 0.4, 0.0, 54.5);
        if climate.latitude(0.0) >= 0.0 {
            assert!(july > january, "july {july} should be warmer than january {january}");
        } else {
            assert!(january > july, "january {january} should be warmer than july {july}");
        }
    }

    #[test]
    fn precipitation_noise_is_deterministic() {
        let config = config();
        let climate = WorldClimate::new(&config, None);
        let a = climate.precipitation_noise_at(512000.0, 512000.0, 500.0, 0.0);
        let b = climate.precipitation_noise_at(512000.0, 512000.0, 500.0, 0.0);
        assert_eq!(a, b);
        assert!(a >= 0.0);
    }
}

