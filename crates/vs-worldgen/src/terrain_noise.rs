//! Improved 3D simplex noise used by the vanilla terrain generator.
//!
//! This is a direct port of `NewSimplexNoiseLayer` and
//! `NewNormalizedSimplexFractalNoise` from VintagestoryAPI.

use crate::fastmath::FloorI32;

const PRIME_X: i64 = 5_910_200_641_878_280_303;
const PRIME_Y: i64 = 6_452_764_530_575_939_509;
const PRIME_Z: i64 = 6_614_699_811_220_273_867;
const HASH_MULTIPLIER: i64 = 6_026_932_503_003_350_773;
const SEED_FLIP_3D: i64 = -5_968_755_714_895_566_377;
const ROOT3_OVER_3: f64 = 0.577_350_269_189_626;
const NORMALIZER_3D: f64 = 0.278_192_611_752_718_6;
const VALUE_MULTIPLIER: f64 = 1.184_575_850_675_642_3;
const THRESHOLD_RESCALE: f64 = 1.013_020_820_334_603_6;
const SMOOTHING: f64 = 3.5;

const GRAD3: [f32; 192] = [
    2.2247448f32,
    2.2247448f32,
    -1.0f32,
    0.0f32,
    2.2247448f32,
    2.2247448f32,
    1.0f32,
    0.0f32,
    3.0862665f32,
    1.1721513f32,
    0.0f32,
    0.0f32,
    1.1721513f32,
    3.0862665f32,
    0.0f32,
    0.0f32,
    -2.2247448f32,
    2.2247448f32,
    -1.0f32,
    0.0f32,
    -2.2247448f32,
    2.2247448f32,
    1.0f32,
    0.0f32,
    -1.1721513f32,
    3.0862665f32,
    0.0f32,
    0.0f32,
    -3.0862665f32,
    1.1721513f32,
    0.0f32,
    0.0f32,
    -1.0f32,
    -2.2247448f32,
    -2.2247448f32,
    0.0f32,
    1.0f32,
    -2.2247448f32,
    -2.2247448f32,
    0.0f32,
    0.0f32,
    -3.0862665f32,
    -1.1721513f32,
    0.0f32,
    0.0f32,
    -1.1721513f32,
    -3.0862665f32,
    0.0f32,
    -1.0f32,
    -2.2247448f32,
    2.2247448f32,
    0.0f32,
    1.0f32,
    -2.2247448f32,
    2.2247448f32,
    0.0f32,
    0.0f32,
    -1.1721513f32,
    3.0862665f32,
    0.0f32,
    0.0f32,
    -3.0862665f32,
    1.1721513f32,
    0.0f32,
    -2.2247448f32,
    -2.2247448f32,
    -1.0f32,
    0.0f32,
    -2.2247448f32,
    -2.2247448f32,
    1.0f32,
    0.0f32,
    -3.0862665f32,
    -1.1721513f32,
    0.0f32,
    0.0f32,
    -1.1721513f32,
    -3.0862665f32,
    0.0f32,
    0.0f32,
    -2.2247448f32,
    -1.0f32,
    -2.2247448f32,
    0.0f32,
    -2.2247448f32,
    1.0f32,
    -2.2247448f32,
    0.0f32,
    -1.1721513f32,
    0.0f32,
    -3.0862665f32,
    0.0f32,
    -3.0862665f32,
    0.0f32,
    -1.1721513f32,
    0.0f32,
    -2.2247448f32,
    -1.0f32,
    2.2247448f32,
    0.0f32,
    -2.2247448f32,
    1.0f32,
    2.2247448f32,
    0.0f32,
    -3.0862665f32,
    0.0f32,
    1.1721513f32,
    0.0f32,
    -1.1721513f32,
    0.0f32,
    3.0862665f32,
    0.0f32,
    -1.0f32,
    2.2247448f32,
    -2.2247448f32,
    0.0f32,
    1.0f32,
    2.2247448f32,
    -2.2247448f32,
    0.0f32,
    0.0f32,
    1.1721513f32,
    -3.0862665f32,
    0.0f32,
    0.0f32,
    3.0862665f32,
    -1.1721513f32,
    0.0f32,
    -1.0f32,
    2.2247448f32,
    2.2247448f32,
    0.0f32,
    1.0f32,
    2.2247448f32,
    2.2247448f32,
    0.0f32,
    0.0f32,
    3.0862665f32,
    1.1721513f32,
    0.0f32,
    0.0f32,
    1.1721513f32,
    3.0862665f32,
    0.0f32,
    2.2247448f32,
    -2.2247448f32,
    -1.0f32,
    0.0f32,
    2.2247448f32,
    -2.2247448f32,
    1.0f32,
    0.0f32,
    1.1721513f32,
    -3.0862665f32,
    0.0f32,
    0.0f32,
    3.0862665f32,
    -1.1721513f32,
    0.0f32,
    0.0f32,
    2.2247448f32,
    -1.0f32,
    -2.2247448f32,
    0.0f32,
    2.2247448f32,
    1.0f32,
    -2.2247448f32,
    0.0f32,
    3.0862665f32,
    0.0f32,
    -1.1721513f32,
    0.0f32,
    1.1721513f32,
    0.0f32,
    -3.0862665f32,
    0.0f32,
    2.2247448f32,
    -1.0f32,
    2.2247448f32,
    0.0f32,
    2.2247448f32,
    1.0f32,
    2.2247448f32,
    0.0f32,
    1.1721513f32,
    0.0f32,
    3.0862665f32,
    0.0f32,
    3.0862665f32,
    0.0f32,
    1.1721513f32,
    0.0f32,
];

/// GRAD3 divided by the normalizer, computed at compile time. Vanilla does
/// the division in double and stores float; const evaluation follows the
/// same IEEE rules, so the values are identical to the runtime ones.
static NORMALIZED_GRAD3: [f32; 192] = {
    let mut out = [0.0f32; 192];
    let mut i = 0;
    while i < 192 {
        out[i] = (GRAD3[i] as f64 / NORMALIZER_3D) as f32;
        i += 1;
    }
    out
};

#[inline]
fn hash_primes(seed: i64, x: i64, y: i64, z: i64) -> i64 {
    seed ^ x ^ y ^ z
}

#[inline]
fn grad(hash: i64, dx: f32, dy: f32, dz: f32) -> f32 {
    let mut hash = hash.wrapping_mul(HASH_MULTIPLIER);
    hash ^= hash >> 58;
    let gi = (hash as i32 & 0x3FC) as usize;
    // 192 is a multiple of 4, so the three consecutive entries are always
    // available modulo the table.
    // gi is a multiple of 4 below 1024, so base + 2 < 192.
    let base = gi % 192;
    let g = &NORMALIZED_GRAD3[base..base + 3];
    g[0] * dx + g[1] * dy + g[2] * dz
}

pub fn evaluate_improved_xz(seed: i64, x: f64, y: f64, z: f64) -> f32 {
    let sum = x + z;
    let s2 = sum * -0.211_324_865_405_187;
    let yy = y * ROOT3_OVER_3;
    let xr = x + s2 + yy;
    let zr = z + s2 + yy;
    let yr = sum * -ROOT3_OVER_3 + yy;
    noise3_unrotated_base(seed, xr, yr, zr)
}

fn noise3_unrotated_base(seed: i64, xr: f64, yr: f64, zr: f64) -> f32 {
    let xrb = xr.floor_i32();
    let yrb = yr.floor_i32();
    let zrb = zr.floor_i32();
    let xi = (xr - xrb as f64) as f32;
    let yi = (yr - yrb as f64) as f32;
    let zi = (zr - zrb as f64) as f32;
    let xrbp = (xrb as i64).wrapping_mul(PRIME_X);
    let yrbp = (yrb as i64).wrapping_mul(PRIME_Y);
    let zrbp = (zrb as i64).wrapping_mul(PRIME_Z);
    let seed2 = seed ^ SEED_FLIP_3D;
    let x_n_mask = (-0.5f32 - xi) as i32;
    let y_n_mask = (-0.5f32 - yi) as i32;
    let z_n_mask = (-0.5f32 - zi) as i32;
    let x0 = xi + x_n_mask as f32;
    let y0 = yi + y_n_mask as f32;
    let z0 = zi + z_n_mask as f32;
    let a0 = 0.75f32 - x0 * x0 - y0 * y0 - z0 * z0;
    let hash0 = hash_primes(
        seed,
        xrbp.wrapping_add((x_n_mask as i64) & 0x5205402B9270C86F),
        yrbp.wrapping_add((y_n_mask as i64) & 0x598CD327003817B5),
        zrbp.wrapping_add((z_n_mask as i64) & 0x5BCC226E9FA0BACB),
    );
    let mut value = a0 * a0 * (a0 * a0) * grad(hash0, x0, y0, z0);
    let x1 = xi - 0.5f32;
    let y1 = yi - 0.5f32;
    let z1 = zi - 0.5f32;
    let a1 = 0.75f32 - x1 * x1 - y1 * y1 - z1 * z1;
    value += a1
        * a1
        * (a1 * a1)
        * grad(
            hash_primes(
                seed2,
                xrbp.wrapping_add(PRIME_X),
                yrbp.wrapping_add(PRIME_Y),
                zrbp.wrapping_add(PRIME_Z),
            ),
            x1,
            y1,
            z1,
        );
    let x_a_flip_mask0 = ((x_n_mask | 1) << 1) as f32 * x1;
    let y_a_flip_mask0 = ((y_n_mask | 1) << 1) as f32 * y1;
    let z_a_flip_mask0 = ((z_n_mask | 1) << 1) as f32 * z1;
    let x_a_flip_mask1 = (-2 - (x_n_mask << 2)) as f32 * x1 - 1.0;
    let y_a_flip_mask1 = (-2 - (y_n_mask << 2)) as f32 * y1 - 1.0;
    let z_a_flip_mask1 = (-2 - (z_n_mask << 2)) as f32 * z1 - 1.0;

    let mut skip5 = false;
    let a2 = x_a_flip_mask0 + a0;
    if a2 > 0.0 {
        value += a2
            * a2
            * (a2 * a2)
            * grad(
                hash_primes(
                    seed,
                    xrbp.wrapping_add((!x_n_mask as i64) & 0x5205402B9270C86F),
                    yrbp.wrapping_add((y_n_mask as i64) & 0x598CD327003817B5),
                    zrbp.wrapping_add((z_n_mask as i64) & 0x5BCC226E9FA0BACB),
                ),
                x0 - (x_n_mask | 1) as f32,
                y0,
                z0,
            );
    } else {
        let a3 = y_a_flip_mask0 + z_a_flip_mask0 + a0;
        if a3 > 0.0 {
            value += a3
                * a3
                * (a3 * a3)
                * grad(
                    hash_primes(
                        seed,
                        xrbp.wrapping_add((x_n_mask as i64) & 0x5205402B9270C86F),
                        yrbp.wrapping_add((!y_n_mask as i64) & 0x598CD327003817B5),
                        zrbp.wrapping_add((!z_n_mask as i64) & 0x5BCC226E9FA0BACB),
                    ),
                    x0,
                    y0 - (y_n_mask | 1) as f32,
                    z0 - (z_n_mask | 1) as f32,
                );
        }
        let a4 = x_a_flip_mask1 + a1;
        if a4 > 0.0 {
            value += a4
                * a4
                * (a4 * a4)
                * grad(
                    hash_primes(
                        seed2,
                        xrbp.wrapping_add((x_n_mask as i64) & -6_626_342_789_952_991_010),
                        yrbp.wrapping_add(PRIME_Y),
                        zrbp.wrapping_add(PRIME_Z),
                    ),
                    (x_n_mask | 1) as f32 + x1,
                    y1,
                    z1,
                );
            skip5 = true;
        }
    }

    let mut skip9 = false;
    let a6 = y_a_flip_mask0 + a0;
    if a6 > 0.0 {
        value += a6
            * a6
            * (a6 * a6)
            * grad(
                hash_primes(
                    seed,
                    xrbp.wrapping_add((x_n_mask as i64) & 0x5205402B9270C86F),
                    yrbp.wrapping_add((!y_n_mask as i64) & 0x598CD327003817B5),
                    zrbp.wrapping_add((z_n_mask as i64) & 0x5BCC226E9FA0BACB),
                ),
                x0,
                y0 - (y_n_mask | 1) as f32,
                z0,
            );
    } else {
        let a7 = x_a_flip_mask0 + z_a_flip_mask0 + a0;
        if a7 > 0.0 {
            value += a7
                * a7
                * (a7 * a7)
                * grad(
                    hash_primes(
                        seed,
                        xrbp.wrapping_add((!x_n_mask as i64) & 0x5205402B9270C86F),
                        yrbp.wrapping_add((y_n_mask as i64) & 0x598CD327003817B5),
                        zrbp.wrapping_add((!z_n_mask as i64) & 0x5BCC226E9FA0BACB),
                    ),
                    x0 - (x_n_mask | 1) as f32,
                    y0,
                    z0 - (z_n_mask | 1) as f32,
                );
        }
        let a8 = y_a_flip_mask1 + a1;
        if a8 > 0.0 {
            value += a8
                * a8
                * (a8 * a8)
                * grad(
                    hash_primes(
                        seed2,
                        xrbp.wrapping_add(PRIME_X),
                        yrbp.wrapping_add((y_n_mask as i64) & -5_541_215_012_557_672_598),
                        zrbp.wrapping_add(PRIME_Z),
                    ),
                    x1,
                    (y_n_mask | 1) as f32 + y1,
                    z1,
                );
            skip9 = true;
        }
    }

    let mut skip_d = false;
    let aa = z_a_flip_mask0 + a0;
    if aa > 0.0 {
        value += aa
            * aa
            * (aa * aa)
            * grad(
                hash_primes(
                    seed,
                    xrbp.wrapping_add((x_n_mask as i64) & 0x5205402B9270C86F),
                    yrbp.wrapping_add((y_n_mask as i64) & 0x598CD327003817B5),
                    zrbp.wrapping_add((!z_n_mask as i64) & 0x5BCC226E9FA0BACB),
                ),
                x0,
                y0,
                z0 - (z_n_mask | 1) as f32,
            );
    } else {
        let ab = x_a_flip_mask0 + y_a_flip_mask0 + a0;
        if ab > 0.0 {
            value += ab
                * ab
                * (ab * ab)
                * grad(
                    hash_primes(
                        seed,
                        xrbp.wrapping_add((!x_n_mask as i64) & 0x5205402B9270C86F),
                        yrbp.wrapping_add((!y_n_mask as i64) & 0x598CD327003817B5),
                        zrbp.wrapping_add((z_n_mask as i64) & 0x5BCC226E9FA0BACB),
                    ),
                    x0 - (x_n_mask | 1) as f32,
                    y0 - (y_n_mask | 1) as f32,
                    z0,
                );
        }
        let ac = z_a_flip_mask1 + a1;
        if ac > 0.0 {
            value += ac
                * ac
                * (ac * ac)
                * grad(
                    hash_primes(
                        seed2,
                        xrbp.wrapping_add(PRIME_X),
                        yrbp.wrapping_add(PRIME_Y),
                        zrbp.wrapping_add((z_n_mask as i64) & -5_217_344_451_269_003_882),
                    ),
                    x1,
                    y1,
                    (z_n_mask | 1) as f32 + z1,
                );
            skip_d = true;
        }
    }

    if !skip5 {
        let a9 = y_a_flip_mask1 + z_a_flip_mask1 + a1;
        if a9 > 0.0 {
            value += a9
                * a9
                * (a9 * a9)
                * grad(
                    hash_primes(
                        seed2,
                        xrbp.wrapping_add(PRIME_X),
                        yrbp.wrapping_add((y_n_mask as i64) & -5_541_215_012_557_672_598),
                        zrbp.wrapping_add((z_n_mask as i64) & -5_217_344_451_269_003_882),
                    ),
                    x1,
                    (y_n_mask | 1) as f32 + y1,
                    (z_n_mask | 1) as f32 + z1,
                );
        }
    }
    if !skip9 {
        let a10 = x_a_flip_mask1 + z_a_flip_mask1 + a1;
        if a10 > 0.0 {
            value += a10
                * a10
                * (a10 * a10)
                * grad(
                    hash_primes(
                        seed2,
                        xrbp.wrapping_add((x_n_mask as i64) & -6_626_342_789_952_991_010),
                        yrbp.wrapping_add(PRIME_Y),
                        zrbp.wrapping_add((z_n_mask as i64) & -5_217_344_451_269_003_882),
                    ),
                    (x_n_mask | 1) as f32 + x1,
                    y1,
                    (z_n_mask | 1) as f32 + z1,
                );
        }
    }
    if !skip_d {
        let ad = x_a_flip_mask1 + y_a_flip_mask1 + a1;
        if ad > 0.0 {
            value += ad
                * ad
                * (ad * ad)
                * grad(
                    hash_primes(
                        seed2,
                        xrbp.wrapping_add((x_n_mask as i64) & -6_626_342_789_952_991_010),
                        yrbp.wrapping_add((y_n_mask as i64) & -5_541_215_012_557_672_598),
                        zrbp.wrapping_add(PRIME_Z),
                    ),
                    (x_n_mask | 1) as f32 + x1,
                    (y_n_mask | 1) as f32 + y1,
                    z1,
                );
        }
    }
    value
}

pub struct NewNormalizedSimplexFractalNoise {
    pub frequencies: Vec<f64>,
    pub input_amplitudes: Vec<f64>,
    pub scaled_amplitudes3d: Vec<f64>,
    pub octave_seeds: Vec<i64>,
}

impl NewNormalizedSimplexFractalNoise {
    pub fn new(input_amplitudes: Vec<f64>, frequencies: Vec<f64>, seed: i64) -> Self {
        let octave_seeds = (0..input_amplitudes.len())
            .map(|i| seed.wrapping_mul(65599).wrapping_add(i as i64))
            .collect();
        let mut normalization3d = 0.0;
        for (i, amplitude) in input_amplitudes.iter().enumerate() {
            normalization3d += amplitude * 0.64f64.powi(i as i32 + 1);
        }
        let scaled_amplitudes3d = input_amplitudes
            .iter()
            .map(|amplitude| amplitude / normalization3d)
            .collect();
        Self {
            frequencies,
            input_amplitudes,
            scaled_amplitudes3d,
            octave_seeds,
        }
    }

    pub fn from_default_octaves(
        quantity: usize,
        base_frequency: f64,
        persistence: f64,
        seed: i64,
    ) -> Self {
        let mut frequencies = Vec::with_capacity(quantity);
        let mut amplitudes = Vec::with_capacity(quantity);
        for i in 0..quantity {
            frequencies.push(2f64.powi(i as i32) * base_frequency);
            amplitudes.push(persistence.powi(i as i32));
        }
        Self::new(amplitudes, frequencies, seed)
    }

    pub fn noise(&self, x: f64, y: f64, z: f64, amplitudes: &[f64], thresholds: &[f64]) -> f64 {
        let mut value = 0.0;
        for i in 0..self.scaled_amplitudes3d.len() {
            let freq = self.frequencies[i];
            let val = evaluate_improved_xz(self.octave_seeds[i], x * freq, y * freq, z * freq)
                as f64
                * amplitudes[i];
            let smoothing = amplitudes[i] * freq * SMOOTHING;
            value += VALUE_MULTIPLIER
                * apply_thresholding(val, thresholds[i] * THRESHOLD_RESCALE, smoothing);
        }
        noise_value_curve(value)
    }

    pub fn for_column(
        &self,
        relative_y_frequency: f64,
        amplitudes: &[f64],
        thresholds: &[f64],
        noise_x: f64,
        noise_z: f64,
    ) -> ColumnNoise {
        ColumnNoise::new(
            self,
            relative_y_frequency,
            amplitudes,
            thresholds,
            noise_x,
            noise_z,
        )
    }
}

pub fn noise_value_curve(value: f64) -> f64 {
    value / (1.0 + value * value).sqrt() * 0.5 + 0.5
}

pub fn noise_value_curve_inverse(value: f64) -> f64 {
    if value <= 0.0 {
        return f64::NEG_INFINITY;
    }
    if value >= 1.0 {
        return f64::INFINITY;
    }
    let value = value * 2.0 - 1.0;
    value / (1.0 - value * value).sqrt()
}

/// `Math.Max` semantics: NaN propagates. Rust's `f64::max` ignores NaN,
/// which changes the uncertainty pre-pass in `NoiseSign`.
fn dotnet_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

fn dotnet_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

fn smooth_min(a: f64, b: f64, smoothing: f64) -> f64 {
    let falloff = dotnet_max(smoothing - (a - b).abs(), 0.0) / smoothing;
    dotnet_min(a, b) - falloff * falloff * smoothing * 0.25
}

fn smooth_max(a: f64, b: f64, smoothing: f64) -> f64 {
    let falloff = dotnet_max(smoothing - (a - b).abs(), 0.0) / smoothing;
    dotnet_max(a, b) + falloff * falloff * smoothing * 0.25
}

fn apply_thresholding(value: f64, threshold: f64, smoothing: f64) -> f64 {
    smooth_max(0.0, value - threshold, smoothing) + smooth_min(0.0, value + threshold, smoothing)
}

struct OctaveEntry {
    seed: i64,
    x: f64,
    frequency_y: f64,
    z: f64,
    amplitude: f64,
    threshold: f64,
    smoothing_factor: f64,
    stop_bound: f64,
}

pub struct ColumnNoise {
    entries: Vec<OctaveEntry>,
    past: Vec<(f64, f64)>,
    pub uncurved_bound: f64,
    pub bound_min: f64,
    pub bound_max: f64,
}

impl ColumnNoise {
    fn new(
        noise: &NewNormalizedSimplexFractalNoise,
        relative_y_frequency: f64,
        amplitudes: &[f64],
        thresholds: &[f64],
        noise_x: f64,
        noise_z: f64,
    ) -> Self {
        let count = noise.frequencies.len();
        let mut max_values = vec![0.0; count];
        let mut order = vec![0i32; count];
        let mut used = 0usize;
        let mut bound = 0.0;
        for i in (0..count).rev() {
            max_values[i] = (amplitudes[i].abs() - thresholds[i]).max(0.0) * VALUE_MULTIPLIER;
            bound += max_values[i];
            if max_values[i] != 0.0 {
                order[used] = i as i32;
                let mut j = used as i32 - 1;
                while j >= 0 {
                    if max_values[order[j as usize + 1] as usize]
                        > max_values[order[j as usize] as usize]
                    {
                        order.swap(j as usize, j as usize + 1);
                    }
                    j -= 1;
                }
                used += 1;
            }
        }
        let mut entries_slots: Vec<Option<OctaveEntry>> = (0..used).map(|_| None).collect();
        // C# PastEvaluation defaults to Value = 0 and Y = NaN.
        let mut past_slots = vec![(0.0, f64::NAN); used];
        let mut uncertainty = 0.0;
        for j in (0..used).rev() {
            let i = order[j] as usize;
            uncertainty += max_values[i];
            let freq = noise.frequencies[i];
            entries_slots[j] = Some(OctaveEntry {
                seed: noise.octave_seeds[i],
                x: noise_x * freq,
                z: noise_z * freq,
                frequency_y: freq * relative_y_frequency,
                amplitude: amplitudes[i] * VALUE_MULTIPLIER,
                threshold: thresholds[i] * 1.200_000_000_000_000_2,
                smoothing_factor: amplitudes[i] * freq * SMOOTHING,
                stop_bound: uncertainty,
            });
        }
        let entries: Vec<OctaveEntry> = entries_slots.into_iter().flatten().collect();
        let past = past_slots.drain(..used).collect();
        Self {
            entries,
            past,
            uncurved_bound: bound,
            bound_min: noise_value_curve(-bound),
            bound_max: noise_value_curve(bound),
        }
    }

    pub fn noise_sign(&mut self, y: f64, inverse_curved_thresholder: f64) -> f64 {
        let mut value = inverse_curved_thresholder;
        let mut value_temp_min = inverse_curved_thresholder;
        let mut value_temp_max = inverse_curved_thresholder;
        for j in 0..self.entries.len() {
            if value_temp_max > 0.0 && value_temp_min < 0.0 {
                break;
            }
            let entry = &self.entries[j];
            if value_temp_min >= entry.stop_bound {
                return value_temp_min;
            }
            if value_temp_max <= -entry.stop_bound {
                return value_temp_max;
            }
            let eval_y = y * entry.frequency_y;
            let delta_y = (self.past[j].1 - eval_y).abs();
            value_temp_min += apply_thresholding(
                dotnet_max(self.past[j].0 - delta_y * 5.0, -1.0) * entry.amplitude,
                entry.threshold,
                entry.smoothing_factor,
            );
            value_temp_max += apply_thresholding(
                dotnet_min(self.past[j].0 + delta_y * 5.0, 1.0) * entry.amplitude,
                entry.threshold,
                entry.smoothing_factor,
            );
        }
        for i in 0..self.entries.len() {
            let entry = &self.entries[i];
            if value >= entry.stop_bound || value <= -entry.stop_bound {
                break;
            }
            let eval_y = y * entry.frequency_y;
            let noise_value = evaluate_improved_xz(entry.seed, entry.x, eval_y, entry.z) as f64;
            self.past[i] = (noise_value, eval_y);
            value += apply_thresholding(
                noise_value * entry.amplitude,
                entry.threshold,
                entry.smoothing_factor,
            );
        }
        value
    }

    pub fn noise(&self, y: f64) -> f64 {
        let mut value = 0.0;
        for entry in &self.entries {
            let noise_value =
                evaluate_improved_xz(entry.seed, entry.x, y * entry.frequency_y, entry.z) as f64
                    * entry.amplitude;
            value += apply_thresholding(noise_value, entry.threshold, entry.smoothing_factor);
        }
        noise_value_curve(value)
    }
}
