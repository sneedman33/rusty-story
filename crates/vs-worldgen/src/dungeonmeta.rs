//! Minimal parsing of tiled-dungeon schematic connector metadata.
//!
//! Dungeon tiles store their connector information in `meta-connector` block
//! entities. Vanilla decodes an ASCII85-encoded `TreeAttribute` containing
//! `name`, `target` and `direction`. This module extracts that data from the
//! schematic JSON so the dungeon generator can be ported without depending on
//! the server-only tree attribute serializer.

use anyhow::{bail, Context, Result};

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DungeonConnector {
    pub position: (i32, i32, i32),
    pub facing: usize,
    pub rotation: i32,
    pub name: String,
    pub targets: Vec<String>,
}

/// Decode the raw ASCII85 payload used by `BlockSchematic` block entities.
pub fn decode_ascii85(input: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut group = [0u8; 5];
    let mut count = 0;
    for &byte in bytes {
        let value = match byte {
            b'!'..=b'u' => byte - b'!',
            b'z' if count == 0 => {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => bail!("invalid ASCII85 byte {byte}"),
        };
        group[count] = value;
        count += 1;
        if count == 5 {
            let mut value = 0u32;
            for digit in group {
                value = value * 85 + digit as u32;
            }
            out.extend_from_slice(&value.to_be_bytes());
            count = 0;
        }
    }
    if count > 1 {
        for slot in group.iter_mut().skip(count) {
            *slot = 84;
        }
        let mut value = 0u32;
        for digit in group {
            value = value * 85 + digit as u32;
        }
        out.extend_from_slice(&value.to_be_bytes()[..count - 1]);
    }
    Ok(out)
}

/// Encode bytes with the same ASCII85 variant used by schematic block-entity
/// payloads (big-endian groups, `z` shorthand for four zero bytes).
pub fn encode_ascii85(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(4) * 5);
    for chunk in data.chunks(4) {
        let mut group = [0u8; 4];
        group[..chunk.len()].copy_from_slice(chunk);
        let mut value = u32::from_be_bytes(group);
        if chunk.len() == 4 && value == 0 {
            out.push('z');
            continue;
        }
        let mut digits = [b'!'; 5];
        for slot in digits.iter_mut().rev() {
            *slot = (value % 85) as u8 + b'!';
            value /= 85;
        }
        let count = if chunk.len() == 4 { 5 } else { chunk.len() + 1 };
        for &digit in &digits[..count] {
            out.push(digit as char);
        }
    }
    out
}

fn read_u8(data: &[u8], offset: &mut usize) -> Result<u8> {
    let value = *data.get(*offset).context("unexpected end of tree data")?;
    *offset += 1;
    Ok(value)
}

fn read_i16(data: &[u8], offset: &mut usize) -> Result<i16> {
    let bytes = data
        .get(*offset..*offset + 2)
        .context("unexpected end of tree data")?;
    *offset += 2;
    Ok(i16::from_le_bytes(bytes.try_into().unwrap()))
}

fn read_i32(data: &[u8], offset: &mut usize) -> Result<i32> {
    let bytes = data
        .get(*offset..*offset + 4)
        .context("unexpected end of tree data")?;
    *offset += 4;
    Ok(i32::from_le_bytes(bytes.try_into().unwrap()))
}

fn read_string(data: &[u8], offset: &mut usize) -> Result<String> {
    let mut length = 0usize;
    let mut shift = 0;
    loop {
        let byte = read_u8(data, offset)?;
        length |= ((byte & 0x7f) as usize) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 28 {
            bail!("invalid tree string length");
        }
    }
    let bytes = data
        .get(*offset..*offset + length)
        .context("unexpected end of tree string")?;
    *offset += length;
    Ok(String::from_utf8_lossy(bytes).to_string())
}

/// Parse the top-level connector tree attributes.
pub fn parse_connector_tree(data: &[u8]) -> Result<DungeonConnectorFields> {
    let mut offset = 0;
    let mut fields = DungeonConnectorFields::default();
    loop {
        let id = read_u8(data, &mut offset)?;
        if id == 0 {
            return Ok(fields);
        }
        let key = read_string(data, &mut offset)?;
        match id {
            1 => {
                let value = read_i32(data, &mut offset)?;
                match key.as_str() {
                    "direction" => fields.direction = Some(value),
                    _ => {}
                }
            }
            5 => {
                let value = read_string(data, &mut offset)?;
                match key.as_str() {
                    "name" => fields.name = value,
                    "target" => fields.target = value,
                    _ => {}
                }
            }
            // Skip known scalar/array types that are not needed here.
            2 => offset += 8,
            3 => offset += 8,
            4 => offset += 4,
            8 => {
                let length = read_i16(data, &mut offset)? as usize;
                offset += length;
            }
            9 | 10 | 11 => {
                let count = read_i32(data, &mut offset)? as usize;
                offset += match id {
                    9 => 4 * count,
                    10 => 4 * count,
                    _ => 4 * count,
                };
            }
            12 => offset += 1,
            6 => bail!("nested tree in connector data is unsupported"),
            _ => bail!("unsupported tree attribute id {id} in connector data"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DungeonConnectorFields {
    pub name: String,
    pub target: String,
    pub direction: Option<i32>,
}

/// Extract all connectors from a dungeon-tile schematic JSON.
pub fn connectors_from_schematic_json(text: &str) -> Result<Vec<DungeonConnector>> {
    let value: serde_json::Value = serde_json::from_str(text)?;
    let Some(object) = value.as_object() else {
        bail!("schematic is not an object");
    };
    let block_codes = object
        .get("BlockCodes")
        .and_then(|value| value.as_object())
        .context("schematic has no BlockCodes")?;
    let indices = object
        .get("Indices")
        .and_then(|value| value.as_array())
        .context("schematic has no Indices")?;
    let block_ids = object
        .get("BlockIds")
        .and_then(|value| value.as_array())
        .context("schematic has no BlockIds")?;
    let block_entities = object
        .get("BlockEntities")
        .and_then(|value| value.as_object())
        .cloned()
        .unwrap_or_default();
    let connector_ids: Vec<i32> = block_codes
        .iter()
        .filter_map(|(key, code)| {
            let code = code.as_str()?;
            if code.ends_with("meta-connector") {
                key.parse().ok()
            } else {
                None
            }
        })
        .collect();
    if connector_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut connectors = Vec::new();
    for (entry, block_id) in indices.iter().zip(block_ids) {
        let Some(block_id) = block_id.as_i64() else {
            continue;
        };
        if !connector_ids.contains(&(block_id as i32)) {
            continue;
        }
        let Some(packed) = entry.as_u64() else {
            continue;
        };
        let key = packed.to_string();
        let Some(raw) = block_entities.get(&key).and_then(|value| value.as_str()) else {
            continue;
        };
        let decoded = decode_ascii85(raw)
            .with_context(|| format!("decode connector block entity at index {key}"))?;
        let fields = parse_connector_tree(&decoded)?;
        let Some(direction) = fields.direction else {
            continue;
        };
        let targets = if fields.target.is_empty() {
            Vec::new()
        } else {
            fields.target.split(',').map(str::to_string).collect()
        };
        connectors.push(DungeonConnector {
            position: (
                (packed & 0x3FF) as i32,
                ((packed >> 20) & 0x3FF) as i32,
                ((packed >> 10) & 0x3FF) as i32,
            ),
            facing: direction as usize,
            rotation: 0,
            name: fields.name,
            targets,
        });
    }
    Ok(connectors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_connectors_from_shipped_dungeon_tile() {
        let path = std::path::Path::new(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets/survival/worldgen/dungeontiles/refinerynew/simple/shaft/bottom1.json"),
        );
        if !path.exists() {
            return;
        }
        let text = std::fs::read_to_string(path).unwrap();
        let connectors = connectors_from_schematic_json(&text).unwrap();
        assert_eq!(connectors.len(), 3);
        assert!(connectors
            .iter()
            .any(|c| c.name == "shaft" && c.targets == vec!["shaft"]));
        assert_eq!(connectors[0].position, (2, 6, 2));
        assert_eq!(connectors[0].facing, 4);
    }

    #[test]
    fn loads_four_dungeon_tile_rotations() {
        let path = std::path::Path::new(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets/survival/worldgen/dungeontiles/refinerynew/simple/shaft/bottom1.json"),
        );
        if !path.exists() {
            return;
        }
        let text = std::fs::read_to_string(path).unwrap();
        let tile = load_dungeon_tile_schematic(&text, crate::schematic::is_fluid_code).unwrap();
        assert_eq!(tile.rotations.len(), 4);
        assert_eq!(tile.connectors.len(), 4);
        assert_eq!(tile.connectors[1].len(), 3);
        for rotation in &tile.rotations {
            assert!(rotation.size_x > 0 && rotation.size_y > 0 && rotation.size_z > 0);
        }
        // Horizontal facings rotate with the schematic; vertical facings stay.
        assert_eq!(tile.connectors[0][0].facing, 4);
        assert_eq!(tile.connectors[1][0].facing, 4);
        assert_eq!(tile.connectors[0][1].facing, 2);
        assert_eq!(tile.connectors[1][1].facing, 3);
        assert_eq!(tile.connectors[2][1].facing, 0);
        assert_eq!(tile.connectors[3][1].facing, 1);
    }
}

use std::collections::HashMap;

/// A dungeon tile resolved into its four `BottomCenter` rotations.
#[derive(Debug, Clone, Default)]
pub struct DungeonTileSchematic {
    pub rotations: Vec<crate::schematic::BlockSchematic>,
    pub connectors: Vec<Vec<DungeonConnector>>,
}

/// Load a dungeon-tile schematic, strip its `meta-connector` blocks and
/// produce vanilla's four rotations with rotated connector metadata.
pub fn load_dungeon_tile_schematic(
    text: &str,
    is_fluid: impl Fn(&str) -> bool + Copy,
) -> Result<DungeonTileSchematic> {
    let mut schematic = crate::schematic::BlockSchematic::from_json_with(text, is_fluid)?;
    let connectors = connectors_from_schematic_json(text)?;

    let mut x0_blocks = false;
    let mut y0_blocks = false;
    let mut z0_blocks = false;
    let mut x1_blocks = false;
    let mut y1_blocks = false;
    let mut z1_blocks = false;
    let mut x0_connector = false;
    let mut y0_connector = false;
    let mut z0_connector = false;
    let mut x1_connector = false;
    let mut y1_connector = false;
    let mut z1_connector = false;
    let max_x = schematic.size_x - 1;
    let max_y = schematic.size_y - 1;
    let max_z = schematic.size_z - 1;
    for block in &schematic.blocks {
        let connector = block
            .code
            .split_once(':')
            .map(|(_, path)| path)
            .unwrap_or(&block.code)
            == "meta-connector";
        if connector {
            x0_connector |= block.x == 0;
            y0_connector |= block.y == 0
                && block.x != 0
                && block.x != max_x
                && block.z != 0
                && block.z != max_z;
            z0_connector |= block.z == 0;
            x1_connector |= block.x == max_x;
            y1_connector |= block.y == max_y
                && block.x != 0
                && block.x != max_x
                && block.z != 0
                && block.z != max_z;
            z1_connector |= block.z == max_z;
        } else {
            x0_blocks |= block.x == 0;
            y0_blocks |= block.y == 0;
            z0_blocks |= block.z == 0;
            x1_blocks |= block.x == max_x;
            y1_blocks |= block.y == max_y;
            z1_blocks |= block.z == max_z;
        }
    }
    let move_x0 = x0_connector && !x0_blocks;
    let move_y0 = y0_connector && !y0_blocks;
    let move_z0 = z0_connector && !z0_blocks;
    let move_x1 = x1_connector && !x1_blocks;
    let move_y1 = y1_connector && !y1_blocks;
    let move_z1 = z1_connector && !z1_blocks;

    schematic.blocks.retain(|block| {
        block
            .code
            .split_once(':')
            .map(|(_, path)| path)
            .unwrap_or(&block.code)
            != "meta-connector"
    });
    schematic
        .block_entities
        .retain(|_, data| !data.contains_code("meta-connector"));
    if move_x0 {
        schematic.size_x -= 1;
    }
    if move_x1 {
        schematic.size_x -= 1;
    }
    if move_z0 {
        schematic.size_z -= 1;
    }
    if move_z1 {
        schematic.size_z -= 1;
    }
    if move_y0 {
        schematic.size_y -= 1;
    }
    if move_y1 {
        schematic.size_y -= 1;
    }
    let shift = |x: i32, y: i32, z: i32| {
        (
            x - i32::from(move_x0),
            y - i32::from(move_y0),
            z - i32::from(move_z0),
        )
    };
    if move_x0 || move_y0 || move_z0 {
        for block in &mut schematic.blocks {
            let (x, y, z) = shift(block.x, block.y, block.z);
            block.x = x;
            block.y = y;
            block.z = z;
        }
        for index in &mut schematic.decor_indices {
            let (x, y, z) = crate::schematic::BlockSchematic::unpack_index(*index);
            let (x, y, z) = shift(x, y, z);
            *index = ((y as u32) << 20) | ((z as u32) << 10) | (x as u32);
        }
        let old = std::mem::take(&mut schematic.block_entities);
        for (index, data) in old {
            let (x, y, z) = crate::schematic::BlockSchematic::unpack_index(index);
            let (x, y, z) = shift(x, y, z);
            schematic
                .block_entities
                .insert(((y as u32) << 20) | ((z as u32) << 10) | (x as u32), data);
        }
    }

    let mut rotations = Vec::with_capacity(4);
    let mut rotated_connectors = Vec::with_capacity(4);
    for angle in [0, 90, 180, 270] {
        let rotated = schematic.rotated(angle, is_fluid, |_| None);
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut min_z = i32::MAX;
        for block in &rotated.blocks {
            if !block.fluid() {
                min_x = min_x.min(block.x);
                min_y = min_y.min(block.y);
                min_z = min_z.min(block.z);
            }
        }
        if min_x != i32::MAX {
            let mut ox = i32::MAX;
            let mut oy = i32::MAX;
            let mut oz = i32::MAX;
            for block in &schematic.blocks {
                if block.fluid() {
                    continue;
                }
                let (bx, by, bz) = crate::schematic::rotate_local_pos(
                    angle,
                    schematic.size_x,
                    schematic.size_z,
                    block.x,
                    block.y,
                    block.z,
                );
                ox = ox.min(bx);
                oy = oy.min(by);
                oz = oz.min(bz);
            }
            let translated = connectors
                .iter()
                .map(|connector| {
                    let (x, y, z) = crate::schematic::rotate_local_pos(
                        angle,
                        schematic.size_x,
                        schematic.size_z,
                        connector.position.0,
                        connector.position.1,
                        connector.position.2,
                    );
                    DungeonConnector {
                        position: (x - ox, y - oy, z - oz),
                        facing: crate::schematic::rotate_local_face(connector.facing as i32, angle)
                            as usize,
                        rotation: if connector.facing < 4 {
                            angle / 90
                        } else {
                            connector.rotation
                        },
                        name: connector.name.clone(),
                        targets: connector.targets.clone(),
                    }
                })
                .collect();
            rotations.push(rotated);
            rotated_connectors.push(translated);
        } else {
            rotations.push(rotated);
            rotated_connectors.push(Vec::new());
        }
    }
    Ok(DungeonTileSchematic {
        rotations,
        connectors: rotated_connectors,
    })
}
