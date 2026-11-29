//! Exact ports of the vanilla noise/LCG primitives used by world generation.

use std::sync::OnceLock;

const LCG_A: i64 = 6_364_136_223_846_793_005;
const LCG_C: i64 = 1_442_695_040_888_963_407;

#[derive(Debug, Clone)]
pub struct LcgRandom {
    pub world_seed: i64,
    pub map_gen_seed: i64,
    pub current_seed: i64,
}

impl LcgRandom {
    pub fn new(world_seed: i64) -> Self {
        let mut rng = Self {
            world_seed,
            map_gen_seed: 0,
            current_seed: 0,
        };
        rng.set_world_seed(world_seed);
        rng
    }

    pub fn set_world_seed(&mut self, world_seed: i64) {
        self.world_seed = world_seed;
        self.current_seed = self.map_gen_seed.wrapping_mul(LCG_A).wrapping_add(LCG_C);
        let multiplier = world_seed.wrapping_mul(LCG_A).wrapping_add(LCG_C);
        let mut seed = world_seed.wrapping_mul(multiplier).wrapping_add(1);
        seed = seed.wrapping_mul(multiplier).wrapping_add(2);
        seed = seed.wrapping_mul(multiplier).wrapping_add(3);
        self.map_gen_seed = seed;
    }

    pub fn init_position_seed(&mut self, x: i32, z: i32) {
        let mut seed = self.map_gen_seed;
        seed = seed
            .wrapping_mul(LCG_A)
            .wrapping_add(LCG_C)
            .wrapping_mul(seed)
            .wrapping_add(x as i64);
        seed = seed
            .wrapping_mul(LCG_A)
            .wrapping_add(LCG_C)
            .wrapping_mul(seed)
            .wrapping_add(z as i64);
        seed = seed
            .wrapping_mul(LCG_A)
            .wrapping_add(LCG_C)
            .wrapping_mul(seed)
            .wrapping_add(x as i64);
        seed = seed
            .wrapping_mul(LCG_A)
            .wrapping_add(LCG_C)
            .wrapping_mul(seed)
            .wrapping_add(z as i64);
        self.current_seed = seed;
    }

    pub fn set_current_seed(&mut self, seed: i64) {
        self.current_seed = seed;
    }

    pub fn map_gen_seed(&self) -> i64 {
        self.map_gen_seed
    }

    pub fn current_seed(&self) -> i64 {
        self.current_seed
    }

    pub fn set_map_gen_seed(&mut self, seed: i64) {
        self.map_gen_seed = seed;
    }

    pub fn next_int(&mut self, max: i32) -> i32 {
        let seed = self.current_seed;
        let mut r = ((seed >> 24) % max as i64) as i32;
        if r < 0 {
            r += max;
        }
        self.current_seed = seed
            .wrapping_mul(seed.wrapping_mul(LCG_A).wrapping_add(LCG_C))
            .wrapping_add(self.map_gen_seed);
        r
    }

    pub fn next_int_fast(&mut self, mask: i32) -> i32 {
        let result = (self.current_seed & mask as i64) as i32;
        self.current_seed = self.current_seed.wrapping_mul(LCG_A).wrapping_add(LCG_C);
        result
    }

    /// `LCGRandom.NextInt()` (31-bit, no upper bound).
    pub fn next_int31(&mut self) -> i32 {
        let seed = self.current_seed;
        let result = ((seed >> 24) & 0x7fff_ffff) as i32;
        self.current_seed = seed
            .wrapping_mul(seed.wrapping_mul(LCG_A).wrapping_add(LCG_C))
            .wrapping_add(self.map_gen_seed);
        result
    }

    /// `LCGRandom.NextFloat` (float division by 2.1474836E+09f).
    pub fn next_float(&mut self) -> f32 {
        let seed = self.current_seed;
        let num = ((seed >> 24) & 0x7fff_ffff) as i32;
        self.current_seed = seed
            .wrapping_mul(seed.wrapping_mul(LCG_A).wrapping_add(LCG_C))
            .wrapping_add(self.map_gen_seed);
        num as f32 / 2_147_483_648.0f32
    }

    /// `LCGRandom.NextFloatMinusToPlusOne`.
    pub fn next_float_minus_to_plus_one(&mut self) -> f32 {
        let seed = self.current_seed;
        let r = ((seed >> 24) & 0x7fff_ffff) as i32;
        self.current_seed = seed
            .wrapping_mul(seed.wrapping_mul(LCG_A).wrapping_add(LCG_C))
            .wrapping_add(self.map_gen_seed);
        (r % 46_341 - r / 46_341) as f32 / 46_340.0f32
    }

    /// `LCGRandom.NextDouble` (unsigned 32-bit numerator / 4294967295).
    pub fn next_double(&mut self) -> f64 {
        let seed = self.current_seed;
        let num = (seed >> 24) as u32;
        self.current_seed = seed
            .wrapping_mul(seed.wrapping_mul(LCG_A).wrapping_add(LCG_C))
            .wrapping_add(self.map_gen_seed);
        num as f64 / 4_294_967_295.0
    }
}

/// Port of the seeded legacy `System.Random` used by vanilla worldgen
/// (`new Random(seed)`), including its subtractive generator.
#[derive(Debug, Clone)]
pub struct DotNetRandom {
    seed_array: [i32; 56],
    inext: usize,
    inextp: usize,
}

impl DotNetRandom {
    const MBIG: i32 = 2_147_483_647;
    const MSEED: i32 = 161_803_398;

    pub fn new(seed: i32) -> Self {
        let subtraction = if seed == i32::MIN {
            i32::MAX
        } else {
            seed.abs()
        };
        let mut seed_array = [0i32; 56];
        let mut mj = Self::MSEED.wrapping_sub(subtraction);
        seed_array[55] = mj;
        let mut mk = 1i32;
        for i in 1..55 {
            let ii = (21 * i) % 55;
            seed_array[ii] = mk;
            mk = mj.wrapping_sub(mk);
            if mk < 0 {
                mk = mk.wrapping_add(Self::MBIG);
            }
            mj = seed_array[ii];
        }
        for _k in 1..5 {
            for i in 1..56 {
                seed_array[i] = seed_array[i].wrapping_sub(seed_array[1 + (i + 30) % 55]);
                if seed_array[i] < 0 {
                    seed_array[i] = seed_array[i].wrapping_add(Self::MBIG);
                }
            }
        }
        Self {
            seed_array,
            inext: 0,
            inextp: 21,
        }
    }

    pub fn next_double(&mut self) -> f64 {
        self.next() as f64 * (1.0 / 2_147_483_647.0)
    }

    pub fn next(&mut self) -> i32 {
        self.inext += 1;
        if self.inext >= 56 {
            self.inext = 1;
        }
        self.inextp += 1;
        if self.inextp >= 56 {
            self.inextp = 1;
        }
        let mut ret = self.seed_array[self.inext].wrapping_sub(self.seed_array[self.inextp]);
        if ret == Self::MBIG {
            ret -= 1;
        }
        if ret < 0 {
            ret = ret.wrapping_add(Self::MBIG);
        }
        self.seed_array[self.inext] = ret;
        ret
    }
}

#[inline]
fn rotl32(x: u32, r: u32) -> u32 {
    (x << r) | (x >> (32 - r))
}

#[inline]
fn fmix(mut h: u32) -> u32 {
    h = (h ^ (h >> 16)).wrapping_mul(2_246_822_507);
    h = (h ^ (h >> 13)).wrapping_mul(3_266_489_909);
    h ^ (h >> 16)
}

/// Exact port of `GameMath.MurmurHash3(int x, int y, int z)`.
pub fn murmur_hash3(x: i32, y: i32, z: i32) -> i32 {
    let mix = |v: i32| rotl32((v as u32).wrapping_mul(0xcc9e_2d51), 15).wrapping_mul(0x1b87_3593);
    let mut h = 0x90u32 ^ mix(x);
    h = rotl32(h, 13).wrapping_mul(5).wrapping_add(0xe654_6b64);
    h ^= mix(y);
    h = rotl32(h, 13).wrapping_mul(5).wrapping_add(0xe654_6b64);
    h ^= mix(z);
    h = rotl32(h, 13).wrapping_mul(5).wrapping_add(0xe654_6b64);
    fmix(h ^ 3) as i32
}

/// Port of `ClampedSimplexNoise` (2D subset).
#[derive(Debug, Clone)]
pub struct ClampedSimplexNoise {
    octaves: Vec<SimplexNoiseOctave>,
    amplitudes: Vec<f64>,
    frequencies: Vec<f64>,
}

impl ClampedSimplexNoise {
    pub fn new(amplitudes: Vec<f64>, frequencies: Vec<f64>, seed: i64) -> Self {
        let octaves = (0..amplitudes.len())
            .map(|i| SimplexNoiseOctave::new(seed.wrapping_mul(65599).wrapping_add(i as i64)))
            .collect();
        Self {
            octaves,
            amplitudes,
            frequencies,
        }
    }

    pub fn noise(&self, x: f64, y: f64) -> f64 {
        self.noise_with_offset(x, y, 0.0)
    }

    pub fn noise_with_offset(&self, x: f64, y: f64, offset: f64) -> f64 {
        let mut value = 1.0;
        for i in 0..self.amplitudes.len() {
            value += self.octaves[i].evaluate(x * self.frequencies[i], y * self.frequencies[i])
                * self.amplitudes[i];
        }
        (value / 2.0 + offset).clamp(0.0, 1.0)
    }
}

/// Port of `NoiseBase` (the world-gen seed mixer).
#[derive(Debug, Clone)]
pub struct NoiseBase {
    pub world_seed: i64,
    pub map_gen_seed: i64,
    pub current_seed: i64,
}

impl NoiseBase {
    pub fn new(world_seed: i64) -> Self {
        let current_seed = LCG_C;
        let multiplier = world_seed.wrapping_mul(LCG_A).wrapping_add(LCG_C);
        let mut map_gen_seed = world_seed.wrapping_mul(multiplier).wrapping_add(1);
        map_gen_seed = map_gen_seed.wrapping_mul(multiplier).wrapping_add(2);
        map_gen_seed = map_gen_seed.wrapping_mul(multiplier).wrapping_add(3);
        Self {
            world_seed,
            map_gen_seed,
            current_seed,
        }
    }

    pub fn init_position_seed(&mut self, x: i32, z: i32) {
        let mut seed = self.map_gen_seed;
        seed = seed
            .wrapping_mul(LCG_A)
            .wrapping_add(LCG_C)
            .wrapping_mul(seed)
            .wrapping_add(x as i64);
        seed = seed
            .wrapping_mul(LCG_A)
            .wrapping_add(LCG_C)
            .wrapping_mul(seed)
            .wrapping_add(z as i64);
        seed = seed
            .wrapping_mul(LCG_A)
            .wrapping_add(LCG_C)
            .wrapping_mul(seed)
            .wrapping_add(x as i64);
        seed = seed
            .wrapping_mul(LCG_A)
            .wrapping_add(LCG_C)
            .wrapping_mul(seed)
            .wrapping_add(z as i64);
        self.current_seed = seed;
    }

    pub fn next_int(&mut self, max: i32) -> i32 {
        let seed = self.current_seed;
        let mut r = ((seed >> 24) % max as i64) as i32;
        if r < 0 {
            r += max;
        }
        self.current_seed = seed
            .wrapping_mul(seed.wrapping_mul(LCG_A).wrapping_add(LCG_C))
            .wrapping_add(self.map_gen_seed);
        r
    }

    pub fn next_int_fast(&mut self, mask: i32) -> i32 {
        let result = (self.current_seed & mask as i64) as i32;
        self.current_seed = self.current_seed.wrapping_mul(LCG_A).wrapping_add(LCG_C);
        result
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Contribution2 {
    dx: f64,
    dy: f64,
    xsb: i32,
    ysb: i32,
}

const WARP_UPGRADE_VECTORS_2D: [f64; 384] = [
    0.9238795325112866f64,
    0.3826834323650898f64,
    4.97524354451166f64,
    2.060813352245919f64,
    -4.975243544511659f64,
    -2.060813352245919f64,
    0.7071067811865476f64,
    0.7071067811865476f64,
    3.807886552931954f64,
    3.807886552931954f64,
    3.8078865529319543f64,
    -3.8078865529319543f64,
    1.0f64,
    0.0f64,
    4.975243544511659f64,
    2.0608133522459187f64,
    4.975243544511659f64,
    -2.0608133522459187f64,
    0.3826834323650897f64,
    0.9238795325112867f64,
    0.0f64,
    5.385164807134505f64,
    5.385164807134505f64,
    0.0f64,
    1.0f64,
    0.0f64,
    4.975243544511659f64,
    2.0608133522459187f64,
    -4.975243544511659f64,
    2.0608133522459187f64,
    0.9238795325112867f64,
    -0.3826834323650897f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    0.9238795325112866f64,
    0.3826834323650898f64,
    4.975243544511659f64,
    2.060813352245919f64,
    4.97524354451166f64,
    2.060813352245919f64,
    0.7071067811865476f64,
    0.7071067811865476f64,
    3.8078865529319543f64,
    -3.8078865529319543f64,
    3.807886552931954f64,
    3.807886552931954f64,
    0.7071067811865476f64,
    0.7071067811865476f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -3.8078865529319543f64,
    3.8078865529319543f64,
    0.3826834323650898f64,
    0.9238795325112866f64,
    2.060813352245919f64,
    4.97524354451166f64,
    2.060813352245919f64,
    4.975243544511659f64,
    -0.3826834323650897f64,
    0.9238795325112867f64,
    -5.385164807134505f64,
    0.0f64,
    0.0f64,
    5.385164807134505f64,
    0.0f64,
    1.0f64,
    -2.0608133522459187f64,
    4.975243544511659f64,
    2.0608133522459187f64,
    4.975243544511659f64,
    0.9238795325112867f64,
    0.3826834323650897f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    0.0f64,
    1.0f64,
    2.0608133522459187f64,
    -4.975243544511659f64,
    2.0608133522459187f64,
    4.975243544511659f64,
    0.7071067811865476f64,
    0.7071067811865476f64,
    -3.8078865529319543f64,
    3.8078865529319543f64,
    3.807886552931954f64,
    3.807886552931954f64,
    0.3826834323650898f64,
    0.9238795325112866f64,
    -2.060813352245919f64,
    -4.975243544511659f64,
    2.060813352245919f64,
    4.97524354451166f64,
    -1.0f64,
    0.0f64,
    4.975243544511659f64,
    -2.0608133522459187f64,
    4.975243544511659f64,
    2.0608133522459187f64,
    -0.3826834323650897f64,
    0.9238795325112867f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    -0.9238795325112866f64,
    0.3826834323650898f64,
    4.975243544511659f64,
    -2.060813352245919f64,
    -4.97524354451166f64,
    2.060813352245919f64,
    -0.7071067811865476f64,
    0.7071067811865476f64,
    3.8078865529319543f64,
    3.8078865529319543f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    -0.9238795325112866f64,
    0.3826834323650898f64,
    4.97524354451166f64,
    -2.060813352245919f64,
    4.975243544511659f64,
    -2.060813352245919f64,
    -0.7071067811865476f64,
    0.7071067811865476f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    -3.8078865529319543f64,
    -3.8078865529319543f64,
    -1.0f64,
    0.0f64,
    4.975243544511659f64,
    -2.0608133522459187f64,
    -4.975243544511659f64,
    -2.0608133522459187f64,
    -0.9238795325112867f64,
    -0.3826834323650897f64,
    5.385164807134505f64,
    0.0f64,
    0.0f64,
    -5.385164807134505f64,
    0.3826834323650897f64,
    0.9238795325112867f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    0.0f64,
    1.0f64,
    2.0608133522459187f64,
    4.975243544511659f64,
    -2.0608133522459187f64,
    4.975243544511659f64,
    -0.7071067811865476f64,
    0.7071067811865476f64,
    -3.8078865529319543f64,
    -3.8078865529319543f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    -0.3826834323650898f64,
    0.9238795325112866f64,
    -2.060813352245919f64,
    4.975243544511659f64,
    -2.060813352245919f64,
    4.97524354451166f64,
    -0.7071067811865476f64,
    0.7071067811865476f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    3.8078865529319543f64,
    3.8078865529319543f64,
    -0.3826834323650898f64,
    0.9238795325112866f64,
    2.060813352245919f64,
    -4.97524354451166f64,
    -2.060813352245919f64,
    4.975243544511659f64,
    -0.9238795325112867f64,
    0.3826834323650897f64,
    0.0f64,
    -5.385164807134505f64,
    -5.385164807134505f64,
    0.0f64,
    0.0f64,
    1.0f64,
    -2.0608133522459187f64,
    -4.975243544511659f64,
    -2.0608133522459187f64,
    4.975243544511659f64,
    1.0f64,
    0.0f64,
    4.975243544511659f64,
    -2.0608133522459187f64,
    -4.975243544511659f64,
    -2.0608133522459187f64,
    0.9238795325112867f64,
    0.3826834323650897f64,
    5.385164807134505f64,
    0.0f64,
    0.0f64,
    -5.385164807134505f64,
    0.9238795325112866f64,
    -0.3826834323650898f64,
    4.97524354451166f64,
    -2.060813352245919f64,
    4.975243544511659f64,
    -2.060813352245919f64,
    0.7071067811865476f64,
    -0.7071067811865476f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    -3.8078865529319543f64,
    -3.8078865529319543f64,
    0.9238795325112866f64,
    -0.3826834323650898f64,
    4.975243544511659f64,
    -2.060813352245919f64,
    -4.97524354451166f64,
    2.060813352245919f64,
    0.7071067811865476f64,
    -0.7071067811865476f64,
    3.8078865529319543f64,
    3.8078865529319543f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    1.0f64,
    0.0f64,
    4.975243544511659f64,
    -2.0608133522459187f64,
    4.975243544511659f64,
    2.0608133522459187f64,
    0.3826834323650897f64,
    -0.9238795325112867f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    0.9238795325112867f64,
    -0.3826834323650897f64,
    0.0f64,
    -5.385164807134505f64,
    -5.385164807134505f64,
    0.0f64,
    0.0f64,
    -1.0f64,
    -2.0608133522459187f64,
    -4.975243544511659f64,
    -2.0608133522459187f64,
    4.975243544511659f64,
    0.7071067811865476f64,
    -0.7071067811865476f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    3.8078865529319543f64,
    3.8078865529319543f64,
    0.3826834323650898f64,
    -0.9238795325112866f64,
    2.060813352245919f64,
    -4.97524354451166f64,
    -2.060813352245919f64,
    4.975243544511659f64,
    0.7071067811865476f64,
    -0.7071067811865476f64,
    -3.8078865529319543f64,
    -3.8078865529319543f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    0.3826834323650898f64,
    -0.9238795325112866f64,
    -2.060813352245919f64,
    4.975243544511659f64,
    -2.060813352245919f64,
    4.97524354451166f64,
    -0.3826834323650897f64,
    -0.9238795325112867f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    0.0f64,
    -1.0f64,
    2.0608133522459187f64,
    4.975243544511659f64,
    -2.0608133522459187f64,
    4.975243544511659f64,
    -0.9238795325112866f64,
    -0.3826834323650898f64,
    4.975243544511659f64,
    2.060813352245919f64,
    4.97524354451166f64,
    2.060813352245919f64,
    -0.7071067811865476f64,
    -0.7071067811865476f64,
    3.8078865529319543f64,
    -3.8078865529319543f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -1.0f64,
    0.0f64,
    4.975243544511659f64,
    2.0608133522459187f64,
    -4.975243544511659f64,
    2.0608133522459187f64,
    -0.9238795325112867f64,
    0.3826834323650897f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    -1.0f64,
    0.0f64,
    4.975243544511659f64,
    2.0608133522459187f64,
    4.975243544511659f64,
    -2.0608133522459187f64,
    -0.3826834323650897f64,
    -0.9238795325112867f64,
    0.0f64,
    5.385164807134505f64,
    5.385164807134505f64,
    0.0f64,
    -0.9238795325112866f64,
    -0.3826834323650898f64,
    4.97524354451166f64,
    2.060813352245919f64,
    -4.975243544511659f64,
    -2.060813352245919f64,
    -0.7071067811865476f64,
    -0.7071067811865476f64,
    3.807886552931954f64,
    3.807886552931954f64,
    3.8078865529319543f64,
    -3.8078865529319543f64,
    -0.7071067811865476f64,
    -0.7071067811865476f64,
    -3.8078865529319543f64,
    3.8078865529319543f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -0.3826834323650898f64,
    -0.9238795325112866f64,
    -2.060813352245919f64,
    -4.975243544511659f64,
    2.060813352245919f64,
    4.97524354451166f64,
    -0.9238795325112867f64,
    -0.3826834323650897f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -3.807886552931954f64,
    3.807886552931954f64,
    0.0f64,
    -1.0f64,
    2.0608133522459187f64,
    -4.975243544511659f64,
    2.0608133522459187f64,
    4.975243544511659f64,
    0.3826834323650897f64,
    -0.9238795325112867f64,
    -5.385164807134505f64,
    0.0f64,
    0.0f64,
    5.385164807134505f64,
    0.0f64,
    -1.0f64,
    -2.0608133522459187f64,
    4.975243544511659f64,
    2.0608133522459187f64,
    4.975243544511659f64,
    -0.7071067811865476f64,
    -0.7071067811865476f64,
    3.807886552931954f64,
    3.807886552931954f64,
    -3.8078865529319543f64,
    3.8078865529319543f64,
    -0.3826834323650898f64,
    -0.9238795325112866f64,
    2.060813352245919f64,
    4.97524354451166f64,
    2.060813352245919f64,
    4.975243544511659f64,
];

const GRADIENTS_2D: [f64; 16] = [
    5.0, 2.0, 2.0, 5.0, -5.0, 2.0, -2.0, 5.0, 5.0, -2.0, 2.0, -5.0, -5.0, -2.0, -2.0, -5.0,
];

const GRADIENTS_3D: [f64; 72] = [
    -11.0, 4.0, 4.0, -4.0, 11.0, 4.0, -4.0, 4.0, 11.0, 11.0, 4.0, 4.0,
    4.0, 11.0, 4.0, 4.0, 4.0, 11.0, -11.0, -4.0, 4.0, -4.0, -11.0, 4.0,
    -4.0, -4.0, 11.0, 11.0, -4.0, 4.0, 4.0, -11.0, 4.0, 4.0, -4.0, 11.0,
    -11.0, 4.0, -4.0, -4.0, 11.0, -4.0, -4.0, 4.0, -11.0, 11.0, 4.0, -4.0,
    4.0, 11.0, -4.0, 4.0, 4.0, -11.0, -11.0, -4.0, -4.0, -4.0, -11.0, -4.0,
    -4.0, -4.0, -11.0, 11.0, -4.0, -4.0, 4.0, -11.0, -4.0, 4.0, -4.0, -11.0,
];

const BASE_3D: [&[i32]; 3] = [
    &[0, 0, 0, 0, 1, 1, 0, 0, 1, 0, 1, 0, 1, 0, 0, 1],
    &[2, 1, 1, 0, 2, 1, 0, 1, 2, 0, 1, 1, 3, 1, 1, 1],
    &[1, 1, 0, 0, 1, 0, 1, 0, 1, 0, 0, 1, 2, 1, 1, 0, 2, 1, 0, 1, 2, 0, 1, 1],
];

const P3D: [i32; 216] = [
    0, 0, 1, -1, 0, 0, 1, 0, -1, 0, 0, -1, 1, 0, 0, 0,
    1, -1, 0, 0, -1, 0, 1, 0, 0, -1, 1, 0, 2, 1, 1, 0,
    1, 1, 1, -1, 0, 2, 1, 0, 1, 1, 1, -1, 1, 0, 2, 0,
    1, 1, 1, -1, 1, 1, 1, 3, 2, 1, 0, 3, 1, 2, 0, 1,
    3, 2, 0, 1, 3, 1, 0, 2, 1, 3, 0, 2, 1, 3, 0, 1,
    2, 1, 1, 1, 0, 0, 2, 2, 0, 0, 1, 1, 0, 1, 0, 2,
    0, 2, 0, 1, 1, 0, 0, 1, 2, 0, 0, 2, 2, 0, 0, 0,
    0, 1, 1, -1, 1, 2, 0, 0, 0, 0, 1, -1, 1, 1, 2, 0,
    0, 0, 0, 1, 1, 1, -1, 2, 3, 1, 1, 1, 2, 0, 0, 2,
    2, 3, 1, 1, 1, 2, 2, 0, 0, 2, 3, 1, 1, 1, 2, 0,
    2, 0, 2, 1, 1, -1, 1, 2, 0, 0, 2, 2, 1, 1, -1, 1,
    2, 2, 0, 0, 2, 1, -1, 1, 1, 2, 0, 0, 2, 2, 1, -1,
    1, 1, 2, 0, 2, 0, 2, 1, 1, 1, -1, 2, 2, 0, 0, 2,
    1, 1, 1, -1, 2, 0, 2, 0,
];

const LOOKUP_PAIRS_3D: [usize; 144] = [
    0, 2, 1, 1, 2, 2, 5, 1, 6, 0, 7, 0, 32, 2, 34, 2,
    129, 1, 133, 1, 160, 5, 161, 5, 518, 0, 519, 0, 546, 4, 550, 4,
    645, 3, 647, 3, 672, 5, 673, 5, 674, 4, 677, 3, 678, 4, 679, 3,
    680, 13, 681, 13, 682, 12, 685, 14, 686, 12, 687, 14, 712, 20, 714, 18,
    809, 21, 813, 23, 840, 20, 841, 21, 1198, 19, 1199, 22, 1226, 18, 1230, 19,
    1325, 23, 1327, 22, 1352, 15, 1353, 17, 1354, 15, 1357, 17, 1358, 16, 1359, 16,
    1360, 11, 1361, 10, 1362, 11, 1365, 10, 1366, 9, 1367, 9, 1392, 11, 1394, 11,
    1489, 10, 1493, 10, 1520, 8, 1521, 8, 1878, 9, 1879, 9, 1906, 7, 1910, 7,
    2005, 6, 2007, 6, 2032, 8, 2033, 8, 2034, 7, 2037, 6, 2038, 7, 2039, 6,
];

#[derive(Debug, Clone, Copy, Default)]
struct Contribution3 {
    dx: f64,
    dy: f64,
    dz: f64,
    xsb: i32,
    ysb: i32,
    zsb: i32,
}

#[derive(Debug, Clone, Copy)]
struct Lookup3D {
    contributions: [Contribution3; 8],
    len: usize,
}

static LOOKUP_3D: OnceLock<Box<[Lookup3D]>> = OnceLock::new();

fn lookup_3d() -> &'static [Lookup3D] {
    LOOKUP_3D.get_or_init(|| {
        let mut contributions: Vec<([Contribution3; 8], usize)> = Vec::with_capacity(24);
        for i in (0..P3D.len()).step_by(9) {
            let base_set = BASE_3D[P3D[i] as usize];
            let mut chain = [Contribution3::default(); 8];
            let mut len = 0;
            for k in (0..base_set.len()).step_by(4) {
                let multiplier = base_set[k] as f64;
                let xsb = base_set[k + 1];
                let ysb = base_set[k + 2];
                let zsb = base_set[k + 3];
                chain[len] = Contribution3 {
                    dx: -(xsb as f64) - multiplier * (1.0 / 3.0),
                    dy: -(ysb as f64) - multiplier * (1.0 / 3.0),
                    dz: -(zsb as f64) - multiplier * (1.0 / 3.0),
                    xsb,
                    ysb,
                    zsb,
                };
                len += 1;
            }
            for extra in 0..2 {
                let base = i + 1 + extra * 4;
                let multiplier = P3D[base] as f64;
                let xsb = P3D[base + 1];
                let ysb = P3D[base + 2];
                let zsb = P3D[base + 3];
                chain[len] = Contribution3 {
                    dx: -(xsb as f64) - multiplier * (1.0 / 3.0),
                    dy: -(ysb as f64) - multiplier * (1.0 / 3.0),
                    dz: -(zsb as f64) - multiplier * (1.0 / 3.0),
                    xsb,
                    ysb,
                    zsb,
                };
                len += 1;
            }
            contributions.push((chain, len));
        }
        let mut lookup = vec![
            Lookup3D {
                contributions: [Contribution3::default(); 8],
                len: 0,
            };
            2048
        ];
        for pair in LOOKUP_PAIRS_3D.chunks_exact(2) {
            let (chain, len) = contributions[pair[1]];
            lookup[pair[0]] = Lookup3D {
                contributions: chain,
                len,
            };
        }
        lookup.into_boxed_slice()
    })
}

/// Port of `SimplexNoiseOctave` (KdotJPG OpenSimplex), 2D and 3D.
#[derive(Debug, Clone)]
pub struct SimplexNoiseOctave {
    perm: [u8; 256],
    perm2d: [u8; 256],
    perm3d: [u8; 256],
    lookup2d: [[Contribution2; 4]; 64],
}

impl SimplexNoiseOctave {
    pub fn new(seed: i64) -> Self {
        let mut seed = seed;
        seed = seed.wrapping_mul(LCG_A).wrapping_add(LCG_C);
        seed = seed.wrapping_mul(LCG_A).wrapping_add(LCG_C);
        seed = seed.wrapping_mul(LCG_A).wrapping_add(LCG_C);

        let mut source = [0u8; 256];
        for (i, value) in source.iter_mut().enumerate() {
            *value = i as u8;
        }
        let mut perm = [0u8; 256];
        let mut perm2d = [0u8; 256];
        let mut perm3d = [0u8; 256];
        for i2 in (0..256).rev() {
            seed = seed.wrapping_mul(LCG_A).wrapping_add(LCG_C);
            let mut r = ((seed.wrapping_add(31)) % (i2 as i64 + 1)) as i32;
            if r < 0 {
                r += i2 as i32 + 1;
            }
            perm[i2] = source[r as usize];
            perm2d[i2] = perm[i2] & 0xE;
            perm3d[i2] = (perm[i2] % 24) * 3;
            source[r as usize] = source[i2];
        }

        let base2d: [[i32; 9]; 2] = [[1, 1, 0, 1, 0, 1, 0, 0, 0], [1, 1, 0, 1, 0, 1, 2, 1, 1]];
        let p2d: [i32; 24] = [
            0, 0, 1, -1, 0, 0, -1, 1, 0, 2, 1, 1, 1, 2, 2, 0, 1, 2, 0, 2, 1, 0, 0, 0,
        ];
        let lookup_pairs: [usize; 24] = [
            0, 1, 1, 0, 4, 1, 17, 0, 20, 2, 21, 2, 22, 5, 23, 5, 26, 4, 39, 3, 42, 4, 43, 3,
        ];

        let mut contributions = Vec::with_capacity(6);
        for i in (0..p2d.len()).step_by(4) {
            let base_set = base2d[p2d[i] as usize];
            let mut chain = [Contribution2::default(); 4];
            for k in 0..3 {
                let multiplier = base_set[k * 3] as f64;
                let xsb = base_set[k * 3 + 1];
                let ysb = base_set[k * 3 + 2];
                chain[k] = Contribution2 {
                    dx: -(xsb as f64) - multiplier * 0.366025403784439,
                    dy: -(ysb as f64) - multiplier * 0.366025403784439,
                    xsb,
                    ysb,
                };
            }
            let multiplier = p2d[i + 1] as f64;
            let xsb = p2d[i + 2];
            let ysb = p2d[i + 3];
            chain[3] = Contribution2 {
                dx: -(xsb as f64) - multiplier * 0.366025403784439,
                dy: -(ysb as f64) - multiplier * 0.366025403784439,
                xsb,
                ysb,
            };
            contributions.push(chain);
        }

        let mut lookup2d = [[Contribution2::default(); 4]; 64];
        for pair in lookup_pairs.chunks_exact(2) {
            let hash = pair[0];
            let group = pair[1];
            lookup2d[hash] = contributions[group];
        }

        Self {
            perm,
            perm2d,
            perm3d,
            lookup2d,
        }
    }

    pub fn evaluate(&self, x: f64, y: f64) -> f64 {
        let stretch_offset = (x + y) * -0.211324865405187;
        let stretched_x = x + stretch_offset;
        let stretched_y = y + stretch_offset;
        let xsb = stretched_x.floor() as i32;
        let ysb = stretched_y.floor() as i32;
        let squish_offset = (xsb + ysb) as f64 * 0.366025403784439;
        let dx0 = x - (xsb as f64 + squish_offset);
        let dy0 = y - (ysb as f64 + squish_offset);
        let xins = stretched_x - xsb as f64;
        let yins = stretched_y - ysb as f64;
        let in_sum = xins + yins;
        let hash = ((xins - yins + 1.0) as u32)
            | ((in_sum as u32) << 1)
            | (((in_sum + yins) as u32) << 2)
            | (((in_sum + xins) as u32) << 4);
        let chain = &self.lookup2d[hash as usize];

        let mut value = 0.0;
        for c in chain {
            let dx1 = dx0 + c.dx;
            let dy1 = dy0 + c.dy;
            let mut attn = 2.0 - dx1 * dx1 - dy1 * dy1;
            if attn > 0.0 {
                let px = xsb + c.xsb;
                let py = ysb + c.ysb;
                let p_idx = ((px & 0xFF) as usize) & 0xFF;
                let idx = ((self.perm[p_idx] as i32 + py) & 0xFF) as usize;
                let g = self.perm2d[idx] as usize;
                let value_part = GRADIENTS_2D[g] * dx1 + GRADIENTS_2D[g + 1] * dy1;
                attn *= attn;
                value += attn * attn * value_part;
            }
        }
        value * (1.0 / 47.0)
    }

    pub fn evaluate_3d(&self, x: f64, y: f64, z: f64) -> f64 {
        let stretch_offset = (x + y + z) * (-1.0 / 6.0);
        let stretched_x = x + stretch_offset;
        let stretched_y = y + stretch_offset;
        let stretched_z = z + stretch_offset;
        let xsb = stretched_x.floor() as i32;
        let ysb = stretched_y.floor() as i32;
        let zsb = stretched_z.floor() as i32;
        let squish_offset = (xsb + ysb + zsb) as f64 * (1.0 / 3.0);
        let dx0 = x - (xsb as f64 + squish_offset);
        let dy0 = y - (ysb as f64 + squish_offset);
        let dz0 = z - (zsb as f64 + squish_offset);
        let xins = stretched_x - xsb as f64;
        let yins = stretched_y - ysb as f64;
        let zins = stretched_z - zsb as f64;
        let in_sum = xins + yins + zins;
        let hash = ((yins - zins + 1.0) as i32)
            | (((xins - yins + 1.0) as i32) << 1)
            | (((xins - zins + 1.0) as i32) << 2)
            | ((in_sum as i32) << 3)
            | (((in_sum + zins) as i32) << 5)
            | (((in_sum + yins) as i32) << 7)
            | (((in_sum + xins) as i32) << 9);
        let lookup = lookup_3d();
        let entry = &lookup[hash.clamp(0, lookup.len() as i32 - 1) as usize];

        let mut value = 0.0;
        for c in &entry.contributions[..entry.len] {
            let dx1 = dx0 + c.dx;
            let dy1 = dy0 + c.dy;
            let dz1 = dz0 + c.dz;
            let mut attn = 2.0 - dx1 * dx1 - dy1 * dy1 - dz1 * dz1;
            if attn > 0.0 {
                let px = xsb + c.xsb;
                let py = ysb + c.ysb;
                let pz = zsb + c.zsb;
                let pi = ((self.perm[(px & 0xFF) as usize] as i32 + py) & 0xFF) as usize;
                let pj = ((self.perm[pi] as i32 + pz) & 0xFF) as usize;
                let g = self.perm3d[pj] as usize;
                let value_part =
                    GRADIENTS_3D[g] * dx1 + GRADIENTS_3D[g + 1] * dy1 + GRADIENTS_3D[g + 2] * dz1;
                attn *= attn;
                value += attn * attn * value_part;
            }
        }
        value * (1.0 / 103.0)
    }

    pub fn evaluate_fair_warp_vector(
        original_warp_x: &SimplexNoiseOctave,
        original_warp_z: &SimplexNoiseOctave,
        x: f64,
        y: f64,
    ) -> (f64, f64) {
        let stretch_offset = (x + y) * -0.211324865405187;
        let xs = x + stretch_offset;
        let ys = y + stretch_offset;
        let xsb = xs.floor() as i32;
        let ysb = ys.floor() as i32;
        let xins = xs - xsb as f64;
        let yins = ys - ysb as f64;
        let squish_offset = (xsb + ysb) as f64 * 0.366025403784439;
        let dx0 = x - (xsb as f64 + squish_offset);
        let dy0 = y - (ysb as f64 + squish_offset);
        let in_sum = xins + yins;
        let hash = ((xins - yins + 1.0) as u32)
            | ((in_sum as u32) << 1)
            | (((in_sum + yins) as u32) << 2)
            | (((in_sum + xins) as u32) << 4);
        let chain = &original_warp_x.lookup2d[hash as usize];
        let mut dist_x = 0.0;
        let mut dist_y = 0.0;
        for c in chain {
            let dx1 = dx0 + c.dx;
            let dy1 = dy0 + c.dy;
            let mut attn = 2.0 - dx1 * dx1 - dy1 * dy1;
            if attn > 0.0 {
                let px = xsb + c.xsb;
                let py = ysb + c.ysb;
                let idx_x =
                    ((original_warp_x.perm[(px & 0xFF) as usize] as i32 + py) & 0xFF) as usize;
                let idx_z =
                    ((original_warp_z.perm[(px & 0xFF) as usize] as i32 + py) & 0xFF) as usize;
                let b = original_warp_x.perm2d[idx_x] as usize;
                let j = original_warp_z.perm2d[idx_z] as usize;
                let k = (b * 8 + j) * 3;
                let rx = WARP_UPGRADE_VECTORS_2D[k];
                let ry = WARP_UPGRADE_VECTORS_2D[k + 1];
                let value_part_a =
                    WARP_UPGRADE_VECTORS_2D[k + 2] * dx1 + WARP_UPGRADE_VECTORS_2D[k + 3] * dy1;
                let value_part_b =
                    WARP_UPGRADE_VECTORS_2D[k + 4] * dx1 + WARP_UPGRADE_VECTORS_2D[k + 5] * dy1;
                attn *= attn;
                attn *= attn;
                dist_x += attn * (value_part_a * rx + value_part_b * ry);
                dist_y += attn * (value_part_a * ry - value_part_b * rx);
            }
        }
        (dist_x * 0.020435461373899677, dist_y * 0.020435461373899677)
    }
}

#[derive(Debug, Clone)]
pub struct SimplexNoise {
    pub octaves: Vec<SimplexNoiseOctave>,
    pub amplitudes: Vec<f64>,
    pub frequencies: Vec<f64>,
}

impl SimplexNoise {
    pub fn new(amplitudes: Vec<f64>, frequencies: Vec<f64>, seed: i64) -> Self {
        let octaves = (0..amplitudes.len())
            .map(|i| SimplexNoiseOctave::new(seed.wrapping_mul(65599).wrapping_add(i as i64)))
            .collect();
        Self {
            octaves,
            amplitudes,
            frequencies,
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

    pub fn noise(&self, x: f64, y: f64) -> f64 {
        let mut value = 0.0;
        for i in 0..self.amplitudes.len() {
            value += self.octaves[i].evaluate(x * self.frequencies[i], y * self.frequencies[i])
                * self.amplitudes[i];
        }
        value
    }

    pub fn noise_thresholded(&self, x: f64, y: f64, thresholds: &[f64]) -> f64 {
        let mut value = 0.0;
        for i in 0..self.amplitudes.len() {
            let val = self.octaves[i].evaluate(x * self.frequencies[i], y * self.frequencies[i])
                * self.amplitudes[i];
            value += if val > 0.0 {
                (val - thresholds[i]).max(0.0)
            } else {
                (val + thresholds[i]).min(0.0)
            };
        }
        value
    }

    pub fn noise_3d(&self, x: f64, y: f64, z: f64) -> f64 {
        let mut value = 0.0;
        for i in 0..self.amplitudes.len() {
            value += self.octaves[i].evaluate_3d(
                x * self.frequencies[i],
                y * self.frequencies[i],
                z * self.frequencies[i],
            ) * self.amplitudes[i];
        }
        value
    }

    pub fn noise_fair_warp_vector(&self, other: &Self, x: f64, y: f64) -> (f64, f64) {
        let mut dist_x = 0.0;
        let mut dist_y = 0.0;
        for i in 0..self.amplitudes.len() {
            let freq = self.frequencies[i];
            let (dx, dy) = SimplexNoiseOctave::evaluate_fair_warp_vector(
                &self.octaves[i],
                &other.octaves[i],
                x * freq,
                y * freq,
            );
            dist_x += dx * self.amplitudes[i];
            dist_y += dy * self.amplitudes[i];
        }
        (dist_x, dist_y)
    }
}

/// Port of `NormalizedSimplexNoise` (2D subset).
#[derive(Debug, Clone)]
pub struct NormalizedSimplexNoise {
    pub octaves: Vec<SimplexNoiseOctave>,
    pub frequencies: Vec<f64>,
    pub input_amplitudes: Vec<f64>,
    pub scaled_amplitudes2d: Vec<f64>,
}

impl NormalizedSimplexNoise {
    pub fn new(input_amplitudes: Vec<f64>, frequencies: Vec<f64>, seed: i64) -> Self {
        let octaves = (0..input_amplitudes.len())
            .map(|i| SimplexNoiseOctave::new(seed.wrapping_mul(65599).wrapping_add(i as i64)))
            .collect();
        let mut normalization = 0.0;
        for (i, amplitude) in input_amplitudes.iter().enumerate() {
            normalization += *amplitude * 0.73f64.powi(i as i32 + 1);
        }
        let scaled_amplitudes2d = input_amplitudes
            .iter()
            .map(|amplitude| amplitude / normalization)
            .collect();
        Self {
            octaves,
            frequencies,
            input_amplitudes,
            scaled_amplitudes2d,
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

    pub fn noise(&self, x: f64, y: f64) -> f64 {
        let mut value = 0.0;
        for i in 0..self.scaled_amplitudes2d.len() {
            value += 1.2
                * self.octaves[i].evaluate(x * self.frequencies[i], y * self.frequencies[i])
                * self.scaled_amplitudes2d[i];
        }
        noise_value_curve(value)
    }

    pub fn noise_thresholded(&self, x: f64, y: f64, thresholds: &[f64]) -> f64 {
        let mut value = 0.0;
        for i in 0..self.scaled_amplitudes2d.len() {
            let val = self.octaves[i].evaluate(x * self.frequencies[i], y * self.frequencies[i])
                * self.scaled_amplitudes2d[i];
            value += 1.2
                * if val > 0.0 {
                    (val - thresholds[i]).max(0.0)
                } else {
                    (val + thresholds[i]).min(0.0)
                };
        }
        noise_value_curve(value)
    }
}

pub fn noise_value_curve(value: f64) -> f64 {
    value.tanh() * 0.5 + 0.5
}

pub fn apply_thresholding(value: f64, threshold: f64) -> f64 {
    if value > 0.0 {
        (value - threshold).max(0.0)
    } else {
        (value + threshold).min(0.0)
    }
}

/// The original `NormalizedSimplexNoise.NoiseValueCurveInverse` used by
/// `GenTerra` (not the newer fractal-noise curve).
pub fn normalized_noise_value_curve_inverse(value: f64) -> f64 {
    if value <= 0.0 {
        return f64::NEG_INFINITY;
    }
    if value >= 1.0 {
        return f64::INFINITY;
    }
    0.5 * (value / (1.0 - value)).ln()
}

pub fn positive_mod(value: i32, modulus: i32) -> i32 {
    let mut value = value % modulus;
    if value < 0 {
        value += modulus;
    }
    value
}

const SIN_BITS: u32 = 12;
const SIN_MASK: i32 = (1 << SIN_BITS) - 1;
const SIN_COUNT: usize = (SIN_MASK + 1) as usize;

fn fast_trig_tables() -> &'static ([f32; SIN_COUNT], [f32; SIN_COUNT]) {
    use std::sync::OnceLock;
    static TABLES: OnceLock<([f32; SIN_COUNT], [f32; SIN_COUNT])> = OnceLock::new();
    TABLES.get_or_init(|| {
        let rad_full = std::f32::consts::PI * 2.0f32;
        let mut sin_values = [0.0f32; SIN_COUNT];
        let mut cos_values = [0.0f32; SIN_COUNT];
        for i in 0..SIN_COUNT {
            // Vanilla evaluates `Math.Sin`/`Math.Cos` in double precision and
            // casts the result to float. Use the same rounding; `f32::sin`
            // can differ by one ULP and shifts cave/tunnel boundaries.
            let angle = ((i as f32 + 0.5f32) / SIN_COUNT as f32 * rad_full) as f64;
            sin_values[i] = angle.sin() as f32;
            cos_values[i] = angle.cos() as f32;
        }
        let deg_to_index = SIN_COUNT as f32 / 360.0f32;
        for j in (0..360).step_by(90) {
            let index = ((j as f32 * deg_to_index) as i32 & SIN_MASK) as usize;
            let angle = j as f64 * std::f64::consts::PI / 180.0;
            sin_values[index] = angle.sin() as f32;
            cos_values[index] = angle.cos() as f32;
        }
        (sin_values, cos_values)
    })
}

/// `GameMath.FastSin`.
pub fn fast_sin(rad: f32) -> f32 {
    let (sin_values, _) = fast_trig_tables();
    let rad_to_index = SIN_COUNT as f32 / (std::f32::consts::PI * 2.0f32);
    sin_values[((rad * rad_to_index) as i32 & SIN_MASK) as usize]
}

/// `GameMath.FastCos`.
pub fn fast_cos(rad: f32) -> f32 {
    let (_, cos_values) = fast_trig_tables();
    let rad_to_index = SIN_COUNT as f32 / (std::f32::consts::PI * 2.0f32);
    cos_values[((rad * rad_to_index) as i32 & SIN_MASK) as usize]
}

#[cfg(test)]
mod tests {
    use super::SimplexNoiseOctave;

    #[test]
    fn three_dimensional_octave_matches_vanilla_samples() {
        // Expected values generated by an independent Python port of
        // `SimplexNoiseOctave.Evaluate(x, y, z)` from the decompiled assembly.
        let samples = [
            (12345i64, -12.5f64, 7.25f64, 511.75f64, -0.10296051697218739f64),
            (
                12345,
                0.123456789,
                987.654321,
                -0.0001,
                0.3614942903263273,
            ),
            (
                1747390210,
                -12.5,
                7.25,
                511.75,
                -0.45330906626828515,
            ),
            (
                1747390210,
                0.123456789,
                987.654321,
                -0.0001,
                -0.216999068329109,
            ),
            (
                1921699228,
                0.123456789,
                987.654321,
                -0.0001,
                0.03980379561906278,
            ),
        ];
        for (seed, x, y, z, expected) in samples {
            let octave = SimplexNoiseOctave::new(seed);
            let actual = octave.evaluate_3d(x, y, z);
            assert!(
                (actual - expected).abs() < 1e-12,
                "seed {seed} ({x}, {y}, {z}): {actual} != {expected}"
            );
        }
    }

    #[test]
    fn three_dimensional_noise_stays_within_vanilla_bounds() {
        let noise = super::SimplexNoise::from_default_octaves(4, 1.0 / 150.0, 0.95, 42);
        for i in 0..512 {
            let x = i as f64 * 1.7;
            let z = (i * 13 % 977) as f64 * 0.31;
            let w = i as f64 * 0.07;
            let value = noise.noise_3d(x, z, w);
            // Raw multi-octave vanilla simplex is not normalized; the maximum
            // is the sum of amplitudes times the octave peak.
            assert!(value.abs() <= 4.0, "out of bounds: {value}");
        }
    }
}
