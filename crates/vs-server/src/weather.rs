//! Server-side region weather simulation.
//!
//! The official 1.22.7 `WeatherSystemServer` keeps one weather simulation per
//! map region (512x512 blocks). Weather pattern, wind pattern and weather
//! event choices are deterministic from the world seed and region position;
//! players receive the same `WeatherState` messages the vanilla client uses
//! to drive clouds, precipitation, fog, wind and lightning.
//!
//! The client performs its own interpolation/cloud rendering from the state
//! snapshot, so the server only has to advance the region simulation and send
//! snapshots when a pattern starts or the transition completes.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::outbound::Outbound;
use crate::packets;
use crate::session::ServerState;
use crate::world::Position;

pub const WEATHER_CHANNEL: i32 = 5;
const WEATHER_STATE_MESSAGE: i32 = 0;
const WEATHER_CONFIG_MESSAGE: i32 = 1;
const WEATHER_ASSETS_MESSAGE: i32 = 2;
const WEATHER_CLOUD_YPOS_MESSAGE: i32 = 4;

const MAP_REGION_SIZE: i32 = 512;
const SEA_LEVEL: f32 = 110.0;

const ASSETS_JSON: &str = include_str!("../../../data/weather-assets.json");

/// Exact `LCGRandom` from the vanilla API. Weather choices must match a
/// vanilla process given the same world seed and region.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Lcg {
    world_seed: i64,
    map_gen_seed: i64,
    current_seed: i64,
}

impl Lcg {
    fn new(world_seed: i64) -> Self {
        let mut rng = Self {
            world_seed,
            map_gen_seed: 0,
            current_seed: 0,
        };
        rng.set_world_seed(world_seed);
        rng
    }

    fn set_world_seed(&mut self, world_seed: i64) {
        self.world_seed = world_seed;
        self.current_seed = self
            .map_gen_seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let mut seed = world_seed;
        seed = seed.wrapping_mul(
            world_seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407),
        );
        seed = seed.wrapping_add(1);
        seed = seed.wrapping_mul(
            world_seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407),
        );
        seed = seed.wrapping_add(2);
        seed = seed.wrapping_mul(
            world_seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407),
        );
        seed = seed.wrapping_add(3);
        self.map_gen_seed = seed;
    }

    fn init_position_seed(&mut self, x: i32, z: i32) {
        let mut seed = self.map_gen_seed;
        seed = seed.wrapping_mul(
            seed.wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407),
        );
        seed = seed.wrapping_add(i64::from(x));
        seed = seed.wrapping_mul(
            seed.wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407),
        );
        seed = seed.wrapping_add(i64::from(z));
        seed = seed.wrapping_mul(
            seed.wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407),
        );
        seed = seed.wrapping_add(i64::from(x));
        seed = seed.wrapping_mul(
            seed.wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407),
        );
        seed = seed.wrapping_add(i64::from(z));
        self.current_seed = seed;
    }

    fn raw_seed(&mut self) -> i64 {
        let seed = self.current_seed;
        self.current_seed = seed
            .wrapping_mul(
                seed.wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407),
            )
            .wrapping_add(self.map_gen_seed);
        seed
    }

    fn next_int(&mut self, max: i32) -> i32 {
        if max <= 0 {
            return 0;
        }
        let seed = self.raw_seed();
        let mut value = ((seed >> 24) % i64::from(max)) as i32;
        if value < 0 {
            value += max;
        }
        value
    }

    fn next_float(&mut self) -> f32 {
        let seed = self.raw_seed();
        ((seed >> 24) as i32 & 0x7fff_ffff) as f32 / 2_147_483_640.0
    }

    fn next_double(&mut self) -> f64 {
        let seed = self.raw_seed();
        (((seed >> 24) as i32) as u32) as f64 / 4_294_967_295.0
    }
}

#[derive(Debug, Clone, Copy)]
enum Distribution {
    Uniform,
    Triangle,
    Gaussian,
    NarrowGaussian,
    VeryNarrowGaussian,
    InverseGaussian,
    NarrowInverseGaussian,
    InvExp,
    StrongInvExp,
    StrongerInvExp,
    Dirac,
}

impl Distribution {
    fn parse(value: Option<&Value>) -> Self {
        match value {
            Some(Value::Number(number)) => match number.as_i64().unwrap_or(0) {
                1 => Self::Triangle,
                2 => Self::Gaussian,
                3 => Self::NarrowGaussian,
                4 => Self::InverseGaussian,
                5 => Self::NarrowInverseGaussian,
                6 => Self::InvExp,
                7 => Self::StrongInvExp,
                8 => Self::StrongerInvExp,
                9 => Self::Dirac,
                10 => Self::VeryNarrowGaussian,
                _ => Self::Uniform,
            },
            Some(Value::String(name)) => match name.to_ascii_lowercase().as_str() {
                "triangle" => Self::Triangle,
                "gaussian" => Self::Gaussian,
                "narrowgaussian" => Self::NarrowGaussian,
                "verynarrowgaussian" => Self::VeryNarrowGaussian,
                "inversegaussian" => Self::InverseGaussian,
                "narrowinversegaussian" => Self::NarrowInverseGaussian,
                "invexp" => Self::InvExp,
                "stronginvexp" => Self::StrongInvExp,
                "strongerinvexp" => Self::StrongerInvExp,
                "dirac" => Self::Dirac,
                _ => Self::Uniform,
            },
            _ => Self::Uniform,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct NatFloat {
    offset: f32,
    avg: f32,
    var: f32,
    dist: Distribution,
}

impl NatFloat {
    fn constant(value: f32) -> Self {
        Self {
            offset: 0.0,
            avg: value,
            var: 0.0,
            dist: Distribution::Uniform,
        }
    }

    fn from_value(value: Option<&Value>, default_avg: f32, default_var: f32) -> Self {
        let Some(value) = value else {
            return Self {
                offset: 0.0,
                avg: default_avg,
                var: default_var,
                dist: Distribution::Uniform,
            };
        };
        let number = |key: &str| value.get(key).and_then(Value::as_f64).map(|v| v as f32);
        Self {
            offset: number("offset").or_else(|| number("Offset")).unwrap_or(0.0),
            avg: number("avg")
                .or_else(|| number("Avg"))
                .unwrap_or(default_avg),
            var: number("var")
                .or_else(|| number("Var"))
                .unwrap_or(default_var),
            dist: Distribution::parse(value.get("dist").or_else(|| value.get("Dist"))),
        }
    }

    fn sample(&self, rng: &mut Lcg, multiplier: f32) -> f32 {
        let mut rnd = || rng.next_float();
        match self.dist {
            Distribution::Uniform => {
                self.offset + multiplier * (self.avg + (rnd() - 0.5) * 2.0 * self.var)
            }
            Distribution::Gaussian => {
                let value = (rnd() + rnd() + rnd()) / 3.0 - 0.5;
                self.offset + multiplier * (self.avg + value * 2.0 * self.var)
            }
            Distribution::NarrowGaussian => {
                let value = (rnd() + rnd() + rnd() + rnd() + rnd() + rnd()) / 6.0 - 0.5;
                self.offset + multiplier * (self.avg + value * 2.0 * self.var)
            }
            Distribution::VeryNarrowGaussian => {
                let value = (rnd()
                    + rnd()
                    + rnd()
                    + rnd()
                    + rnd()
                    + rnd()
                    + rnd()
                    + rnd()
                    + rnd()
                    + rnd()
                    + rnd()
                    + rnd())
                    / 12.0
                    - 0.5;
                self.offset + multiplier * (self.avg + value * 2.0 * self.var)
            }
            Distribution::InverseGaussian => {
                let mut value = (rnd() + rnd() + rnd()) / 3.0;
                value = if value > 0.5 { value - 0.5 } else { value + 0.5 } - 0.5;
                self.offset + multiplier * (self.avg + 2.0 * value * self.var)
            }
            Distribution::NarrowInverseGaussian => {
                let mut value = (rnd() + rnd() + rnd() + rnd() + rnd() + rnd()) / 6.0;
                value = if value > 0.5 { value - 0.5 } else { value + 0.5 } - 0.5;
                self.offset + multiplier * (self.avg + 2.0 * value * self.var)
            }
            Distribution::InvExp => {
                let value = rnd() * rnd();
                self.offset + multiplier * (self.avg + value * self.var)
            }
            Distribution::StrongInvExp => {
                let value = rnd() * rnd() * rnd();
                self.offset + multiplier * (self.avg + value * self.var)
            }
            Distribution::StrongerInvExp => {
                let value = rnd() * rnd() * rnd() * rnd();
                self.offset + multiplier * (self.avg + value * self.var)
            }
            Distribution::Dirac => {
                let value = rnd() - 0.5;
                self.offset + multiplier * (self.avg + value * 2.0 * self.var)
            }
            Distribution::Triangle => {
                let value = (rnd() + rnd()) / 2.0 - 0.5;
                self.offset + multiplier * (self.avg + value * 2.0 * self.var)
            }
        }
    }
}

fn number(value: &Value, key: &str) -> Option<f32> {
    value.get(key).and_then(Value::as_f64).map(|value| value as f32)
}

fn bool_value(value: &Value, key: &str) -> Option<bool> {
    value.get(key).and_then(Value::as_bool)
}

#[derive(Debug, Clone)]
struct PatternDef {
    code: String,
    weight: f32,
    weight_function: i32,
    min_rain: Option<f32>,
    max_rain: Option<f32>,
    rain_range: f32,
    min_temp: Option<f32>,
    max_temp: Option<f32>,
    temp_range: f32,
    duration: NatFloat,
    scene_brightness: NatFloat,
    precip_base_intensity: NatFloat,
    precip_type: i32,
    cloud_brightness: NatFloat,
    cloud_height_mul: NatFloat,
    cloud_base_thickness: NatFloat,
    cloud_thin: NatFloat,
    cloud_undulating: NatFloat,
    cloud_thickness_mul: NatFloat,
    cloud_opaqueness: NatFloat,
    fog_brightness: Option<NatFloat>,
    fog_density: Option<NatFloat>,
    fog_mist_density: Option<NatFloat>,
    fog_mist_y: Option<NatFloat>,
}

impl PatternDef {
    fn from_json(value: &Value) -> Self {
        let clouds = value.get("Clouds").unwrap_or(&Value::Null);
        let precip = value.get("Precipitation").unwrap_or(&Value::Null);
        let fog = value.get("Fog").unwrap_or(&Value::Null);
        Self {
            code: value
                .get("Code")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string(),
            weight: number(value, "Weight").unwrap_or(1.0),
            weight_function: number(value, "WeightFunction").unwrap_or(0.0) as i32,
            min_rain: number(value, "MinRain"),
            max_rain: number(value, "MaxRain"),
            rain_range: number(value, "RainRange").unwrap_or(1.0),
            min_temp: number(value, "MinTemp"),
            max_temp: number(value, "MaxTemp"),
            temp_range: number(value, "TempRange").unwrap_or(1.0),
            duration: NatFloat::from_value(value.get("DurationHours"), 7.5, 4.5),
            scene_brightness: NatFloat::from_value(value.get("SceneBrightness"), 1.0, 0.0),
            precip_base_intensity: NatFloat::from_value(
                precip.get("BaseIntensity"),
                0.0,
                0.0,
            ),
            precip_type: number(precip, "Type")
                .map(|value| value as i32)
                .or_else(|| {
                    precip.get("Type").and_then(Value::as_str).map(|value| {
                        match value.to_ascii_lowercase().as_str() {
                            "rain" => 0,
                            "snow" => 1,
                            "hail" => 2,
                            _ => 3,
                        }
                    })
                })
                .unwrap_or(3),
            cloud_brightness: NatFloat::from_value(clouds.get("Brightness"), 1.0, 0.0),
            cloud_height_mul: NatFloat::from_value(clouds.get("HeightMul"), 1.0, 0.0),
            cloud_base_thickness: NatFloat::from_value(clouds.get("BaseThickness"), 0.0, 0.0),
            cloud_thin: NatFloat::from_value(clouds.get("ThinCloudMode"), 0.0, 0.0),
            cloud_undulating: NatFloat::from_value(clouds.get("UndulatingCloudMode"), 0.0, 0.0),
            cloud_thickness_mul: NatFloat::from_value(clouds.get("ThicknessMul"), 1.0, 0.0),
            cloud_opaqueness: NatFloat::from_value(clouds.get("Opaqueness"), 0.0, 0.0),
            fog_brightness: fog.get("FogBrightness").map(|value| {
                NatFloat::from_value(Some(value), 1.0, 0.0)
            }),
            fog_density: fog
                .get("Density")
                .map(|value| NatFloat::from_value(Some(value), 0.0, 0.0)),
            fog_mist_density: fog
                .get("MistDensity")
                .map(|value| NatFloat::from_value(Some(value), 0.0, 0.0)),
            fog_mist_y: fog
                .get("MistYPos")
                .map(|value| NatFloat::from_value(Some(value), 0.0, 0.0)),
        }
    }

    fn here_chance(&self, rainfall: f32, temperature: f32) -> f32 {
        let mut weight = self.weight;
        match self.weight_function {
            1 => {
                if let Some(min) = self.min_rain {
                    weight *= ((rainfall - min).clamp(0.0, self.rain_range)) / self.rain_range;
                }
                if let Some(min) = self.min_temp {
                    weight *= ((temperature - min).clamp(0.0, self.temp_range)) / self.temp_range;
                }
                if let Some(max) = self.max_rain {
                    weight *= ((max - rainfall).clamp(0.0, self.rain_range)) / self.rain_range;
                }
                if let Some(max) = self.max_temp {
                    weight *= ((max - temperature).clamp(0.0, self.temp_range)) / self.temp_range;
                }
            }
            2 => {
                let tmprel = (self.temp_range + 20.0) / 60.0;
                weight *= rainfall * (1.0 - tmprel);
            }
            _ => {}
        }
        weight
    }
}

#[derive(Debug, Clone)]
struct WindDef {
    code: String,
    weight: f32,
    duration: NatFloat,
    strength: NatFloat,
}

impl WindDef {
    fn from_json(value: &Value) -> Self {
        Self {
            code: value
                .get("Code")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string(),
            weight: number(value, "Weight").unwrap_or(1.0),
            duration: NatFloat::from_value(value.get("DurationHours"), 7.5, 4.5),
            strength: NatFloat::from_value(value.get("Strength"), 0.0, 0.0),
        }
    }
}

#[derive(Debug, Clone)]
struct EventDef {
    code: String,
    weight: f32,
    weight_function: i32,
    min_rain: Option<f32>,
    max_rain: Option<f32>,
    rain_range: f32,
    min_temp: Option<f32>,
    max_temp: Option<f32>,
    temp_range: f32,
    duration: NatFloat,
    strength: NatFloat,
    lightning_rate: f32,
    near_thunder_rate: f32,
    distant_thunder_rate: f32,
    lightning_min_temp: f32,
    prec_type: i32,
}

impl EventDef {
    fn from_json(value: &Value) -> Self {
        let lightning = value.get("Lightning").unwrap_or(&Value::Null);
        Self {
            code: value
                .get("Code")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string(),
            weight: number(value, "Weight").unwrap_or(1.0),
            weight_function: number(value, "WeightFunction").unwrap_or(0.0) as i32,
            min_rain: number(value, "MinRain"),
            max_rain: number(value, "MaxRain"),
            rain_range: number(value, "RainRange").unwrap_or(1.0),
            min_temp: number(value, "MinTemp"),
            max_temp: number(value, "MaxTemp"),
            temp_range: number(value, "TempRange").unwrap_or(1.0),
            duration: NatFloat::from_value(value.get("DurationHours"), 7.5, 4.5),
            strength: NatFloat::from_value(value.get("Strength"), 0.0, 0.0),
            lightning_rate: number(lightning, "LightningRate").unwrap_or(0.0) / 100.0,
            near_thunder_rate: number(lightning, "NearThunderRate").unwrap_or(0.0) / 100.0,
            distant_thunder_rate: number(lightning, "DistantThunderRate").unwrap_or(0.0) / 100.0,
            lightning_min_temp: number(lightning, "MinTemperature").unwrap_or(0.0),
            prec_type: number(value, "PrecType")
                .map(|value| value as i32)
                .unwrap_or(3),
        }
    }

    fn here_chance(&self, rainfall: f32, temperature: f32) -> f32 {
        let mut weight = self.weight;
        match self.weight_function {
            1 => {
                if let Some(min) = self.min_rain {
                    weight *= ((rainfall - min).clamp(0.0, self.rain_range)) / self.rain_range;
                }
                if let Some(min) = self.min_temp {
                    weight *= ((temperature - min).clamp(0.0, self.temp_range)) / self.temp_range;
                }
                if let Some(max) = self.max_rain {
                    weight *= ((max - rainfall).clamp(0.0, self.rain_range)) / self.rain_range;
                }
                if let Some(max) = self.max_temp {
                    weight *= ((max - temperature).clamp(0.0, self.temp_range)) / self.temp_range;
                }
            }
            2 => {
                let tmprel = (self.temp_range + 20.0) / 60.0;
                weight *= rainfall * (1.0 - tmprel);
            }
            _ => {}
        }
        weight
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PatternState {
    begin_use: bool,
    index: i32,
    scene_brightness: f32,
    thickness_mul: f32,
    base_thickness: f32,
    base_opaqueness: f32,
    thin_cloud_modeness: f32,
    undulating_cloud_modeness: f32,
    cloud_brightness: f32,
    height_mul: f32,
    active_until: f64,
    fog_brightness: f32,
    fog_density: f32,
    mist_density: f32,
    mist_y: f32,
    near_lightning_rate: f32,
    distant_lightning_rate: f32,
    lightning_min_temp: f32,
    prec_intensity: f32,
    prec_type: i32,
    base_prec_intensity: f32,
}

impl PatternState {
    fn begin(&mut self, index: i32, def: &PatternDef, rng: &mut Lcg, total_hours: f64) {
        self.begin_use = true;
        self.index = index;
        self.active_until = total_hours + f64::from(def.duration.sample(rng, 1.0));
        self.scene_brightness = def.scene_brightness.sample(rng, 1.0);
        self.thin_cloud_modeness = def.cloud_thin.sample(rng, 1.0);
        self.undulating_cloud_modeness = def.cloud_undulating.sample(rng, 1.0);
        self.base_thickness = def.cloud_base_thickness.sample(rng, 1.0);
        self.thickness_mul = def.cloud_thickness_mul.sample(rng, 1.0);
        self.base_opaqueness = def.cloud_opaqueness.sample(rng, 1.0);
        self.cloud_brightness = def.cloud_brightness.sample(rng, 1.0);
        self.height_mul = def.cloud_height_mul.sample(rng, 1.0);
        self.fog_brightness = def
            .fog_brightness
            .map(|mut value| value.sample(rng, 1.0))
            .unwrap_or(1.0);
        self.fog_density = def
            .fog_density
            .map(|mut value| value.sample(rng, 1.0))
            .unwrap_or(0.0);
        self.mist_density = def
            .fog_mist_density
            .map(|mut value| value.sample(rng, 1.0))
            .unwrap_or(0.0);
        self.mist_y = def
            .fog_mist_y
            .map(|mut value| value.sample(rng, 1.0))
            .unwrap_or(0.0);
        self.base_prec_intensity = def.precip_base_intensity.sample(rng, 1.0);
        self.prec_intensity = self.base_prec_intensity;
        self.prec_type = def.precip_type;
        self.near_lightning_rate = 0.0;
        self.distant_lightning_rate = 0.0;
        self.lightning_min_temp = 0.0;
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct WindState {
    index: i32,
    base_strength: f32,
    active_until: f64,
}

impl WindState {
    fn begin(&mut self, index: i32, def: &WindDef, rng: &mut Lcg, total_hours: f64) {
        self.index = index;
        self.base_strength = def.strength.sample(rng, 1.0);
        self.active_until = total_hours + f64::from(def.duration.sample(rng, 1.0));
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct EventState {
    index: i32,
    base_strength: f32,
    active_until: f64,
    lightning_rate: f32,
    near_thunder_rate: f32,
    distant_thunder_rate: f32,
    lightning_min_temp: f32,
    prec_type: i32,
}

impl EventState {
    fn begin(&mut self, index: i32, def: &EventDef, rng: &mut Lcg, total_hours: f64) {
        self.index = index;
        self.base_strength = def.strength.sample(rng, 1.0);
        self.active_until = total_hours + f64::from(def.duration.sample(rng, 1.0));
        self.lightning_rate = def.lightning_rate;
        self.near_thunder_rate = def.near_thunder_rate;
        self.distant_thunder_rate = def.distant_thunder_rate;
        self.lightning_min_temp = def.lightning_min_temp;
        self.prec_type = def.prec_type;
    }
}

/// One hourly `WeatherSimulationRegion.UpdateSnowAccumulation` sample at the
/// eight region-corner climate probes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub struct SnowSnapshot {
    pub total_hours: f64,
    pub values: [f32; 8],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeatherRegion {
    x: i32,
    z: i32,
    rng: Lcg,
    new_index: i32,
    old_index: i32,
    new: PatternState,
    old: PatternState,
    wind_index: i32,
    wind: WindState,
    event_index: i32,
    event: EventState,
    weight: f32,
    transition_delay: f32,
    transitioning: bool,
    rainfall: f32,
    temperature: f32,
    last_total_hours: f64,
    dirty: bool,
    /// Hourly snow-accumulation deltas for the previous year.
    #[serde(skip)]
    snow_snapshots: VecDeque<SnowSnapshot>,
    /// `lastSnowAccumUpdateTotalHours` equivalent for this weather region.
    #[serde(default)]
    snow_last_update_hours: f64,
}

impl WeatherRegion {
    fn new(x: i32, z: i32, seed: i64, total_hours: f64, rainfall: f32, temperature: f32, weather: &WeatherSystem) -> Self {
        let mut rng = Lcg::new(seed);
        rng.init_position_seed(x / 3, z / 3);
        let mut region = Self {
            x,
            z,
            rng,
            new_index: 0,
            old_index: 0,
            new: PatternState::default(),
            old: PatternState::default(),
            wind_index: 0,
            wind: WindState::default(),
            event_index: 0,
            event: EventState::default(),
            weight: 1.0,
            transition_delay: 0.0,
            transitioning: false,
            rainfall,
            temperature,
            last_total_hours: total_hours,
            dirty: true,
            snow_snapshots: VecDeque::new(),
            snow_last_update_hours: total_hours,
        };
        region.new_index = weather.pick_pattern(&mut region.rng, rainfall, temperature);
        region.old_index = weather.pick_pattern(&mut region.rng, rainfall, temperature);
        let new_def = &weather.patterns[region.new_index as usize];
        let old_def = &weather.patterns[region.old_index as usize];
        region.new.begin(region.new_index, new_def, &mut region.rng, total_hours);
        region.old.begin(region.old_index, old_def, &mut region.rng, total_hours);
        region.wind_index = weather.pick_wind(&mut region.rng);
        region.wind.begin(
            region.wind_index,
            &weather.winds[region.wind_index as usize],
            &mut region.rng,
            total_hours,
        );
        region.event_index = weather.pick_event(&mut region.rng, rainfall, temperature);
        region.event.begin(
            region.event_index,
            &weather.events[region.event_index as usize],
            &mut region.rng,
            total_hours,
        );
        region
    }

    fn tick(&mut self, weather: &WeatherSystem, total_hours: f64, dt: f32) -> bool {
        let mut changed = self.dirty;
        self.dirty = false;
        if self.transitioning {
            self.weight += dt / self.transition_delay.max(0.001) * 60.0;
            if self.weight >= 1.0 {
                self.weight = 1.0;
                self.transitioning = false;
                changed = true;
            }
        } else if weather.auto_change.load(Ordering::Relaxed)
            && total_hours > self.new.active_until
        {
            self.transition(weather, total_hours);
            changed = true;
        }
        if weather.auto_change.load(Ordering::Relaxed) && total_hours > self.wind.active_until {
            self.wind_index = weather.pick_wind(&mut self.rng);
            self.wind.begin(
                self.wind_index,
                &weather.winds[self.wind_index as usize],
                &mut self.rng,
                total_hours,
            );
            changed = true;
        }
        let event_chance = weather
            .events
            .get(self.event_index as usize)
            .map(|event| event.here_chance(self.rainfall, self.temperature))
            .unwrap_or(1.0);
        if weather.auto_change.load(Ordering::Relaxed)
            && (total_hours > self.event.active_until || event_chance <= 0.0)
        {
            self.event_index = weather.pick_event(&mut self.rng, self.rainfall, self.temperature);
            self.event.begin(
                self.event_index,
                &weather.events[self.event_index as usize],
                &mut self.rng,
                total_hours,
            );
            changed = true;
        }
        self.last_total_hours = total_hours;
        changed
    }

    fn transition(&mut self, weather: &WeatherSystem, total_hours: f64) {
        self.transitioning = true;
        self.transition_delay = 30.0 + self.rng.next_float() * 60.0;
        self.weight = 0.0;
        self.old = self.new.clone();
        self.old_index = self.new_index;
        self.new_index = weather.pick_pattern(&mut self.rng, self.rainfall, self.temperature);
        self.new.begin(
            self.new_index,
            &weather.patterns[self.new_index as usize],
            &mut self.rng,
            total_hours,
        );
    }

    fn tick_lightning(&mut self, total_hours: f64) -> Option<(f64, f64, f64, i32)> {
        if self.event.lightning_rate <= 0.0 || self.temperature < self.event.lightning_min_temp {
            return None;
        }
        if self.rng.next_double() >= f64::from(self.event.lightning_rate) {
            return None;
        }
        let x = f64::from(self.x * MAP_REGION_SIZE + MAP_REGION_SIZE / 2)
            - 200.0
            + self.rng.next_double() * 400.0;
        let z = f64::from(self.z * MAP_REGION_SIZE + MAP_REGION_SIZE / 2)
            - 200.0
            + self.rng.next_double() * 400.0;
        let seed = self.rng.next_int(i32::MAX);
        let _ = total_hours;
        Some((x, f64::from(SEA_LEVEL), z, seed))
    }

    fn rainfall_now(&self) -> f32 {
        let old = self.old.base_prec_intensity.max(0.0);
        let new = self.new.base_prec_intensity.max(0.0);
        old * (1.0 - self.weight) + new * self.weight
    }

    fn precipitation_type(&self) -> i32 {
        if self.event.prec_type != 3 {
            return self.event.prec_type;
        }
        let old = self.old.prec_type;
        let new = self.new.prec_type;
        if old == new {
            old
        } else if self.weight >= 0.5 {
            new
        } else {
            old
        }
    }
}

pub struct WeatherSystem {
    patterns: Vec<PatternDef>,
    winds: Vec<WindDef>,
    events: Vec<EventDef>,
    regions: Mutex<HashMap<(i32, i32), WeatherRegion>>,
    last_player_regions: Mutex<HashMap<i32, (i32, i32)>>,
    initialized_players: Mutex<HashSet<i32>>,
    seed: i64,
    override_precip: Mutex<Option<f32>>,
    auto_change: AtomicBool,
    cloud_ypos: Mutex<f32>,
}

impl WeatherSystem {
    pub fn new(seed: i64) -> Self {
        let mut system = Self {
            patterns: Vec::new(),
            winds: Vec::new(),
            events: Vec::new(),
            regions: Mutex::new(HashMap::new()),
            last_player_regions: Mutex::new(HashMap::new()),
            initialized_players: Mutex::new(HashSet::new()),
            seed,
            override_precip: Mutex::new(None),
            auto_change: AtomicBool::new(true),
            cloud_ypos: Mutex::new(1.0),
        };
        let Ok(assets) = serde_json::from_str::<Value>(ASSETS_JSON) else {
            return system;
        };
        if let Some(patterns) = assets.get("WeatherConfigs").and_then(Value::as_array) {
            system.patterns = patterns.iter().map(PatternDef::from_json).collect();
        }
        if let Some(winds) = assets.get("WindConfigs").and_then(Value::as_array) {
            system.winds = winds.iter().map(WindDef::from_json).collect();
        }
        if let Some(events) = assets.get("WeatherEventConfigs").and_then(Value::as_array) {
            system.events = events.iter().map(EventDef::from_json).collect();
        }
        system
    }

    fn region_center(&self, state: &ServerState, rx: i32, rz: i32) -> Position {
        Position {
            x: f64::from(rx * MAP_REGION_SIZE + MAP_REGION_SIZE / 2),
            y: f64::from(state.config.sea_level),
            z: f64::from(rz * MAP_REGION_SIZE + MAP_REGION_SIZE / 2),
            yaw: 0.0,
            pitch: 0.0,
        }
    }

    fn ensure_region(
        &self,
        state: &ServerState,
        regions: &mut HashMap<(i32, i32), WeatherRegion>,
        rx: i32,
        rz: i32,
        total_hours: f64,
    ) {
        if regions.contains_key(&(rx, rz)) {
            return;
        }
        let center = self.region_center(state, rx, rz);
        let (temperature, rainfall) = crate::survival::climate_at(state, center);
        regions.insert(
            (rx, rz),
            WeatherRegion::new(rx, rz, self.seed, total_hours, rainfall, temperature, self),
        );
    }

    /// `WeatherSimulationRegion.UpdateSnowAccumulation`: generate up to 480
    /// hourly snapshots per call, each sampling temperature/rainfall at the
    /// eight 2x2x2 region-corner probes.
    fn update_region_snow(
        &self,
        state: &ServerState,
        region: &mut WeatherRegion,
        total_hours: f64,
    ) {
        let climate = state.climate();
        if !climate.snow_accum {
            region.snow_last_update_hours = total_hours;
            return;
        }
        if region.snow_last_update_hours <= 0.0
            || region.snow_last_update_hours > total_hours
        {
            region.snow_last_update_hours = total_hours;
        }
        let missing = (total_hours - region.snow_last_update_hours).floor() as i64;
        let count = missing.clamp(0, 480) as usize;
        if count == 0 {
            return;
        }
        let capacity =
            (climate.days_per_year * climate.hours_per_day).floor().max(1.0) as usize + 1;
        for index in 0..count {
            let snapshot_hours = region.snow_last_update_hours + index as f64;
            let total_days = (snapshot_hours + 0.5) / climate.hours_per_day;
            let mut values = [0.0f32; 8];
            for ix in 0..2 {
                for iy in 0..2 {
                    for iz in 0..2 {
                        let y = if iy == 0 {
                            climate.sea_level
                        } else {
                            (climate.map_size_y - 1).max(climate.sea_level)
                        };
                        let position = Position {
                            x: f64::from(region.x * MAP_REGION_SIZE + ix * (MAP_REGION_SIZE - 1)),
                            y: f64::from(y),
                            z: f64::from(region.z * MAP_REGION_SIZE + iz * (MAP_REGION_SIZE - 1)),
                            yaw: 0.0,
                            pitch: 0.0,
                        };
                        let sample = climate.sample_at_days(state, position, total_days);
                        values[(iy as usize * 2 + iz as usize) * 2 + ix as usize] =
                            if sample.temperature > 1.5
                                || (sample.rainfall < 0.05 && sample.temperature > 0.0)
                            {
                                -sample.temperature / 15.0
                            } else {
                                sample.rainfall / 3.0
                            };
                    }
                }
            }
            region.snow_snapshots.push_back(SnowSnapshot {
                total_hours: snapshot_hours,
                values,
            });
            while region.snow_snapshots.len() > capacity {
                region.snow_snapshots.pop_front();
            }
        }
        region.snow_last_update_hours += count as f64;
    }

    #[cfg(test)]
    pub(crate) fn test_push_snow_snapshot(
        &self,
        state: &ServerState,
        rx: i32,
        rz: i32,
        snapshot: SnowSnapshot,
    ) {
        let total_hours = 0.0;
        let mut regions = self.regions.lock().expect("weather regions lock");
        self.ensure_region(state, &mut regions, rx, rz, total_hours);
        if let Some(region) = regions.get_mut(&(rx, rz)) {
            region.snow_snapshots.push_back(snapshot);
            region.snow_last_update_hours = snapshot.total_hours;
        }
    }

    /// Latest generated snow snapshot hour for `(rx, rz)`.
    pub fn snow_latest_hour(&self, state: &ServerState, rx: i32, rz: i32) -> f64 {
        let total_hours = state.world.total_seconds() as f64 / 3600.0;
        let mut regions = self.regions.lock().expect("weather regions lock");
        self.ensure_region(state, &mut regions, rx, rz, total_hours);
        let Some(region) = regions.get_mut(&(rx, rz)) else {
            return 0.0;
        };
        self.update_region_snow(state, region, total_hours);
        region
            .snow_snapshots
            .back()
            .map(|snapshot| snapshot.total_hours)
            .unwrap_or(0.0)
    }

    /// Sum snow-accumulation deltas newer than `after` for a chunk, matching
    /// `WeatherSimulationSnowAccum.GetSnowUpdate`.
    pub fn snow_chunk_update(
        &self,
        state: &ServerState,
        cx: i32,
        cz: i32,
        after: f64,
    ) -> Option<([f32; 8], f64, i32, i32)> {
        let total_hours = state.world.total_seconds() as f64 / 3600.0;
        let rx = (cx * 32).div_euclid(MAP_REGION_SIZE);
        let rz = (cz * 32).div_euclid(MAP_REGION_SIZE);
        let mut regions = self.regions.lock().expect("weather regions lock");
        self.ensure_region(state, &mut regions, rx, rz, total_hours);
        let region = regions.get_mut(&(rx, rz))?;
        self.update_region_snow(state, region, total_hours);
        let mut sum = [0.0f32; 8];
        let mut max_hours = f64::NEG_INFINITY;
        let mut count = 0;
        for snapshot in &region.snow_snapshots {
            if snapshot.total_hours <= after {
                continue;
            }
            for (total, value) in sum.iter_mut().zip(snapshot.values) {
                *total += value;
            }
            max_hours = max_hours.max(snapshot.total_hours);
            count += 1;
        }
        if count == 0 {
            None
        } else {
            Some((sum, max_hours, region.x, region.z))
        }
    }

    fn pick_pattern(&self, rng: &mut Lcg, rainfall: f32, temperature: f32) -> i32 {
        if self.patterns.is_empty() {
            return 0;
        }
        let mut total = 0.0f32;
        for pattern in &self.patterns {
            total += pattern.here_chance(rainfall, temperature).max(0.0);
        }
        if total <= 0.0 {
            return rng.next_int(self.patterns.len() as i32);
        }
        let mut roll = rng.next_float() * total;
        for (index, pattern) in self.patterns.iter().enumerate() {
            roll -= pattern.here_chance(rainfall, temperature).max(0.0);
            if roll <= 0.0 {
                return index as i32;
            }
        }
        self.patterns.len() as i32 - 1
    }

    fn pick_wind(&self, rng: &mut Lcg) -> i32 {
        if self.winds.is_empty() {
            return 0;
        }
        let total: f32 = self.winds.iter().map(|wind| wind.weight.max(0.0)).sum();
        if total <= 0.0 {
            return rng.next_int(self.winds.len() as i32);
        }
        let mut roll = rng.next_float() * total;
        for (index, wind) in self.winds.iter().enumerate() {
            roll -= wind.weight.max(0.0);
            if roll <= 0.0 {
                return index as i32;
            }
        }
        self.winds.len() as i32 - 1
    }

    fn pick_event(&self, rng: &mut Lcg, rainfall: f32, temperature: f32) -> i32 {
        if self.events.is_empty() {
            return 0;
        }
        let mut total = 0.0f32;
        for event in &self.events {
            total += event.here_chance(rainfall, temperature).max(0.0);
        }
        if total <= 0.0 {
            return 0;
        }
        let mut roll = rng.next_float() * total;
        for (index, event) in self.events.iter().enumerate() {
            roll -= event.weight;
            if roll <= 0.0 {
                return index as i32;
            }
        }
        self.events.len() as i32 - 1
    }

    pub fn tick(&self, state: &ServerState) {
        if self.patterns.is_empty() {
            return;
        }
        let total_hours = state.world.total_seconds() as f64 / 3600.0;
        let players = state.world.players();
        let mut wanted = HashMap::new();
        let mut regions = self.regions.lock().expect("weather regions lock");
        for player in &players {
            if !player.is_ready() {
                continue;
            }
            let position = player.position();
            let rx = (position.x.floor() as i32).div_euclid(MAP_REGION_SIZE);
            let rz = (position.z.floor() as i32).div_euclid(MAP_REGION_SIZE);
            for dx in -1..=1 {
                for dz in -1..=1 {
                    let key = (rx + dx, rz + dz);
                    if !regions.contains_key(&key) {
                        let center = crate::world::Position {
                            x: f64::from(key.0 * MAP_REGION_SIZE + MAP_REGION_SIZE / 2),
                            y: f64::from(state.config.sea_level),
                            z: f64::from(key.1 * MAP_REGION_SIZE + MAP_REGION_SIZE / 2),
                            yaw: 0.0,
                            pitch: 0.0,
                        };
                        let (temperature, rainfall) = crate::survival::climate_at(state, center);
                        regions.insert(
                            key,
                            WeatherRegion::new(
                                key.0,
                                key.1,
                                self.seed,
                                total_hours,
                                rainfall,
                                temperature,
                                self,
                            ),
                        );
                    }
                    wanted.insert(key, true);
                }
            }
        }
        let mut changed = Vec::new();
        let mut flashes = Vec::new();
        for (key, region) in regions.iter_mut() {
            if !wanted.contains_key(key) {
                continue;
            }
            if region.tick(self, total_hours, 0.2) {
                changed.push(*key);
            }
            self.update_region_snow(state, region, total_hours);
            if let Some(flash) = region.tick_lightning(total_hours) {
                flashes.push((*key, flash));
            }
        }
        // Prune regions that no player can currently see. Keeping only the
        // active ±1 region window bounds memory for large player counts.
        regions.retain(|key, _| wanted.contains_key(key));

        let mut last_regions = self
            .last_player_regions
            .lock()
            .expect("weather player region lock");
        let mut initialized = self
            .initialized_players
            .lock()
            .expect("weather player init lock");
        for player in &players {
            if !player.is_ready() {
                continue;
            }
            let position = player.position();
            let rx = (position.x.floor() as i32).div_euclid(MAP_REGION_SIZE);
            let rz = (position.z.floor() as i32).div_euclid(MAP_REGION_SIZE);
            let moved = last_regions.insert(player.client_id, (rx, rz)) != Some((rx, rz));
            let first = initialized.insert(player.client_id);
            if first || moved {
                if first {
                    push_weather_assets(state, player.as_ref());
                    push_weather_config(state, player.as_ref());
                    push_cloud_ypos(state, player.as_ref());
                }
                for dx in -1..=1 {
                    for dz in -1..=1 {
                        if let Some(region) = regions.get(&(rx + dx, rz + dz)) {
                            push_weather_state(state, player.as_ref(), region);
                        }
                    }
                }
            } else {
                for key in &changed {
                    if (key.0 - rx).abs() <= 1 && (key.1 - rz).abs() <= 1 {
                        if let Some(region) = regions.get(key) {
                            push_weather_state(state, player.as_ref(), region);
                        }
                    }
                }
            }
            for (key, flash) in &flashes {
                if (key.0 - rx).abs() <= 1 && (key.1 - rz).abs() <= 1 {
                    let flash = crate::extra::redirect_lightning(state, *flash);
                    push_lightning(state, player.as_ref(), flash);
                }
            }
        }
        let player_ids: HashSet<i32> = players.iter().map(|player| player.client_id).collect();
        last_regions.retain(|id, _| player_ids.contains(id));
        initialized.retain(|id| player_ids.contains(id));
    }

    pub fn wind_speed_at(&self, state: &ServerState, position: Position) -> Option<f32> {
        let rx = (position.x.floor() as i32).div_euclid(MAP_REGION_SIZE);
        let rz = (position.z.floor() as i32).div_euclid(MAP_REGION_SIZE);
        let total_hours = state.world.total_seconds() as f64 / 3600.0;
        let mut regions = self.regions.lock().expect("weather regions lock");
        if !regions.contains_key(&(rx, rz)) {
            let center = Position {
                x: f64::from(rx * MAP_REGION_SIZE + MAP_REGION_SIZE / 2),
                y: f64::from(state.config.sea_level),
                z: f64::from(rz * MAP_REGION_SIZE + MAP_REGION_SIZE / 2),
                yaw: 0.0,
                pitch: 0.0,
            };
            let (temperature, rainfall) = crate::survival::climate_at(state, center);
            regions.insert(
                (rx, rz),
                WeatherRegion::new(rx, rz, self.seed, total_hours, rainfall, temperature, self),
            );
        }
        let region = regions.get(&(rx, rz))?;
        let mut strength = region.wind.base_strength + region.event.base_strength;
        if position.y > f64::from(SEA_LEVEL) {
            strength *= (0.9 + (position.y as f32 - SEA_LEVEL) / 100.0).max(1.0);
            Some(strength.min(1.5))
        } else {
            Some(strength / (1.0 + (SEA_LEVEL - position.y as f32) / 4.0))
        }
    }

    pub fn precipitation_at(&self, state: &ServerState, position: Position) -> Option<f32> {
        if let Some(value) = *self
            .override_precip
            .lock()
            .expect("weather override lock")
        {
            return Some(value.max(0.0));
        }
        let rx = (position.x.floor() as i32).div_euclid(MAP_REGION_SIZE);
        let rz = (position.z.floor() as i32).div_euclid(MAP_REGION_SIZE);
        let total_hours = state.world.total_seconds() as f64 / 3600.0;
        let mut regions = self.regions.lock().expect("weather regions lock");
        if !regions.contains_key(&(rx, rz)) {
            let center = Position {
                x: f64::from(rx * MAP_REGION_SIZE + MAP_REGION_SIZE / 2),
                y: f64::from(state.config.sea_level),
                z: f64::from(rz * MAP_REGION_SIZE + MAP_REGION_SIZE / 2),
                yaw: 0.0,
                pitch: 0.0,
            };
            let (temperature, rainfall) = crate::survival::climate_at(state, center);
            regions.insert(
                (rx, rz),
                WeatherRegion::new(rx, rz, self.seed, total_hours, rainfall, temperature, self),
            );
        }
        let region = regions.get(&(rx, rz))?;
        Some(region.rainfall_now())
    }

    pub fn region_count(&self) -> usize {
        self.regions.lock().expect("weather regions lock").len()
    }

    /// Encoded `weatherState` for one region, creating the simulation on
    /// demand. Used as map-region moddata so a client initialising a new
    /// region reproduces the server's current weather instead of a random
    /// pattern.
    pub fn weather_state_for(
        &self,
        state: &ServerState,
        rx: i32,
        rz: i32,
    ) -> Option<Vec<u8>> {
        let total_hours = state.world.total_seconds() as f64 / 3600.0;
        let mut regions = self.regions.lock().expect("weather regions lock");
        self.ensure_region(state, &mut regions, rx, rz, total_hours);
        let region = regions.get(&(rx, rz))?;
        Some(encode_saved_weather_state(region))
    }

    /// Encode every live region in the vanilla map-region `weatherState`
    /// format. Includes the snow-accumulation snapshot ring.
    pub fn native_states(&self) -> Vec<(i32, i32, Vec<u8>)> {
        self.regions
            .lock()
            .expect("weather regions lock")
            .values()
            .map(|region| (region.x, region.z, encode_saved_weather_state(region)))
            .collect()
    }

    /// Restore `weatherState` moddata entries loaded from map regions.
    pub fn restore_native(
        &self,
        state: &ServerState,
        entries: impl IntoIterator<Item = (i32, i32, Vec<u8>)>,
    ) {
        let mut regions = self.regions.lock().expect("weather regions lock");
        for (rx, rz, data) in entries {
            let Some(mut region) = decode_saved_weather_state(&data, rx, rz) else {
                continue;
            };
            let center = Position {
                x: f64::from(rx * MAP_REGION_SIZE + MAP_REGION_SIZE / 2),
                y: f64::from(state.config.sea_level),
                z: f64::from(rz * MAP_REGION_SIZE + MAP_REGION_SIZE / 2),
                yaw: 0.0,
                pitch: 0.0,
            };
            let (temperature, rainfall) = crate::survival::climate_at(state, center);
            region.rainfall = rainfall;
            region.temperature = temperature;
            regions.insert((rx, rz), region);
        }
    }

    pub fn snapshot_regions(&self) -> Vec<WeatherRegion> {
        self.regions
            .lock()
            .expect("weather regions lock")
            .values()
            .cloned()
            .collect()
    }

    pub fn restore_regions(&self, mut regions: Vec<WeatherRegion>) {
        if regions.is_empty() {
            return;
        }
        // `WeatherSimulationRegion.FromBytes` clamps a saved update time to at
        // most one year behind the current calendar before catching up.
        for region in &mut regions {
            region.snow_snapshots.clear();
        }
        *self.regions.lock().expect("weather regions lock") = regions
            .into_iter()
            .map(|region| ((region.x, region.z), region))
            .collect();
    }

    /// Apply vanilla's one-year catch-up clamp after the world clock is known.
    pub fn clamp_restored_snow(&self, state: &ServerState, year_hours: f64) {
        let now = state.world.total_seconds() as f64 / 3600.0;
        let mut regions = self.regions.lock().expect("weather regions lock");
        for region in regions.values_mut() {
            if region.snow_last_update_hours <= 0.0 {
                region.snow_last_update_hours = now;
            } else {
                region.snow_last_update_hours = region
                    .snow_last_update_hours
                    .max(now - year_hours + 0.5)
                    .min(now);
            }
        }
    }

    pub fn pattern_codes(&self) -> Vec<String> {
        self.patterns.iter().map(|pattern| pattern.code.clone()).collect()
    }

    pub fn wind_codes(&self) -> Vec<String> {
        self.winds
            .iter()
            .map(|wind| wind.code.clone())
            .collect::<Vec<_>>()
    }

    pub fn event_codes(&self) -> Vec<String> {
        self.events
            .iter()
            .map(|event| event.code.clone())
            .collect::<Vec<_>>()
    }

    pub fn auto_change(&self) -> bool {
        self.auto_change.load(Ordering::Relaxed)
    }

    pub fn set_auto_change(&self, enabled: bool) {
        self.auto_change.store(enabled, Ordering::Relaxed);
    }

    pub fn precipitation_override(&self) -> Option<f32> {
        *self.override_precip.lock().expect("weather override lock")
    }

    pub fn set_precipitation_override(&self, state: &ServerState, value: Option<f32>) {
        *self.override_precip.lock().expect("weather override lock") =
            value.map(|value| value.clamp(-1.0, 1.0));
        for player in state.world.players() {
            push_weather_config(state, player.as_ref());
        }
    }

    pub fn cloud_ypos(&self) -> f32 {
        *self.cloud_ypos.lock().expect("cloud ypos lock")
    }

    pub fn set_cloud_ypos(&self, state: &ServerState, value: f32) {
        *self.cloud_ypos.lock().expect("cloud ypos lock") = value;
        for player in state.world.players() {
            push_cloud_ypos(state, player.as_ref());
        }
    }

    pub fn force_transition(&self, state: &ServerState, quick: bool) {
        let total_hours = state.world.total_seconds() as f64 / 3600.0;
        let mut regions = self.regions.lock().expect("weather regions lock");
        for region in regions.values_mut() {
            region.transition(self, total_hours);
            if quick {
                region.weight = 1.0;
                region.transitioning = false;
            }
            region.dirty = true;
        }
    }

    pub fn set_pattern(&self, state: &ServerState, region_only: bool, code: &str) -> bool {
        let Some(index) = self.patterns.iter().position(|pattern| pattern.code == code) else {
            return false;
        };
        let total_hours = state.world.total_seconds() as f64 / 3600.0;
        let player_region = state.world.players().first().map(|player| {
            let position = player.position();
            (
                (position.x.floor() as i32).div_euclid(MAP_REGION_SIZE),
                (position.z.floor() as i32).div_euclid(MAP_REGION_SIZE),
            )
        });
        let mut regions = self.regions.lock().expect("weather regions lock");
        for (key, region) in regions.iter_mut() {
            if region_only && player_region.is_some_and(|region_key| region_key != *key) {
                continue;
            }
            region.old = region.new.clone();
            region.old_index = region.new_index;
            region.new_index = index as i32;
            region.new.begin(
                index as i32,
                &self.patterns[index],
                &mut region.rng,
                total_hours,
            );
            region.weight = 1.0;
            region.transitioning = false;
            region.transition_delay = 0.0;
            region.dirty = true;
        }
        true
    }

    pub fn set_wind(&self, state: &ServerState, code: &str) -> bool {
        let Some(index) = self.winds.iter().position(|wind| wind.code == code) else {
            return false;
        };
        let total_hours = state.world.total_seconds() as f64 / 3600.0;
        let mut regions = self.regions.lock().expect("weather regions lock");
        for region in regions.values_mut() {
            region.wind_index = index as i32;
            region.wind.begin(
                index as i32,
                &self.winds[index],
                &mut region.rng,
                total_hours,
            );
            region.dirty = true;
        }
        true
    }

    pub fn set_event(&self, state: &ServerState, code: &str) -> bool {
        let Some(index) = self.events.iter().position(|event| event.code == code) else {
            return false;
        };
        let total_hours = state.world.total_seconds() as f64 / 3600.0;
        let mut regions = self.regions.lock().expect("weather regions lock");
        for region in regions.values_mut() {
            region.event_index = index as i32;
            region.event.begin(
                index as i32,
                &self.events[index],
                &mut region.rng,
                total_hours,
            );
            region.dirty = true;
        }
        true
    }

    pub fn weather_report(&self, state: &ServerState) -> Option<String> {
        let position = state.world.players().first().map(|player| player.position())?;
        let rx = (position.x.floor() as i32).div_euclid(MAP_REGION_SIZE);
        let rz = (position.z.floor() as i32).div_euclid(MAP_REGION_SIZE);
        let regions = self.regions.lock().expect("weather regions lock");
        let region = regions.get(&(rx, rz))?;
        let new = &self.patterns.get(region.new_index as usize)?.code;
        let old = &self.patterns.get(region.old_index as usize)?.code;
        let wind = self.winds.get(region.wind_index as usize)?.weight;
        let event = self.events.get(region.event_index as usize)?.weight;
        Some(format!(
            "weather {new} (from {old}, {:.0}% blend), wind pattern {wind:.1}, event weight {event:.1}, precipitation {:.0}%",
            region.weight * 100.0,
            region.rainfall_now() * 100.0
        ))
    }
}

fn push_packet(state: &ServerState, player: &crate::world::PlayerHandle, packet: &vs_proto::Server) {
    let frame = packets::frame(packet, state.config.compress_packets());
    player.outbound.push(Outbound::Frame(frame.into()));
}

fn push_weather_assets(state: &ServerState, player: &crate::world::PlayerHandle) {
    push_packet(
        state,
        player,
        &packets::custom_packet(
            WEATHER_CHANNEL,
            WEATHER_ASSETS_MESSAGE,
            encode_assets_packet(ASSETS_JSON),
        ),
    );
}

fn push_weather_config(state: &ServerState, player: &crate::world::PlayerHandle) {
    let mut data = Vec::new();
    if let Some(value) = state.weather.precipitation_override() {
        // WeatherConfigPacket.OverridePrecipitation is a nullable float.
        put_fixed32_raw(&mut data, 1, value);
    }
    put_double(&mut data, 2, 0.0);
    push_packet(
        state,
        player,
        &packets::custom_packet(WEATHER_CHANNEL, WEATHER_CONFIG_MESSAGE, data),
    );
}

fn push_cloud_ypos(state: &ServerState, player: &crate::world::PlayerHandle) {
    let mut data = Vec::new();
    put_fixed32_raw(&mut data, 1, state.weather.cloud_ypos());
    push_packet(
        state,
        player,
        &packets::custom_packet(WEATHER_CHANNEL, WEATHER_CLOUD_YPOS_MESSAGE, data),
    );
}

fn push_weather_state(state: &ServerState, player: &crate::world::PlayerHandle, region: &WeatherRegion) {
    push_packet(
        state,
        player,
        &packets::custom_packet(
            WEATHER_CHANNEL,
            WEATHER_STATE_MESSAGE,
            encode_weather_state(region),
        ),
    );
}

fn push_lightning(
    state: &ServerState,
    player: &crate::world::PlayerHandle,
    flash: (f64, f64, f64, i32),
) {
    let mut data = Vec::new();
    let mut pos = Vec::new();
    put_double(&mut pos, 1, flash.0);
    put_double(&mut pos, 2, flash.1);
    put_double(&mut pos, 3, flash.2);
    put_message(&mut data, 1, &pos);
    put_varint(&mut data, 2, flash.3 as u64);
    push_packet(
        state,
        player,
        &packets::custom_packet(WEATHER_CHANNEL, 3, data),
    );
}

fn encode_assets_packet(json: &str) -> Vec<u8> {
    let mut out = Vec::new();
    put_string(&mut out, 1, json);
    out
}

fn encode_weather_state(region: &WeatherRegion) -> Vec<u8> {
    let mut out = Vec::new();
    put_varint(&mut out, 1, region.x as u64);
    put_varint(&mut out, 2, region.z as u64);
    put_message(&mut out, 3, &encode_pattern_state(&region.new));
    put_message(&mut out, 4, &encode_pattern_state(&region.old));
    put_message(&mut out, 5, &encode_wind_state(&region.wind));
    put_message(&mut out, 6, &encode_event_state(&region.event));
    put_fixed32(&mut out, 7, region.transition_delay);
    put_fixed32(&mut out, 8, region.weight);
    put_varint(&mut out, 9, if region.transitioning { 1 } else { 0 });
    put_double(&mut out, 11, region.last_total_hours);
    put_varint(&mut out, 12, region.rng.world_seed as u64);
    put_varint(&mut out, 13, region.rng.map_gen_seed as u64);
    put_varint(&mut out, 14, region.rng.current_seed as u64);
    out
}

fn encode_pattern_state(state: &PatternState) -> Vec<u8> {
    let mut out = Vec::new();
    // Protobuf-net `ImplicitFields.AllPublic` numbers members by *case-sensitive
    // ordinal* name order (uppercase before lowercase), verified against the
    // captured vanilla `LatitudeData` (ZOffset=1 ahead of isRealisticClimate)
    // and `TemporalStormRunTimeData` (spawnPatternCode=6, stormDayNotify=8)
    // packets. Sorting `WeatherPatternState` ordinally:
    //   1 ActiveUntilTotalHours   2 BeginUseExecuted      3 Index
    //   4 nowBasePrecIntensity    5 nowCloudBrightness    6 nowDistantLightningRate
    //   7 nowFogBrightness        8 nowFogDensity         9 nowHeightMul
    //  10 nowLightningMinTempature 11 nowMistDensity     12 nowMistYPos
    //  13 nowNearLightningRate    14 nowPrecIntensity    15 nowPrecType (enum)
    //  16 nowSceneBrightness      17 nowThicknessMul     18 nowThinCloudModeness
    //  19 nowUndulatingCloudModeness 20 nowbaseOpaqueness 21 nowbaseThickness
    // Note the wire-type collisions this ordering creates: field 15 is a
    // varint (enum) while field 17 is a fixed32 float. Writing the old
    // case-insensitive-alphabetical layout put a float on 15 and a varint on
    // 17, which made the client throw `Invalid wire-type` on deserialize.
    put_double(&mut out, 1, state.active_until);
    put_varint(&mut out, 2, if state.begin_use { 1 } else { 0 });
    put_varint(&mut out, 3, state.index as u64);
    put_fixed32(&mut out, 4, state.base_prec_intensity);
    put_fixed32(&mut out, 5, state.cloud_brightness);
    put_fixed32(&mut out, 6, state.distant_lightning_rate);
    put_fixed32(&mut out, 7, state.fog_brightness);
    put_fixed32(&mut out, 8, state.fog_density);
    put_fixed32(&mut out, 9, state.height_mul);
    put_fixed32(&mut out, 10, state.lightning_min_temp);
    put_fixed32(&mut out, 11, state.mist_density);
    put_fixed32(&mut out, 12, state.mist_y);
    put_fixed32(&mut out, 13, state.near_lightning_rate);
    put_fixed32(&mut out, 14, state.prec_intensity);
    put_varint_always(&mut out, 15, state.prec_type as u64);
    put_fixed32(&mut out, 16, state.scene_brightness);
    put_fixed32(&mut out, 17, state.thickness_mul);
    put_fixed32(&mut out, 18, state.thin_cloud_modeness);
    put_fixed32(&mut out, 19, state.undulating_cloud_modeness);
    put_fixed32(&mut out, 20, state.base_opaqueness);
    put_fixed32(&mut out, 21, state.base_thickness);
    out
}

fn encode_wind_state(state: &WindState) -> Vec<u8> {
    let mut out = Vec::new();
    put_double(&mut out, 1, state.active_until);
    put_fixed32(&mut out, 2, state.base_strength);
    put_varint(&mut out, 3, state.index as u64);
    out
}

fn encode_event_state(state: &EventState) -> Vec<u8> {
    let mut out = Vec::new();
    put_double(&mut out, 1, state.active_until);
    put_fixed32(&mut out, 2, state.base_strength);
    put_fixed32(&mut out, 3, state.distant_thunder_rate);
    put_varint(&mut out, 4, state.index as u64);
    put_fixed32(&mut out, 5, state.lightning_min_temp);
    put_fixed32(&mut out, 6, state.lightning_rate);
    put_fixed32(&mut out, 7, state.near_thunder_rate);
    // ParticleSize is field 8 (zero in the vanilla `OnBeginUse` state);
    // protobuf-net puts PrecType at field 9.
    put_varint_always(&mut out, 9, state.prec_type as u64);
    out
}

fn put_varint(out: &mut Vec<u8>, field: u32, value: u64) {
    if value == 0 {
        return;
    }
    write_varint(out, u64::from(field) << 3);
    write_varint(out, value);
}

fn put_varint_always(out: &mut Vec<u8>, field: u32, value: u64) {
    write_varint(out, u64::from(field) << 3);
    write_varint(out, value);
}

fn put_fixed32_raw(out: &mut Vec<u8>, field: u32, value: f32) {
    write_varint(out, (u64::from(field) << 3) | 5);
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_fixed32(out: &mut Vec<u8>, field: u32, value: f32) {
    if value == 0.0 {
        return;
    }
    write_varint(out, (u64::from(field) << 3) | 5);
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_double(out: &mut Vec<u8>, field: u32, value: f64) {
    if value == 0.0 {
        return;
    }
    write_varint(out, (u64::from(field) << 3) | 1);
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_string(out: &mut Vec<u8>, field: u32, value: &str) {
    if value.is_empty() {
        return;
    }
    put_bytes(out, field, value.as_bytes());
}

fn put_message(out: &mut Vec<u8>, field: u32, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    put_bytes(out, field, data);
}

fn put_bytes(out: &mut Vec<u8>, field: u32, data: &[u8]) {
    write_varint(out, (u64::from(field) << 3) | 2);
    write_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}


/// Encode the `WeatherState` stored in each map region's `weatherState`
/// moddata, including the vanilla snow-accumulation snapshot ring.
pub fn encode_saved_weather_state(region: &WeatherRegion) -> Vec<u8> {
    let mut out = encode_weather_state(region);
    for snapshot in &region.snow_snapshots {
        let mut message = Vec::new();
        put_double(&mut message, 1, snapshot.total_hours);
        put_float_map3d(&mut message, 2, &[0.0; 8]);
        put_float_map3d(&mut message, 4, &snapshot.values);
        put_message(&mut out, 15, &message);
    }
    if !region.snow_snapshots.is_empty() {
        put_varint(
            &mut out,
            16,
            region.snow_snapshots.len().saturating_sub(1) as u64,
        );
    }
    out
}

fn put_float_map3d(out: &mut Vec<u8>, field: u32, values: &[f32]) {
    let mut message = Vec::new();
    // FloatDataMap3D: packed float data, then width/length/height.
    let mut data = Vec::with_capacity(values.len() * 4);
    for value in values {
        data.extend_from_slice(&value.to_le_bytes());
    }
    put_bytes(&mut message, 1, &data);
    put_varint(&mut message, 2, 2);
    put_varint(&mut message, 3, 2);
    put_varint(&mut message, 4, 2);
    put_message(out, field, &message);
}

pub fn decode_saved_weather_state(
    data: &[u8],
    region_x: i32,
    region_z: i32,
) -> Option<WeatherRegion> {
    let mut offset = 0usize;
    let mut new = PatternState::default();
    let mut old = PatternState::default();
    let mut wind = WindState::default();
    let mut event = EventState::default();
    let mut transition_delay = 0.0;
    let mut weight = 0.0;
    let mut transitioning = false;
    let mut last_total_hours = 0.0;
    let mut world_seed = 0i64;
    let mut map_gen_seed = 0i64;
    let mut current_seed = 0i64;
    let mut snow_snapshots = VecDeque::new();
    while let Some((tag, wire)) = read_tag(data, &mut offset) {
        match (tag, wire) {
            (1, 0) => {
                let _ = read_varint(data, &mut offset);
            }
            (2, 0) => {
                let _ = read_varint(data, &mut offset);
            }
            (3, 2) => {
                if let Some(bytes) = read_bytes(data, &mut offset) {
                    new = decode_pattern_state(bytes).unwrap_or_default();
                }
            }
            (4, 2) => {
                if let Some(bytes) = read_bytes(data, &mut offset) {
                    old = decode_pattern_state(bytes).unwrap_or_default();
                }
            }
            (5, 2) => {
                if let Some(bytes) = read_bytes(data, &mut offset) {
                    wind = decode_wind_state(bytes).unwrap_or_default();
                }
            }
            (6, 2) => {
                if let Some(bytes) = read_bytes(data, &mut offset) {
                    event = decode_event_state(bytes).unwrap_or_default();
                }
            }
            (7, 5) => transition_delay = f32::from_bits(read_fixed32(data, &mut offset)?),
            (8, 5) => weight = f32::from_bits(read_fixed32(data, &mut offset)?),
            (9, 0) => transitioning = read_varint(data, &mut offset)? != 0,
            (10, 0) => {
                let _ = read_varint(data, &mut offset);
            }
            (11, 1) => last_total_hours = f64::from_bits(read_fixed64(data, &mut offset)?),
            (12, 0) => world_seed = read_varint(data, &mut offset)? as i64,
            (13, 0) => map_gen_seed = read_varint(data, &mut offset)? as i64,
            (14, 0) => current_seed = read_varint(data, &mut offset)? as i64,
            (15, 2) => {
                if let Some(bytes) = read_bytes(data, &mut offset) {
                    if let Some(snapshot) = decode_snow_snapshot(bytes) {
                        snow_snapshots.push_back(snapshot);
                    }
                }
            }
            (16, 0) => {
                let _ = read_varint(data, &mut offset);
            }
            _ => {
                if !skip_value(data, &mut offset, wire) {
                    break;
                }
            }
        }
    }
    Some(WeatherRegion {
        x: region_x,
        z: region_z,
        rng: Lcg {
            world_seed,
            map_gen_seed,
            current_seed,
        },
        new_index: new.index,
        old_index: old.index,
        new,
        old,
        wind_index: wind.index,
        wind,
        event_index: event.index,
        event,
        weight,
        transition_delay,
        transitioning,
        rainfall: 0.0,
        temperature: 0.0,
        last_total_hours,
        dirty: false,
        snow_last_update_hours: last_total_hours,
        snow_snapshots,
    })
}

fn decode_pattern_state(data: &[u8]) -> Option<PatternState> {
    let mut state = PatternState::default();
    let mut offset = 0usize;
    while let Some((tag, wire)) = read_tag(data, &mut offset) {
        match (tag, wire) {
            (1, 1) => state.active_until = f64::from_bits(read_fixed64(data, &mut offset)?),
            (2, 0) => state.begin_use = read_varint(data, &mut offset)? != 0,
            (3, 0) => state.index = read_varint(data, &mut offset)? as i32,
            (4, 5) => state.base_opaqueness = f32::from_bits(read_fixed32(data, &mut offset)?),
            (5, 5) => state.base_prec_intensity = f32::from_bits(read_fixed32(data, &mut offset)?),
            (6, 5) => state.base_thickness = f32::from_bits(read_fixed32(data, &mut offset)?),
            (7, 5) => state.cloud_brightness = f32::from_bits(read_fixed32(data, &mut offset)?),
            (8, 5) => state.distant_lightning_rate = f32::from_bits(read_fixed32(data, &mut offset)?),
            (9, 5) => state.fog_brightness = f32::from_bits(read_fixed32(data, &mut offset)?),
            (10, 5) => state.fog_density = f32::from_bits(read_fixed32(data, &mut offset)?),
            (11, 5) => state.height_mul = f32::from_bits(read_fixed32(data, &mut offset)?),
            (12, 5) => state.lightning_min_temp = f32::from_bits(read_fixed32(data, &mut offset)?),
            (13, 5) => state.mist_density = f32::from_bits(read_fixed32(data, &mut offset)?),
            (14, 5) => state.mist_y = f32::from_bits(read_fixed32(data, &mut offset)?),
            (15, 5) => state.near_lightning_rate = f32::from_bits(read_fixed32(data, &mut offset)?),
            (16, 5) => state.prec_intensity = f32::from_bits(read_fixed32(data, &mut offset)?),
            (17, 0) => state.prec_type = read_varint(data, &mut offset)? as i32,
            (18, 5) => state.scene_brightness = f32::from_bits(read_fixed32(data, &mut offset)?),
            (19, 5) => state.thin_cloud_modeness = f32::from_bits(read_fixed32(data, &mut offset)?),
            (20, 5) => state.thickness_mul = f32::from_bits(read_fixed32(data, &mut offset)?),
            (21, 5) => {
                state.undulating_cloud_modeness = f32::from_bits(read_fixed32(data, &mut offset)?)
            }
            _ => {
                if !skip_value(data, &mut offset, wire) {
                    break;
                }
            }
        }
    }
    Some(state)
}

fn decode_wind_state(data: &[u8]) -> Option<WindState> {
    let mut state = WindState::default();
    let mut offset = 0usize;
    while let Some((tag, wire)) = read_tag(data, &mut offset) {
        match (tag, wire) {
            (1, 1) => state.active_until = f64::from_bits(read_fixed64(data, &mut offset)?),
            (2, 5) => state.base_strength = f32::from_bits(read_fixed32(data, &mut offset)?),
            (3, 0) => state.index = read_varint(data, &mut offset)? as i32,
            _ => {
                if !skip_value(data, &mut offset, wire) {
                    break;
                }
            }
        }
    }
    Some(state)
}

fn decode_event_state(data: &[u8]) -> Option<EventState> {
    let mut state = EventState::default();
    let mut offset = 0usize;
    while let Some((tag, wire)) = read_tag(data, &mut offset) {
        match (tag, wire) {
            (1, 1) => state.active_until = f64::from_bits(read_fixed64(data, &mut offset)?),
            (2, 5) => state.base_strength = f32::from_bits(read_fixed32(data, &mut offset)?),
            (3, 5) => state.distant_thunder_rate = f32::from_bits(read_fixed32(data, &mut offset)?),
            (4, 0) => state.index = read_varint(data, &mut offset)? as i32,
            (5, 5) => state.lightning_min_temp = f32::from_bits(read_fixed32(data, &mut offset)?),
            (6, 5) => state.lightning_rate = f32::from_bits(read_fixed32(data, &mut offset)?),
            (7, 5) => state.near_thunder_rate = f32::from_bits(read_fixed32(data, &mut offset)?),
            (9, 0) => state.prec_type = read_varint(data, &mut offset)? as i32,
            _ => {
                if !skip_value(data, &mut offset, wire) {
                    break;
                }
            }
        }
    }
    Some(state)
}

fn decode_snow_snapshot(data: &[u8]) -> Option<SnowSnapshot> {
    let mut total_hours = 0.0;
    let mut values = [0.0f32; 8];
    let mut offset = 0usize;
    while let Some((tag, wire)) = read_tag(data, &mut offset) {
        match (tag, wire) {
            (1, 1) => total_hours = f64::from_bits(read_fixed64(data, &mut offset)?),
            (4, 2) => {
                if let Some(map) = read_bytes(data, &mut offset) {
                    if let Some(decoded) = decode_float_map3d(map) {
                        let count = decoded.len().min(values.len());
                        values[..count].copy_from_slice(&decoded[..count]);
                    }
                }
            }
            _ => {
                if !skip_value(data, &mut offset, wire) {
                    break;
                }
            }
        }
    }
    Some(SnowSnapshot {
        total_hours,
        values,
    })
}

fn decode_float_map3d(data: &[u8]) -> Option<Vec<f32>> {
    let mut values = Vec::new();
    let mut offset = 0usize;
    while let Some((tag, wire)) = read_tag(data, &mut offset) {
        if tag == 1 && wire == 2 {
            let bytes = read_bytes(data, &mut offset)?;
            for chunk in bytes.chunks_exact(4) {
                values.push(f32::from_le_bytes(chunk.try_into().ok()?));
            }
        } else if !skip_value(data, &mut offset, wire) {
            break;
        }
    }
    Some(values)
}

fn read_tag(data: &[u8], offset: &mut usize) -> Option<(u32, u8)> {
    let key = read_varint(data, offset)?;
    let wire = (key & 7) as u8;
    let tag = (key >> 3) as u32;
    (tag != 0).then_some((tag, wire))
}

fn read_varint(data: &[u8], offset: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *data.get(*offset)?;
        *offset += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

fn read_fixed32(data: &[u8], offset: &mut usize) -> Option<u32> {
    let bytes = data.get(*offset..*offset + 4)?;
    *offset += 4;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_fixed64(data: &[u8], offset: &mut usize) -> Option<u64> {
    let bytes = data.get(*offset..*offset + 8)?;
    *offset += 8;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

fn read_bytes<'a>(data: &'a [u8], offset: &mut usize) -> Option<&'a [u8]> {
    let len = read_varint(data, offset)? as usize;
    let bytes = data.get(*offset..*offset + len)?;
    *offset += len;
    Some(bytes)
}

fn skip_value(data: &[u8], offset: &mut usize, wire: u8) -> bool {
    match wire {
        0 => read_varint(data, offset).is_some(),
        1 => {
            if data.len() < *offset + 8 {
                false
            } else {
                *offset += 8;
                true
            }
        }
        2 => read_bytes(data, offset).is_some(),
        5 => {
            if data.len() < *offset + 4 {
                false
            } else {
                *offset += 4;
                true
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_official_weather_assets_in_client_order() {
        let weather = WeatherSystem::new(1747390210);
        assert_eq!(weather.patterns.len(), 19);
        assert_eq!(weather.patterns[0].code, "altocumulus");
        assert_eq!(weather.winds.len(), 5);
        assert_eq!(weather.events.len(), 5);
    }

    #[test]
    fn lcg_matches_vanilla_sequence() {
        // Values checked against Vintagestory.API.MathTools.LCGRandom.
        let mut rng = Lcg::new(1747390210);
        rng.init_position_seed(100, 200);
        assert_eq!(rng.next_int(1000), 677);
        assert!((rng.next_float() - 0.12227401).abs() < 1e-6);
    }

    #[test]
    fn short_snow_accumulation_maps_are_zero_filled() {
        let mut map = Vec::new();
        let data = [1.0f32, 2.0, 3.0, 4.0];
        let mut packed = Vec::new();
        for value in data {
            packed.extend_from_slice(&value.to_le_bytes());
        }
        put_bytes(&mut map, 1, &packed);
        put_varint(&mut map, 2, 2);
        put_varint(&mut map, 3, 2);
        put_varint(&mut map, 4, 1);
        let mut snapshot = Vec::new();
        put_double(&mut snapshot, 1, 9.5);
        put_message(&mut snapshot, 4, &map);
        let decoded = decode_snow_snapshot(&snapshot).expect("snapshot");
        assert_eq!(decoded.total_hours, 9.5);
        assert_eq!(decoded.values[..4], data);
        assert_eq!(decoded.values[4..], [0.0; 4]);
    }

    #[test]
    fn saved_weather_state_round_trips_through_mapregion_moddata() {
        let mut region = WeatherRegion {
            x: 4,
            z: -3,
            rng: Lcg {
                world_seed: 17,
                map_gen_seed: 23,
                current_seed: 42,
            },
            new_index: 2,
            old_index: 1,
            new: PatternState {
                begin_use: true,
                index: 2,
                scene_brightness: 0.5,
                active_until: 11.25,
                prec_type: 2,
                ..PatternState::default()
            },
            old: PatternState {
                index: 1,
                active_until: 10.0,
                ..PatternState::default()
            },
            wind_index: 3,
            wind: WindState {
                index: 3,
                base_strength: 0.7,
                active_until: 12.0,
            },
            event_index: 4,
            event: EventState {
                index: 4,
                base_strength: 0.3,
                active_until: 13.0,
                prec_type: 1,
                ..EventState::default()
            },
            weight: 0.6,
            transition_delay: 2.5,
            transitioning: true,
            rainfall: 0.4,
            temperature: 12.0,
            last_total_hours: 15.0,
            dirty: false,
            snow_snapshots: VecDeque::from([SnowSnapshot {
                total_hours: 14.0,
                values: [0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.0],
            }]),
            snow_last_update_hours: 15.0,
        };
        let saved = encode_saved_weather_state(&region);
        let decoded = decode_saved_weather_state(&saved, 4, -3).expect("weather state");
        assert_eq!(decoded.x, 4);
        assert_eq!(decoded.z, -3);
        assert_eq!(decoded.new.index, 2);
        assert_eq!(decoded.old.index, 1);
        assert_eq!(decoded.wind.index, 3);
        assert_eq!(decoded.event.index, 4);
        assert!((decoded.new.active_until - 11.25).abs() < 1e-9);
        assert!((decoded.wind.base_strength - 0.7).abs() < 1e-6);
        assert!((decoded.transition_delay - 2.5).abs() < 1e-6);
        assert!(decoded.transitioning);
        assert!((decoded.last_total_hours - 15.0).abs() < 1e-9);
        assert_eq!(decoded.snow_snapshots.len(), 1);
        assert_eq!(decoded.snow_snapshots[0].values[7], 4.0);
        region.snow_snapshots.clear();
    }

    #[test]
    fn weather_state_is_wire_compatible_with_protobuf_net() {
        let pattern = PatternState {
            begin_use: true,
            index: 2,
            scene_brightness: 0.5,
            thickness_mul: 2.0,
            base_thickness: 3.0,
            base_opaqueness: 4.0,
            thin_cloud_modeness: 5.0,
            undulating_cloud_modeness: 6.0,
            cloud_brightness: 7.0,
            height_mul: 8.0,
            active_until: 1.0,
            fog_brightness: 9.0,
            fog_density: 10.0,
            mist_density: 11.0,
            mist_y: 12.0,
            near_lightning_rate: 13.0,
            distant_lightning_rate: 14.0,
            lightning_min_temp: 15.0,
            prec_intensity: 16.0,
            prec_type: 1,
            base_prec_intensity: 17.0,
        };
        let region = WeatherRegion {
            x: 1,
            z: 2,
            rng: Lcg {
                world_seed: 9,
                map_gen_seed: 10,
                current_seed: 11,
            },
            new_index: 2,
            old_index: 2,
            new: pattern.clone(),
            old: pattern,
            wind_index: 3,
            wind: WindState {
                index: 3,
                base_strength: 0.6,
                active_until: 4.5,
            },
            event_index: 4,
            event: EventState {
                index: 4,
                base_strength: 0.4,
                active_until: 5.5,
                lightning_rate: 0.1,
                near_thunder_rate: 0.2,
                distant_thunder_rate: 0.3,
                lightning_min_temp: 6.0,
                prec_type: 2,
            },
            weight: 0.7,
            transition_delay: 6.5,
            transitioning: true,
            rainfall: 0.0,
            temperature: 0.0,
            last_total_hours: 8.25,
            dirty: false,
            snow_snapshots: VecDeque::new(),
            snow_last_update_hours: 0.0,
        };
        let bytes = encode_weather_state(&region);

        // Decode the WeatherState envelope (explicit ProtoMember fields 1-16)
        // and assert every value lands on the field number protobuf-net
        // assigns. Field numbering follows the vanilla class layout, so a
        // mismatch here is a client-side desync or crash.
        let fields = decode_fields(&bytes);
        assert_eq!(fields.varint(1), Some(1)); // RegionX
        assert_eq!(fields.varint(2), Some(2)); // RegionZ
        assert_eq!(fields.fixed64(11), Some(8.25)); // LastUpdateTotalHours
        assert_eq!(fields.varint(12), Some(9)); // LcgWorldSeed
        assert_eq!(fields.varint(13), Some(10)); // LcgMapGenSeed
        assert_eq!(fields.varint(14), Some(11)); // LcgCurrentSeed
        assert_eq!(fields.fixed32(7), Some(6.5)); // TransitionDelay
        assert_eq!(fields.fixed32(8), Some(0.7)); // Weight
        assert_eq!(fields.varint(9), Some(1)); // Transitioning
        assert_eq!(fields.varint(10), None); // updateInstant defaults to false

        // NewPattern (field 3) and OldPattern (field 4) carry the implicit
        // WeatherPatternState layout. protobuf-net numbers those members in
        // case-sensitive ordinal order; the `now*` floats shift accordingly
        // and fields 15/17 collide on wire type (enum varint vs float).
        for field in [3u32, 4] {
            let pattern = decode_fields(fields.bytes(field).expect("nested pattern state"));
            assert_eq!(pattern.fields.len(), 21);
            assert_eq!(pattern.fixed64(1), Some(1.0)); // ActiveUntilTotalHours
            assert_eq!(pattern.varint(2), Some(1)); // BeginUseExecuted
            assert_eq!(pattern.varint(3), Some(2)); // Index
            assert_eq!(pattern.fixed32(4), Some(17.0)); // nowBasePrecIntensity
            assert_eq!(pattern.fixed32(5), Some(7.0)); // nowCloudBrightness
            assert_eq!(pattern.fixed32(6), Some(14.0)); // nowDistantLightningRate
            assert_eq!(pattern.fixed32(7), Some(9.0)); // nowFogBrightness
            assert_eq!(pattern.fixed32(8), Some(10.0)); // nowFogDensity
            assert_eq!(pattern.fixed32(9), Some(8.0)); // nowHeightMul
            assert_eq!(pattern.fixed32(10), Some(15.0)); // nowLightningMinTempature
            assert_eq!(pattern.fixed32(11), Some(11.0)); // nowMistDensity
            assert_eq!(pattern.fixed32(12), Some(12.0)); // nowMistYPos
            assert_eq!(pattern.fixed32(13), Some(13.0)); // nowNearLightningRate
            assert_eq!(pattern.fixed32(14), Some(16.0)); // nowPrecIntensity
            assert_eq!(pattern.varint(15), Some(1)); // nowPrecType (enum, varint)
            assert_eq!(pattern.fixed32(16), Some(0.5)); // nowSceneBrightness
            assert_eq!(pattern.fixed32(17), Some(2.0)); // nowThicknessMul (float)
            assert_eq!(pattern.fixed32(18), Some(5.0)); // nowThinCloudModeness
            assert_eq!(pattern.fixed32(19), Some(6.0)); // nowUndulatingCloudModeness
            assert_eq!(pattern.fixed32(20), Some(4.0)); // nowbaseOpaqueness
            assert_eq!(pattern.fixed32(21), Some(3.0)); // nowbaseThickness
        }

        // WindPattern (field 5): ActiveUntilTotalHours, BaseStrength, Index.
        let wind = decode_fields(fields.bytes(5).expect("wind pattern"));
        assert_eq!(wind.fields.len(), 3);
        assert_eq!(wind.fixed64(1), Some(4.5));
        assert_eq!(wind.fixed32(2), Some(0.6));
        assert_eq!(wind.varint(3), Some(3));

        // WeatherEvent (field 6): ActiveUntilTotalHours, BaseStrength,
        // DistantThunderRate, Index, LightningMinTemp, LightningRate,
        // NearThunderRate, ParticleSize, PrecType.
        let event = decode_fields(fields.bytes(6).expect("event state"));
        assert_eq!(event.varint(4), Some(4)); // Index
        assert_eq!(event.varint(9), Some(2)); // PrecType
        assert!(event.fields.iter().all(|(field, _, _)| *field <= 9));
    }

    /// Minimal protobuf wire walker for tests.
    struct DecodedFields<'a> {
        fields: Vec<(u32, u8, DecodedValue<'a>)>,
    }

    enum DecodedValue<'a> {
        Varint(u64),
        Fixed64(u64),
        Fixed32(u32),
        Bytes(&'a [u8]),
    }

    impl<'a> DecodedFields<'a> {
        fn varint(&self, field: u32) -> Option<u64> {
            self.fields.iter().find_map(|(no, wire, value)| {
                (*no == field && *wire == 0).then(|| match value {
                    DecodedValue::Varint(value) => *value,
                    _ => panic!("field {no} has unexpected wire type {wire}"),
                })
            })
        }

        fn fixed64(&self, field: u32) -> Option<f64> {
            self.fields.iter().find_map(|(no, wire, value)| {
                (*no == field && *wire == 1).then(|| match value {
                    DecodedValue::Fixed64(bits) => f64::from_bits(*bits),
                    _ => panic!("field {no} has unexpected wire type {wire}"),
                })
            })
        }

        fn fixed32(&self, field: u32) -> Option<f32> {
            self.fields.iter().find_map(|(no, wire, value)| {
                (*no == field && *wire == 5).then(|| match value {
                    DecodedValue::Fixed32(bits) => f32::from_bits(*bits),
                    _ => panic!("field {no} has unexpected wire type {wire}"),
                })
            })
        }

        fn bytes(&self, field: u32) -> Option<&'a [u8]> {
            self.fields.iter().find_map(|(no, wire, value)| {
                (*no == field && *wire == 2).then(|| match value {
                    DecodedValue::Bytes(bytes) => *bytes,
                    _ => panic!("field {no} has unexpected wire type {wire}"),
                })
            })
        }
    }

    fn decode_fields(bytes: &[u8]) -> DecodedFields<'_> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos < bytes.len() {
            let mut key = 0u64;
            let mut shift = 0;
            loop {
                let byte = bytes[pos];
                pos += 1;
                key |= u64::from(byte & 0x7f) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
                shift += 7;
            }
            let field = (key >> 3) as u32;
            let wire = (key & 7) as u8;
            let value = match wire {
                0 => {
                    let mut value = 0u64;
                    let mut shift = 0;
                    loop {
                        let byte = bytes[pos];
                        pos += 1;
                        value |= u64::from(byte & 0x7f) << shift;
                        if byte & 0x80 == 0 {
                            break;
                        }
                        shift += 7;
                    }
                    DecodedValue::Varint(value)
                }
                1 => {
                    let bits = u64::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
                    pos += 8;
                    DecodedValue::Fixed64(bits)
                }
                5 => {
                    let bits = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap());
                    pos += 4;
                    DecodedValue::Fixed32(bits)
                }
                2 => {
                    let mut len = 0usize;
                    let mut shift = 0;
                    loop {
                        let byte = bytes[pos];
                        pos += 1;
                        len |= usize::from(byte & 0x7f) << shift;
                        if byte & 0x80 == 0 {
                            break;
                        }
                        shift += 7;
                    }
                    let value = &bytes[pos..pos + len];
                    pos += len;
                    DecodedValue::Bytes(value)
                }
                other => panic!("unsupported wire type {other}"),
            };
            out.push((field, wire, value));
        }
        DecodedFields { fields: out }
    }
}