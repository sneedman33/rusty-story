//! `GameCalendar.GetDayLightStrength(x, z)` on the server, with
//! `SurvivalCoreSystem.GetSolarSphericalCoords` as the solar delegate.
//!
//! The server calendar never sets `SunsetMod` (only `ClientGameCalendar`
//! does), so it is 0 here exactly as on a vanilla server.

use super::sunlight_row::SUNLIGHT_ROW;

/// `SurvivalCoreSystem.EarthAxialTilt`.
const EARTH_AXIAL_TILT: f32 = 0.409_105_18;
/// `GameCalendar.MoonOrbitDays`.
const MOON_ORBIT_DAYS: i32 = 8;
/// `GameCalendar.MoonBrightnesByPhase`.
const MOON_BRIGHTNESS_BY_PHASE: [f32; 8] = [-0.1, 0.1, 0.2, 0.26, 0.33, 0.26, 0.2, 0.1];

fn modf(k: f32, n: f32) -> f32 {
    let k = k % n;
    if k < 0.0 {
        k + n
    } else {
        k
    }
}

fn modd(k: f64, n: f64) -> f64 {
    let k = k % n;
    if k < 0.0 {
        k + n
    } else {
        k
    }
}

/// Calendar inputs.
#[derive(Debug, Clone, Copy)]
pub struct CalendarState {
    pub total_days: f64,
    pub days_per_year: f64,
}

/// `SurvivalCoreSystem.GetSolarSphericalCoords` -> (zenith, azimuth).
fn solar_spherical_coords(latitude: f64, year_rel: f32, day_rel: f32) -> (f32, f32) {
    use std::f32::consts::PI;
    let lat = latitude * std::f64::consts::PI / 2.0;
    let hour_angle = PI * 2.0 * (day_rel - 0.5);
    let declination = (-EARTH_AXIAL_TILT) as f64 * ((PI * 2.0 * (year_rel + 0.027_397_26)) as f64).cos();
    let sin_lat = lat.sin();
    let cos_lat = lat.cos();
    let sin_decl = declination.sin();
    let cos_zenith = (sin_lat * sin_decl + cos_lat * (declination as f32).cos() as f64 * hour_angle.cos() as f64).clamp(-1.0, 1.0);
    let sin_zenith = (1.0 - cos_zenith * cos_zenith).sqrt();
    let mut azimuth = ((sin_lat * cos_zenith - sin_decl) / (cos_lat * sin_zenith + 1.000_000_011_686_097_4e-7))
        .clamp(-1.0, 1.0)
        .acos() as f32;
    let sign = if hour_angle > 0.0 {
        1.0
    } else if hour_angle < 0.0 {
        -1.0
    } else {
        0.0
    };
    azimuth = (PI + sign * azimuth) % (PI * 2.0);
    (PI * 2.0 - cos_zenith.acos() as f32, PI * 2.0 - azimuth)
}

/// `GetMoonAscensionDeclination` -> (RA, sinDelta).
fn moon_ascension_declination(total_days: f64, days_per_year: f64) -> (f64, f64) {
    let t = 1386.0 + (total_days - 3.0) / days_per_year;
    let l = modd(218.3164477 + 4812.6788123421 * t, 360.0);
    let m = modd(134.9634114 + 4771.988675605 * t, 360.0).to_radians();
    let f = modd(93.2720906 + 4832.020175273 * t, 360.0).to_radians();
    let d = (297.8501921 + 4452.671114034 * t).to_radians();
    let mut el = l + 6.289 * m.sin() - 1.274 * (m - 2.0 * d).sin() + 0.658 * (2.0 * d).sin();
    let b = 5.128 * f.sin() + 0.28 * (f + m).sin() - 0.28 * (f - m).sin();
    el = el.to_radians();
    let b = b.to_radians();
    let (cos_b, sin_b) = (b.cos(), b.sin());
    let cos_b_sin_l = cos_b * el.sin();
    let x = cos_b * el.cos();
    let y = 0.9174771 * cos_b_sin_l - 0.3977885 * sin_b;
    let sin_delta = 0.3977885 * cos_b_sin_l + 0.9174771 * sin_b;
    (y.atan2(x), sin_delta)
}

/// `GetSunAscension`.
fn sun_ascension(total_days: f64, days_per_year: f64) -> f64 {
    let year_rel = modd(total_days, days_per_year) / days_per_year;
    let day_rel = modd(total_days, 1.0);
    (modd(total_days - year_rel, 1.0) - (day_rel - 0.5)) * 6.283_185_482_025_146_5
}

/// `GetMoonPhase(totalDays)` (`moonPhaseCached`).
fn moon_phase(cal: CalendarState) -> f64 {
    let ra_sun = sun_ascension(cal.total_days, cal.days_per_year);
    let (ra, _) = moon_ascension_declination(cal.total_days, cal.days_per_year);
    let rel = modf(((ra - ra_sun) as f32) / (std::f32::consts::PI * 2.0), 1.0);
    ((rel * MOON_ORBIT_DAYS as f32) as f64 + 0.5) % MOON_ORBIT_DAYS as f64
}

/// `MoonPhaseBrightness`.
fn moon_phase_brightness(cal: CalendarState) -> f32 {
    let ph = moon_phase(cal);
    let l = ph as f32 - (ph as i32) as f32;
    let a = MOON_BRIGHTNESS_BY_PHASE[(ph as i32).rem_euclid(MOON_ORBIT_DAYS) as usize];
    let b = MOON_BRIGHTNESS_BY_PHASE[((ph + 1.0) as i32 % MOON_ORBIT_DAYS) as usize];
    a * (1.0 - l) + b * l
}

/// `GetMoonPosition(posZ)` using the per-tick moon cache.
fn moon_position(cal: CalendarState, latitude: f64) -> (f32, f32, f32) {
    let (ra, sin_delta) = moon_ascension_declination(cal.total_days, cal.days_per_year);
    let tau = modd(cal.total_days - modd(cal.total_days, cal.days_per_year) / cal.days_per_year, 1.0)
        * 6.283_185_482_025_146_5
        - ra;
    let cos_delta = (1.0 - sin_delta * sin_delta).sqrt();
    let lat = latitude * 1.570_796_370_506_286_6;
    let (sin_lat, cos_lat) = (lat.sin(), lat.cos());
    let cos_tau = tau.cos();
    let sinh = sin_lat * sin_delta + cos_lat * cos_delta * cos_tau;
    let az = -(tau.sin()).atan2(sin_lat * cos_tau - cos_lat * sin_delta / cos_delta);
    let cosh = (1.0 - sinh * sinh).sqrt();
    ((cosh * az.sin()) as f32, sinh as f32, (cosh * az.cos()) as f32)
}

/// `getSunlightPixelRel(relx, 0.01f)` -> (R + G + B) / 3 / 255.
fn sunlight_pixel_brightness(relx: f32) -> f32 {
    let w = SUNLIGHT_ROW.len();
    let fx = ((w - 1) as f32).min(relx * w as f32);
    let x = fx as usize;
    let lx = fx - x as f32;
    let c1 = SUNLIGHT_ROW[x];
    let c2 = SUNLIGHT_ROW[(x + 1).min(w - 1)];
    // `GameMath.LerpRgbaColor` per channel.
    let lerp = |shift: u32| {
        let a = ((c1 >> shift) & 0xff) as f32;
        let b = ((c2 >> shift) & 0xff) as f32;
        (a + (b - a) * lx) as i32
    };
    (lerp(16) + lerp(8) + lerp(0)) as f32 / 3.0 / 255.0
}

/// `GameCalendar.GetDayLightStrength(x, z)`.
pub fn day_light_strength(cal: CalendarState, latitude: f64) -> f32 {
    let year_rel = (modd(cal.total_days, cal.days_per_year) / cal.days_per_year) as f32;
    let day_rel = modd(cal.total_days, 1.0) as f32;
    let (theta, phi) = solar_spherical_coords(latitude, year_rel, day_rel);
    let sin_theta = theta.sin();
    let sun = (sin_theta * phi.sin(), theta.cos(), sin_theta * phi.cos());
    let moon = moon_position(cal, latitude);
    let moon_phase_brightness = moon_phase_brightness(cal);
    let mut sun_intensity = ((sun.1 * 1.4 + 0.2).clamp(-1.0, 1.0) + 1.0) / 2.0;
    let moon_y = moon.1;
    let mut moon_bright = (moon_phase_brightness * (0.66 + 0.33 * moon_y)).clamp(-0.2, moon_phase_brightness);
    let dot = sun.0 * moon.0 + sun.1 * moon.1 + sun.2 * moon.2;
    let eclipse = ((dot - 0.99955) * 2500.0).clamp(0.0, sun_intensity * 0.6);
    sun_intensity = (sun_intensity - eclipse).max(0.0);
    moon_bright = (moon_bright - eclipse).max(0.0);
    let val = moon_bright * (moon_y * 20.0).clamp(0.0, 1.0);
    let sun_extra = ((sun.1 - 0.4) / 7.5).max(0.0);
    // `SunsetMod` is 0 on the server.
    let col = sunlight_pixel_brightness(sun_intensity.clamp(0.0, 1.0));
    val.max(col + sun_extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noon_is_bright_and_midnight_is_dark() {
        let cal = |hour: f64| CalendarState {
            total_days: 100.0 + hour / 24.0,
            days_per_year: 108.0,
        };
        let noon = day_light_strength(cal(12.0), 0.5);
        let midnight = day_light_strength(cal(0.0), 0.5);
        assert!(noon > 0.9, "noon {noon}");
        assert!(midnight < 0.35, "midnight {midnight}");
    }
}

#[cfg(test)]
mod curve {
    #[test]
    #[ignore]
    fn print_curve() {
        for h in 0..24 {
            let v = super::day_light_strength(
                super::CalendarState { total_days: 100.0 + h as f64 / 24.0, days_per_year: 108.0 },
                0.5,
            );
            eprintln!("{h:02}h {v:.3}");
        }
    }
}
