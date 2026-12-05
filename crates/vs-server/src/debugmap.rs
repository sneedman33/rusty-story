//! Vanilla `NoiseBase.DebugDrawBitmap` and `GameMath.BiLerpColorMap` for the
//! `/wgen` debug map commands. Vanilla saves `map-<name>.png` into the
//! server's working directory through SkiaSharp; this writes the same pixels
//! as an uncompressed (stored-deflate) 8-bit RGB PNG.

use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Vanilla `DebugDrawMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawMode {
    Rgb,
    FirstByteGrayscale,
    LandformRgb,
    ProvinceRgb,
}

/// `GeologicProvinceVariant.ColorInt` (`int.Parse(hexcolor, HexNumber)`) in
/// `NoiseGeoProvince.provinces.Variants` order.
pub fn province_colors() -> &'static [i32] {
    static COLORS: OnceLock<Vec<i32>> = OnceLock::new();
    COLORS.get_or_init(|| {
        let file: serde_json::Value = serde_json::from_str(include_str!(
            "../../vs-worldgen/data/geologicprovinces.json"
        ))
        .unwrap_or_default();
        file.get("variants")
            .and_then(|variants| variants.as_array())
            .map(|variants| {
                variants
                    .iter()
                    .map(|variant| {
                        variant
                            .get("hexcolor")
                            .and_then(|value| value.as_str())
                            .and_then(|hex| i32::from_str_radix(hex.trim_start_matches('#'), 16).ok())
                            .unwrap_or(0)
                    })
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// `LandformVariant.ColorInt`: vanilla draws each from an unseeded
/// `new Random()` (`rnd.Next(int.MaxValue) | 0xFF000000`), so the colors are
/// random per process; they are fixed here once per process too.
pub fn landform_colors() -> &'static [i32] {
    static COLORS: OnceLock<Vec<i32>> = OnceLock::new();
    COLORS.get_or_init(|| {
        let count = vs_worldgen::landforms::Landforms::vanilla(256).variant_count();
        (0..count)
            .map(|_| {
                let value = (crate::world::world_random() * i32::MAX as f64) as u32;
                (value | 0xFF00_0000) as i32
            })
            .collect()
    })
}

/// Pixel colour for one map value (`NoiseBase.DebugDrawBitmap`).
fn pixel(mode: DrawMode, value: i32) -> [u8; 3] {
    let mut num = value;
    match mode {
        DrawMode::FirstByteGrayscale => {
            let gray = num & 0xFF;
            num = gray | (gray << 8) | (gray << 16);
        }
        DrawMode::LandformRgb => {
            let colors = landform_colors();
            if let Some(color) = usize::try_from(num).ok().and_then(|index| colors.get(index)) {
                num = *color;
            }
        }
        DrawMode::ProvinceRgb => {
            let colors = province_colors();
            if let Some(color) = usize::try_from(num).ok().and_then(|index| colors.get(index)) {
                num = *color;
            }
        }
        DrawMode::Rgb => {}
    }
    [(num >> 16) as u8, (num >> 8) as u8, num as u8]
}

/// `NoiseBase.DebugDrawBitmap(mode, values, sizeX, sizeZ, name)`: writes
/// `map-<name>.png` and returns its path.
pub fn draw(mode: DrawMode, values: &[i32], size_x: usize, size_z: usize, name: &str) -> io::Result<PathBuf> {
    let mut rgb = vec![0u8; size_x * size_z * 3];
    for z in 0..size_z {
        for x in 0..size_x {
            let value = values.get(z * size_x + x).copied().unwrap_or(0);
            let offset = (z * size_x + x) * 3;
            rgb[offset..offset + 3].copy_from_slice(&pixel(mode, value));
        }
    }
    let path = PathBuf::from(format!("map-{name}.png"));
    write_png(&path, size_x as u32, size_z as u32, &rgb)?;
    Ok(path)
}

/// `GameMath.BiLerpColorMap(IntDataMap2D, zoom)`: bilinear zoom of the
/// unpadded area, without padding in the result.
pub fn bilerp_color_map(data: &[i32], size: usize, top_left_padding: usize, inner_size: usize, zoom: usize) -> Vec<i32> {
    let out_size = inner_size * zoom;
    let mut result = vec![0i32; out_size * out_size];
    let pad = top_left_padding;
    let at = |x: usize, z: usize| data.get(z * size + x).copied().unwrap_or(0);
    for in_x in 0..inner_size {
        for in_z in 0..inner_size {
            let left_top = at(in_x + pad, in_z + pad);
            let right_top = at(in_x + 1 + pad, in_z + pad);
            let left_bottom = at(in_x + pad, in_z + 1 + pad);
            let right_bottom = at(in_x + 1 + pad, in_z + 1 + pad);
            for dz in 0..zoom {
                let z = in_z * zoom + dz;
                for dx in 0..zoom {
                    let x = in_x * zoom + dx;
                    result[z * out_size + x] = vs_worldgen::climate::bi_lerp_rgb_color(
                        dx as f32 / zoom as f32,
                        dz as f32 / zoom as f32,
                        left_top,
                        right_top,
                        left_bottom,
                        right_bottom,
                    );
                }
            }
        }
    }
    result
}

/// `ColorUtil.ColorAverage(colors, weights)`.
pub fn color_average(colors: &[i32], weights: &[f32]) -> i32 {
    let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
    for (color, weight) in colors.iter().zip(weights) {
        if *weight != 0.0 {
            r += (weight * ((color >> 16) & 0xFF) as f32) as i32;
            g += (weight * ((color >> 8) & 0xFF) as f32) as i32;
            b += (weight * (color & 0xFF) as f32) as i32;
        }
    }
    (r.min(255) << 16) + (g.min(255) << 8) + b.min(255)
}

fn crc32(chunks: &[&[u8]]) -> u32 {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (n, entry) in table.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *entry = c;
        }
        table
    });
    let mut crc = 0xFFFF_FFFFu32;
    for chunk in chunks {
        for byte in *chunk {
            crc = table[((crc ^ u32::from(*byte)) & 0xFF) as usize] ^ (crc >> 8);
        }
    }
    crc ^ 0xFFFF_FFFF
}

/// Encode 8-bit RGB pixels as a PNG.
pub fn encode_png(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let row = width as usize * 3;
    let mut raw = Vec::with_capacity((row + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0);
        raw.extend_from_slice(&rgb[y * row..(y + 1) * row]);
    }
    // zlib stream of stored deflate blocks.
    let mut zlib = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = if raw.is_empty() { vec![&[][..]] } else { raw.chunks(65_535).collect() };
    for (index, block) in blocks.iter().enumerate() {
        zlib.push(u8::from(index + 1 == blocks.len()));
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &raw {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        png.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
    };
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &header);
    chunk(b"IDAT", &zlib);
    chunk(b"IEND", &[]);
    png
}

pub fn write_png(path: &std::path::Path, width: u32, height: u32, rgb: &[u8]) -> io::Result<()> {
    std::fs::write(path, encode_png(width, height, rgb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_has_valid_crc_and_zlib_trailer() {
        assert_eq!(crc32(&[b"IEND"]), 0xAE42_6082);
        let png = encode_png(2, 1, &[255, 0, 0, 0, 0, 255]);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert!(png.ends_with(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]));
    }

    #[test]
    fn grayscale_uses_first_byte() {
        assert_eq!(pixel(DrawMode::FirstByteGrayscale, 0x12_34_56), [0x56; 3]);
        assert_eq!(pixel(DrawMode::Rgb, 0x12_34_56), [0x12, 0x34, 0x56]);
        assert!(!province_colors().is_empty());
    }

    #[test]
    fn bilerp_zooms_inner_area() {
        // 3x3 map, padding 0, inner 2: corners lerp between neighbours.
        let data = [0, 0xFF, 0, 0, 0, 0, 0, 0, 0];
        let out = bilerp_color_map(&data, 3, 0, 2, 2);
        assert_eq!(out.len(), 16);
        assert_eq!(out[0], 0);
        assert_eq!(out[2], 0xFF);
    }
}
