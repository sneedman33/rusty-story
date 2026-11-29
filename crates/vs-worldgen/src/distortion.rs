//! Vanilla terrain distortion and geo-upheaval noise helpers.

use crate::noise::{NormalizedSimplexNoise, SimplexNoise};

pub struct DistortionNoise {
    noise_x: SimplexNoise,
    noise_z: SimplexNoise,
}

impl DistortionNoise {
    pub fn new(seed: i64, noise_scale: f64) -> Self {
        let amplitudes = vec![55.0, 40.0, 30.0, 10.0];
        let base = [0.2, 0.4, 0.8, 1.538_461_538_461_538_3];
        let frequencies = base.iter().map(|f| f / noise_scale).collect::<Vec<_>>();
        Self {
            noise_x: SimplexNoise::new(amplitudes.clone(), frequencies.clone(), seed + 9876),
            noise_z: SimplexNoise::new(amplitudes, frequencies, seed + 9878),
        }
    }

    pub fn surface_noise_x(&self, world_x: f64, world_z: f64) -> f64 {
        self.noise_x.noise(world_x, world_z)
    }

    pub fn distort(&self, world_x: f64, world_z: f64) -> (f64, f64) {
        self.noise_x
            .noise_fair_warp_vector(&self.noise_z, world_x / 400.0, world_z / 400.0)
    }
}

pub fn apply_isotropic_distortion_threshold(
    dist: (f64, f64),
    threshold: f64,
    maximum: f64,
) -> (f64, f64) {
    let magnitude_squared = dist.0 * dist.0 + dist.1 * dist.1;
    let threshold_squared = threshold * threshold;
    if magnitude_squared <= threshold_squared {
        return (0.0, 0.0);
    }
    let num = (magnitude_squared - threshold_squared) / magnitude_squared;
    let maximum_squared = maximum * maximum;
    let base_curve_reciprocal = maximum_squared / (maximum_squared - threshold_squared);
    let num3 = num * base_curve_reciprocal;
    let num4 = num3 * num3;
    let expected_output_maximum = maximum - threshold;
    let force_down = num4 * (expected_output_maximum / maximum);
    (dist.0 * force_down, dist.1 * force_down)
}

pub struct GeoUpheavalNoise {
    noise: NormalizedSimplexNoise,
}

impl GeoUpheavalNoise {
    pub fn new(seed: i64, noise_scale: f64) -> Self {
        let base = [
            186.0 / 1023.0,
            0.4,
            48.0 / 55.0,
            1.678_321_678_321_678_3,
            2.666_666_666_666_666_5,
            4.8,
        ];
        let frequencies = base.iter().map(|f| f / noise_scale).collect();
        Self {
            noise: NormalizedSimplexNoise::new(
                vec![55.0, 40.0, 30.0, 15.0, 7.0, 4.0],
                frequencies,
                seed + 9877,
            ),
        }
    }

    pub fn noise(&self, world_x: f64, world_z: f64) -> f64 {
        self.noise.noise(world_x, world_z)
    }
}
