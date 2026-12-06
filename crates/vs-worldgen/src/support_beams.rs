//! Support-beam block entities.
//!
//! Vanilla `BEBehaviorSupportBeam` stores its `PlacedBeam[]` as a protobuf
//! blob in the block entity tree key `beams`. The client renders one beam
//! segment per entry and `BlockBehaviorUnstableRock` uses the same segments
//! for stabilization. `PlacedBeam` is a protobuf-net contract:
//!
//! ```text
//! message PlacedBeam {
//!   Vec3f Start = 1;
//!   Vec3f End = 2;
//!   int32 BlockId = 3;
//!   int32 FacingIndex = 4;
//! }
//! ```
//!
//! Serializing a top-level `PlacedBeam[]` in protobuf-net writes each element
//! as repeated field 1, exactly as encoded here.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlacedBeam {
    pub start: [f32; 3],
    pub end: [f32; 3],
    pub block_id: i32,
    pub facing: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSupportBeam {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub beams: Vec<PlacedBeam>,
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            return;
        }
    }
}

fn read_varint(data: &[u8], offset: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0u32;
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

fn write_key(out: &mut Vec<u8>, field: u32, wire: u8) {
    write_varint(out, u64::from(field << 3 | u32::from(wire)));
}

fn write_vec3f(out: &mut Vec<u8>, field: u32, values: [f32; 3]) {
    let mut message = Vec::with_capacity(15);
    for (index, value) in values.iter().enumerate() {
        write_key(&mut message, index as u32 + 1, 5);
        message.extend_from_slice(&value.to_bits().to_le_bytes());
    }
    write_key(out, field, 2);
    write_varint(out, message.len() as u64);
    out.extend_from_slice(&message);
}

fn read_vec3f(data: &[u8]) -> Option<[f32; 3]> {
    let mut values = [0.0f32; 3];
    let mut offset = 0usize;
    while offset < data.len() {
        let key = read_varint(data, &mut offset)?;
        let field = (key >> 3) as usize;
        match key & 7 {
            0 => {
                read_varint(data, &mut offset)?;
            }
            5 => {
                let bytes = data.get(offset..offset + 4)?;
                offset += 4;
                if (1..=3).contains(&field) {
                    values[field - 1] = f32::from_le_bytes(bytes.try_into().ok()?);
                }
            }
            1 => offset += 8,
            2 => {
                let length = read_varint(data, &mut offset)? as usize;
                offset = offset.checked_add(length)?;
            }
            _ => return None,
        }
    }
    Some(values)
}

fn decode_beam(data: &[u8]) -> Option<PlacedBeam> {
    let mut beam = PlacedBeam {
        start: [0.0; 3],
        end: [0.0; 3],
        block_id: 0,
        facing: 0,
    };
    let mut offset = 0usize;
    while offset < data.len() {
        let key = read_varint(data, &mut offset)?;
        let field = key >> 3;
        match (field, key & 7) {
            (1, 2) | (2, 2) => {
                let length = read_varint(data, &mut offset)? as usize;
                let value = data.get(offset..offset + length)?;
                offset += length;
                let vector = read_vec3f(value)?;
                if field == 1 {
                    beam.start = vector;
                } else {
                    beam.end = vector;
                }
            }
            (3, 0) | (4, 0) => {
                let value = read_varint(data, &mut offset)? as i32;
                if field == 3 {
                    beam.block_id = value;
                } else {
                    beam.facing = value;
                }
            }
            (1..=4, 0) => {
                read_varint(data, &mut offset)?;
            }
            (1..=4, 1) => offset += 8,
            (1..=4, 2) => {
                let length = read_varint(data, &mut offset)? as usize;
                offset = offset.checked_add(length)?;
            }
            (1..=4, 5) => offset += 4,
            _ => return None,
        }
    }
    Some(beam)
}

pub fn decode(data: &[u8]) -> Option<Vec<PlacedBeam>> {
    let mut beams = Vec::new();
    let mut offset = 0usize;
    while offset < data.len() {
        let key = read_varint(data, &mut offset)?;
        match (key >> 3, key & 7) {
            (1, 2) => {
                let length = read_varint(data, &mut offset)? as usize;
                let value = data.get(offset..offset + length)?;
                offset += length;
                if let Some(beam) = decode_beam(value) {
                    beams.push(beam);
                }
            }
            (1, 0) => {
                read_varint(data, &mut offset)?;
            }
            (1, 5) => offset += 4,
            (1, 1) => offset += 8,
            _ => return None,
        }
    }
    Some(beams)
}

pub fn encode(beams: &[PlacedBeam]) -> Vec<u8> {
    let mut out = Vec::new();
    for beam in beams {
        let mut message = Vec::with_capacity(40);
        write_vec3f(&mut message, 1, beam.start);
        write_vec3f(&mut message, 2, beam.end);
        write_key(&mut message, 3, 0);
        write_varint(&mut message, beam.block_id.max(0) as u64);
        write_key(&mut message, 4, 0);
        write_varint(&mut message, beam.facing.max(0) as u64);
        write_key(&mut out, 1, 2);
        write_varint(&mut out, message.len() as u64);
        out.extend_from_slice(&message);
    }
    out
}

/// Translate every beam material id, dropping entries that no longer resolve
/// (for example stale ids from a modded world).
pub fn remap(data: &[u8], map: impl Fn(i32) -> i32) -> Option<Vec<u8>> {
    let mut beams = decode(data)?;
    beams.retain_mut(|beam| {
        beam.block_id = map(beam.block_id);
        beam.block_id > 0
    });
    Some(encode(&beams))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "0a270a0f0d0000003e150000c03e1d0000803d120f0df8ffff3d150400803d1d0000b83f18f86f2004";

    fn sample_bytes() -> Vec<u8> {
        SAMPLE
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| {
                u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()
            })
            .collect()
    }

    #[test]
    fn decodes_the_vanilla_protobuf_net_array_layout() {
        let beams = decode(&sample_bytes()).expect("decode");
        assert_eq!(beams.len(), 1);
        assert_eq!(beams[0].start, [0.125, 0.375, 0.0625]);
        assert_eq!(beams[0].end, [0.12499994, 0.06250003, 1.4375]);
        assert_eq!(beams[0].block_id, 14328);
        assert_eq!(beams[0].facing, 4);
        assert_eq!(encode(&beams), sample_bytes());
    }

    #[test]
    fn remap_translates_material_ids_and_drops_unknown_beams() {
        let remapped = remap(&sample_bytes(), |id| if id == 14328 { 4224 } else { 0 })
            .expect("remap");
        let beams = decode(&remapped).expect("decode remapped");
        assert_eq!(beams.len(), 1);
        assert_eq!(beams[0].block_id, 4224);
        let dropped = remap(&sample_bytes(), |_| 0).expect("remap dropped");
        assert!(decode(&dropped).expect("decode dropped").is_empty());
    }

    #[test]
    fn empty_and_truncated_input_is_handled() {
        assert_eq!(decode(&[]), Some(Vec::new()));
        assert_eq!(decode(&[0x0a, 0x05, 0x01]), None);
        assert_eq!(encode(&[]), Vec::<u8>::new());
    }
}
