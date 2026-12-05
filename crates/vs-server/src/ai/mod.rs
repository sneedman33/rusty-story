//! Vanilla-faithful creature simulation: physics, pathfinding, AI task
//! manager and tasks, entity behaviors and the runtime spawner.
//!
//! Each submodule is a port of the corresponding Vintage Story 1.22.7 class
//! (see `reference/decompiled`). The `mobs` module owns entity storage,
//! networking and persistence and drives these systems at the vanilla
//! server cadence (one entity tick + one 1/30 s physics tick per frame).

#![allow(dead_code)]

pub mod anim;
pub mod blocks;
pub mod collide;
pub mod daylight;
mod sunlight_row;
pub mod emotion;
pub mod geom;
pub mod physics;
pub mod spawner;
pub mod task;
pub mod tasks;

use blocks::BlockProps;
use geom::Vec3d;

/// `IBlockFlowing.GetPushVector` for a fluid-layer block, or `None` when the
/// liquid is still (`IsStill`).
pub fn liquid_push_vector(block: &BlockProps) -> Option<Vec3d> {
    block.push_vector
}

pub mod pathfind;

/// `System.Random` stand-in. Vanilla draws from per-thread unseeded
/// `Random` instances, so only the distribution (not the sequence) is
/// reproducible; a seeded xorshift keeps tests deterministic.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// `Random.NextDouble()` in `[0, 1)`.
    pub fn next_double(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn next_f32(&mut self) -> f32 {
        self.next_double() as f32
    }

    /// `Random.Next(maxExclusive)`; returns 0 for `max <= 0`.
    pub fn next_int(&mut self, max: i32) -> i32 {
        if max <= 0 {
            return 0;
        }
        (self.next_double() * max as f64) as i32
    }

    /// `Random.Next(min, maxExclusive)`.
    pub fn next_range(&mut self, min: i32, max: i32) -> i32 {
        if max <= min {
            return min;
        }
        min + self.next_int(max - min)
    }
}

/// `EnumDistribution`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Distribution {
    Uniform,
    Gaussian,
    NarrowGaussian,
    VeryNarrowGaussian,
    InvExp,
    StrongInvExp,
    StrongerInvExp,
    InverseGaussian,
    NarrowInverseGaussian,
    Dirac,
    Triangle,
}

impl Distribution {
    pub fn parse(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "gaussian" => Self::Gaussian,
            "narrowgaussian" => Self::NarrowGaussian,
            "verynarrowgaussian" => Self::VeryNarrowGaussian,
            "invexp" => Self::InvExp,
            "stronginvexp" => Self::StrongInvExp,
            "strongerinvexp" => Self::StrongerInvExp,
            "inversegaussian" => Self::InverseGaussian,
            "narrowinversegaussian" => Self::NarrowInverseGaussian,
            "dirac" => Self::Dirac,
            "triangle" => Self::Triangle,
            _ => Self::Uniform,
        }
    }
}

/// `NatFloat`.
#[derive(Debug, Clone, Copy)]
pub struct NatFloat {
    pub avg: f32,
    pub var: f32,
    pub offset: f32,
    pub dist: Distribution,
}

impl NatFloat {
    pub fn new(avg: f32, var: f32, dist: Distribution) -> Self {
        Self {
            avg,
            var,
            offset: 0.0,
            dist,
        }
    }

    /// Parse `{ avg, var, dist }` JSON (or a bare number).
    pub fn from_json(
        value: Option<&serde_json::Value>,
        default_avg: f32,
        default_var: f32,
    ) -> Self {
        match value {
            Some(serde_json::Value::Number(n)) => Self::new(
                n.as_f64().unwrap_or(default_avg as f64) as f32,
                0.0,
                Distribution::Uniform,
            ),
            Some(v @ serde_json::Value::Object(_)) => {
                let get = |k: &str| {
                    v.as_object().and_then(|o| {
                        o.iter()
                            .find(|(key, _)| key.eq_ignore_ascii_case(k))
                            .map(|(_, v)| v)
                    })
                };
                Self {
                    avg: get("avg")
                        .and_then(|x| x.as_f64())
                        .map(|x| x as f32)
                        .unwrap_or(default_avg),
                    var: get("var")
                        .and_then(|x| x.as_f64())
                        .map(|x| x as f32)
                        .unwrap_or(default_var),
                    offset: get("offset")
                        .and_then(|x| x.as_f64())
                        .map(|x| x as f32)
                        .unwrap_or(0.0),
                    dist: get("dist")
                        .and_then(|x| x.as_str())
                        .map(Distribution::parse)
                        .unwrap_or(Distribution::Uniform),
                }
            }
            _ => Self::new(default_avg, default_var, Distribution::Uniform),
        }
    }

    /// `NatFloat.nextFloat(multiplier, rand)`.
    pub fn next_float(&mut self, multiplier: f32, rng: &mut Rng) -> f32 {
        let (avg, var, off) = (self.avg, self.var, self.offset);
        let sum = |n: usize, rng: &mut Rng| (0..n).map(|_| rng.next_double()).sum::<f64>();
        match self.dist {
            Distribution::Uniform => {
                let r = rng.next_double() as f32 - 0.5;
                off + multiplier * (avg + r * 2.0 * var)
            }
            Distribution::Gaussian => {
                let r = sum(3, rng) as f32 / 3.0 - 0.5;
                off + multiplier * (avg + r * 2.0 * var)
            }
            Distribution::NarrowGaussian => {
                let r = sum(6, rng) as f32 / 6.0 - 0.5;
                off + multiplier * (avg + r * 2.0 * var)
            }
            Distribution::VeryNarrowGaussian => {
                let r = sum(12, rng) as f32 / 12.0 - 0.5;
                off + multiplier * (avg + r * 2.0 * var)
            }
            Distribution::InvExp => {
                let r = (rng.next_double() * rng.next_double()) as f32;
                off + multiplier * (avg + r * var)
            }
            Distribution::StrongInvExp => {
                let r = (rng.next_double() * rng.next_double() * rng.next_double()) as f32;
                off + multiplier * (avg + r * var)
            }
            Distribution::StrongerInvExp => {
                let r =
                    (rng.next_double() * rng.next_double() * rng.next_double() * rng.next_double())
                        as f32;
                off + multiplier * (avg + r * var)
            }
            Distribution::InverseGaussian | Distribution::NarrowInverseGaussian => {
                let n = if self.dist == Distribution::InverseGaussian {
                    3
                } else {
                    6
                };
                let mut r = sum(n, rng) as f32 / n as f32;
                r = if r > 0.5 { r - 0.5 } else { r + 0.5 };
                r -= 0.5;
                off + multiplier * (avg + 2.0 * r * var)
            }
            Distribution::Dirac => {
                let r = rng.next_double() as f32 - 0.5;
                let result = off + multiplier * (avg + r * 2.0 * var);
                self.avg = 0.0;
                self.var = 0.0;
                result
            }
            Distribution::Triangle => {
                let r = sum(2, rng) as f32 / 2.0 - 0.5;
                off + multiplier * (avg + r * 2.0 * var)
            }
        }
    }
}

/// `WildcardUtil.Match` for `*` patterns (case-insensitive like asset codes).
pub fn wildcard(pattern: &str, value: &str) -> bool {
    let p = pattern.to_ascii_lowercase();
    let v = value.to_ascii_lowercase();
    fn rec(p: &[u8], v: &[u8]) -> bool {
        match p.split_first() {
            None => v.is_empty(),
            Some((b'*', rest)) => (0..=v.len()).any(|i| rec(rest, &v[i..])),
            Some((c, rest)) => v.first() == Some(c) && rec(rest, &v[1..]),
        }
    }
    rec(p.as_bytes(), v.as_bytes())
}
