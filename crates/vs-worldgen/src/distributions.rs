//! Ports of `NatFloat` and `EvolvingNatFloat` used by deposits and trees.

use serde::{Deserialize, Deserializer};

use crate::noise::LcgRandom;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Distribution {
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

impl Default for Distribution {
    fn default() -> Self {
        Self::Uniform
    }
}

impl<'de> Deserialize<'de> for Distribution {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(match value.to_ascii_lowercase().as_str() {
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
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NatFloat {
    #[serde(default)]
    pub offset: f32,
    #[serde(default)]
    pub avg: f32,
    #[serde(default)]
    pub var: f32,
    #[serde(default)]
    pub dist: Distribution,
}

impl Default for NatFloat {
    fn default() -> Self {
        Self {
            offset: 0.0,
            avg: 0.0,
            var: 0.0,
            dist: Distribution::Uniform,
        }
    }
}

impl NatFloat {
    pub fn uniform(avg: f32, var: f32) -> Self {
        Self {
            offset: 0.0,
            avg,
            var,
            dist: Distribution::Uniform,
        }
    }

    /// `NatFloat.nextFloat(multiplier, IRandom)` using `LCGRandom.NextFloat`.
    pub fn next_float(&mut self, multiplier: f32, rand: &mut LcgRandom) -> f32 {
        match self.dist {
            Distribution::Uniform => {
                let rnd = rand.next_float() - 0.5;
                self.offset + multiplier * (self.avg + rnd * 2.0 * self.var)
            }
            Distribution::Triangle => {
                let rnd = (rand.next_float() + rand.next_float()) / 2.0 - 0.5;
                self.offset + multiplier * (self.avg + rnd * 2.0 * self.var)
            }
            Distribution::Gaussian => {
                let rnd = (rand.next_float() + rand.next_float() + rand.next_float()) / 3.0 - 0.5;
                self.offset + multiplier * (self.avg + rnd * 2.0 * self.var)
            }
            Distribution::NarrowGaussian => {
                let mut rnd = 0.0;
                for _ in 0..6 {
                    rnd += rand.next_float();
                }
                let rnd = rnd / 6.0 - 0.5;
                self.offset + multiplier * (self.avg + rnd * 2.0 * self.var)
            }
            Distribution::VeryNarrowGaussian => {
                let mut rnd = 0.0;
                for _ in 0..12 {
                    rnd += rand.next_float();
                }
                let rnd = rnd / 12.0 - 0.5;
                self.offset + multiplier * (self.avg + rnd * 2.0 * self.var)
            }
            Distribution::InverseGaussian => {
                let mut rnd = (rand.next_float() + rand.next_float() + rand.next_float()) / 3.0;
                rnd = if !(rnd > 0.5) { rnd + 0.5 } else { rnd - 0.5 };
                let rnd = rnd - 0.5;
                self.offset + multiplier * (self.avg + 2.0 * rnd * self.var)
            }
            Distribution::NarrowInverseGaussian => {
                let mut rnd = 0.0;
                for _ in 0..6 {
                    rnd += rand.next_float();
                }
                let mut rnd = rnd / 6.0;
                rnd = if !(rnd > 0.5) { rnd + 0.5 } else { rnd - 0.5 };
                let rnd = rnd - 0.5;
                self.offset + multiplier * (self.avg + 2.0 * rnd * self.var)
            }
            Distribution::InvExp => {
                let rnd = rand.next_float() * rand.next_float();
                self.offset + multiplier * (self.avg + rnd * self.var)
            }
            Distribution::StrongInvExp => {
                let rnd = rand.next_float() * rand.next_float() * rand.next_float();
                self.offset + multiplier * (self.avg + rnd * self.var)
            }
            Distribution::StrongerInvExp => {
                let rnd =
                    rand.next_float() * rand.next_float() * rand.next_float() * rand.next_float();
                self.offset + multiplier * (self.avg + rnd * self.var)
            }
            Distribution::Dirac => {
                let rnd = rand.next_float() - 0.5;
                let result = self.offset + multiplier * (self.avg + rnd * 2.0 * self.var);
                self.avg = 0.0;
                self.var = 0.0;
                result
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransformFunction {
    Identical,
    Linear,
    LinearNullify,
    LinearReduce,
    LinearIncrease,
    Quadratic,
    InverseLinear,
    Root,
    Sinus,
    ClampedPositiveSinus,
    Cosinus,
    SmoothStep,
    Unspecified,
}

impl Default for TransformFunction {
    fn default() -> Self {
        Self::Identical
    }
}

impl<'de> Deserialize<'de> for TransformFunction {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(match value.to_ascii_uppercase().as_str() {
            "LINEAR" => Self::Linear,
            "LINEARNULLIFY" => Self::LinearNullify,
            "LINEARREDUCE" => Self::LinearReduce,
            "LINEARINCREASE" => Self::LinearIncrease,
            "QUADRATIC" => Self::Quadratic,
            "INVERSELINEAR" => Self::InverseLinear,
            "ROOT" => Self::Root,
            "SINUS" => Self::Sinus,
            "CLAMPEDPOSITIVESINUS" => Self::ClampedPositiveSinus,
            "COSINUS" => Self::Cosinus,
            "SMOOTHSTEP" => Self::SmoothStep,
            "UNSPECIFIED" => Self::Unspecified,
            _ => Self::Identical,
        })
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct EvolvingNatFloat {
    #[serde(default)]
    pub transform: TransformFunction,
    #[serde(default)]
    pub factor: f32,
    #[serde(default)]
    pub maxvalue: Option<f32>,
    /// Internal marker for `NoValueSet`; JSON input never sets it.
    #[serde(skip)]
    pub no_value_set: bool,
}

impl EvolvingNatFloat {
    pub fn no_value_set() -> Self {
        Self {
            transform: TransformFunction::Unspecified,
            factor: 0.0,
            maxvalue: None,
            no_value_set: true,
        }
    }

    pub fn identical(factor: f32) -> Self {
        Self {
            transform: TransformFunction::Identical,
            factor,
            maxvalue: None,
            no_value_set: false,
        }
    }

    pub fn next_float(&self, first_value: f32, sequence: f32) -> f32 {
        if self.transform == TransformFunction::Unspecified {
            return 0.0;
        }
        let factor = self.factor;
        let result = match self.transform {
            TransformFunction::Identical => first_value,
            TransformFunction::Linear => first_value + factor * sequence,
            TransformFunction::LinearNullify => {
                if factor > 0.0 {
                    (first_value + factor * sequence).min(0.0)
                } else {
                    (first_value + factor * sequence).max(0.0)
                }
            }
            TransformFunction::LinearReduce => {
                first_value - first_value / first_value.abs() * factor * sequence
            }
            TransformFunction::LinearIncrease => {
                first_value + first_value / first_value.abs() * factor * sequence
            }
            TransformFunction::Quadratic => {
                first_value + factor.signum() * (factor * sequence) * (factor * sequence)
            }
            TransformFunction::InverseLinear => first_value + 1.0 / (1.0 + factor * sequence),
            TransformFunction::Root => first_value + (factor * sequence).sqrt(),
            TransformFunction::Sinus => first_value + crate::noise::fast_sin(factor * sequence),
            TransformFunction::ClampedPositiveSinus => {
                first_value * (5.0 * crate::noise::fast_sin(factor * sequence).abs()).min(1.0)
            }
            TransformFunction::Cosinus => first_value + crate::noise::fast_cos(factor * sequence),
            TransformFunction::SmoothStep => first_value + smooth_step(factor * sequence),
            TransformFunction::Unspecified => 0.0,
        };
        if let Some(max) = self.maxvalue {
            result.min(max)
        } else {
            result
        }
    }
}

fn smooth_step(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}
