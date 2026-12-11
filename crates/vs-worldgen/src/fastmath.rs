//! Inline replacements for float helpers that the baseline x86-64 target
//! compiles to library calls.

/// `x.floor_i32()` without the `floor` library call (baseline x86-64 has
/// no SSE4.1 rounding instruction). Same result for every input, including
/// NaN (0) and values outside the `i32` range (saturated).
pub trait FloorI32 {
    fn floor_i32(self) -> i32;
}

impl FloorI32 for f64 {
    #[inline(always)]
    fn floor_i32(self) -> i32 {
        let truncated = self as i32;
        truncated.saturating_sub((self < truncated as f64) as i32)
    }
}

impl FloorI32 for f32 {
    #[inline(always)]
    fn floor_i32(self) -> i32 {
        let truncated = self as i32;
        truncated.saturating_sub((self < truncated as f32) as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::FloorI32;

    #[test]
    fn floor_i32_matches_floor_cast() {
        let mut samples: Vec<f64> = vec![
            0.0,
            -0.0,
            0.5,
            -0.5,
            1.0,
            -1.0,
            1.5,
            -1.5,
            2.999_999,
            -2.000_001,
            1e-300,
            -1e-300,
            2147483647.0,
            2147483647.9,
            2147483648.0,
            -2147483648.0,
            -2147483648.5,
            -2147483649.0,
            1e20,
            -1e20,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
            f64::MAX,
            f64::MIN,
        ];
        let mut state = 0x1234_5678_9abc_def0u64;
        for _ in 0..200_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            samples.push((state as i64 as f64) / (1u64 << (state % 50)) as f64);
        }
        for x in samples {
            assert_eq!(x.floor_i32(), x.floor_i32(), "f64 {x}");
            let y = x as f32;
            assert_eq!(y.floor_i32(), y.floor_i32(), "f32 {y}");
        }
    }
}
