#![allow(dead_code)]
//! Small protobuf wire editor for captured messages whose negative int32
//! values must keep the game's 5-byte varint encoding.
//!
//! Prost encodes negative `int32` as a 10-byte sign-extended varint. The game
//! encodes it as a 5-byte unsigned varint. Re-encoding a captured
//! `PlayerData` with prost can therefore corrupt inventory item classes. This
//! module patches only strings/ids in the original wire bytes and copies all
//! other fields verbatim.

use anyhow::{bail, Result};

#[derive(Debug, Clone)]
struct Field {
    number: u32,
    wire: u8,
    value: FieldValue,
}

#[derive(Debug, Clone)]
enum FieldValue {
    Varint(u64),
    Bytes(Vec<u8>),
}

fn read_varint(data: &[u8], off: &mut usize) -> Result<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *data
            .get(*off)
            .ok_or_else(|| anyhow::anyhow!("eof varint"))?;
        *off += 1;
        value |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
        if shift > 63 {
            bail!("varint too long");
        }
    }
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
            break;
        }
    }
}

fn parse_fields(data: &[u8]) -> Result<Vec<Field>> {
    let mut fields = Vec::new();
    let mut off = 0;
    while off < data.len() {
        let key = read_varint(data, &mut off)?;
        let number = (key >> 3) as u32;
        let wire = (key & 7) as u8;
        let value = match wire {
            0 => FieldValue::Varint(read_varint(data, &mut off)?),
            2 => {
                let length = read_varint(data, &mut off)? as usize;
                let bytes = data
                    .get(off..off + length)
                    .ok_or_else(|| anyhow::anyhow!("eof bytes"))?;
                off += length;
                FieldValue::Bytes(bytes.to_vec())
            }
            other => bail!("unsupported wire type {other}"),
        };
        fields.push(Field {
            number,
            wire,
            value,
        });
    }
    Ok(fields)
}

fn write_field(out: &mut Vec<u8>, field: &Field) {
    write_varint(out, ((field.number as u64) << 3) | field.wire as u64);
    match &field.value {
        FieldValue::Varint(value) => write_varint(out, *value),
        FieldValue::Bytes(bytes) => {
            write_varint(out, bytes.len() as u64);
            out.extend_from_slice(bytes);
        }
    }
}

fn bytes(value: &[u8]) -> Field {
    Field {
        number: 0,
        wire: 2,
        value: FieldValue::Bytes(value.to_vec()),
    }
}

fn varint(number: u32, value: u64) -> Field {
    Field {
        number,
        wire: 0,
        value: FieldValue::Varint(value),
    }
}

fn string_field(number: u32, value: &str) -> Field {
    let mut field = bytes(value.as_bytes());
    field.number = number;
    field
}

/// Build a `Server` envelope containing one raw length-delimited payload.
pub fn encode_server_field(id: i32, field: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 16);
    write_varint(&mut out, 90 << 3); // Server.Id
    write_varint(&mut out, id as u64);
    write_varint(&mut out, ((field as u64) << 3) | 2);
    write_varint(&mut out, payload.len() as u64);
    out.extend_from_slice(payload);
    out
}

/// Extract a length-delimited field from a protobuf message.
pub fn extract_bytes_field(data: &[u8], wanted: u32) -> Option<Vec<u8>> {
    parse_fields(data).ok()?.into_iter().find_map(|field| {
        if field.number == wanted {
            if let FieldValue::Bytes(bytes) = field.value {
                return Some(bytes);
            }
        }
        None
    })
}

/// Patch PlayerData ids, strings and spawn position while preserving the
/// captured inventory item stacks exactly.
pub fn patch_player_data(
    data: &[u8],
    client_id: i32,
    entity_id: i64,
    game_mode: i32,
    player_name: &str,
    player_uid: &str,
    spawn_x: i32,
    spawn_y: i32,
    spawn_z: i32,
) -> Result<Vec<u8>> {
    let fields = parse_fields(data)?;
    let mut out = Vec::with_capacity(data.len() + 64);
    let mut has_name = false;

    for mut field in fields {
        match field.number {
            1 => field = varint(1, client_id as u64),
            2 => field = varint(2, entity_id as u64),
            3 => field = varint(3, game_mode as u64),
            7 => {
                if let FieldValue::Bytes(inventory) = &field.value {
                    if let Ok(patched) = patch_inventory(inventory, client_id, player_uid) {
                        field = bytes(&patched);
                        field.number = 7;
                    }
                }
            }
            8 => field = string_field(8, player_uid),
            13 => {
                field = string_field(13, player_name);
                has_name = true;
            }
            17 => field = varint(17, spawn_x as u64),
            18 => field = varint(18, spawn_y as u64),
            19 => field = varint(19, spawn_z as u64),
            _ => {}
        }
        write_field(&mut out, &field);
    }

    if !has_name {
        write_field(&mut out, &string_field(13, player_name));
    }
    Ok(out)
}

fn patch_inventory(data: &[u8], client_id: i32, player_uid: &str) -> Result<Vec<u8>> {
    let fields = parse_fields(data)?;
    let mut out = Vec::with_capacity(data.len());
    for mut field in fields {
        match field.number {
            1 => field = varint(1, client_id as u64),
            3 => {
                if let FieldValue::Bytes(value) = &field.value {
                    let id = String::from_utf8_lossy(value);
                    let patched = id.replace("probe-uid-0001", player_uid);
                    field = string_field(3, &patched);
                }
            }
            _ => {}
        }
        write_field(&mut out, &field);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_and_patch_player_data() {
        let raw = include_bytes!("../../../fixtures/1.22.7-playing/player_data_raw.bin");
        let patched = patch_player_data(
            raw,
            7,
            11,
            2,
            "RealPlayer",
            "real-uid-1234",
            512000,
            116,
            512000,
        )
        .unwrap();
        assert!(patched.windows(10).any(|w| w == b"RealPlayer"));
        assert!(patched.windows(13).any(|w| w == b"real-uid-1234"));
        assert!(!patched.windows(14).any(|w| w == b"probe-uid-0001"));
        // GameMode is field 3, set to creative.
        assert!(patched.windows(2).any(|w| w == [0x18, 0x02]));
        // The captured negative ItemClass values must remain byte-identical.
        assert!(patched.windows(2).any(|w| w == [0x08, 0xff]));
    }
}
