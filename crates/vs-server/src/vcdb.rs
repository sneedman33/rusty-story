//! Writable vanilla `.vcdbs` persistence.
//!
//! Runtime snapshots that are not part of vanilla's typed tables are stored as
//! `SaveGame.StoreData` moddata (`vsWorldState`/`vsEntityState`). The old
//! `vsserver` side table is read only for migration and dropped on save.
//! while this backend is validated. The vanilla database is a writable copy of
//! the user's official save (never the source file itself), and this module
//! updates the rows whose canonical representation is already understood:
//!
//! - `gamedata` time, world identity and spawn (unknown fields preserved)
//! - edited `chunk` rows, with block ids translated back to the save's ids
//! - `playerdata` inventories, survival, character, spawn and position
//!
//! Chunks retain their original light, liquid, entity, block-entity and mod
//! data. Live non-player entities are re-encoded from their live managers;
//! unsupported/dead classes are written back as their original opaque blobs.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Mutex;

use anyhow::{bail, Context, Result};
use prost::Message;
use rusqlite::{params, Connection};
use tracing::{debug, info, warn};
use vs_proto as proto;

use crate::official::{to_chunk_index, ChunkModEntry, OfficialWorld};
use crate::session::ServerState;
use crate::treeattr;
use crate::world::{PlayerInventory, Position, SavedCharacter};

/// One raw protobuf field, including its original key and payload bytes.
struct RawField {
    tag: u32,
    bytes: Vec<u8>,
}

fn read_varint(data: &[u8], offset: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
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

fn parse_fields(data: &[u8]) -> Result<Vec<RawField>> {
    let mut fields = Vec::new();
    let mut offset = 0usize;
    while offset < data.len() {
        let start = offset;
        let key = read_varint(data, &mut offset).context("invalid protobuf key")?;
        let tag = (key >> 3) as u32;
        let wire = (key & 7) as u8;
        match wire {
            0 => {
                read_varint(data, &mut offset).context("invalid protobuf varint")?;
            }
            1 => {
                if offset + 8 > data.len() {
                    bail!("truncated fixed64 field");
                }
                offset += 8;
            }
            2 => {
                let len =
                    read_varint(data, &mut offset).context("invalid protobuf length")? as usize;
                if offset + len > data.len() {
                    bail!("truncated length-delimited field");
                }
                offset += len;
            }
            5 => {
                if offset + 4 > data.len() {
                    bail!("truncated fixed32 field");
                }
                offset += 4;
            }
            other => bail!("unsupported protobuf wire type {other}"),
        }
        fields.push(RawField {
            tag,
            bytes: data[start..offset].to_vec(),
        });
    }
    Ok(fields)
}

fn field_varint(tag: u32, value: u64) -> RawField {
    let mut bytes = Vec::new();
    write_varint(&mut bytes, u64::from(tag) << 3);
    write_varint(&mut bytes, value);
    RawField { tag, bytes }
}

fn field_fixed32(tag: u32, value: u32) -> RawField {
    let mut bytes = Vec::new();
    write_varint(&mut bytes, (u64::from(tag) << 3) | 5);
    bytes.extend_from_slice(&value.to_le_bytes());
    RawField { tag, bytes }
}

fn field_bytes(tag: u32, value: &[u8]) -> RawField {
    let mut bytes = Vec::new();
    write_varint(&mut bytes, (u64::from(tag) << 3) | 2);
    write_varint(&mut bytes, value.len() as u64);
    bytes.extend_from_slice(value);
    RawField { tag, bytes }
}

fn field_varint_value(fields: &[RawField], tag: u32) -> Option<u64> {
    let field = fields.iter().find(|field| field.tag == tag)?;
    let mut offset = 0usize;
    let key = read_varint(&field.bytes, &mut offset)?;
    if key & 7 != 0 {
        return None;
    }
    read_varint(&field.bytes, &mut offset)
}

fn replace_field(fields: &mut Vec<RawField>, replacement: RawField) {
    fields.retain(|field| field.tag != replacement.tag);
    fields.push(replacement);
}

/// Replace one `SaveGame.modData` entry (top-level field 11) while preserving
/// every other field and mod entry byte-for-byte.
fn replace_mod_data(fields: &mut Vec<RawField>, key: &str, value: &[u8]) -> bool {
    let mut replaced = false;
    for field in fields.iter_mut() {
        let mut offset = 0usize;
        let Some(tag) = read_varint(&field.bytes, &mut offset) else {
            continue;
        };
        if tag >> 3 != 11 || tag & 7 != 2 {
            continue;
        }
        let Some(len) = read_varint(&field.bytes, &mut offset) else {
            continue;
        };
        let Some(payload) = field.bytes.get(offset..offset + len as usize) else {
            continue;
        };
        let Ok(mut entry) = ChunkModEntry::decode(payload) else {
            continue;
        };
        if entry.key.as_deref() != Some(key) {
            continue;
        }
        entry.value = Some(value.to_vec());
        *field = field_bytes(11, &entry.encode_to_vec());
        replaced = true;
    }
    if !replaced {
        fields.push(field_bytes(
            11,
            &ChunkModEntry {
                key: Some(key.to_string()),
                value: Some(value.to_vec()),
            }
            .encode_to_vec(),
        ));
    }
    replaced
}

/// Replace one `playerdata` moddata entry (top-level field 15) while
/// preserving every other player field and mod entry.
fn replace_player_mod_entry(fields: &mut Vec<RawField>, key: &str, value: &[u8]) -> bool {
    let mut replaced = false;
    for field in fields.iter_mut() {
        let mut offset = 0usize;
        let Some(tag) = read_varint(&field.bytes, &mut offset) else {
            continue;
        };
        if tag >> 3 != 15 || tag & 7 != 2 {
            continue;
        }
        let Some(len) = read_varint(&field.bytes, &mut offset) else {
            continue;
        };
        let Some(payload) = field.bytes.get(offset..offset + len as usize) else {
            continue;
        };
        let Ok(mut entry) = ChunkModEntry::decode(payload) else {
            continue;
        };
        if entry.key.as_deref() != Some(key) {
            continue;
        }
        entry.value = Some(value.to_vec());
        *field = field_bytes(15, &entry.encode_to_vec());
        replaced = true;
    }
    if !replaced {
        fields.push(field_bytes(
            15,
            &ChunkModEntry {
                key: Some(key.to_string()),
                value: Some(value.to_vec()),
            }
            .encode_to_vec(),
        ));
    }
    replaced
}

fn encode_fields(fields: &[RawField]) -> Vec<u8> {
    let mut out = Vec::new();
    for field in fields {
        out.extend_from_slice(&field.bytes);
    }
    out
}

#[derive(Clone, PartialEq, Message)]
struct PlayerDataRead {
    #[prost(string, optional, tag = "1")]
    player_uid: Option<String>,
    #[prost(map = "string, bytes", tag = "2")]
    inventories: HashMap<String, Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "3")]
    entity_player: Option<Vec<u8>>,
    #[prost(int32, optional, tag = "4")]
    game_mode: Option<i32>,
    #[prost(float, optional, tag = "5")]
    move_speed: Option<f32>,
    #[prost(int32, optional, tag = "9")]
    selected_hotbar_slot: Option<i32>,
    #[prost(message, optional, tag = "14")]
    spawn: Option<SpawnRead>,
}

#[derive(Clone, PartialEq, Message)]
struct SpawnRead {
    #[prost(int32, optional, tag = "1")]
    x: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    y: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    z: Option<i32>,
    /// -1 means unlimited uses. Protobuf's default 0 would make vanilla
    /// consume and clear the spawn on the first death.
    #[prost(int32, optional, tag = "7")]
    remaining_uses: Option<i32>,
}

fn read_dotnet_string(data: &[u8], offset: &mut usize) -> Option<String> {
    let len = read_varint(data, offset)? as usize;
    let bytes = data.get(*offset..*offset + len)?;
    *offset += len;
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn write_dotnet_string(out: &mut Vec<u8>, value: &str) {
    write_varint(out, value.len() as u64);
    out.extend_from_slice(value.as_bytes());
}

fn inventory_tree(world: &OfficialWorld, inventory: &[Option<proto::ItemStack>]) -> Vec<u8> {
    let mut slots = Vec::new();
    for (index, stack) in inventory.iter().enumerate() {
        let Some(stack) = stack else {
            continue;
        };
        let mut stack = treeattr::ItemStackAttr::from_proto(stack);
        world.itemstack_to_save(&mut stack);
        if stack.id <= 0 {
            continue;
        }
        slots.push((index.to_string(), treeattr::Attr::ItemStack(Some(stack))));
    }
    treeattr::encode(&vec![
        (
            "qslots".to_string(),
            treeattr::Attr::Int(inventory.len() as i32),
        ),
        ("slots".to_string(), treeattr::Attr::Tree(slots)),
    ])
}

fn build_inventory_map(
    world: &OfficialWorld,
    uid: &str,
    inventory: &PlayerInventory,
    existing: &HashMap<String, Vec<u8>>,
) -> HashMap<String, Vec<u8>> {
    let mut map = existing.clone();
    for (class, slots) in [
        ("hotbar", &inventory.hotbar),
        ("backpack", &inventory.backpack),
        ("character", &inventory.character),
        ("ground", &inventory.ground),
        ("mouse", &inventory.mouse),
    ] {
        map.insert(
            format!("{class}-{uid}"),
            inventory_tree(world, slots.as_slice()),
        );
    }
    // Vanilla's InventoryCraftingGrid stores only the nine input slots; the
    // output slot is recomputed and is not part of the saved tree.
    let crafting_inputs = &inventory.crafting[..inventory.crafting.len().min(9)];
    map.insert(
        format!("craftinggrid-{uid}"),
        inventory_tree(world, crafting_inputs),
    );
    // Vanilla keeps an empty `creative` inventory entry for every player.
    map.entry(format!("creative-{uid}"))
        .or_insert_with(|| treeattr::encode(&treeattr::Tree::new()));
    map
}

fn encode_spawn(position: Position) -> Vec<u8> {
    let message = SpawnRead {
        x: Some(position.x.floor() as i32),
        y: Some(position.y.floor() as i32),
        z: Some(position.z.floor() as i32),
        remaining_uses: Some(-1),
    };
    message.encode_to_vec()
}

fn hash_f32<H: Hasher>(state: &mut H, value: f32) {
    value.to_bits().hash(state);
}

fn hash_position<H: Hasher>(state: &mut H, position: &Position) {
    position.x.to_bits().hash(state);
    position.y.to_bits().hash(state);
    position.z.to_bits().hash(state);
    hash_f32(state, position.yaw);
    hash_f32(state, position.pitch);
}

fn hash_stack<H: Hasher>(state: &mut H, stack: &Option<proto::ItemStack>) {
    match stack {
        None => 0u8.hash(state),
        Some(stack) => {
            1u8.hash(state);
            stack.item_class.unwrap_or(0).hash(state);
            stack.item_id.unwrap_or(0).hash(state);
            stack.stack_size.unwrap_or(0).hash(state);
            match &stack.attributes {
                Some(attributes) => {
                    1u8.hash(state);
                    attributes.hash(state);
                }
                None => 0u8.hash(state),
            }
        }
    }
}

fn hash_inventory<H: Hasher>(state: &mut H, inventory: &PlayerInventory) {
    inventory.active_slot.hash(state);
    for slots in [
        &inventory.hotbar,
        &inventory.backpack,
        &inventory.character,
        &inventory.crafting,
        &inventory.ground,
        &inventory.mouse,
    ] {
        slots.len().hash(state);
        for stack in slots {
            hash_stack(state, stack);
        }
    }
}

fn hash_survival<H: Hasher>(state: &mut H, survival: &crate::survival::SurvivalState) {
    for value in [
        survival.saturation,
        survival.max_saturation,
        survival.saturation_loss_delay_fruit,
        survival.saturation_loss_delay_vegetable,
        survival.saturation_loss_delay_protein,
        survival.saturation_loss_delay_grain,
        survival.saturation_loss_delay_dairy,
        survival.fruit_level,
        survival.vegetable_level,
        survival.protein_level,
        survival.grain_level,
        survival.dairy_level,
        survival.body_temp,
        survival.wetness,
        survival.temporal_stability,
        survival.base_max_health,
        survival.intoxication,
        survival.psychedelic,
    ] {
        hash_f32(state, value);
    }
    match survival.health {
        Some(value) => {
            1u8.hash(state);
            hash_f32(state, value);
        }
        None => 0u8.hash(state),
    }
}

fn hash_character<H: Hasher>(state: &mut H, character: &SavedCharacter) {
    character.character_class.hash(state);
    character.voice_type.hash(state);
    character.voice_pitch.hash(state);
    character.skin_parts.hash(state);
}

/// Cheap fingerprint of everything that goes into a player's vanilla save
/// row. The writer uses it to skip players whose state did not change between
/// autosaves; the full protobuf/tree encoding is only done for changed or
/// online players.
#[allow(clippy::too_many_arguments)]
fn player_fingerprint(
    uid: &str,
    inventory: &PlayerInventory,
    position: Option<Position>,
    survival: Option<&crate::survival::SurvivalState>,
    character: Option<&SavedCharacter>,
    game_mode: i32,
    move_speed: f32,
    spawn: Option<Position>,
    name: Option<&str>,
    online: Option<&(i64, String, Position, (f64, f64, f64))>,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    uid.hash(&mut hasher);
    name.hash(&mut hasher);
    hash_inventory(&mut hasher, inventory);
    match position {
        Some(position) => {
            1u8.hash(&mut hasher);
            hash_position(&mut hasher, &position);
        }
        None => 0u8.hash(&mut hasher),
    }
    match survival {
        Some(survival) => {
            1u8.hash(&mut hasher);
            hash_survival(&mut hasher, survival);
        }
        None => 0u8.hash(&mut hasher),
    }
    match character {
        Some(character) => {
            1u8.hash(&mut hasher);
            hash_character(&mut hasher, character);
        }
        None => 0u8.hash(&mut hasher),
    }
    game_mode.hash(&mut hasher);
    hash_f32(&mut hasher, move_speed);
    match spawn {
        Some(spawn) => {
            1u8.hash(&mut hasher);
            hash_position(&mut hasher, &spawn);
        }
        None => 0u8.hash(&mut hasher),
    }
    match online {
        Some((entity_id, name, position, motion)) => {
            1u8.hash(&mut hasher);
            entity_id.hash(&mut hasher);
            name.hash(&mut hasher);
            hash_position(&mut hasher, position);
            motion.0.to_bits().hash(&mut hasher);
            motion.1.to_bits().hash(&mut hasher);
            motion.2.to_bits().hash(&mut hasher);
        }
        None => 0u8.hash(&mut hasher),
    }
    hasher.finish()
}

fn map_entry(key: &str, value: &[u8]) -> RawField {
    let mut entry = Vec::new();
    entry.extend_from_slice(&field_bytes(1, key.as_bytes()).bytes);
    entry.extend_from_slice(&field_bytes(2, value).bytes);
    field_bytes(2, &entry)
}

fn patch_player_data(
    template: &[u8],
    uid: &str,
    inventories: &HashMap<String, Vec<u8>>,
    entity_player: &[u8],
    game_mode: i32,
    move_speed: f32,
    active_slot: i32,
    spawn: Option<Position>,
    mod_entry: Option<(&str, &[u8])>,
) -> Vec<u8> {
    let mut fields = parse_fields(template).unwrap_or_default();
    fields.retain(|field| !matches!(field.tag, 1 | 2 | 3 | 4 | 5 | 9 | 14));
    fields.push(field_bytes(1, uid.as_bytes()));
    // HashMap iteration order is not stable; write map entries in a stable
    // order so unchanged rows serialize to identical bytes.
    let mut inventory_keys: Vec<&String> = inventories.keys().collect();
    inventory_keys.sort();
    for key in inventory_keys {
        fields.push(map_entry(key, &inventories[key]));
    }
    fields.push(field_bytes(3, entity_player));
    fields.push(field_varint(4, game_mode as u32 as u64));
    fields.push(field_fixed32(5, move_speed.to_bits()));
    fields.push(field_varint(9, active_slot as u32 as u64));
    if let Some(spawn) = spawn {
        fields.push(field_bytes(14, &encode_spawn(spawn)));
    }
    if let Some((key, value)) = mod_entry {
        replace_player_mod_entry(&mut fields, key, value);
    }
    encode_fields(&fields)
}

fn patch_player_entity(
    template: &[u8],
    entity_id: Option<i64>,
    name: Option<&str>,
    uid: &str,
    position: Position,
    motion: (f64, f64, f64),
    survival: Option<&crate::survival::SurvivalState>,
    character: Option<&SavedCharacter>,
) -> Option<Vec<u8>> {
    let mut offset = 0usize;
    let class_name = read_dotnet_string(template, &mut offset)?;
    let _version = read_dotnet_string(template, &mut offset)?;
    if offset + 8 > template.len() {
        return None;
    }
    let existing_id = i64::from_le_bytes(template[offset..offset + 8].try_into().ok()?);
    offset += 8;
    let (mut tree, consumed) = treeattr::decode(template.get(offset..)?).ok()?;
    let pos_start = offset + consumed;
    if template.len() < pos_start + 88 {
        return None;
    }

    treeattr::set_string_path(&mut tree, "playerUID", uid);
    if let Some(name) = name {
        treeattr::set_string_path(&mut tree, "name", name);
        treeattr::set_string_path(&mut tree, "nametag/name", name);
    }
    // Start from a clean character block. The template may belong to another
    // player when a brand-new playerdata row is created.
    tree.retain(|(key, _)| {
        !matches!(
            key.as_str(),
            "characterClass" | "voicetype" | "voicepitch" | "skinConfig"
        )
    });
    if let Some(character) = character {
        if let Some(class) = &character.character_class {
            treeattr::set_string_path(&mut tree, "characterClass", class);
        }
        if let Some(voice) = &character.voice_type {
            treeattr::set_string_path(&mut tree, "voicetype", voice);
        }
        if let Some(pitch) = &character.voice_pitch {
            treeattr::set_string_path(&mut tree, "voicepitch", pitch);
        }
        for (part, variant) in &character.skin_parts {
            treeattr::set_string_path(
                &mut tree,
                &format!("skinConfig/appliedParts/{part}"),
                variant,
            );
        }
    }
    if let Some(survival) = survival {
        let health = survival
            .health
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(survival.base_max_health.max(1.0));
        treeattr::set_int_path(
            &mut tree,
            "entityDead",
            if survival.health.is_some() { 0 } else { 1 },
        );
        treeattr::set_float_path(&mut tree, "health/currenthealth", health);
        treeattr::set_float_path(
            &mut tree,
            "health/basemaxhealth",
            survival.base_max_health.max(1.0),
        );
        treeattr::set_float_path(&mut tree, "hunger/currentsaturation", survival.saturation);
        treeattr::set_float_path(
            &mut tree,
            "hunger/maxsaturation",
            survival.max_saturation.max(1.0),
        );
        for (field, value) in [
            (
                "saturationlossdelayfruit",
                survival.saturation_loss_delay_fruit,
            ),
            (
                "saturationlossdelayvegetable",
                survival.saturation_loss_delay_vegetable,
            ),
            (
                "saturationlossdelayprotein",
                survival.saturation_loss_delay_protein,
            ),
            (
                "saturationlossdelaygrain",
                survival.saturation_loss_delay_grain,
            ),
            (
                "saturationlossdelaydairy",
                survival.saturation_loss_delay_dairy,
            ),
            ("fruitLevel", survival.fruit_level),
            ("vegetableLevel", survival.vegetable_level),
            ("grainLevel", survival.grain_level),
            ("proteinLevel", survival.protein_level),
            ("dairyLevel", survival.dairy_level),
        ] {
            treeattr::set_float_path(&mut tree, &format!("hunger/{field}"), value);
        }
        treeattr::set_float_path(&mut tree, "bodyTemp/bodytemp", survival.body_temp);
        treeattr::set_float_path(&mut tree, "wetness", survival.wetness);
        // Vanilla stores temporal stability as a double and reads it with
        // GetDouble; a float value would silently reset to 1.0 on load.
        treeattr::set_double_path(
            &mut tree,
            "temporalStability",
            f64::from(survival.temporal_stability),
        );
        treeattr::set_float_path(&mut tree, "intoxication", survival.intoxication);
        treeattr::set_float_path(&mut tree, "psychedelic", survival.psychedelic);
    } else {
        // A player without a survival record is alive; do not inherit a dead
        // template entity.
        treeattr::set_int_path(&mut tree, "entityDead", 0);
    }

    let id = entity_id.unwrap_or(existing_id);
    let mut out = Vec::with_capacity(template.len() + 64);
    write_dotnet_string(&mut out, &class_name);
    write_dotnet_string(&mut out, "1.22.7");
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&treeattr::encode(&tree));

    // EntityPos.ToBytes: x, y, z, roll, yaw, pitch, stance, motion xyz.
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    out.extend_from_slice(&0f32.to_le_bytes());
    out.extend_from_slice(&position.yaw.to_le_bytes());
    out.extend_from_slice(&position.pitch.to_le_bytes());
    out.extend_from_slice(&template[pos_start + 36..pos_start + 40]);
    out.extend_from_slice(&motion.0.to_le_bytes());
    out.extend_from_slice(&motion.1.to_le_bytes());
    out.extend_from_slice(&motion.2.to_le_bytes());

    // PositionBeforeFalling.
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    // The playerdata wrapper writes `EntityPos.ToBytes` a second time after
    // the entity body. Vanilla's FromBytes reads that final copy, so it has to
    // carry the live position instead of the template player's position.
    let suffix = template.get(pos_start + 88..)?;
    if suffix.len() < 64 {
        return None;
    }
    out.extend_from_slice(&suffix[..suffix.len() - 64]);
    out.extend_from_slice(&entity_pos_bytes(position, motion));
    Some(out)
}

fn entity_pos_bytes(position: Position, motion: (f64, f64, f64)) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    out.extend_from_slice(&0f32.to_le_bytes()); // roll
    out.extend_from_slice(&position.yaw.to_le_bytes());
    out.extend_from_slice(&position.pitch.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes()); // stance
    out.extend_from_slice(&motion.0.to_le_bytes());
    out.extend_from_slice(&motion.1.to_le_bytes());
    out.extend_from_slice(&motion.2.to_le_bytes());
    out
}

fn entity_agent_blob(
    entity_id: i64,
    class_name: &str,
    code: &str,
    position: Position,
    motion: (f64, f64, f64),
    watched_attributes: &[u8],
    attributes: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    write_dotnet_string(&mut out, class_name);
    write_dotnet_string(&mut out, "1.22.7");
    out.extend_from_slice(&entity_id.to_le_bytes());
    out.extend_from_slice(watched_attributes);
    out.extend_from_slice(&entity_pos_bytes(position, motion));
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    write_dotnet_string(&mut out, code);
    // Entity.Attributes, then the (empty) animation tree.
    out.extend_from_slice(attributes);
    out.extend_from_slice(&treeattr::encode(&treeattr::Tree::new()));
    out.extend_from_slice(&0i32.to_le_bytes()); // EntityControls
    out
}

fn generic_entity_blob(
    entity_id: i64,
    class_name: &str,
    code: &str,
    position: Position,
    motion: (f64, f64, f64),
    watched_attributes: &[u8],
    block_code: Option<&str>,
    initial_pos: (i32, i32, i32),
) -> Vec<u8> {
    let mut out = Vec::new();
    write_dotnet_string(&mut out, class_name);
    write_dotnet_string(&mut out, "1.22.7");
    out.extend_from_slice(&entity_id.to_le_bytes());
    out.extend_from_slice(watched_attributes);
    out.extend_from_slice(&entity_pos_bytes(position, motion));
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    write_dotnet_string(&mut out, code);
    // Entity.Attributes and the animation tree are empty for generic entities.
    out.extend_from_slice(&treeattr::encode(&treeattr::Tree::new()));
    out.extend_from_slice(&treeattr::encode(&treeattr::Tree::new()));
    if class_name == "EntityBlockfalling" {
        out.extend_from_slice(&initial_pos.0.to_le_bytes());
        out.extend_from_slice(&initial_pos.1.to_le_bytes());
        out.extend_from_slice(&initial_pos.2.to_le_bytes());
        write_dotnet_string(&mut out, block_code.unwrap_or("rock-granite"));
        out.push(1); // blockEntityAttributes == null
        out.push(0); // DoRemoveBlock
    }
    out
}

fn itemstack_save_bytes(world: &OfficialWorld, stack: &proto::ItemStack) -> Vec<u8> {
    let mut stack = treeattr::ItemStackAttr::from_proto(stack);
    world.itemstack_to_save(&mut stack);
    let mut out = Vec::new();
    out.extend_from_slice(&stack.class.to_le_bytes());
    out.extend_from_slice(&stack.id.to_le_bytes());
    out.extend_from_slice(&stack.size.to_le_bytes());
    out.extend_from_slice(&treeattr::encode(&stack.attributes));
    out
}

fn projectile_blob(
    world: &OfficialWorld,
    entity_id: i64,
    class_name: &str,
    code: &str,
    stack: &proto::ItemStack,
    position: Position,
    motion: (f64, f64, f64),
) -> Vec<u8> {
    let tree = vec![("entityDead".to_string(), treeattr::Attr::Int(0))];
    let mut out = Vec::new();
    write_dotnet_string(&mut out, class_name);
    write_dotnet_string(&mut out, "1.22.7");
    out.extend_from_slice(&entity_id.to_le_bytes());
    out.extend_from_slice(&treeattr::encode(&tree));
    out.extend_from_slice(&entity_pos_bytes(position, motion));
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    write_dotnet_string(&mut out, code);
    out.extend_from_slice(&treeattr::encode(&treeattr::Tree::new()));
    out.extend_from_slice(&treeattr::encode(&treeattr::Tree::new()));
    out.push(0); // beforeCollided
    out.extend_from_slice(&itemstack_save_bytes(world, stack));
    out
}

fn item_entity_blob(
    world: &OfficialWorld,
    entity_id: i64,
    stack: &proto::ItemStack,
    position: Position,
    motion: (f64, f64, f64),
) -> Option<Vec<u8>> {
    if stack.item_id.unwrap_or(0) <= 0 || stack.stack_size.unwrap_or(0) <= 0 {
        return None;
    }
    let mut stack = treeattr::ItemStackAttr::from_proto(stack);
    world.itemstack_to_save(&mut stack);
    let tree = vec![
        (
            "itemstack".to_string(),
            treeattr::Attr::ItemStack(Some(stack)),
        ),
        ("entityDead".to_string(), treeattr::Attr::Int(0)),
    ];
    let mut out = Vec::new();
    write_dotnet_string(&mut out, "EntityItem");
    write_dotnet_string(&mut out, "1.22.7");
    out.extend_from_slice(&entity_id.to_le_bytes());
    out.extend_from_slice(&treeattr::encode(&tree));
    out.extend_from_slice(&entity_pos_bytes(position, motion));
    out.extend_from_slice(&position.x.to_le_bytes());
    out.extend_from_slice(&position.y.to_le_bytes());
    out.extend_from_slice(&position.z.to_le_bytes());
    write_dotnet_string(&mut out, "item");
    out.extend_from_slice(&treeattr::encode(&treeattr::Tree::new()));
    out.extend_from_slice(&treeattr::encode(&treeattr::Tree::new()));
    Some(out)
}

/// Write access to a writable vanilla save copy.
pub struct VanillaSave {
    path: std::path::PathBuf,
    connection: Mutex<Connection>,
    template: Option<Vec<u8>>,
    /// Last written player fingerprint, used to skip unchanged offline
    /// players between autosaves.
    fingerprints: Mutex<HashMap<String, u64>>,
    /// Chunks that may still contain stale managed entities from the previous
    /// save. Discovered once from the source save, then updated from the live
    /// entity set after every successful write.
    entity_chunks: Mutex<Option<std::collections::HashSet<(i32, i32, i32)>>>,
    /// Block-entity positions written by the previous save. Positions that
    /// disappear are explicitly removed from their chunk.
    block_entity_positions: Mutex<std::collections::HashSet<(i32, i32, i32)>>,
}

#[derive(Debug, Default)]
pub struct SaveStats {
    pub chunks: usize,
    pub players: usize,
    pub unchanged_players: usize,
    pub skipped_players: usize,
}

impl VanillaSave {
    pub fn open(path: &Path, template: Option<Vec<u8>>) -> Result<Self> {
        if !path.is_file() {
            bail!("vanilla save copy does not exist: {}", path.display());
        }
        let connection = Connection::open(path)
            .with_context(|| format!("open writable vanilla save {}", path.display()))?;
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .context("set vanilla save journal mode")?;
        connection
            .pragma_update(None, "synchronous", "NORMAL")
            .context("set vanilla save synchronous mode")?;
        connection
            .busy_timeout(std::time::Duration::from_secs(10))
            .context("set vanilla save busy timeout")?;
        // The vanilla schema has a non-unique playeruid index. Older builds
        // and interrupted saves can leave duplicate rows; keep the newest row
        // for each UID before writing.
        connection
            .execute(
                "DELETE FROM playerdata WHERE rowid NOT IN \
                 (SELECT MAX(rowid) FROM playerdata GROUP BY playeruid)",
                [],
            )
            .context("deduplicate vanilla playerdata")?;
        Ok(Self {
            path: path.to_path_buf(),
            connection: Mutex::new(connection),
            template,
            fingerprints: Mutex::new(HashMap::new()),
            entity_chunks: Mutex::new(None),
            block_entity_positions: Mutex::new(std::collections::HashSet::new()),
        })
    }

    /// Write chunks produced by native worldgen into the writable vanilla
    /// save. Existing rows are replaced; normal block edits are still applied
    /// on top during the regular save pass.
    pub fn write_generated_chunks(&self, rows: &[((i32, i32, i32), Vec<u8>)]) -> Result<usize> {
        if rows.is_empty() {
            return Ok(0);
        }
        let mut connection = self
            .connection
            .lock()
            .expect("vanilla save connection lock");
        let transaction = connection
            .transaction()
            .context("begin generated chunk transaction")?;
        {
            let mut statement = transaction
                .prepare_cached("INSERT OR REPLACE INTO chunk (position, data) VALUES (?1, ?2)")
                .context("prepare generated chunk write")?;
            for (key, data) in rows {
                statement
                    .execute(params![to_chunk_index(key.0, key.1, key.2) as i64, data])
                    .context("write generated chunk")?;
            }
        }
        transaction
            .commit()
            .context("commit generated chunk transaction")?;
        Ok(rows.len())
    }

    /// `IMapRegion.AddGeneratedStructure` for regions that already have a
    /// saved row: append each structure not already listed. Every other
    /// field is preserved byte-for-byte. Returns the regions changed.
    pub fn append_map_region_structures(
        &self,
        rows: &[((i32, i32), Vec<Vec<u8>>)],
    ) -> Result<Vec<(i32, i32)>> {
        let mut changed = Vec::new();
        if rows.is_empty() {
            return Ok(changed);
        }
        let mut connection = self
            .connection
            .lock()
            .expect("vanilla save connection lock");
        let transaction = connection
            .transaction()
            .context("begin map region structure transaction")?;
        {
            let mut select = transaction
                .prepare_cached("SELECT data FROM mapregion WHERE position = ?1")
                .context("prepare map region structure read")?;
            let mut write = transaction
                .prepare_cached("INSERT OR REPLACE INTO mapregion (position, data) VALUES (?1, ?2)")
                .context("prepare map region structure write")?;
            for ((rx, rz), structures) in rows {
                let position = to_chunk_index(*rx, 0, *rz) as i64;
                let existing: Option<Vec<u8>> =
                    select.query_row(params![position], |row| row.get(0)).ok();
                let Some(existing) = existing else {
                    continue;
                };
                let mut fields = parse_fields(&existing).context("parse mapregion")?;
                let mut known: std::collections::HashSet<(String, i32, i32, i32)> = fields
                    .iter()
                    .filter(|field| field.tag == 11)
                    .filter_map(field_payload)
                    .filter_map(crate::official::generated_structure_key)
                    .collect();
                let mut added = false;
                for structure in structures {
                    let Some(key) = crate::official::generated_structure_key(structure) else {
                        continue;
                    };
                    if known.insert(key) {
                        fields.push(field_bytes(11, structure));
                        added = true;
                    }
                }
                if added {
                    write
                        .execute(params![position, encode_fields(&fields)])
                        .context("write map region structures")?;
                    changed.push((*rx, *rz));
                }
            }
        }
        transaction
            .commit()
            .context("commit map region structure transaction")?;
        Ok(changed)
    }

    /// Persist map-region rows for regions generated by this server.
    pub fn write_generated_map_regions(&self, rows: &[((i32, i32), Vec<u8>)]) -> Result<usize> {
        if rows.is_empty() {
            return Ok(0);
        }
        let mut connection = self
            .connection
            .lock()
            .expect("vanilla save connection lock");
        let transaction = connection
            .transaction()
            .context("begin generated map region transaction")?;
        {
            let mut statement = transaction
                .prepare_cached("INSERT OR REPLACE INTO mapregion (position, data) VALUES (?1, ?2)")
                .context("prepare generated map region write")?;
            for ((rx, rz), data) in rows {
                statement
                    .execute(params![to_chunk_index(*rx, 0, *rz) as i64, data])
                    .context("write generated map region")?;
            }
        }
        transaction
            .commit()
            .context("commit generated map region transaction")?;
        Ok(rows.len())
    }

    /// Vanilla `CorruptionProtection`: ask SQLite to verify cell sizes while
    /// reading, which surfaces page corruption early.
    pub fn set_corruption_protection(&self, enabled: bool) {
        let connection = self
            .connection
            .lock()
            .expect("vanilla save connection lock");
        let _ = connection.pragma_update(None, "cell_size_check", enabled);
    }

    /// Delete chunk and map-chunk rows for the given columns, matching
    /// `WorldManager.DeleteChunkColumn`. Region rows are left alone.
    pub fn delete_columns(&self, columns: &[(i32, i32)], y_count: i32) -> Result<usize> {
        if columns.is_empty() {
            return Ok(0);
        }
        let mut connection = self
            .connection
            .lock()
            .expect("vanilla save connection lock");
        let transaction = connection
            .transaction()
            .context("begin chunk deletion transaction")?;
        let mut deleted = 0usize;
        {
            let mut chunk = transaction
                .prepare_cached("DELETE FROM chunk WHERE position = ?1")
                .context("prepare chunk deletion")?;
            let mut map_chunk = transaction
                .prepare_cached("DELETE FROM mapchunk WHERE position = ?1")
                .context("prepare map chunk deletion")?;
            for (cx, cz) in columns {
                for cy in 0..y_count.max(1) {
                    deleted += chunk
                        .execute(params![to_chunk_index(*cx, cy, *cz) as i64])
                        .context("delete chunk row")?;
                }
                map_chunk
                    .execute(params![to_chunk_index(*cx, 0, *cz) as i64])
                    .context("delete map chunk row")?;
            }
        }
        transaction
            .commit()
            .context("commit chunk deletion transaction")?;
        *self.entity_chunks.lock().expect("entity chunk cache lock") = None;
        self.block_entity_positions
            .lock()
            .expect("block entity position lock")
            .clear();
        Ok(deleted)
    }

    /// Delete map-region rows (vanilla `WorldManager.DeleteMapRegion`).
    pub fn delete_map_regions(&self, regions: &[(i32, i32)]) -> Result<usize> {
        if regions.is_empty() {
            return Ok(0);
        }
        let mut connection = self
            .connection
            .lock()
            .expect("vanilla save connection lock");
        let transaction = connection
            .transaction()
            .context("begin map region deletion transaction")?;
        let mut deleted = 0usize;
        {
            let mut statement = transaction
                .prepare_cached("DELETE FROM mapregion WHERE position = ?1")
                .context("prepare map region deletion")?;
            for (rx, rz) in regions {
                deleted += statement
                    .execute(params![to_chunk_index(*rx, 0, *rz) as i64])
                    .context("delete map region row")?;
            }
        }
        transaction
            .commit()
            .context("commit map region deletion transaction")?;
        Ok(deleted)
    }

    pub fn save(&self, state: &ServerState) -> Result<SaveStats> {
        let relit = state.world.light_store.take_dirty();
        let result = self.save_with_light(state, &relit);
        if result.is_err() {
            // Keep relit light layers for the next save attempt.
            state.world.light_store.mark_dirty(relit.keys().copied());
        }
        result
    }

    fn save_with_light(
        &self,
        state: &ServerState,
        relit: &HashMap<(i32, i32, i32), crate::relight::SavedChunkLight>,
    ) -> Result<SaveStats> {
        let official = state
            .world
            .official()
            .context("vanilla save writer needs an official save base")?;
        let mut connection = self
            .connection
            .lock()
            .expect("vanilla save connection lock");
        let transaction = connection.transaction().context("begin save transaction")?;
        let mut stats = SaveStats::default();

        let gamedata: Vec<u8> = transaction
            .query_row("SELECT data FROM gamedata LIMIT 1", [], |row| row.get(0))
            .context("read gamedata for patching")?;
        let patched = patch_gamedata(&gamedata, state, &official)?;
        transaction
            .execute(
                "INSERT OR REPLACE INTO gamedata (savegameid, data) VALUES (1, ?1)",
                params![patched],
            )
            .context("write gamedata")?;

        // Vanilla stores each map region's weather simulation in the
        // `weatherState` moddata entry of its mapregion row, and consumed
        // locator-map structures in `consumedStrucLocPos`.
        let mut region_moddata: Vec<(i32, i32, &str, Vec<u8>)> = state
            .weather
            .native_states()
            .into_iter()
            .map(|(rx, rz, data)| (rx, rz, "weatherState", data))
            .collect();
        region_moddata.extend(
            state
                .mobs
                .consumed_structure_states()
                .into_iter()
                .map(|(rx, rz, data)| (rx, rz, "consumedStrucLocPos", data)),
        );
        if !region_moddata.is_empty() {
            let mut select = transaction
                .prepare_cached("SELECT data FROM mapregion WHERE position = ?1")
                .context("prepare mapregion weather read")?;
            let mut write = transaction
                .prepare_cached("INSERT OR REPLACE INTO mapregion (position, data) VALUES (?1, ?2)")
                .context("prepare mapregion weather write")?;
            for (rx, rz, key, value) in region_moddata {
                let position = to_chunk_index(rx, 0, rz) as i64;
                let existing: Option<Vec<u8>> =
                    select.query_row(params![position], |row| row.get(0)).ok();
                let Some(existing) = existing else {
                    continue;
                };
                let patched = patch_map_region_moddata(&existing, key, &value)?;
                write
                    .execute(params![position, patched])
                    .context("write mapregion weather")?;
            }
        }

        // Vanilla stores rain heights, snow accumulation and the snow-update
        // timestamp directly in the mapchunk row.
        let snow_states = state.snow.native_states();
        let rain_overrides = state.world.rain_height_overrides_by_chunk();
        let mut map_chunks: std::collections::BTreeSet<(i32, i32)> =
            std::collections::BTreeSet::new();
        map_chunks.extend(snow_states.iter().map(|(cx, cz, _, _)| (*cx, *cz)));
        map_chunks.extend(rain_overrides.keys().copied());
        if !map_chunks.is_empty() {
            let mut select = transaction
                .prepare_cached("SELECT data FROM mapchunk WHERE position = ?1")
                .context("prepare mapchunk weather read")?;
            let mut write = transaction
                .prepare_cached("INSERT OR REPLACE INTO mapchunk (position, data) VALUES (?1, ?2)")
                .context("prepare mapchunk weather write")?;
            for key in map_chunks {
                let position = to_chunk_index(key.0, 0, key.1) as i64;
                let existing: Option<Vec<u8>> =
                    select.query_row(params![position], |row| row.get(0)).ok();
                let Some(existing) = existing else {
                    continue;
                };
                let snow = snow_states
                    .iter()
                    .find(|(cx, cz, _, _)| (*cx, *cz) == key)
                    .map(|(_, _, accum, _)| accum);
                let mods: Vec<(&str, Vec<u8>)> = snow_states
                    .iter()
                    .find(|(cx, cz, _, _)| (*cx, *cz) == key)
                    .map(|(_, _, _, last)| {
                        vec![("lastSnowAccumUpdateTotalHours", encode_proto_double(*last))]
                    })
                    .unwrap_or_default();
                let patched = patch_map_chunk(
                    &existing,
                    rain_overrides.get(&key).map(Vec::as_slice),
                    snow,
                    &mods,
                )?;
                write
                    .execute(params![position, patched])
                    .context("write mapchunk weather")?;
            }
        }

        let mut edited = state.world.edited_chunks();
        edited.extend(relit.keys().copied());
        let mut block_entities: HashMap<(i32, i32, i32), Vec<((i32, i32, i32), Vec<u8>)>> =
            HashMap::new();
        let tracked_block_entities = crate::session::tracked_block_entities(state);
        let current_block_entity_positions: std::collections::HashSet<(i32, i32, i32)> =
            tracked_block_entities
                .iter()
                .map(|(pos, _, _)| *pos)
                .collect();
        for (pos, chunk, data) in tracked_block_entities {
            edited.insert(chunk);
            block_entities.entry(chunk).or_default().push((pos, data));
        }
        let mut previous_block_entity_positions = self
            .block_entity_positions
            .lock()
            .expect("vanilla save block entity position lock");
        let mut removed_block_entities: HashMap<(i32, i32, i32), Vec<(i32, i32, i32)>> =
            HashMap::new();
        for pos in previous_block_entity_positions.difference(&current_block_entity_positions) {
            let chunk = (
                pos.0.div_euclid(32),
                pos.1.div_euclid(32),
                pos.2.div_euclid(32),
            );
            edited.insert(chunk);
            removed_block_entities.entry(chunk).or_default().push(*pos);
        }
        let mut live_entities: HashMap<(i32, i32, i32), Vec<(i64, Vec<u8>)>> = HashMap::new();
        for (id, code, class_name, position, motion, watched_attributes, attributes) in
            state.mobs.save_entities()
        {
            let chunk = (
                (position.x.floor() as i32).div_euclid(32),
                (position.y.floor() as i32).div_euclid(32),
                (position.z.floor() as i32).div_euclid(32),
            );
            live_entities.entry(chunk).or_default().push((
                id,
                entity_agent_blob(
                    id,
                    &class_name,
                    &code,
                    position,
                    motion,
                    &watched_attributes,
                    &attributes,
                ),
            ));
        }
        for (id, class_name, code, position, motion, tree, block_code, initial_pos) in
            state.generic.save_entities()
        {
            let chunk = (
                (position.x.floor() as i32).div_euclid(32),
                (position.y.floor() as i32).div_euclid(32),
                (position.z.floor() as i32).div_euclid(32),
            );
            live_entities.entry(chunk).or_default().push((
                id,
                generic_entity_blob(
                    id,
                    &class_name,
                    &code,
                    position,
                    motion,
                    &tree,
                    block_code.as_deref(),
                    initial_pos,
                ),
            ));
        }
        for (id, raw) in state.generic.save_raw_entities() {
            let Some(position) = state.generic.position(id) else {
                continue;
            };
            let chunk = (
                (position.x.floor() as i32).div_euclid(32),
                (position.y.floor() as i32).div_euclid(32),
                (position.z.floor() as i32).div_euclid(32),
            );
            live_entities.entry(chunk).or_default().push((id, raw));
        }
        for (id, stack, position, motion) in state.entities.save_entities() {
            let Some(blob) = item_entity_blob(&official, id, &stack, position, motion) else {
                continue;
            };
            let chunk = (
                (position.x.floor() as i32).div_euclid(32),
                (position.y.floor() as i32).div_euclid(32),
                (position.z.floor() as i32).div_euclid(32),
            );
            live_entities.entry(chunk).or_default().push((id, blob));
        }
        for (id, class_name, code, stack, position, motion) in state.projectiles.save_entities() {
            let chunk = (
                (position.x.floor() as i32).div_euclid(32),
                (position.y.floor() as i32).div_euclid(32),
                (position.z.floor() as i32).div_euclid(32),
            );
            live_entities.entry(chunk).or_default().push((
                id,
                projectile_blob(&official, id, &class_name, &code, &stack, position, motion),
            ));
        }
        {
            let mut seen = std::collections::HashSet::new();
            let mut duplicates = Vec::new();
            for entities in live_entities.values() {
                for (id, _) in entities {
                    if !seen.insert(*id) {
                        duplicates.push(*id);
                    }
                }
            }
            if !duplicates.is_empty() {
                warn!("vanilla save duplicate live entity ids: {duplicates:?}");
            }
        }
        let mut managed_entity_classes = state.mobs.entity_classes();
        managed_entity_classes.extend(state.generic.entity_classes());
        let managed_raw_entity_ids = state.generic.raw_entity_ids();
        managed_entity_classes.insert("EntityItem".to_string());
        managed_entity_classes.insert("EntityProjectile".to_string());
        managed_entity_classes.insert("EntityThrownItem".to_string());
        let mut previous_entity_chunks = self
            .entity_chunks
            .lock()
            .expect("vanilla save entity chunk lock");
        let mut entity_chunks = previous_entity_chunks.take().unwrap_or_else(|| {
            // First save in this process: remove stale managed entities that
            // the source save carried in its chunk entity lists.
            official.entity_chunk_keys()
        });
        entity_chunks.extend(live_entities.keys().copied());
        edited.extend(entity_chunks.iter().copied());
        {
            let mut statement = transaction
                .prepare_cached("INSERT OR REPLACE INTO chunk (position, data) VALUES (?1, ?2)")
                .context("prepare chunk write")?;
            for key in edited {
                let edits = state.world.block_edits_in_chunk(key);
                let fluid_edits = state.world.liquid_edits_in_chunk(key);
                let decors = state.world.decor_edits_for_chunk(key);
                let extras = block_entities.get(&key).map(Vec::as_slice).unwrap_or(&[]);
                let removed_entities = removed_block_entities
                    .get(&key)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let extra_entities = if entity_chunks.contains(&key) {
                    Some(live_entities.get(&key).map(Vec::as_slice).unwrap_or(&[]))
                } else {
                    None
                };
                let Some(data) = official.chunk_save_bytes(
                    key,
                    &edits,
                    &fluid_edits,
                    decors.as_deref(),
                    extras,
                    removed_entities,
                    extra_entities,
                    &managed_entity_classes,
                    &managed_raw_entity_ids,
                    relit.get(&key),
                ) else {
                    debug!(
                        "vanilla save: no source chunk {}/{}/{} to update",
                        key.0, key.1, key.2
                    );
                    continue;
                };
                statement
                    .execute(params![to_chunk_index(key.0, key.1, key.2) as i64, data])
                    .context("write edited chunk")?;
                stats.chunks += 1;
            }
        }

        let inventories = state.world.all_player_inventories();
        let positions = state.world.all_last_positions();
        // Overlay connected players' live hunger/health. World survival is
        // only updated on disconnect and would otherwise lag by a full session.
        let mut survival = state.world.all_survival_states();
        for player in state.world.players() {
            let mut current = player.survival_state();
            current.health = if player.alive.load(std::sync::atomic::Ordering::Acquire) {
                let health = player.health_value();
                (health.is_finite() && health > 0.0).then_some(health)
            } else {
                None
            };
            survival.insert(player.uid.clone(), current);
        }
        let uids = state.world.all_player_uids();
        let online: HashMap<String, (i64, String, Position, (f64, f64, f64))> = state
            .world
            .players()
            .into_iter()
            .map(|player| {
                let (_, _, _, _, _, motion) = player.rotation_and_motion();
                (
                    player.uid.clone(),
                    (
                        player.entity_id,
                        player.name.clone(),
                        player.position(),
                        motion,
                    ),
                )
            })
            .collect();
        let previous_fingerprints = self
            .fingerprints
            .lock()
            .expect("vanilla save fingerprints lock")
            .clone();
        let mut next_fingerprints = previous_fingerprints.clone();
        let default_spawn = Position {
            x: state.config.spawn_x as f64 + 0.5,
            y: state.config.spawn_y as f64,
            z: state.config.spawn_z as f64 + 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let template = self
            .template
            .clone()
            .or_else(|| official.player_entity_template());
        {
            let mut select = transaction
                .prepare_cached("SELECT data FROM playerdata WHERE playeruid = ?1")
                .context("prepare playerdata read")?;
            let mut update = transaction
                .prepare_cached("UPDATE playerdata SET data = ?1 WHERE playeruid = ?2")
                .context("prepare playerdata update")?;
            let mut insert = transaction
                .prepare_cached("INSERT INTO playerdata (playeruid, data) VALUES (?1, ?2)")
                .context("prepare playerdata insert")?;
            for uid in uids {
                let inventory = inventories.get(&uid).cloned().unwrap_or_default();
                let position = positions
                    .get(&uid)
                    .copied()
                    .or_else(|| online.get(&uid).map(|entry| entry.2))
                    .or_else(|| state.world.player_spawn(&uid))
                    .unwrap_or(default_spawn);
                let motion = online
                    .get(&uid)
                    .map(|entry| entry.3)
                    .unwrap_or((0.0, 0.0, 0.0));
                let character = state.world.character(&uid);
                let survival_state = survival.get(&uid);
                let game_mode = state
                    .world
                    .game_mode(&uid)
                    .unwrap_or_else(|| state.config.game_mode_id());
                let move_speed = state.world.move_speed(&uid).unwrap_or(64).max(1) as f32 / 64.0;
                let spawn = state.world.player_spawn(&uid).or(Some(default_spawn));
                let online_entry = online.get(&uid);
                let online_name = online_entry.map(|entry| entry.1.as_str());
                let stored_name = state.world.player_name(&uid);
                let name = online_name.or(stored_name.as_deref());
                let fingerprint = player_fingerprint(
                    &uid,
                    &inventory,
                    Some(position),
                    survival_state,
                    character.as_ref(),
                    game_mode,
                    move_speed,
                    spawn,
                    name,
                    online_entry,
                );
                if online_entry.is_none() && previous_fingerprints.get(&uid) == Some(&fingerprint) {
                    stats.unchanged_players += 1;
                    continue;
                }
                let existing_data: Option<Vec<u8>> =
                    select.query_row(params![uid], |row| row.get(0)).ok();
                let existing = existing_data
                    .as_deref()
                    .and_then(|data| PlayerDataRead::decode(data).ok());
                let existing_map = existing
                    .as_ref()
                    .map(|data| data.inventories.clone())
                    .unwrap_or_default();
                let entity_template = existing
                    .as_ref()
                    .and_then(|data| data.entity_player.clone())
                    .or_else(|| official.player_entity_blob(&uid))
                    .or_else(|| template.clone());
                let Some(entity_template) = entity_template else {
                    stats.skipped_players += 1;
                    continue;
                };
                let map = build_inventory_map(&official, &uid, &inventory, &existing_map);
                let entity_id = online_entry.map(|entry| entry.0);
                let Some(entity) = patch_player_entity(
                    &entity_template,
                    entity_id,
                    name,
                    &uid,
                    position,
                    motion,
                    survival_state,
                    character.as_ref(),
                ) else {
                    stats.skipped_players += 1;
                    continue;
                };
                let death_setting = state
                    .world
                    .death_waypointing(&uid)
                    .map(crate::waypoints::encode_bool_moddata);
                let data = patch_player_data(
                    existing_data.as_deref().unwrap_or_default(),
                    &uid,
                    &map,
                    &entity,
                    game_mode,
                    move_speed,
                    inventory.active_slot,
                    spawn,
                    death_setting
                        .as_deref()
                        .map(|value| ("deathWaypointing", value)),
                );
                if existing_data.as_deref() == Some(data.as_slice()) {
                    next_fingerprints.insert(uid.clone(), fingerprint);
                    stats.players += 1;
                    continue;
                }
                if update
                    .execute(params![data, uid])
                    .context("update playerdata row")?
                    == 0
                {
                    insert
                        .execute(params![uid, data])
                        .context("insert playerdata row")?;
                }
                next_fingerprints.insert(uid, fingerprint);
                stats.players += 1;
            }
        }

        // The proprietary side table from earlier builds is no longer used
        // once the native moddata payloads are in this transaction.
        transaction
            .execute("DROP TABLE IF EXISTS vsserver", [])
            .context("drop legacy server state table")?;
        transaction.commit().context("commit save transaction")?;
        // Chunks with only unmanaged entities are preserved as-is and do not
        // need another rewrite. Track only chunks that held live managed
        // entities; they must be revisited when those entities move or die.
        *previous_entity_chunks = Some(live_entities.keys().copied().collect());
        *previous_block_entity_positions = current_block_entity_positions;
        *self
            .fingerprints
            .lock()
            .expect("vanilla save fingerprints lock") = next_fingerprints;
        // Fold the WAL back into the main database so the file is a
        // self-contained `.vcdbs` after every save (backups/copies do not
        // have to remember the sidecar files).
        if let Err(err) = connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);") {
            warn!("vanilla save WAL checkpoint failed: {err:#}");
        }
        info!(
            "vanilla save: {} chunk(s), {} player(s) written, {} unchanged, {} skipped -> {}",
            stats.chunks,
            stats.players,
            stats.unchanged_players,
            stats.skipped_players,
            self.path.display()
        );
        Ok(stats)
    }
}

fn field_payload(field: &RawField) -> Option<&[u8]> {
    let mut offset = 0usize;
    let tag = read_varint(&field.bytes, &mut offset)?;
    if tag & 7 != 2 {
        return None;
    }
    let len = read_varint(&field.bytes, &mut offset)? as usize;
    field.bytes.get(offset..offset + len)
}

/// Patch one map-region moddata entry while preserving every other
/// map-region field and moddata entry.
fn patch_map_region_moddata(data: &[u8], key: &str, value: &[u8]) -> Result<Vec<u8>> {
    let mut fields = parse_fields(data).context("parse mapregion")?;
    let mut entries = Vec::new();
    for field in &fields {
        if field.tag != 9 {
            continue;
        }
        if let Some(payload) = field_payload(field) {
            if let Ok(entry) = ChunkModEntry::decode(payload) {
                entries.push(entry);
            }
        }
    }
    entries.retain(|entry| entry.key.as_deref() != Some(key));
    entries.push(ChunkModEntry {
        key: Some(key.to_string()),
        value: Some(value.to_vec()),
    });
    fields.retain(|field| field.tag != 9);
    for entry in entries {
        fields.push(field_bytes(9, &entry.encode_to_vec()));
    }
    Ok(encode_fields(&fields))
}

/// Patch the native `ServerMapChunk` rain-height, snow-accumulation and
/// moddata fields. All other FastSerializer fields are preserved byte-for-byte.
fn patch_map_chunk(
    data: &[u8],
    rain_overrides: Option<&[(usize, u16)]>,
    snow: Option<&[f32; 1024]>,
    mod_updates: &[(&str, Vec<u8>)],
) -> Result<Vec<u8>> {
    let mut fields = parse_fields(data).context("parse mapchunk")?;
    if let Some(overrides) = rain_overrides {
        let mut heights = Vec::new();
        for field in &fields {
            if field.tag != 3 {
                continue;
            }
            let mut offset = 0usize;
            while offset < field.bytes.len() {
                let key = read_varint(&field.bytes, &mut offset);
                let Some(key) = key else { break };
                match key & 7 {
                    0 => {
                        if let Some(value) = read_varint(&field.bytes, &mut offset) {
                            heights.push(value as u16);
                        }
                    }
                    2 => {
                        if let Some(len) = read_varint(&field.bytes, &mut offset) {
                            let Some(packed) = field.bytes.get(offset..offset + len as usize)
                            else {
                                break;
                            };
                            offset += len as usize;
                            let mut packed_offset = 0usize;
                            while let Some(value) = read_varint(packed, &mut packed_offset) {
                                heights.push(value as u16);
                            }
                        }
                    }
                    _ => break,
                }
            }
        }
        if heights.len() < 1024 {
            if let Ok(saved) = crate::official::SavedMapChunkProto::decode(data) {
                let fallback = if saved.rain_height_map.is_empty() {
                    &saved.terrain_height_map
                } else {
                    &saved.rain_height_map
                };
                for (index, value) in fallback.iter().enumerate().take(1024) {
                    if heights.len() <= index {
                        heights.push(*value as u16);
                    } else if heights[index] == 0 {
                        heights[index] = *value as u16;
                    }
                }
            }
        }
        heights.resize(1024, 0);
        for (index, height) in overrides {
            if *index < heights.len() {
                heights[*index] = *height;
            }
        }
        fields.retain(|field| field.tag != 3);
        for height in heights {
            fields.push(field_varint(3, u64::from(height)));
        }
    }
    if let Some(snow) = snow {
        let mut packed = Vec::with_capacity(snow.len() * 4);
        for value in snow {
            packed.extend_from_slice(&value.to_le_bytes());
        }
        fields.retain(|field| field.tag != 18);
        fields.push(field_bytes(18, &packed));
    }
    if !mod_updates.is_empty() {
        let mut entries = fields
            .iter()
            .find(|field| field.tag == 1)
            .and_then(field_payload)
            .and_then(crate::official::decode_moddata_dictionary)
            .unwrap_or_default();
        for (key, value) in mod_updates {
            entries.retain(|entry| entry.key.as_deref() != Some(*key));
            entries.push(ChunkModEntry {
                key: Some((*key).to_string()),
                value: Some(value.clone()),
            });
        }
        let mut encoded = Vec::new();
        for entry in entries {
            let message = entry.encode_to_vec();
            encoded.push(0x0a);
            write_varint(&mut encoded, message.len() as u64);
            encoded.extend_from_slice(&message);
        }
        fields.retain(|field| field.tag != 1);
        fields.push(field_bytes(1, &encoded));
    }
    Ok(encode_fields(&fields))
}

fn encode_proto_double(value: f64) -> Vec<u8> {
    let mut out = Vec::with_capacity(9);
    out.push(0x09);
    out.extend_from_slice(&value.to_le_bytes());
    out
}

fn claim_bytes(claim: &crate::claims::Claim) -> Vec<u8> {
    let mut out = Vec::new();
    for area in &claim.areas {
        let mut cuboid = Vec::new();
        for (tag, value) in [
            (1, area.x1),
            (2, area.y1),
            (3, area.z1),
            (4, area.x2),
            (5, area.y2),
            (6, area.z2),
        ] {
            cuboid.extend_from_slice(&field_varint(tag, value as u32 as u64).bytes);
        }
        out.extend_from_slice(&field_bytes(1, &cuboid).bytes);
    }
    out.extend_from_slice(&field_varint(2, claim.protection_level as u32 as u64).bytes);
    out.extend_from_slice(&field_bytes(4, claim.owner_uid.as_bytes()).bytes);
    out.extend_from_slice(&field_bytes(6, claim.owner_name.as_bytes()).bytes);
    out.extend_from_slice(&field_bytes(7, claim.description.as_bytes()).bytes);
    for (uid, flags) in &claim.permitted {
        let mut entry = Vec::new();
        entry.extend_from_slice(&field_bytes(1, uid.as_bytes()).bytes);
        entry.extend_from_slice(&field_varint(2, u64::from(*flags)).bytes);
        out.extend_from_slice(&field_bytes(9, &entry).bytes);
    }
    for (uid, name) in &claim.permitted_names {
        let mut entry = Vec::new();
        entry.extend_from_slice(&field_bytes(1, uid.as_bytes()).bytes);
        entry.extend_from_slice(&field_bytes(2, name.as_bytes()).bytes);
        out.extend_from_slice(&field_bytes(10, &entry).bytes);
    }
    for (group_uid, flags) in &claim.permitted_groups {
        let mut entry = Vec::new();
        entry.extend_from_slice(&field_varint(1, *group_uid as u32 as u64).bytes);
        entry.extend_from_slice(&field_varint(2, u64::from(*flags)).bytes);
        out.extend_from_slice(&field_bytes(8, &entry).bytes);
    }
    out.extend_from_slice(&field_varint(11, u64::from(claim.allow_use_everyone)).bytes);
    out.extend_from_slice(&field_varint(12, u64::from(claim.allow_traverse_everyone)).bytes);
    out
}

fn patch_gamedata(data: &[u8], state: &ServerState, official: &OfficialWorld) -> Result<Vec<u8>> {
    let mut fields = parse_fields(data).context("parse gamedata")?;
    let total = state.world.total_seconds();
    let start = state.world.total_seconds_start();
    let mut max_entity = 0i64;
    for player in state.world.players() {
        max_entity = max_entity.max(player.entity_id);
    }
    for id in state.mobs.ids() {
        max_entity = max_entity.max(id);
    }
    for id in state.entities.item_ids() {
        max_entity = max_entity.max(id);
    }
    for id in state.projectiles.ids() {
        max_entity = max_entity.max(id);
    }

    replace_field(&mut fields, field_varint(12, total as u64));
    replace_field(&mut fields, field_varint(38, start as u64));
    if let Some(existing) = field_varint_value(&fields, 10) {
        max_entity = max_entity.max(existing as i64);
    }
    replace_field(&mut fields, field_varint(10, max_entity as u64));
    replace_field(&mut fields, field_varint(37, 2));
    replace_field(&mut fields, field_bytes(21, b"1.22.7"));
    replace_field(
        &mut fields,
        field_varint(23, u64::from(state.config.mob_spawning)),
    );
    let info = official.info();
    replace_field(&mut fields, field_varint(1, info.map_size_x as u64));
    replace_field(&mut fields, field_varint(2, info.map_size_y as u64));
    replace_field(&mut fields, field_varint(3, info.map_size_z as u64));
    if let Some(seed) = info.seed {
        replace_field(&mut fields, field_varint(7, seed as u32 as u64));
    }
    let spawn = Position {
        x: state.config.spawn_x as f64 + 0.5,
        y: state.config.spawn_y as f64,
        z: state.config.spawn_z as f64 + 0.5,
        yaw: 0.0,
        pitch: 0.0,
    };
    let spawn_bytes = encode_spawn(spawn);
    replace_field(&mut fields, field_bytes(40, &spawn_bytes));
    fields.retain(|field| field.tag != 27);
    for claim in state.world.all_claims() {
        fields.push(field_bytes(27, &claim_bytes(&claim)));
    }
    replace_mod_data(&mut fields, "temporalStormData", &state.storms.encode());
    if let Some(bytes) = state.timeswitch.save_bytes() {
        replace_mod_data(&mut fields, "timeswitchPos", &bytes);
    }
    replace_mod_data(&mut fields, "dialogueData", &state.variables.encode());
    replace_mod_data(
        &mut fields,
        "rifts",
        &crate::rifts::encode_saved_rifts(&state.world.rifts()),
    );
    replace_mod_data(
        &mut fields,
        "auctionsData",
        &state.auctions.encode_for_save(official),
    );
    replace_mod_data(
        &mut fields,
        "playerMapMarkers_v2",
        &crate::waypoints::encode_list(&state.world.waypoints()),
    );
    for (uid, readings) in state.prospecting.snapshot() {
        replace_mod_data(
            &mut fields,
            &format!("oreMapMarkers-{uid}"),
            &crate::prospecting::encode_list(&readings),
        );
    }
    replace_mod_data(
        &mut fields,
        "vsWorldState",
        &state.world.encode_save_bytes()?,
    );
    replace_mod_data(
        &mut fields,
        "vsEntityState",
        &crate::persistence::encode_state(state)?,
    );
    replace_mod_data(&mut fields, "vsNativePersistence", &[1]);
    if let Some(weather) = state.world.rift_weather() {
        replace_mod_data(
            &mut fields,
            "riftweather",
            &crate::rifts::encode_saved_rift_weather(&weather),
        );
    }
    Ok(encode_fields(&fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player_data_template() -> Vec<u8> {
        let mut fields = Vec::new();
        fields.push(field_varint(8, 1536));
        fields.push(field_bytes(11, b"unknown"));
        fields.push(map_entry("creative-test", &[0]));
        fields.push(field_bytes(3, b"old-entity"));
        encode_fields(&fields)
    }

    #[test]
    fn raw_field_patch_preserves_unknown_tags() {
        let original = player_data_template();
        let patched = patch_player_data(
            &original,
            "uid",
            &HashMap::from([
                ("hotbar-uid".to_string(), vec![1, 2, 3]),
                ("creative-test".to_string(), vec![0]),
            ]),
            b"entity",
            1,
            1.0,
            2,
            Some(Position::default()),
            Some(("deathWaypointing", &[0x08, 0x01])),
        );
        let fields = parse_fields(&patched).unwrap();
        assert!(fields.iter().any(|field| field.tag == 8));
        assert!(fields.iter().any(|field| field.tag == 11));
        let mod_entry = fields
            .iter()
            .find(|field| field.tag == 15)
            .and_then(|field| {
                let mut offset = 0;
                let _key = read_varint(&field.bytes, &mut offset)?;
                let len = read_varint(&field.bytes, &mut offset)?;
                field
                    .bytes
                    .get(offset..offset + len as usize)
                    .and_then(|payload| ChunkModEntry::decode(payload).ok())
            })
            .expect("player moddata");
        assert_eq!(mod_entry.key.as_deref(), Some("deathWaypointing"));
        assert_eq!(mod_entry.value.as_deref(), Some(&[0x08, 0x01][..]));
        let decoded = PlayerDataRead::decode(patched.as_slice()).unwrap();
        assert_eq!(decoded.player_uid.as_deref(), Some("uid"));
        assert_eq!(decoded.entity_player.as_deref(), Some(b"entity".as_slice()));
        assert_eq!(decoded.game_mode, Some(1));
        assert_eq!(decoded.selected_hotbar_slot, Some(2));
        assert_eq!(decoded.inventories.get("hotbar-uid"), Some(&vec![1, 2, 3]));
        assert_eq!(decoded.inventories.get("creative-test"), Some(&vec![0]));
    }

    fn player_entity_template() -> Vec<u8> {
        let mut out = Vec::new();
        write_dotnet_string(&mut out, "EntityPlayer");
        write_dotnet_string(&mut out, "1.22.7");
        out.extend_from_slice(&99i64.to_le_bytes());
        let tree = vec![
            (
                "playerUID".to_string(),
                treeattr::Attr::Str("old-uid".to_string()),
            ),
            (
                "health".to_string(),
                treeattr::Attr::Tree(vec![
                    ("currenthealth".to_string(), treeattr::Attr::Float(10.0)),
                    ("basemaxhealth".to_string(), treeattr::Attr::Float(15.0)),
                ]),
            ),
        ];
        out.extend_from_slice(&treeattr::encode(&tree));
        out.extend_from_slice(&[0u8; 64]); // EntityPos
        out.extend_from_slice(&[0u8; 24]); // PositionBeforeFalling
        write_dotnet_string(&mut out, "player");
        out.extend_from_slice(&treeattr::encode(&treeattr::Tree::new()));
        out.extend_from_slice(&treeattr::encode(&treeattr::Tree::new()));
        out.extend_from_slice(&0i32.to_le_bytes()); // EntityControls
        out.extend_from_slice(&[0u8; 64]); // final EntityPos copy
        out
    }

    #[test]
    fn player_entity_patch_updates_pose_identity_and_survival() {
        let template = player_entity_template();
        let mut survival = crate::survival::SurvivalState::default();
        survival.health = Some(12.0);
        survival.base_max_health = 15.0;
        survival.saturation = 800.0;
        survival.max_saturation = 1000.0;
        let character = SavedCharacter {
            character_class: Some("hunter".to_string()),
            voice_type: Some("alto".to_string()),
            ..Default::default()
        };
        let position = Position {
            x: 10.5,
            y: 64.25,
            z: -3.5,
            yaw: 1.25,
            pitch: -0.5,
        };
        let patched = patch_player_entity(
            &template,
            Some(42),
            Some("Player"),
            "new-uid",
            position,
            (1.0, 0.0, -2.0),
            Some(&survival),
            Some(&character),
        )
        .unwrap();

        let mut offset = 0;
        assert_eq!(
            read_dotnet_string(&patched, &mut offset).as_deref(),
            Some("EntityPlayer")
        );
        assert_eq!(
            read_dotnet_string(&patched, &mut offset).as_deref(),
            Some("1.22.7")
        );
        assert_eq!(
            i64::from_le_bytes(patched[offset..offset + 8].try_into().unwrap()),
            42
        );
        offset += 8;
        let (tree, consumed) = treeattr::decode(&patched[offset..]).unwrap();
        assert_eq!(
            treeattr::get_string_path(&tree, "playerUID").as_deref(),
            Some("new-uid")
        );
        assert_eq!(
            treeattr::get_float_path(&tree, "health/currenthealth"),
            Some(12.0)
        );
        assert_eq!(
            treeattr::get_string_path(&tree, "characterClass").as_deref(),
            Some("hunter")
        );
        assert!(matches!(
            tree.iter().find(|(key, _)| key == "temporalStability"),
            Some((_, treeattr::Attr::Double(_)))
        ));
        let pos = offset + consumed;
        assert_eq!(
            f64::from_le_bytes(patched[pos..pos + 8].try_into().unwrap()),
            10.5
        );
        assert_eq!(
            f64::from_le_bytes(patched[pos + 8..pos + 16].try_into().unwrap()),
            64.25
        );
        assert_eq!(
            f32::from_le_bytes(patched[pos + 28..pos + 32].try_into().unwrap()),
            1.25
        );
        // The wrapper's final EntityPos copy is what vanilla reads on load.
        let final_pos = &patched[patched.len() - 64..];
        assert_eq!(
            f64::from_le_bytes(final_pos[0..8].try_into().unwrap()),
            10.5
        );
        assert_eq!(
            f64::from_le_bytes(final_pos[8..16].try_into().unwrap()),
            64.25
        );
        assert_eq!(
            f64::from_le_bytes(final_pos[16..24].try_into().unwrap()),
            -3.5
        );
        assert_eq!(
            f32::from_le_bytes(final_pos[28..32].try_into().unwrap()),
            1.25
        );
    }
}

#[test]
fn mapchunk_patch_preserves_fields_and_writes_rain_snow_moddata() {
    let existing = crate::official::SavedMapChunkProto {
        moddata: Some({
            let entry = ChunkModEntry {
                key: Some("existing".to_string()),
                value: Some(vec![1, 2, 3]),
            }
            .encode_to_vec();
            let mut bytes = vec![0x0a];
            write_varint(&mut bytes, entry.len() as u64);
            bytes.extend_from_slice(&entry);
            bytes
        }),
        rain_height_map: vec![100; 1024],
        terrain_height_map: vec![101; 1024],
        ymax: Some(128),
        snow_accum: vec![1.0; 1024],
    };
    let mut snow = [2.0f32; 1024];
    snow[5] = -0.5;
    let patched = patch_map_chunk(
        &existing.encode_to_vec(),
        Some(&[(0, 150), (1023, 99)]),
        Some(&snow),
        &[("lastSnowAccumUpdateTotalHours", encode_proto_double(12.5))],
    )
    .unwrap();
    let decoded = crate::official::SavedMapChunkProto::decode(patched.as_slice()).unwrap();
    assert_eq!(decoded.rain_height_map[0], 150);
    assert_eq!(decoded.rain_height_map[1023], 99);
    assert_eq!(decoded.terrain_height_map[0], 101);
    assert_eq!(decoded.ymax, Some(128));
    assert_eq!(decoded.snow_accum[0], 2.0);
    assert_eq!(decoded.snow_accum[5], -0.5);
    let entries =
        crate::official::decode_moddata_dictionary(decoded.moddata.as_deref().unwrap()).unwrap();
    assert!(entries
        .iter()
        .any(|entry| entry.key.as_deref() == Some("existing")));
    let last = entries
        .iter()
        .find(|entry| entry.key.as_deref() == Some("lastSnowAccumUpdateTotalHours"))
        .and_then(|entry| entry.value.as_deref())
        .unwrap();
    assert_eq!(crate::official::decode_proto_double(last), Some(12.5));
}

#[test]
fn mapregion_patch_preserves_other_moddata_entries() {
    let existing = ChunkModEntry {
        key: Some("existing".to_string()),
        value: Some(vec![9]),
    };
    let data = encode_fields(&[
        field_varint(1, 7),
        field_bytes(9, &existing.encode_to_vec()),
    ]);
    let patched = patch_map_region_moddata(&data, "weatherState", &[4, 5, 6]).unwrap();
    let fields = parse_fields(&patched).unwrap();
    assert!(fields.iter().any(|field| field.tag == 1));
    let mut entries = Vec::new();
    for field in fields.iter().filter(|field| field.tag == 9) {
        entries.push(ChunkModEntry::decode(field_payload(field).unwrap()).unwrap());
    }
    assert_eq!(entries.len(), 2);
    assert!(entries
        .iter()
        .any(|entry| entry.key.as_deref() == Some("existing")));
    assert_eq!(
        entries
            .iter()
            .find(|entry| entry.key.as_deref() == Some("weatherState"))
            .and_then(|entry| entry.value.as_deref()),
        Some(&[4, 5, 6][..])
    );
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    #[derive(Clone, PartialEq, Message)]
    struct Area {
        #[prost(int32, optional, tag = "1")]
        x1: Option<i32>,
        #[prost(int32, optional, tag = "2")]
        y1: Option<i32>,
        #[prost(int32, optional, tag = "3")]
        z1: Option<i32>,
        #[prost(int32, optional, tag = "4")]
        x2: Option<i32>,
        #[prost(int32, optional, tag = "5")]
        y2: Option<i32>,
        #[prost(int32, optional, tag = "6")]
        z2: Option<i32>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct Claim {
        #[prost(message, repeated, tag = "1")]
        areas: Vec<Area>,
        #[prost(int32, optional, tag = "2")]
        protection: Option<i32>,
        #[prost(string, optional, tag = "4")]
        owner_uid: Option<String>,
        #[prost(string, optional, tag = "6")]
        owner_name: Option<String>,
        #[prost(string, optional, tag = "7")]
        description: Option<String>,
        #[prost(map = "int32, int32", tag = "8")]
        permitted_groups: HashMap<i32, i32>,
        #[prost(map = "string, int32", tag = "9")]
        permitted: HashMap<String, i32>,
        #[prost(map = "string, string", tag = "10")]
        permitted_names: HashMap<String, String>,
        #[prost(bool, optional, tag = "11")]
        allow_use: Option<bool>,
        #[prost(bool, optional, tag = "12")]
        allow_traverse: Option<bool>,
    }

    #[test]
    fn land_claim_wire_shape_round_trips() {
        let claim = crate::claims::Claim {
            owner_uid: "uid".to_string(),
            owner_name: "Owner".to_string(),
            description: "home".to_string(),
            protection_level: 2,
            areas: vec![crate::claims::Cuboid {
                x1: 1,
                y1: 2,
                z1: 3,
                x2: 11,
                y2: 12,
                z2: 13,
            }],
            permitted: HashMap::from([("friend".to_string(), 3)]),
            permitted_names: HashMap::from([("friend".to_string(), "Friend".to_string())]),
            permitted_groups: HashMap::from([(7, 5)]),
            allow_use_everyone: true,
            allow_traverse_everyone: false,
        };
        let decoded = Claim::decode(claim_bytes(&claim).as_slice()).unwrap();
        assert_eq!(decoded.owner_uid.as_deref(), Some("uid"));
        assert_eq!(decoded.areas[0].z2, Some(13));
        assert_eq!(decoded.permitted.get("friend"), Some(&3));
        assert_eq!(decoded.permitted_groups.get(&7), Some(&5));
        assert_eq!(decoded.allow_use, Some(true));
    }

    #[test]
    fn entity_blobs_expose_class_id_and_code() {
        let position = Position {
            x: 1.5,
            y: 64.0,
            z: -2.5,
            yaw: 0.5,
            pitch: 0.0,
        };
        let watched = treeattr::encode(&vec![
            (
                "health".to_string(),
                treeattr::Attr::Tree(vec![
                    ("currenthealth".to_string(), treeattr::Attr::Float(10.0)),
                    ("basemaxhealth".to_string(), treeattr::Attr::Float(15.0)),
                ]),
            ),
            ("entityDead".to_string(), treeattr::Attr::Int(0)),
        ]);
        let mob = entity_agent_blob(
            7,
            "EntityDrifter",
            "drifter-normal",
            position,
            (0.0, 0.0, 0.0),
            &watched,
            &treeattr::encode(&treeattr::Tree::new()),
        );
        let mut offset = 0;
        assert_eq!(
            read_dotnet_string(&mob, &mut offset).as_deref(),
            Some("EntityDrifter")
        );
        assert_eq!(
            read_dotnet_string(&mob, &mut offset).as_deref(),
            Some("1.22.7")
        );
        assert_eq!(
            i64::from_le_bytes(mob[offset..offset + 8].try_into().unwrap()),
            7
        );
    }

    #[test]
    fn region_structures_append_without_duplicates() {
        let dir = std::env::temp_dir().join(format!("vs-vcdb-structs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("world.vcdbs");
        let structure = |code: &str, x: i32| {
            crate::official::encode_generated_structure(&crate::official::SavedGeneratedStructure {
                code: code.to_string(),
                group: None,
                x1: x,
                y1: 2,
                z1: 3,
                x2: x + 5,
                y2: 7,
                z2: 8,
                suppress_rivulets: false,
                suppress_trees_and_shrubs: false,
            })
        };
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE playerdata (playeruid TEXT, data BLOB);\
                     CREATE TABLE chunk (position INTEGER PRIMARY KEY, data BLOB);\
                     CREATE TABLE mapchunk (position INTEGER PRIMARY KEY, data BLOB);\
                     CREATE TABLE mapregion (position INTEGER PRIMARY KEY, data BLOB);",
                )
                .unwrap();
            let row = encode_fields(&[field_varint(19, 3), field_bytes(11, &structure("ruin/a", 1))]);
            connection
                .execute(
                    "INSERT INTO mapregion (position, data) VALUES (?1, ?2)",
                    params![to_chunk_index(3, 0, 4) as i64, row],
                )
                .unwrap();
        }
        let save = VanillaSave::open(&path, None).expect("open save");
        let changed = save
            .append_map_region_structures(&[
                ((3, 4), vec![structure("ruin/a", 1), structure("ruin/b", 10)]),
                ((5, 5), vec![structure("ruin/c", 1)]),
            ])
            .unwrap();
        assert_eq!(changed, vec![(3, 4)]);
        let connection = Connection::open(&path).unwrap();
        let data: Vec<u8> = connection
            .query_row(
                "SELECT data FROM mapregion WHERE position = ?1",
                params![to_chunk_index(3, 0, 4) as i64],
                |row| row.get(0),
            )
            .unwrap();
        let fields = parse_fields(&data).unwrap();
        assert!(fields.iter().any(|field| field.tag == 19));
        let codes: Vec<String> = fields
            .iter()
            .filter(|field| field.tag == 11)
            .filter_map(field_payload)
            .filter_map(crate::official::generated_structure_key)
            .map(|key| key.0)
            .collect();
        assert_eq!(codes, ["ruin/a", "ruin/b"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn consumed_location_moddata_matches_protobuf_net() {
        // protobuf-net `List<Vec3i>`: field 1 per element, zero members omitted.
        let data = crate::official::encode_vec3i_list(&[(1, 0, 300)]);
        assert_eq!(data, [0x0a, 0x05, 0x08, 0x01, 0x18, 0xac, 0x02]);
        assert_eq!(crate::official::decode_vec3i_list(&data), [(1, 0, 300)]);
        assert_eq!(crate::official::decode_int_array(&[0x08, 0x02, 0x08, 0x05]), [2, 5]);
    }

    #[test]
    fn chunk_and_region_deletion_removes_the_matching_rows() {
        let dir = std::env::temp_dir().join(format!("vs-vcdb-delete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("world.vcdbs");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE playerdata (playeruid TEXT, data BLOB);\
                     CREATE TABLE chunk (position INTEGER PRIMARY KEY, data BLOB);\
                     CREATE TABLE mapchunk (position INTEGER PRIMARY KEY, data BLOB);\
                     CREATE TABLE mapregion (position INTEGER PRIMARY KEY, data BLOB);",
                )
                .unwrap();
            for cy in 0..2 {
                connection
                    .execute(
                        "INSERT INTO chunk (position, data) VALUES (?1, ?2)",
                        params![to_chunk_index(1, cy, 2) as i64, vec![0u8]],
                    )
                    .unwrap();
            }
            connection
                .execute(
                    "INSERT INTO chunk (position, data) VALUES (?1, ?2)",
                    params![to_chunk_index(9, 0, 9) as i64, vec![0u8]],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO mapchunk (position, data) VALUES (?1, ?2)",
                    params![to_chunk_index(1, 0, 2) as i64, vec![0u8]],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO mapregion (position, data) VALUES (?1, ?2)",
                    params![to_chunk_index(3, 0, 4) as i64, vec![0u8]],
                )
                .unwrap();
        }
        let save = VanillaSave::open(&path, None).expect("open save");
        assert_eq!(save.delete_columns(&[(1, 2)], 2).expect("delete chunks"), 2);
        assert_eq!(save.delete_map_regions(&[(3, 4)]).expect("delete region"), 1);
        let connection = Connection::open(&path).unwrap();
        let chunks: i64 = connection
            .query_row("SELECT COUNT(*) FROM chunk", [], |row| row.get(0))
            .unwrap();
        let mapchunks: i64 = connection
            .query_row("SELECT COUNT(*) FROM mapchunk", [], |row| row.get(0))
            .unwrap();
        let regions: i64 = connection
            .query_row("SELECT COUNT(*) FROM mapregion", [], |row| row.get(0))
            .unwrap();
        assert_eq!((chunks, mapchunks, regions), (1, 0, 0));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
