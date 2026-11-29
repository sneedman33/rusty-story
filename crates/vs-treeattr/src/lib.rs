//! Minimal TreeAttribute parser/serializer used to patch the captured player
//! entity data for the connecting client.
//!
//! The game's TreeAttribute format is:
//!   repeated { attributeId:u8, key:string, value:... } 0x00
//! where strings are .NET BinaryWriter strings (7-bit length + UTF-8).

use anyhow::{bail, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct ItemStackAttr {
    pub class: i32,
    pub id: i32,
    pub size: i32,
    pub attributes: Tree,
}

impl ItemStackAttr {
    pub fn from_proto(stack: &vs_proto::ItemStack) -> Self {
        Self {
            class: stack.item_class.unwrap_or(0),
            id: stack.item_id.unwrap_or(0),
            size: stack.stack_size.unwrap_or(0),
            attributes: stack
                .attributes
                .as_deref()
                .and_then(|data| decode(data).ok().map(|(tree, _)| tree))
                .unwrap_or_default(),
        }
    }

    /// Convert back to the wire representation used by server/client packets.
    pub fn to_proto(&self) -> vs_proto::ItemStack {
        vs_proto::ItemStack {
            item_class: Some(self.class),
            item_id: Some(self.id),
            stack_size: Some(self.size),
            attributes: if self.attributes.is_empty() {
                None
            } else {
                Some(encode(&self.attributes))
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Attr {
    Int(i32),
    Long(i64),
    Double(f64),
    Float(f32),
    Str(String),
    Tree(Tree),
    ItemStack(Option<ItemStackAttr>),
    ByteArray(Vec<u8>),
    Bool(bool),
    StringArray(Vec<String>),
    IntArray(Vec<i32>),
    FloatArray(Vec<f32>),
    DoubleArray(Vec<f64>),
    TreeArray(Vec<Tree>),
    LongArray(Vec<i64>),
    BoolArray(Vec<bool>),
}

pub type Tree = Vec<(String, Attr)>;

fn read_itemstack(data: &[u8], off: &mut usize) -> Result<Option<ItemStackAttr>> {
    let is_null = read_bool(data, off)?;
    if is_null {
        return Ok(None);
    }
    let class = read_i32(data, off)?;
    let id = read_i32(data, off)?;
    let size = read_i32(data, off)?;
    let attributes = parse_tree(data, off)?;
    Ok(Some(ItemStackAttr {
        class,
        id,
        size,
        attributes,
    }))
}

fn write_itemstack(out: &mut Vec<u8>, stack: &Option<ItemStackAttr>) {
    match stack {
        None => out.push(1),
        Some(stack) => {
            out.push(0);
            out.extend_from_slice(&stack.class.to_le_bytes());
            out.extend_from_slice(&stack.id.to_le_bytes());
            out.extend_from_slice(&stack.size.to_le_bytes());
            write_tree(out, &stack.attributes);
        }
    }
}

fn read_u8(data: &[u8], off: &mut usize) -> Result<u8> {
    let value = *data.get(*off).ok_or_else(|| anyhow::anyhow!("eof"))?;
    *off += 1;
    Ok(value)
}

fn read_i16(data: &[u8], off: &mut usize) -> Result<i16> {
    let bytes = data
        .get(*off..*off + 2)
        .ok_or_else(|| anyhow::anyhow!("eof"))?;
    *off += 2;
    Ok(i16::from_le_bytes(bytes.try_into().unwrap()))
}

fn read_i32(data: &[u8], off: &mut usize) -> Result<i32> {
    let bytes = data
        .get(*off..*off + 4)
        .ok_or_else(|| anyhow::anyhow!("eof"))?;
    *off += 4;
    Ok(i32::from_le_bytes(bytes.try_into().unwrap()))
}

fn read_i64(data: &[u8], off: &mut usize) -> Result<i64> {
    let bytes = data
        .get(*off..*off + 8)
        .ok_or_else(|| anyhow::anyhow!("eof"))?;
    *off += 8;
    Ok(i64::from_le_bytes(bytes.try_into().unwrap()))
}

fn read_f32(data: &[u8], off: &mut usize) -> Result<f32> {
    Ok(f32::from_bits(read_i32(data, off)? as u32))
}

fn read_f64(data: &[u8], off: &mut usize) -> Result<f64> {
    Ok(f64::from_bits(read_i64(data, off)? as u64))
}

fn read_bool(data: &[u8], off: &mut usize) -> Result<bool> {
    Ok(read_u8(data, off)? != 0)
}

fn read_string(data: &[u8], off: &mut usize) -> Result<String> {
    let mut length = 0usize;
    let mut shift = 0;
    loop {
        let byte = read_u8(data, off)?;
        length |= ((byte & 0x7f) as usize) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 28 {
            bail!("string length too large");
        }
    }
    let bytes = data
        .get(*off..*off + length)
        .ok_or_else(|| anyhow::anyhow!("eof string"))?;
    *off += length;
    Ok(String::from_utf8_lossy(bytes).to_string())
}

fn write_string(out: &mut Vec<u8>, value: &str) {
    let bytes = value.as_bytes();
    let mut length = bytes.len();
    loop {
        let mut byte = (length & 0x7f) as u8;
        length >>= 7;
        if length != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if length == 0 {
            break;
        }
    }
    out.extend_from_slice(bytes);
}

fn parse_tree(data: &[u8], off: &mut usize) -> Result<Tree> {
    let mut tree = Vec::new();
    loop {
        let id = read_u8(data, off)?;
        if id == 0 {
            return Ok(tree);
        }
        let key = read_string(data, off)?;
        let value = match id {
            1 => Attr::Int(read_i32(data, off)?),
            2 => Attr::Long(read_i64(data, off)?),
            3 => Attr::Double(read_f64(data, off)?),
            4 => Attr::Float(read_f32(data, off)?),
            5 => Attr::Str(read_string(data, off)?),
            6 => Attr::Tree(parse_tree(data, off)?),
            7 => Attr::ItemStack(read_itemstack(data, off)?),
            8 => {
                let length = read_i16(data, off)? as usize;
                let bytes = data
                    .get(*off..*off + length)
                    .ok_or_else(|| anyhow::anyhow!("eof byte array"))?;
                *off += length;
                Attr::ByteArray(bytes.to_vec())
            }
            9 => Attr::Bool(read_bool(data, off)?),
            10 => {
                let count = read_i32(data, off)? as usize;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(read_string(data, off)?);
                }
                Attr::StringArray(values)
            }
            11 => {
                let count = read_i32(data, off)? as usize;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(read_i32(data, off)?);
                }
                Attr::IntArray(values)
            }
            12 => {
                let count = read_i32(data, off)? as usize;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(read_f32(data, off)?);
                }
                Attr::FloatArray(values)
            }
            13 => {
                let count = read_i32(data, off)? as usize;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(read_f64(data, off)?);
                }
                Attr::DoubleArray(values)
            }
            14 => {
                let count = read_i32(data, off)? as usize;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(parse_tree(data, off)?);
                }
                Attr::TreeArray(values)
            }
            15 => {
                let count = read_i32(data, off)? as usize;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(read_i64(data, off)?);
                }
                Attr::LongArray(values)
            }
            16 => {
                let count = read_i32(data, off)? as usize;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(read_bool(data, off)?);
                }
                Attr::BoolArray(values)
            }
            other => bail!("unsupported TreeAttribute id {other}"),
        };
        tree.push((key, value));
    }
}

fn write_tree(out: &mut Vec<u8>, tree: &Tree) {
    for (key, value) in tree {
        out.push(attr_id(value));
        write_string(out, key);
        write_value(out, value);
    }
    out.push(0);
}

/// Read an integer attribute from a TreeAttribute blob.
fn attr_id(value: &Attr) -> u8 {
    match value {
        Attr::Int(_) => 1,
        Attr::Long(_) => 2,
        Attr::Double(_) => 3,
        Attr::Float(_) => 4,
        Attr::Str(_) => 5,
        Attr::Tree(_) => 6,
        Attr::ItemStack(_) => 7,
        Attr::ByteArray(_) => 8,
        Attr::Bool(_) => 9,
        Attr::StringArray(_) => 10,
        Attr::IntArray(_) => 11,
        Attr::FloatArray(_) => 12,
        Attr::DoubleArray(_) => 13,
        Attr::TreeArray(_) => 14,
        Attr::LongArray(_) => 15,
        Attr::BoolArray(_) => 16,
    }
}

/// Serialize one watched attribute for a `Packet_EntityAttributeUpdate`.
///
/// The game's partial update payload is the attribute id byte followed by the
/// attribute value; the path is carried separately in the packet.
pub fn encode_attribute(value: &Attr) -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    out.push(attr_id(value));
    write_value(&mut out, value);
    out
}

fn write_value(out: &mut Vec<u8>, value: &Attr) {
    match value {
        Attr::Int(v) => out.extend_from_slice(&v.to_le_bytes()),
        Attr::Long(v) => out.extend_from_slice(&v.to_le_bytes()),
        Attr::Double(v) => out.extend_from_slice(&v.to_le_bytes()),
        Attr::Float(v) => out.extend_from_slice(&v.to_le_bytes()),
        Attr::Str(v) => write_string(out, v),
        Attr::Tree(v) => write_tree(out, v),
        Attr::ItemStack(v) => write_itemstack(out, v),
        Attr::ByteArray(v) => {
            out.extend_from_slice(&(v.len() as i16).to_le_bytes());
            out.extend_from_slice(v);
        }
        Attr::Bool(v) => out.push(if *v { 1 } else { 0 }),
        Attr::StringArray(v) => {
            out.extend_from_slice(&(v.len() as i32).to_le_bytes());
            for item in v {
                write_string(out, item);
            }
        }
        Attr::IntArray(v) => {
            out.extend_from_slice(&(v.len() as i32).to_le_bytes());
            for item in v {
                out.extend_from_slice(&item.to_le_bytes());
            }
        }
        Attr::FloatArray(v) => {
            out.extend_from_slice(&(v.len() as i32).to_le_bytes());
            for item in v {
                out.extend_from_slice(&item.to_le_bytes());
            }
        }
        Attr::DoubleArray(v) => {
            out.extend_from_slice(&(v.len() as i32).to_le_bytes());
            for item in v {
                out.extend_from_slice(&item.to_le_bytes());
            }
        }
        Attr::TreeArray(v) => {
            out.extend_from_slice(&(v.len() as i32).to_le_bytes());
            for item in v {
                write_tree(out, item);
            }
        }
        Attr::LongArray(v) => {
            out.extend_from_slice(&(v.len() as i32).to_le_bytes());
            for item in v {
                out.extend_from_slice(&item.to_le_bytes());
            }
        }
        Attr::BoolArray(v) => {
            out.extend_from_slice(&(v.len() as i32).to_le_bytes());
            for item in v {
                out.push(if *item { 1 } else { 0 });
            }
        }
    }
}

/// Serialize one attribute value (without the leading type byte) exactly as
/// `SyncedTreeAttribute.GetDirtyPathData` expects it in a partial update.
#[allow(dead_code)]
pub fn attribute_payload(value: &Attr) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.push(attr_id(value));
    write_value(&mut out, value);
    out
}

/// Serialize a .NET BinaryWriter string (7-bit length prefix + UTF-8).
pub fn write_dotnet_string(out: &mut Vec<u8>, value: &str) {
    write_string(out, value);
}

/// Serialize a complete TreeAttribute blob, including the terminating zero.

/// Drop unused microblock materials and remap the cuboid material bytes.
///
/// Chiseled blocks placed by schematics keep the `meta-blocklayer` entry in
/// their material array even after `OnPlacementBySchematic` has
/// removed/replaced every cuboid that used it. The client still creates a
/// `VoxelMaterial` for every array entry, and that special meta material can
/// make `MeshData.AddColorMapIndex` throw while the chunk is tesselated
/// (Vintage Story issues #5156/#5172). Removing unused entries is visually
/// identical and avoids the client crash.
pub fn compact_microblock_materials(tree: &mut Tree) {
    let Some(materials) = tree
        .iter()
        .find_map(|(key, value)| match (key.as_str(), value) {
            ("materials", Attr::IntArray(ids)) => Some(ids.clone()),
            _ => None,
        })
    else {
        return;
    };
    let Some(cuboids) = tree
        .iter()
        .find_map(|(key, value)| match (key.as_str(), value) {
            ("cuboids", Attr::IntArray(ids)) => Some(ids.clone()),
            _ => None,
        })
    else {
        return;
    };
    if materials.is_empty() || cuboids.is_empty() {
        return;
    }
    let mut remap = vec![usize::MAX; materials.len()];
    let mut new_materials = Vec::new();
    let mut new_cuboids = Vec::with_capacity(cuboids.len());
    let mut changed = false;
    for raw in cuboids {
        let value = raw as u32;
        let index = ((value >> 24) & 0xFF) as usize;
        if index >= materials.len() {
            // Invalid material byte; the face can never mesh safely.
            changed = true;
            continue;
        }
        if remap[index] == usize::MAX {
            remap[index] = new_materials.len();
            new_materials.push(materials[index]);
        }
        let next = remap[index];
        if next != index {
            changed = true;
        }
        new_cuboids.push(((value & 0x00FF_FFFF) | ((next as u32) << 24)) as i32);
    }
    if !changed && new_materials.len() == materials.len() {
        return;
    }
    if let Some((_, Attr::IntArray(existing))) = tree.iter_mut().find(|(key, _)| key == "materials")
    {
        *existing = new_materials;
    }
    if let Some((_, Attr::IntArray(existing))) = tree.iter_mut().find(|(key, _)| key == "cuboids") {
        *existing = new_cuboids;
    }
}

pub fn encode(tree: &Tree) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    write_tree(&mut out, tree);
    out
}

/// Parse a complete TreeAttribute blob. Returns the tree and the number of
/// bytes consumed.
#[allow(dead_code)]
pub fn decode(data: &[u8]) -> Result<(Tree, usize)> {
    let mut off = 0;
    let tree = parse_tree(data, &mut off)?;
    Ok((tree, off))
}

/// Split an entity sync blob into (entity id, watched attributes, suffix).
///
/// Entity sync data starts with the little-endian entity id followed by the
/// watched attributes tree. Everything after the tree (position, code,
/// animation tree and tags) is kept verbatim so patching watched attributes
/// never loses body state.
pub fn split_entity_data(data: &[u8]) -> Option<(i64, Tree, Vec<u8>)> {
    if data.len() < 8 {
        return None;
    }
    let entity_id = i64::from_le_bytes(data[..8].try_into().ok()?);
    let mut off = 8;
    let tree = parse_tree(data, &mut off).ok()?;
    Some((entity_id, tree, data[off..].to_vec()))
}

pub fn join_entity_data(entity_id: i64, tree: &Tree, suffix: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + 64 + suffix.len());
    out.extend_from_slice(&entity_id.to_le_bytes());
    write_tree(&mut out, tree);
    out.extend_from_slice(suffix);
    out
}

/// Rewrite the position at the start of an entity sync suffix.
///
/// `EntityPos.ToBytes` starts with three little-endian doubles. The suffix
/// also contains a `PositionBeforeFalling` XYZ triplet at offset 64, which is
/// updated to the same value so respawn/fall tracking starts consistently.
pub fn set_entity_position(data: &[u8], x: f64, y: f64, z: f64) -> Option<Vec<u8>> {
    let (entity_id, tree, mut suffix) = split_entity_data(data)?;
    if suffix.len() < 88 {
        return None;
    }
    suffix[0..8].copy_from_slice(&x.to_le_bytes());
    suffix[8..16].copy_from_slice(&y.to_le_bytes());
    suffix[16..24].copy_from_slice(&z.to_le_bytes());
    suffix[64..72].copy_from_slice(&x.to_le_bytes());
    suffix[72..80].copy_from_slice(&y.to_le_bytes());
    suffix[80..88].copy_from_slice(&z.to_le_bytes());
    Some(join_entity_data(entity_id, &tree, &suffix))
}

/// Rewrite both position and view state in an entity sync blob.
///
/// Server attribute updates carry the complete `Entity` sync blob. If the
/// suffix is left at its original join position, every update also teleports
/// the client back there and restores stale head yaw/pitch. Patch the current
/// motion and look direction before publishing those frames.
#[allow(clippy::too_many_arguments)]
pub fn set_entity_state(
    data: &[u8],
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    head_yaw: f32,
    head_pitch: f32,
    motion: (f64, f64, f64),
) -> Option<Vec<u8>> {
    let (entity_id, mut tree, mut suffix) = split_entity_data(data)?;
    if suffix.len() < 88 {
        return None;
    }
    suffix[0..8].copy_from_slice(&x.to_le_bytes());
    suffix[8..16].copy_from_slice(&y.to_le_bytes());
    suffix[16..24].copy_from_slice(&z.to_le_bytes());
    suffix[24..28].copy_from_slice(&0f32.to_le_bytes());
    suffix[28..32].copy_from_slice(&yaw.to_le_bytes());
    suffix[32..36].copy_from_slice(&pitch.to_le_bytes());
    suffix[40..48].copy_from_slice(&motion.0.to_le_bytes());
    suffix[48..56].copy_from_slice(&motion.1.to_le_bytes());
    suffix[56..64].copy_from_slice(&motion.2.to_le_bytes());
    suffix[64..72].copy_from_slice(&x.to_le_bytes());
    suffix[72..80].copy_from_slice(&y.to_le_bytes());
    suffix[80..88].copy_from_slice(&z.to_le_bytes());
    set_float_path(&mut tree, "headYaw", head_yaw);
    set_float_path(&mut tree, "headPitch", head_pitch);
    Some(join_entity_data(entity_id, &tree, &suffix))
}

fn find_tree_mut<'a>(tree: &'a mut Tree, key: &str) -> Option<&'a mut Tree> {
    tree.iter_mut().find_map(|(k, value)| {
        if k == key {
            if let Attr::Tree(tree) = value {
                return Some(tree);
            }
        }
        None
    })
}

fn ensure_tree_mut<'a>(tree: &'a mut Tree, key: &str) -> &'a mut Tree {
    if !tree.iter().any(|(k, _)| k == key) {
        tree.push((key.to_string(), Attr::Tree(Vec::new())));
    }
    find_tree_mut(tree, key).expect("tree attribute just inserted")
}

fn split_path<'a>(path: &'a str) -> (Vec<&'a str>, &'a str) {
    let mut parts: Vec<&str> = path.split('/').collect();
    let leaf = parts.pop().unwrap_or(path);
    (parts, leaf)
}

fn leaf_tree_mut<'a>(tree: &'a mut Tree, path: &'a str) -> (&'a mut Tree, &'a str) {
    let (parents, leaf) = split_path(path);
    let mut current = tree;
    for parent in parents {
        current = ensure_tree_mut(current, parent);
    }
    (current, leaf)
}

fn set_path(tree: &mut Tree, path: &str, value: Attr) {
    let (target, leaf) = leaf_tree_mut(tree, path);
    if let Some((_, existing)) = target.iter_mut().find(|(key, _)| key == leaf) {
        *existing = value;
    } else {
        target.push((leaf.to_string(), value));
    }
}

pub fn set_int_path(tree: &mut Tree, path: &str, value: i32) {
    set_path(tree, path, Attr::Int(value));
}

pub fn set_float_path(tree: &mut Tree, path: &str, value: f32) {
    set_path(tree, path, Attr::Float(value));
}

#[allow(dead_code)]
pub fn set_double_path(tree: &mut Tree, path: &str, value: f64) {
    set_path(tree, path, Attr::Double(value));
}

pub fn set_string_path(tree: &mut Tree, path: &str, value: &str) {
    set_path(tree, path, Attr::Str(value.to_string()));
}

pub fn set_bytes_path(tree: &mut Tree, path: &str, value: &[u8]) {
    set_path(tree, path, Attr::ByteArray(value.to_vec()));
}

#[allow(dead_code)]
pub fn set_bool_path(tree: &mut Tree, path: &str, value: bool) {
    set_path(tree, path, Attr::Bool(value));
}

#[allow(dead_code)]
pub fn set_itemstack_path(tree: &mut Tree, path: &str, value: Option<ItemStackAttr>) {
    set_path(tree, path, Attr::ItemStack(value));
}

/// Read a float from a nested tree path such as `health/maxhealth`.
pub fn get_float_path(tree: &Tree, path: &str) -> Option<f32> {
    let mut parts = path.split('/').peekable();
    let mut current = tree;
    while let Some(part) = parts.next() {
        let (_, value) = current.iter().find(|(key, _)| key == part)?;
        if parts.peek().is_none() {
            return match value {
                Attr::Float(value) => Some(*value),
                Attr::Double(value) => Some(*value as f32),
                Attr::Int(value) => Some(*value as f32),
                _ => None,
            };
        }
        let Attr::Tree(next) = value else {
            return None;
        };
        current = next;
    }
    None
}

/// Read a string from a nested tree path.
pub fn get_string_path(tree: &Tree, path: &str) -> Option<String> {
    let mut parts = path.split('/').peekable();
    let mut current = tree;
    while let Some(part) = parts.next() {
        let (_, value) = current.iter().find(|(key, _)| key == part)?;
        if parts.peek().is_none() {
            return match value {
                Attr::Str(value) => Some(value.clone()),
                _ => None,
            };
        }
        let Attr::Tree(next) = value else {
            return None;
        };
        current = next;
    }
    None
}

pub fn get_int_attribute(data: &[u8], key: &str) -> Option<i32> {
    let mut off = 0;
    let tree = parse_tree(data, &mut off).ok()?;
    tree.iter().find_map(|(k, value)| {
        if k == key {
            if let Attr::Int(value) = value {
                return Some(*value);
            }
        }
        None
    })
}

/// Set (or add) an integer attribute in a TreeAttribute blob.
pub fn set_int_attribute(data: &[u8], key: &str, value: i32) -> Option<Vec<u8>> {
    let mut off = 0;
    let mut tree = parse_tree(data, &mut off).ok()?;
    if let Some((_, Attr::Int(existing))) = tree.iter_mut().find(|(k, _)| k == key) {
        *existing = value;
    } else {
        tree.push((key.to_string(), Attr::Int(value)));
    }
    let mut out = Vec::with_capacity(data.len() + 8);
    write_tree(&mut out, &tree);
    Some(out)
}

/// Advance past one TreeAttribute blob without keeping its values.
pub fn skip_tree(data: &[u8], off: &mut usize) -> Result<()> {
    parse_tree(data, off).map(|_| ())
}

fn set_string(tree: &mut Tree, key: &str, value: &str) {
    if let Some((_, Attr::Str(existing))) = tree.iter_mut().find(|(k, _)| k == key) {
        *existing = value.to_string();
    }
}

fn set_nametag(tree: &mut Tree, value: &str) {
    if let Some((_, Attr::Tree(nametag))) = tree.iter_mut().find(|(k, _)| k == "nametag") {
        set_string(nametag, "name", value);
    }
}

/// Patch the entity id, `playerUID` and `nametag.name` in an entity data blob.
///
/// The first eight bytes are the little-endian entity id; the rest is the
/// TreeAttribute payload plus the entity position suffix. Returns `None` if
/// the blob does not use the expected TreeAttribute layout.
pub fn patch_player_entity_data(
    data: &[u8],
    entity_id: i64,
    player_name: &str,
    player_uid: &str,
) -> Option<Vec<u8>> {
    if data.len() < 8 {
        return None;
    }
    let prefix = &data[..8];
    let mut off = 8;
    let mut tree = parse_tree(data, &mut off).ok()?;
    set_string(&mut tree, "playerUID", player_uid);
    set_string(&mut tree, "name", player_name);
    set_nametag(&mut tree, player_name);
    let suffix = &data[off..];

    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(prefix);
    out[..8].copy_from_slice(&entity_id.to_le_bytes());
    write_tree(&mut out, &tree);
    out.extend_from_slice(suffix);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_captured_player_entity_data() {
        let data = include_bytes!("../../../fixtures/1.22.7-playing/player_entity_data.bin");
        let patched = patch_player_entity_data(data, 42, "RealPlayer", "real-uid-1234").unwrap();
        assert!(patched.windows(10).any(|w| w == b"RealPlayer"));
        assert!(patched.windows(13).any(|w| w == b"real-uid-1234"));
        // The captured entity id prefix is replaced.
        assert_eq!(&patched[..8], &42i64.to_le_bytes());
    }

    #[test]
    fn patch_tree_strings() {
        let mut tree = Tree::new();
        tree.push(("playerUID".to_string(), Attr::Str("old-uid".to_string())));
        let mut nametag = Tree::new();
        nametag.push(("name".to_string(), Attr::Str("OldName".to_string())));
        tree.push(("nametag".to_string(), Attr::Tree(nametag)));
        tree.push(("health".to_string(), Attr::Float(15.0)));

        let mut data = 11i64.to_le_bytes().to_vec();
        write_tree(&mut data, &tree);
        data.extend_from_slice(b"tail");

        let patched = patch_player_entity_data(&data, 77, "NewName", "new-uid").unwrap();
        assert!(patched.windows(7).any(|w| w == b"new-uid"));
        assert!(patched.windows(7).any(|w| w == b"NewName"));
        assert_eq!(&patched[..8], &77i64.to_le_bytes());
        assert!(patched.ends_with(b"tail"));
    }

    #[test]
    fn entity_sync_position_can_be_rewritten() {
        let data = include_bytes!("../../../fixtures/1.22.7-playing/player_entity_data.bin");
        let patched = set_entity_position(data, 100.5, 64.25, -200.75).unwrap();
        let (_, _, suffix) = split_entity_data(&patched).unwrap();
        let x = f64::from_le_bytes(suffix[0..8].try_into().unwrap());
        let y = f64::from_le_bytes(suffix[8..16].try_into().unwrap());
        let z = f64::from_le_bytes(suffix[16..24].try_into().unwrap());
        assert_eq!((x, y, z), (100.5, 64.25, -200.75));
        let before_y = f64::from_le_bytes(suffix[72..80].try_into().unwrap());
        assert_eq!(before_y, 64.25);
    }

    #[test]
    fn captured_player_entity_can_be_repositioned_for_attribute_updates() {
        let data =
            include_bytes!("../../../fixtures/1.22.7-playing/player_entity_data.bin").to_vec();
        let patched = set_entity_state(
            &data,
            100.0,
            64.0,
            -200.0,
            0.5,
            0.1,
            0.6,
            0.2,
            (1.0, 2.0, 3.0),
        )
        .expect("player entity state patch");
        let (_, tree, suffix) = split_entity_data(&patched).unwrap();
        assert_eq!(f64::from_le_bytes(suffix[0..8].try_into().unwrap()), 100.0);
        assert_eq!(f32::from_le_bytes(suffix[28..32].try_into().unwrap()), 0.5);
        assert_eq!(get_float_path(&tree, "headYaw"), Some(0.6));
    }

    #[test]
    fn entity_state_updates_position_motion_and_look_direction() {
        let mut tree = Tree::new();
        tree.push(("entityId".to_string(), Attr::Long(1)));
        let mut data = Vec::new();
        data.extend_from_slice(&1i64.to_le_bytes());
        data.extend_from_slice(&encode(&tree));
        data.extend_from_slice(&0f64.to_le_bytes());
        data.extend_from_slice(&0f64.to_le_bytes());
        data.extend_from_slice(&0f64.to_le_bytes());
        data.extend_from_slice(&0f32.to_le_bytes());
        data.extend_from_slice(&0f32.to_le_bytes());
        data.extend_from_slice(&0f32.to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&0f64.to_le_bytes());
        data.extend_from_slice(&0f64.to_le_bytes());
        data.extend_from_slice(&0f64.to_le_bytes());
        data.extend_from_slice(&0f64.to_le_bytes());
        data.extend_from_slice(&0f64.to_le_bytes());
        data.extend_from_slice(&0f64.to_le_bytes());
        data.extend_from_slice(&[0u8; 8]);

        let patched = set_entity_state(
            &data,
            100.5,
            64.25,
            -200.75,
            1.25,
            -0.5,
            1.5,
            -0.25,
            (0.1, 0.2, 0.3),
        )
        .unwrap();
        let (_, tree, suffix) = split_entity_data(&patched).unwrap();
        assert_eq!(f64::from_le_bytes(suffix[0..8].try_into().unwrap()), 100.5);
        assert_eq!(f64::from_le_bytes(suffix[8..16].try_into().unwrap()), 64.25);
        assert_eq!(
            f64::from_le_bytes(suffix[16..24].try_into().unwrap()),
            -200.75
        );
        assert_eq!(f32::from_le_bytes(suffix[28..32].try_into().unwrap()), 1.25);
        assert_eq!(f32::from_le_bytes(suffix[32..36].try_into().unwrap()), -0.5);
        assert_eq!(f64::from_le_bytes(suffix[40..48].try_into().unwrap()), 0.1);
        assert_eq!(get_float_path(&tree, "headYaw"), Some(1.5));
        assert_eq!(get_float_path(&tree, "headPitch"), Some(-0.25));
    }

    #[test]
    fn itemstack_attributes_round_trip_and_nested_skin_paths() {
        let mut tree = Tree::new();
        tree.push((
            "itemstack".to_string(),
            Attr::ItemStack(Some(ItemStackAttr {
                class: 1,
                id: 42,
                size: 7,
                attributes: vec![("durability".to_string(), Attr::Int(1234))],
            })),
        ));
        set_string_path(&mut tree, "skinConfig/appliedParts/baseskin", "skin3");
        set_float_path(&mut tree, "health/currenthealth", 12.5);

        let encoded = encode(&tree);
        let (decoded, consumed) = decode(&encoded).unwrap();
        assert_eq!(consumed, encoded.len());
        let item = decoded
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("itemstack", Attr::ItemStack(Some(stack))) => Some(stack),
                _ => None,
            })
            .expect("itemstack attribute");
        assert_eq!(item.id, 42);
        assert_eq!(item.size, 7);
        assert!(treeattr_has_path(
            &decoded,
            "skinConfig/appliedParts/baseskin"
        ));
        assert!(treeattr_has_path(&decoded, "health/currenthealth"));
    }

    fn treeattr_has_path(tree: &Tree, path: &str) -> bool {
        let mut parts = path.split('/').peekable();
        let mut current = tree;
        while let Some(part) = parts.next() {
            let Some((_, value)) = current.iter().find(|(key, _)| key == part) else {
                return false;
            };
            if parts.peek().is_none() {
                return true;
            }
            let Attr::Tree(child) = value else {
                return false;
            };
            current = child;
        }
        false
    }
    #[test]
    fn microblock_material_compaction_drops_unused_meta() {
        let mut tree: Tree = vec![
            (
                "materials".to_string(),
                Attr::IntArray(vec![9575, 9, 12901]),
            ),
            (
                "cuboids".to_string(),
                Attr::IntArray(vec![
                    (0u32 << 24) as i32 | 0x010203,
                    (2u32 << 24) as i32 | 0x040506,
                ]),
            ),
        ];
        compact_microblock_materials(&mut tree);
        let materials = tree
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("materials", Attr::IntArray(ids)) => Some(ids.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(materials, vec![9575, 12901]);
        let cuboids = tree
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("cuboids", Attr::IntArray(ids)) => Some(ids.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(cuboids, vec![0x010203, ((1u32 << 24) | 0x040506) as i32]);
    }
}
