//! Server packet constructors.

use std::sync::Arc;

use prost::Message;
use vs_proto as proto;
use vs_wire::{encode_frame, COMPRESSION_THRESHOLD};

use crate::config::Config;

/// Entity id used by the captured fixture player entity.
pub const PLAYER_ENTITY_ID: i64 = 11;

pub fn encode(packet: &proto::Server) -> Vec<u8> {
    // Vintage Story's Cito serializers write every `int32` through
    // `ProtocolParser.WriteUInt32`, which truncates to 32 bits. Prost follows
    // the protobuf spec and sign-extends negative `int32` values to a 10-byte
    // varint; the client's `ReadUInt32` rejects those (most visibly in
    // MapRegion/ServerChunk headers when travelling into negative regions).
    // Encode packets carrying signed coordinates with the vanilla varint
    // rules instead.
    if let Some(id) = packet.id {
        match id {
            proto::server_id::MAP_REGION => {
                if let Some(map_region) = packet.map_region.as_ref() {
                    return wrap_server(id, 42, &encode_map_region_body(map_region));
                }
            }
            proto::server_id::MAP_CHUNK => {
                if let Some(map_chunk) = packet.map_chunk.as_ref() {
                    return wrap_server(id, 15, &encode_map_chunk_body(map_chunk));
                }
            }
            proto::server_id::UNLOAD_MAP_REGION => {
                if let Some(region) = packet.unload_map_region.as_ref() {
                    return wrap_server(id, 74, &encode_unload_map_region_body(region));
                }
            }
            proto::server_id::UNLOAD_SERVER_CHUNK => {
                if let Some(chunks) = packet.unload_chunk.as_ref() {
                    return wrap_server(id, 10, &encode_unload_chunks_body(chunks));
                }
            }
            proto::server_id::CHUNKS => {
                if let Some(chunks) = packet.chunks.as_ref() {
                    let mut body = Vec::new();
                    for chunk in &chunks.chunks {
                        body.extend_from_slice(&chunk_field(chunk));
                    }
                    return wrap_server(id, 9, &body);
                }
            }
            proto::server_id::BLOCK_ENTITIES => {
                if let Some(entities) = packet.block_entities.as_ref() {
                    return wrap_server(id, 48, &encode_block_entities_body(entities));
                }
            }
            proto::server_id::BLOCK_ENTITY_MESSAGE => {
                if let Some(message) = packet.block_entity_message.as_ref() {
                    return wrap_server(id, 44, &encode_block_entity_message_body(message));
                }
            }
            proto::server_id::BLOCK_DAMAGE => {
                if let Some(damage) = packet.block_damage.as_ref() {
                    return wrap_server(id, 64, &encode_block_damage_body(damage));
                }
            }
            proto::server_id::SOUND => {
                if let Some(sound) = packet.sound.as_ref() {
                    return wrap_server(id, 18, &encode_sound_body(sound));
                }
            }
            proto::server_id::SET_BLOCK => {
                if let Some(block) = packet.set_block.as_ref() {
                    return wrap_server(id, 5, &encode_set_block_body(block));
                }
            }
            proto::server_id::SET_DECORS => {
                if let Some(decors) = packet.set_decors.as_ref() {
                    let mut body = Vec::new();
                    write_bytes_opt(&mut body, 1, decors.set_decors.as_deref());
                    return wrap_server(id, 71, &body);
                }
            }
            proto::server_id::REMOVE_BLOCK_LIGHT => {
                if let Some(light) = packet.remove_block_light.as_ref() {
                    return wrap_server(id, 72, &encode_remove_block_light_body(light));
                }
            }
            _ => {}
        }
    }
    let mut buf = Vec::with_capacity(packet.encoded_len());
    packet
        .encode(&mut buf)
        .expect("Vec grows for encoded message");
    buf
}

fn wrap_server(id: i32, field: u32, body: &[u8]) -> Vec<u8> {
    let mut server = Vec::with_capacity(body.len() + 16);
    write_varint(&mut server, 90 << 3);
    write_varint(&mut server, id as u64);
    write_varint(&mut server, ((field as u64) << 3) | 2);
    write_varint(&mut server, body.len() as u64);
    server.extend_from_slice(body);
    server
}

fn write_int32_opt(out: &mut Vec<u8>, field: u32, value: Option<i32>) {
    if let Some(value) = value {
        write_varint(out, (field as u64) << 3);
        write_varint(out, value as u32 as u64);
    }
}

fn write_int64_opt(out: &mut Vec<u8>, field: u32, value: Option<i64>) {
    if let Some(value) = value {
        write_varint(out, (field as u64) << 3);
        write_varint(out, value as u64);
    }
}

fn write_bytes_opt(out: &mut Vec<u8>, field: u32, value: Option<&[u8]>) {
    if let Some(value) = value {
        write_varint(out, ((field as u64) << 3) | 2);
        write_varint(out, value.len() as u64);
        out.extend_from_slice(value);
    }
}

fn write_string_opt(out: &mut Vec<u8>, field: u32, value: Option<&str>) {
    if let Some(value) = value {
        write_varint(out, ((field as u64) << 3) | 2);
        write_varint(out, value.len() as u64);
        out.extend_from_slice(value.as_bytes());
    }
}

fn write_len_field(out: &mut Vec<u8>, field: u32, body: &[u8]) {
    write_varint(out, ((field as u64) << 3) | 2);
    write_varint(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn encode_entity_body(entity: &proto::Entity) -> Vec<u8> {
    let mut out = Vec::new();
    write_string_opt(&mut out, 1, entity.entity_type.as_deref());
    write_int64_opt(&mut out, 2, entity.entity_id);
    write_int32_opt(&mut out, 3, entity.simulation_range);
    write_bytes_opt(&mut out, 4, entity.data.as_deref());
    out
}

fn encode_block_entity_body(entity: &proto::BlockEntity) -> Vec<u8> {
    let mut out = Vec::new();
    write_string_opt(&mut out, 1, entity.classname.as_deref());
    write_int32_opt(&mut out, 2, entity.pos_x);
    write_int32_opt(&mut out, 3, entity.pos_y);
    write_int32_opt(&mut out, 4, entity.pos_z);
    write_bytes_opt(&mut out, 5, entity.data.as_deref());
    out
}

fn encode_server_chunk_body(chunk: &proto::ServerChunk) -> Vec<u8> {
    let mut out = Vec::new();
    write_bytes_opt(&mut out, 1, chunk.blocks.as_deref());
    write_bytes_opt(&mut out, 2, chunk.light.as_deref());
    write_bytes_opt(&mut out, 3, chunk.light_sat.as_deref());
    write_bytes_opt(&mut out, 15, chunk.liquids.as_deref());
    for value in &chunk.light_positions {
        write_varint(&mut out, 9 << 3);
        write_varint(&mut out, *value as u32 as u64);
    }
    write_int32_opt(&mut out, 4, chunk.x);
    write_int32_opt(&mut out, 5, chunk.y);
    write_int32_opt(&mut out, 6, chunk.z);
    for entity in &chunk.entities {
        write_len_field(&mut out, 7, &encode_entity_body(entity));
    }
    for entity in &chunk.block_entities {
        write_len_field(&mut out, 8, &encode_block_entity_body(entity));
    }
    write_bytes_opt(&mut out, 10, chunk.moddata.as_deref());
    write_int32_opt(&mut out, 11, chunk.empty);
    for value in &chunk.decors_pos {
        write_varint(&mut out, 12 << 3);
        write_varint(&mut out, *value as u32 as u64);
    }
    for value in &chunk.decors_ids {
        write_varint(&mut out, 13 << 3);
        write_varint(&mut out, *value as u32 as u64);
    }
    write_int32_opt(&mut out, 14, chunk.compver);
    out
}

fn encode_int_map_body(map: &proto::IntMap) -> Vec<u8> {
    let mut out = Vec::new();
    for value in &map.data {
        write_varint(&mut out, 1 << 3);
        write_varint(&mut out, *value as u32 as u64);
    }
    write_int32_opt(&mut out, 2, map.size);
    write_int32_opt(&mut out, 3, map.top_left_padding);
    write_int32_opt(&mut out, 4, map.bottom_right_padding);
    out
}

fn encode_generated_structure_body(structure: &proto::GeneratedStructure) -> Vec<u8> {
    let mut out = Vec::new();
    write_int32_opt(&mut out, 1, structure.x1);
    write_int32_opt(&mut out, 2, structure.y1);
    write_int32_opt(&mut out, 3, structure.z1);
    write_int32_opt(&mut out, 4, structure.x2);
    write_int32_opt(&mut out, 5, structure.y2);
    write_int32_opt(&mut out, 6, structure.z2);
    write_string_opt(&mut out, 7, structure.code.as_deref());
    write_string_opt(&mut out, 8, structure.group.as_deref());
    out
}

fn encode_map_region_body(region: &proto::MapRegion) -> Vec<u8> {
    let mut out = Vec::new();
    write_int32_opt(&mut out, 1, region.region_x);
    write_int32_opt(&mut out, 2, region.region_z);
    if let Some(map) = region.landform_map.as_ref() {
        write_len_field(&mut out, 3, &encode_int_map_body(map));
    }
    if let Some(map) = region.forest_map.as_ref() {
        write_len_field(&mut out, 4, &encode_int_map_body(map));
    }
    if let Some(map) = region.climate_map.as_ref() {
        write_len_field(&mut out, 5, &encode_int_map_body(map));
    }
    if let Some(map) = region.geologic_province_map.as_ref() {
        write_len_field(&mut out, 6, &encode_int_map_body(map));
    }
    for structure in &region.generated_structures {
        write_len_field(&mut out, 7, &encode_generated_structure_body(structure));
    }
    write_bytes_opt(&mut out, 8, region.moddata.as_deref());
    if let Some(map) = region.ocean_map.as_ref() {
        write_len_field(&mut out, 9, &encode_int_map_body(map));
    }
    out
}

fn encode_map_chunk_body(chunk: &proto::ServerMapChunk) -> Vec<u8> {
    let mut out = Vec::new();
    write_int32_opt(&mut out, 1, chunk.chunk_x);
    write_int32_opt(&mut out, 2, chunk.chunk_z);
    write_int32_opt(&mut out, 3, chunk.ymax);
    write_bytes_opt(&mut out, 5, chunk.rain_height_map.as_deref());
    write_bytes_opt(&mut out, 7, chunk.terrain_height_map.as_deref());
    write_bytes_opt(&mut out, 6, chunk.structures.as_deref());
    write_bytes_opt(&mut out, 8, chunk.moddata.as_deref());
    out
}

fn encode_unload_map_region_body(region: &proto::UnloadMapRegion) -> Vec<u8> {
    let mut out = Vec::new();
    write_int32_opt(&mut out, 1, region.region_x);
    write_int32_opt(&mut out, 2, region.region_z);
    out
}

fn encode_unload_chunks_body(chunks: &proto::UnloadServerChunk) -> Vec<u8> {
    let mut out = Vec::new();
    for value in &chunks.x {
        write_varint(&mut out, 1 << 3);
        write_varint(&mut out, *value as u32 as u64);
    }
    for value in &chunks.y {
        write_varint(&mut out, 2 << 3);
        write_varint(&mut out, *value as u32 as u64);
    }
    for value in &chunks.z {
        write_varint(&mut out, 3 << 3);
        write_varint(&mut out, *value as u32 as u64);
    }
    out
}

fn encode_block_entities_body(entities: &proto::BlockEntities) -> Vec<u8> {
    let mut out = Vec::new();
    for entity in &entities.block_entitites {
        write_len_field(&mut out, 1, &encode_block_entity_body(entity));
    }
    out
}

fn encode_block_entity_message_body(message: &proto::BlockEntityMessage) -> Vec<u8> {
    let mut out = Vec::new();
    write_int32_opt(&mut out, 1, message.x);
    write_int32_opt(&mut out, 2, message.y);
    write_int32_opt(&mut out, 3, message.z);
    write_int32_opt(&mut out, 4, message.packet_id);
    write_bytes_opt(&mut out, 5, message.data.as_deref());
    out
}

fn encode_block_damage_body(damage: &proto::BlockDamage) -> Vec<u8> {
    let mut out = Vec::new();
    write_int32_opt(&mut out, 1, damage.pos_x);
    write_int32_opt(&mut out, 2, damage.pos_y);
    write_int32_opt(&mut out, 3, damage.pos_z);
    write_int32_opt(&mut out, 4, damage.facing);
    write_int32_opt(&mut out, 5, damage.damage);
    out
}

fn encode_sound_body(sound: &proto::ServerSound) -> Vec<u8> {
    let mut out = Vec::new();
    write_string_opt(&mut out, 1, sound.name.as_deref());
    write_int32_opt(&mut out, 2, sound.x);
    write_int32_opt(&mut out, 3, sound.y);
    write_int32_opt(&mut out, 4, sound.z);
    write_int32_opt(&mut out, 5, sound.pitch);
    write_int32_opt(&mut out, 6, sound.range);
    write_int32_opt(&mut out, 7, sound.volume);
    write_int32_opt(&mut out, 8, sound.sound_type);
    out
}

fn encode_set_block_body(block: &proto::ServerSetBlock) -> Vec<u8> {
    let mut out = Vec::new();
    write_int32_opt(&mut out, 1, block.x);
    write_int32_opt(&mut out, 2, block.y);
    write_int32_opt(&mut out, 3, block.z);
    write_int32_opt(&mut out, 4, block.block_type);
    out
}

fn encode_remove_block_light_body(light: &proto::RemoveBlockLight) -> Vec<u8> {
    let mut out = Vec::new();
    write_int32_opt(&mut out, 1, light.pos_x);
    write_int32_opt(&mut out, 2, light.pos_y);
    write_int32_opt(&mut out, 3, light.pos_z);
    write_int32_opt(&mut out, 4, light.light_h);
    write_int32_opt(&mut out, 5, light.light_s);
    write_int32_opt(&mut out, 6, light.light_v);
    out
}

/// Encode a server packet into a complete wire frame.
pub fn frame(packet: &proto::Server, compress: bool) -> Vec<u8> {
    let payload = encode(packet);
    encode_frame(&payload, compress, COMPRESSION_THRESHOLD)
        .expect("in-memory frame encoding cannot fail")
}

/// Encode one `ServerChunk` as the repeated-field body used by `ServerChunks`.
///
/// The returned bytes include the field tag and length prefix, so batching
/// only has to concatenate cached entries.
pub fn chunk_field(chunk: &proto::ServerChunk) -> Vec<u8> {
    let payload = encode_server_chunk_body(chunk);
    let mut out = Vec::with_capacity(payload.len() + 5);
    write_varint(&mut out, (1 << 3) | 2);
    write_varint(&mut out, payload.len() as u64);
    out.extend_from_slice(&payload);
    out
}

/// Build a `Server{Id=Chunks}` frame from pre-encoded `ServerChunk` fields.
///
/// This avoids cloning and re-encoding previously generated chunks.
pub fn chunks_frame(entries: &[std::sync::Arc<[u8]>], compress: bool) -> Vec<u8> {
    let chunks_len: usize = entries.iter().map(|entry| entry.len()).sum();
    let mut server = Vec::with_capacity(6 + 5 + chunks_len);
    // Server.Id = 10
    write_varint(&mut server, 90 << 3);
    write_varint(&mut server, proto::server_id::CHUNKS as u64);
    // Server.Chunks
    write_varint(&mut server, (9 << 3) | 2);
    write_varint(&mut server, chunks_len as u64);
    for entry in entries {
        server.extend_from_slice(entry);
    }
    encode_frame(&server, compress, COMPRESSION_THRESHOLD)
        .expect("in-memory frame encoding cannot fail")
}

fn varint_len(mut value: u64) -> usize {
    let mut len = 1;
    while value >= 0x80 {
        value >>= 7;
        len += 1;
    }
    len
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

#[derive(Debug, Clone, Copy, Default)]
pub struct PositionExtra {
    pub roll: i32,
    pub body_yaw: i32,
    pub head_yaw: i32,
    pub head_pitch: i32,
    pub motion_x: i64,
    pub motion_y: i64,
    pub motion_z: i64,
    pub position_version: i32,
    pub teleport: bool,
    pub tags: [u64; 4],
    /// `Packet_EntityPosition.MountControls` (field 20).
    pub mount_controls: i32,
}

/// TCP entity-position update frame (`Server{Id=80, EntityPosition}`).
///
/// This is encoded manually because yaw/pitch are signed fixed-point values
/// and the game's protocol writes negative int32 values as 5-byte unsigned
/// varints. Prost would emit a 10-byte sign-extended varint, which the
/// client's `ProtocolParser.ReadUInt32` rejects.
pub fn entity_spawn_position_frame(
    entity_id: i64,
    x: i64,
    y: i64,
    z: i64,
    yaw: i32,
    pitch: i32,
    tick: i32,
) -> Vec<u8> {
    let position = position_payload(
        entity_id,
        x,
        y,
        z,
        yaw,
        pitch,
        tick,
        0,
        &PositionExtra::default(),
    );

    let mut server = Vec::new();
    write_varint(&mut server, 90 << 3);
    write_varint(&mut server, proto::server_id::ENTITY_SPAWN_POSITION as u64);
    write_varint(&mut server, (51 << 3) | 2);
    write_varint(&mut server, position.len() as u64);
    server.extend_from_slice(&position);

    let mut frame = Vec::with_capacity(4 + server.len());
    frame.extend_from_slice(&(server.len() as i32).to_be_bytes());
    frame.extend_from_slice(&server);
    frame
}

/// Fixed-point (`* 16384`) internal Y without its dimension offset.
pub fn strip_dimension_scaled(y: i64) -> i64 {
    const DIMENSION_SCALED: i64 = 32_768 * 16_384;
    if y >= DIMENSION_SCALED {
        y.rem_euclid(DIMENSION_SCALED)
    } else {
        y
    }
}

/// Wrap a pre-encoded `EntityPosition` payload in a `Server{Id=80}` frame.
pub fn entity_position_payload_frame(payload: &[u8]) -> Vec<u8> {
    let mut server = Vec::with_capacity(16 + payload.len());
    write_varint(&mut server, 90 << 3);
    write_varint(&mut server, proto::server_id::ENTITY_SPAWN_POSITION as u64);
    write_varint(&mut server, (51 << 3) | 2);
    write_varint(&mut server, payload.len() as u64);
    server.extend_from_slice(payload);
    let mut frame = Vec::with_capacity(4 + server.len());
    frame.extend_from_slice(&(server.len() as i32).to_be_bytes());
    frame.extend_from_slice(&server);
    frame
}

/// Encode one `EntityPosition` message without its outer field tag.
///
/// Position snapshots reuse these entries for every observing client.
pub fn position_entry_payload(
    entity_id: i64,
    x: i64,
    y: i64,
    z: i64,
    yaw: i32,
    pitch: i32,
    tick: i32,
    controls: i32,
    extra: &PositionExtra,
) -> Vec<u8> {
    position_payload(entity_id, x, y, z, yaw, pitch, tick, controls, extra)
}

fn position_payload(
    entity_id: i64,
    x: i64,
    y: i64,
    z: i64,
    yaw: i32,
    pitch: i32,
    tick: i32,
    controls: i32,
    extra: &PositionExtra,
) -> Vec<u8> {
    // `ServerPackets.getEntityPositionPacket` writes `EntityPos.Y`, which
    // excludes the dimension; positions are kept internally as vanilla's
    // `InternalY` (`Y + Dimension * 32768`).
    let y = strip_dimension_scaled(y);
    fn write_int32(out: &mut Vec<u8>, key: u64, value: i32) {
        if value != 0 {
            write_varint(out, key);
            write_varint(out, (value as u32) as u64);
        }
    }
    fn write_int64(out: &mut Vec<u8>, key: u64, value: i64) {
        if value != 0 {
            write_varint(out, key);
            write_varint(out, value as u64);
        }
    }

    let mut position = Vec::new();
    write_varint(&mut position, 1 << 3);
    write_varint(&mut position, entity_id as u64);
    write_varint(&mut position, 2 << 3);
    write_varint(&mut position, x as u64);
    write_varint(&mut position, 3 << 3);
    write_varint(&mut position, y as u64);
    write_varint(&mut position, 4 << 3);
    write_varint(&mut position, z as u64);
    write_int32(&mut position, 5 << 3, yaw);
    write_int32(&mut position, 6 << 3, pitch);
    write_int32(&mut position, 7 << 3, extra.roll);
    write_int32(&mut position, 8 << 3, extra.head_yaw);
    write_int32(&mut position, 9 << 3, extra.head_pitch);
    write_int32(&mut position, 10 << 3, extra.body_yaw);
    // Control flags: 1 = forward. The client derives walk/idle animations from
    // these bits, so a moving player must not be sent as permanently idle.
    write_int32(&mut position, 11 << 3, controls);
    write_int32(&mut position, 12 << 3, tick);
    write_int32(&mut position, 13 << 3, extra.position_version);
    write_int64(&mut position, 14 << 3, extra.motion_x);
    write_int64(&mut position, 15 << 3, extra.motion_y);
    write_int64(&mut position, 16 << 3, extra.motion_z);
    if extra.teleport {
        write_varint(&mut position, 17 << 3);
        write_varint(&mut position, 1);
    }
    write_int32(&mut position, 20 << 3, extra.mount_controls);
    // Empty TagSetFast: the client dereferences this object unconditionally.
    write_varint(&mut position, (18 << 3) | 2);
    let mut tags_payload = Vec::new();
    write_tag_payload(&mut tags_payload, extra.tags);
    write_varint(&mut position, tags_payload.len() as u64);
    position.extend_from_slice(&tags_payload);
    position
}

fn write_tag_payload(out: &mut Vec<u8>, tags: [u64; 4]) {
    for (index, value) in tags.iter().enumerate() {
        if *value != 0 {
            write_varint(out, ((index as u64 + 1) << 3) as u64);
            write_varint(out, *value);
        }
    }
}

/// Build one raw UDP datagram carrying a single `EntityPosition`.
///
/// The official server sends this as `UdpPacket{Id=5, EntityPosition}`.
/// Datagrams are plain protobuf messages; there is no 4-byte length header or
/// compression on the UDP path.
pub fn udp_single_payload(entry: &[u8]) -> Vec<u8> {
    let mut udp = Vec::with_capacity(entry.len() + 12);
    // UdpPacket.Id = 5 (server single position)
    write_varint(&mut udp, 1 << 3);
    write_varint(&mut udp, 5);
    // UdpPacket.EntityPosition
    write_varint(&mut udp, (2 << 3) | 2);
    write_varint(&mut udp, entry.len() as u64);
    udp.extend_from_slice(entry);
    udp
}

/// Build one raw UDP datagram carrying a `BulkEntityPosition`.
///
/// The official server sends this as `UdpPacket{Id=4, BulkPositions}` and
/// splits batches larger than eight positions into multiple datagrams.
pub fn udp_bulk_payload<T: AsRef<[u8]>>(entries: &[T]) -> Vec<u8> {
    let entries_len: usize = entries
        .iter()
        .map(|entry| entry.as_ref())
        .map(|entry| 1 + varint_len(entry.len() as u64) + entry.len())
        .sum();
    let mut bulk = Vec::with_capacity(entries_len);
    for entry in entries {
        let entry = entry.as_ref();
        // BulkEntityPosition.EntityPositions = 1
        write_varint(&mut bulk, (1 << 3) | 2);
        write_varint(&mut bulk, entry.len() as u64);
        bulk.extend_from_slice(entry);
    }

    let mut udp = Vec::with_capacity(bulk.len() + 8);
    // UdpPacket.Id = 4 (server bulk positions)
    write_varint(&mut udp, 1 << 3);
    write_varint(&mut udp, 4);
    // UdpPacket.BulkPositions
    write_varint(&mut udp, (3 << 3) | 2);
    write_varint(&mut udp, bulk.len() as u64);
    udp.extend_from_slice(&bulk);
    udp
}

/// Wrap a raw `UdpPacket` payload in the TCP fallback frame
/// `Server{Id=79, UdpPacket}`.
///
/// The official server uses this exact wrapper when a client has requested
/// `FallBackToTcp`; it is the same `UdpPacket` that would otherwise be sent as
/// a datagram.
pub fn udp_tcp_frame(payload: &[u8], compress: bool) -> Vec<u8> {
    let mut server = Vec::with_capacity(payload.len() + 12);
    // Server.Id = 79
    write_varint(&mut server, 90 << 3);
    write_varint(&mut server, 79);
    // Server.UdpPacket
    write_varint(&mut server, (78 << 3) | 2);
    write_varint(&mut server, payload.len() as u64);
    server.extend_from_slice(payload);

    encode_frame(&server, compress, COMPRESSION_THRESHOLD)
        .expect("in-memory frame encoding cannot fail")
}

/// Build the TCP fallback frame for a batch of position updates.
///
/// The official server sends `UdpPacket{Id=4, BulkPositions}` datagrams over
/// UDP, and the client accepts the same packet over TCP when it has requested
/// TCP-only operation (`Packet_Server.Id = 79`). The TCP path is not split at
/// eight entries; the official server only applies that split to UDP.
pub fn bulk_position_frame<T: AsRef<[u8]>>(entries: &[T], compress: bool) -> Vec<u8> {
    udp_tcp_frame(&udp_bulk_payload(entries), compress)
}

/// Build the player-data deletion frame with the game's 5-byte encoding for
/// negative int32 values. Prost would encode `-99` as a 10-byte varint, which
/// the client's `ProtocolParser.ReadUInt32` rejects.
pub fn player_data_deletion_frame(uid: &str) -> Vec<u8> {
    let mut player_data = Vec::new();
    // PlayerData.ClientId = -99
    write_varint(&mut player_data, 1 << 3);
    write_varint(&mut player_data, (-99i32) as u32 as u64);
    // PlayerData.PlayerUID = uid
    write_varint(&mut player_data, (8 << 3) | 2);
    write_varint(&mut player_data, uid.len() as u64);
    player_data.extend_from_slice(uid.as_bytes());

    let mut server = Vec::new();
    // Server.Id = 41
    write_varint(&mut server, 90 << 3);
    write_varint(&mut server, 41);
    // Server.PlayerData
    write_varint(&mut server, (41 << 3) | 2);
    write_varint(&mut server, player_data.len() as u64);
    server.extend_from_slice(&player_data);

    let mut frame = Vec::with_capacity(4 + server.len());
    frame.extend_from_slice(&(server.len() as i32).to_be_bytes());
    frame.extend_from_slice(&server);
    frame
}

pub fn token(token: String) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::TOKEN_ANSWER),
        token: Some(proto::LoginTokenAnswer { token: Some(token) }),
        ..Default::default()
    }
}

pub fn identification(
    config: &Config,
    savegame_identifier: &str,
    world_configuration: &[u8],
) -> proto::Server {
    let mods = ["game", "creative", "survival"]
        .into_iter()
        .map(|id| proto::ModId {
            modid: Some(id.to_string()),
            name: Some(
                match id {
                    "game" => "Essentials",
                    "creative" => "Creative Mode",
                    _ => "Survival Mode",
                }
                .to_string(),
            ),
            version: Some("1.22.7".to_string()),
            networkversion: Some("1.22.6".to_string()),
            required_on_client: Some(true),
        })
        .collect();

    proto::Server {
        id: None, // ServerIdentification == 1
        identification: Some(proto::ServerIdentification {
            network_version: Some("1.22.6".to_string()),
            game_version: Some("1.22.7".to_string()),
            server_name: Some(config.server_name.clone()),
            map_size_x: Some(config.map_size_x.max(1)),
            map_size_y: Some(config.map_size_y.max(1)),
            map_size_z: Some(config.map_size_z.max(1)),
            region_map_size_x: Some((config.map_size_x.max(1) / 512).max(1)),
            region_map_size_y: Some(1),
            region_map_size_z: Some((config.map_size_z.max(1) / 512).max(1)),
            seed: Some(config.seed),
            play_style: Some("surviveandbuild".to_string()),
            mods,
            world_configuration: if world_configuration.is_empty() {
                None
            } else {
                Some(world_configuration.to_vec())
            },
            savegame_identifier: Some(savegame_identifier.to_string()),
            play_list_code: Some("survival".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub fn entity_position(entity_id: i64, x: i32, y: i32, z: i32) -> proto::Server {
    const SCALE: i64 = 16_384;
    proto::Server {
        id: Some(proto::server_id::SPAWN_POSITION),
        entity_position: Some(proto::EntityPosition {
            entity_id: Some(entity_id),
            x: Some(x as i64 * SCALE),
            y: Some(y as i64 * SCALE),
            z: Some(z as i64 * SCALE),
            yaw: Some(0),
            pitch: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// TCP entity-position update (`Packet_ServerIdEnum.EntitySpawnPosition`).
///
/// `Tick` must increase for every update: the client ignores a position packet
/// whose tick is not greater than the entity's stored tick.
#[allow(dead_code)]
pub fn entity_spawn_position(position: proto::EntityPosition) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::ENTITY_SPAWN_POSITION),
        entity_position: Some(position),
        ..Default::default()
    }
}

pub fn entity_spawn(entities: Vec<proto::Entity>) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::ENTITY_SPAWN),
        entity_spawn: Some(proto::EntitySpawn { entity: entities }),
        ..Default::default()
    }
}

/// `ServerMain.BroadcastEntityPacket` (`Packet_Server` id 67).
pub fn entity_packet(entity_id: i64, packet_id: i32, data: Option<Vec<u8>>) -> proto::Server {
    proto::Server {
        id: Some(67),
        entity_packet: Some(proto::EntityPacket {
            entity_id: Some(entity_id),
            packetid: Some(packet_id),
            data,
        }),
        ..Default::default()
    }
}

pub fn entity_despawn(entity_ids: Vec<i64>, reason: i32) -> proto::Server {
    let count = entity_ids.len();
    proto::Server {
        id: Some(proto::server_id::ENTITY_DESPAWN),
        entity_despawn: Some(proto::EntityDespawn {
            entity_id: entity_ids,
            despawn_reason: vec![reason; count],
            death_damage_source: vec![0; count],
            by_entity_id: vec![0; count],
        }),
        ..Default::default()
    }
}

#[allow(dead_code)]
pub fn set_block(x: i32, y: i32, z: i32, block_type: i32) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::SET_BLOCK),
        set_block: Some(proto::ServerSetBlock {
            x: Some(x),
            y: Some(y),
            z: Some(z),
            block_type: Some(block_type),
        }),
        ..Default::default()
    }
}

/// Build a `ServerSetBlock` frame with the game's 5-byte unsigned varint
/// encoding for negative fluid-layer ids (`-blockId - 1`). Prost would encode
/// negative `int32` as a 10-byte sign-extended varint, which the client's
/// `ProtocolParser.ReadUInt32` rejects.
pub fn set_block_frame(x: i32, y: i32, z: i32, block_type: i32, compress: bool) -> Vec<u8> {
    let mut packet = Vec::new();
    write_varint(&mut packet, 1 << 3);
    write_varint(&mut packet, x as u32 as u64);
    write_varint(&mut packet, 2 << 3);
    write_varint(&mut packet, y as u32 as u64);
    write_varint(&mut packet, 3 << 3);
    write_varint(&mut packet, z as u32 as u64);
    write_varint(&mut packet, 4 << 3);
    write_varint(&mut packet, block_type as u32 as u64);

    let mut server = Vec::new();
    write_varint(&mut server, 90 << 3);
    write_varint(&mut server, 7); // Packet_Server.Id = SetBlock
    write_varint(&mut server, (5 << 3) | 2);
    write_varint(&mut server, packet.len() as u64);
    server.extend_from_slice(&packet);
    encode_frame(&server, compress, COMPRESSION_THRESHOLD)
        .expect("in-memory frame encoding cannot fail")
}

/// `Packet_ServerExchangeBlock` (id 58): swap the block id on the client
/// while keeping its block entity, as `ServerMain.SendSetBlock(exchangeOnly)`.
pub fn exchange_block_frame(x: i32, y: i32, z: i32, block_type: i32, compress: bool) -> Vec<u8> {
    let mut packet = Vec::new();
    write_varint(&mut packet, 1 << 3);
    write_varint(&mut packet, x as u32 as u64);
    write_varint(&mut packet, 2 << 3);
    write_varint(&mut packet, y as u32 as u64);
    write_varint(&mut packet, 3 << 3);
    write_varint(&mut packet, z as u32 as u64);
    write_varint(&mut packet, 4 << 3);
    write_varint(&mut packet, block_type as u32 as u64);

    let mut server = Vec::new();
    write_varint(&mut server, 90 << 3);
    write_varint(&mut server, 58); // Packet_Server.Id = ExchangeBlock
    write_varint(&mut server, (58 << 3) | 2);
    write_varint(&mut server, packet.len() as u64);
    server.extend_from_slice(&packet);
    encode_frame(&server, compress, COMPRESSION_THRESHOLD)
        .expect("in-memory frame encoding cannot fail")
}

/// `ServerSetDecors` payload: zstd-compressed (chunk index, count, pairs).
/// The client replaces the whole decor dictionary for that chunk.
pub fn set_decors(chunk_index: u64, entries: &[(i32, i32)]) -> proto::Server {
    let mut raw = Vec::with_capacity(12 + entries.len() * 8);
    raw.extend_from_slice(&chunk_index.to_le_bytes());
    raw.extend_from_slice(&(entries.len() as i32).to_le_bytes());
    for (sub_index, block_id) in entries {
        raw.extend_from_slice(&sub_index.to_le_bytes());
        raw.extend_from_slice(&block_id.to_le_bytes());
    }
    let compressed =
        zstd::bulk::compress(&raw, -3).expect("in-memory zstd compression cannot fail");
    proto::Server {
        id: Some(proto::server_id::SET_DECORS),
        set_decors: Some(proto::ServerSetDecors {
            set_decors: Some(compressed),
        }),
        ..Default::default()
    }
}

pub fn block_entity_message(
    x: i32,
    y: i32,
    z: i32,
    packet_id: i32,
    data: Vec<u8>,
) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::BLOCK_ENTITY_MESSAGE),
        block_entity_message: Some(proto::BlockEntityMessage {
            x: Some(x),
            y: Some(y),
            z: Some(z),
            packet_id: Some(packet_id),
            data: Some(data),
        }),
        ..Default::default()
    }
}

pub fn block_entities(entities: Vec<proto::BlockEntity>) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::BLOCK_ENTITIES),
        block_entities: Some(proto::BlockEntities {
            block_entitites: entities,
        }),
        ..Default::default()
    }
}

pub fn calendar_update(total_seconds: i64, total_seconds_start: i64) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::CALENDAR_UPDATE),
        calendarupdate: Some(proto::ServerCalendarUpdate {
            total_seconds: Some(total_seconds),
            total_seconds_start: Some(total_seconds_start),
        }),
        ..Default::default()
    }
}

pub fn level_progress(percent: i32, status: &str) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::LEVEL_DATA_CHUNK),
        level_data_chunk: Some(proto::ServerLevelProgress {
            percent_complete: Some(percent),
            status: Some(status.to_string()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub fn server_ready() -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::SERVER_READY),
        server_ready: Some(proto::ServerReady {}),
        ..Default::default()
    }
}

pub fn level_initialize(view_distance: i32) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::LEVEL_INITIALIZE),
        level_initialize: Some(proto::ServerLevelInitialize {
            server_chunk_size: Some(32),
            server_map_chunk_size: Some(32),
            server_map_region_size: Some(512),
            max_view_distance: Some(view_distance),
        }),
        ..Default::default()
    }
}

pub fn level_finalize() -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::LEVEL_FINALIZE),
        level_finalize: Some(proto::ServerLevelFinalize {}),
        ..Default::default()
    }
}

pub fn disconnect(reason: &str) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::DISCONNECT_PLAYER),
        disconnect_player: Some(proto::ServerDisconnectPlayer {
            disconnect_reason: Some(reason.to_string()),
        }),
        ..Default::default()
    }
}

pub fn ingame_error(code: &str, message: &str) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::INGAME_ERROR),
        ingame_error: Some(proto::IngameError {
            code: Some(code.to_string()),
            message: Some(message.to_string()),
            lang_params: Vec::new(),
        }),
        ..Default::default()
    }
}

/// `ServerPackets.IngameError(code, null, langargs)`: the client shows
/// `Lang.Get("ingameerror-" + code, langargs)`.
pub fn ingame_error_lang(code: &str, lang_params: &[String]) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::INGAME_ERROR),
        ingame_error: Some(proto::IngameError {
            code: Some(code.to_string()),
            message: None,
            lang_params: lang_params.to_vec(),
        }),
        ..Default::default()
    }
}

pub fn chat_line(message: &str, groupid: i32, chat_type: i32) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::CHAT_LINE),
        chatline: Some(proto::ChatLine {
            message: Some(message.to_string()),
            groupid: Some(groupid as u32),
            chat_type: Some(chat_type),
            data: None,
        }),
        ..Default::default()
    }
}

pub fn network_channels(channels: proto::NetworkChannels) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::NETWORK_CHANNELS),
        network_channels: Some(channels),
        ..Default::default()
    }
}

pub fn world_meta_data(meta: proto::WorldMetaData) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::WORLD_META_DATA),
        world_meta_data: Some(meta),
        ..Default::default()
    }
}

pub fn assets(assets: proto::ServerAssets) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::SERVER_ASSETS),
        assets: Some(assets),
        ..Default::default()
    }
}

/// `Packet_QueuePacket` (server id 82): connection-queue position.
pub fn queue_packet(position: i32) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::QUEUE),
        queue_packet: Some(proto::QueuePacket {
            position: Some(position),
        }),
        ..Default::default()
    }
}

pub fn ping() -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::PING),
        ping: Some(proto::ServerPing {}),
        ..Default::default()
    }
}

/// `ServerSystemNotifyPing.BroadcastPlayerPings`: every connected client's
/// measured ping in milliseconds. The client renders the player-list latency.
pub fn goto_group(group_id: i32) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::GOTO_GROUP),
        goto_group: Some(proto::GotoGroup {
            group_id: Some(group_id),
        }),
        ..Default::default()
    }
}

pub fn player_ping(client_ids: Vec<i32>, pings: Vec<i32>) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::PLAYER_PING),
        player_ping: Some(proto::ServerPlayerPing { client_ids, pings }),
        ..Default::default()
    }
}

pub fn request_position_tcp() -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::REQUEST_POSITION_TCP),
        ..Default::default()
    }
}

/// Acknowledgement sent on TCP once the server has bound a UDP endpoint.
pub fn did_receive_udp() -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::DID_RECEIVE_UDP),
        ..Default::default()
    }
}

pub fn unload_chunks(chunks: Vec<(i32, i32, i32)>) -> proto::Server {
    let mut x = Vec::with_capacity(chunks.len());
    let mut y = Vec::with_capacity(chunks.len());
    let mut z = Vec::with_capacity(chunks.len());
    for (cx, cy, cz) in chunks {
        x.push(cx);
        y.push(cy);
        z.push(cz);
    }
    proto::Server {
        id: Some(proto::server_id::UNLOAD_SERVER_CHUNK),
        unload_chunk: Some(proto::UnloadServerChunk { x, y, z }),
        ..Default::default()
    }
}

pub fn unload_map_region(region_x: i32, region_z: i32) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::UNLOAD_MAP_REGION),
        unload_map_region: Some(proto::UnloadMapRegion {
            region_x: Some(region_x),
            region_z: Some(region_z),
        }),
        ..Default::default()
    }
}

pub fn map_region(map_region: proto::MapRegion) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::MAP_REGION),
        map_region: Some(map_region),
        ..Default::default()
    }
}

pub fn map_chunk(map_chunk: proto::ServerMapChunk) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::MAP_CHUNK),
        map_chunk: Some(map_chunk),
        ..Default::default()
    }
}

#[allow(dead_code)]
pub fn chunks(chunks: proto::ServerChunks) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::CHUNKS),
        chunks: Some(chunks),
        ..Default::default()
    }
}

pub fn entities(entities: proto::Entities) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::ENTITIES),
        entities: Some(entities),
        ..Default::default()
    }
}

pub fn calendar(calendar: proto::ServerCalendar) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::CALENDAR),
        calendar: Some(calendar),
        ..Default::default()
    }
}

pub fn player_data(data: proto::PlayerData) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::PLAYER_DATA),
        player_data: Some(data),
        ..Default::default()
    }
}

pub fn mode_change(mode: proto::PlayerMode) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::MODE_CHANGE),
        mode_change: Some(mode),
        ..Default::default()
    }
}

pub fn block_damage(x: i32, y: i32, z: i32, facing: i32, damage: i32) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::BLOCK_DAMAGE),
        block_damage: Some(proto::BlockDamage {
            pos_x: Some(x),
            pos_y: Some(y),
            pos_z: Some(z),
            facing: Some(facing),
            damage: Some(damage),
        }),
        ..Default::default()
    }
}

pub fn sound(
    name: &str,
    x: f64,
    y: f64,
    z: f64,
    pitch: f32,
    range: f32,
    volume: f32,
    sound_type: i32,
) -> proto::Server {
    // Vanilla `CollectibleNet.SerializeFloat` uses ×64 for positions/range
    // and `SerializeFloatPrecise` uses ×1024 for pitch/volume.
    proto::Server {
        id: Some(proto::server_id::SOUND),
        sound: Some(proto::ServerSound {
            name: Some(name.to_string()),
            x: Some((x * 64.0) as i32),
            y: Some((y * 64.0) as i32),
            z: Some((z * 64.0) as i32),
            pitch: Some((pitch * 1024.0) as i32),
            range: Some((range * 64.0) as i32),
            volume: Some((volume * 1024.0) as i32),
            sound_type: Some(sound_type),
        }),
        ..Default::default()
    }
}

pub fn spawn_particles(class_name: &str, data: Vec<u8>) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::SPAWN_PARTICLES),
        spawn_particles: Some(proto::SpawnParticles {
            particle_property_provider_class_name: Some(class_name.to_string()),
            data: Some(data),
        }),
        ..Default::default()
    }
}

pub fn query_answer(answer: proto::ServerQueryAnswer) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::QUERY_ANSWER),
        query_answer: Some(answer),
        ..Default::default()
    }
}

pub fn entity_attributes(entity_id: i64, data: Vec<u8>) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::ENTITY_ATTRIBUTES),
        entity_attributes: Some(proto::EntityAttributes {
            entity_id: Some(entity_id),
            data: Some(data),
        }),
        ..Default::default()
    }
}

/// Partial watched-attribute update (server id 38).
///
/// Vanilla uses this for attribute changes after the initial entity spawn.
/// Unlike `EntityAttributes`, it never re-reads the entity position or head
/// rotation, so it cannot fight client-side movement or camera input.
pub fn entity_attribute_update(
    entity_id: i64,
    attributes: Vec<(String, Option<Vec<u8>>)>,
) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::ENTITY_ATTRIBUTE_UPDATE),
        entity_attribute_update: Some(proto::EntityAttributeUpdate {
            entity_id: Some(entity_id),
            attributes: attributes
                .into_iter()
                .map(|(path, data)| proto::PartialAttribute {
                    path: Some(path),
                    data,
                })
                .collect(),
        }),
        ..Default::default()
    }
}

/// `Packet_BulkEntityAttributes` (server id 60). Vanilla batches all
/// tracked entity full/partial attribute updates into one packet.
pub fn entity_bulk_attributes(
    full: Vec<proto::EntityAttributes>,
    partial: Vec<proto::EntityAttributeUpdate>,
) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::ENTITY_BULK_ATTRIBUTES),
        bulk_entity_attributes: Some(proto::BulkEntityAttributes {
            full_updates: full,
            partial_updates: partial,
        }),
        ..Default::default()
    }
}

/// `Packet_BulkEntityDebugAttributes` (server id 62), sent only while
/// `EntityDebugMode` is on.
pub fn entity_bulk_debug_attributes(full: Vec<proto::EntityAttributes>) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::ENTITY_BULK_DEBUG_ATTRIBUTES),
        bulk_entity_debug_attributes: Some(proto::BulkEntityDebugAttributes { full_updates: full }),
        ..Default::default()
    }
}

/// Serialize `BulkAnimationPacket` from already-serialized `AnimationPacket`
/// payloads. `BulkAnimationPacket.Packets` is repeated field 1.
pub fn bulk_animation_payload(packets: &[Arc<[u8]>]) -> Vec<u8> {
    let mut out = Vec::new();
    for packet in packets {
        write_varint(&mut out, (1 << 3) | 2);
        write_varint(&mut out, packet.len() as u64);
        out.extend_from_slice(packet);
    }
    out
}

/// Serialize `EntityTagPacket` for the `EntityAnims` channel
/// (`ImplicitFields.AllFields`: EntityId=1, TagsBitmask1..4=2..5).
pub fn entity_tag_payload(entity_id: i64, tags: [u64; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    if entity_id != 0 {
        write_varint(&mut out, 1 << 3);
        write_varint(&mut out, entity_id as u64);
    }
    for (index, value) in tags.iter().enumerate() {
        if *value != 0 {
            write_varint(&mut out, ((index as u64 + 2) << 3) as u64);
            write_varint(&mut out, *value);
        }
    }
    out
}

pub fn player_death(client_id: i32, lives_left: i32) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::PLAYER_DEATH),
        player_death: Some(proto::PlayerDeath {
            client_id: Some(client_id as u32),
            // Vanilla encodes -1 (unlimited lives) with the unsigned 32-bit
            // wire representation. A signed prost int32 would expand to a
            // ten-byte varint that the client's ReadUInt32 rejects.
            lives_left: Some(lives_left as u32),
        }),
        ..Default::default()
    }
}

/// Channel index of `screenshake` in the vanilla 1.22.7 `NetworkChannels`
/// packet (`ScreenshakeToClientModSystem`).
pub const SCREENSHAKE_CHANNEL: i32 = 10;

/// `ScreenshakePacket { [ProtoMember(1)] float Strength }`.
pub fn screenshake(strength: f32) -> proto::Server {
    let mut data = Vec::with_capacity(5);
    data.push(0x0d);
    data.extend_from_slice(&strength.to_le_bytes());
    custom_packet(SCREENSHAKE_CHANNEL, 0, data)
}

/// `ScreenshakeToClientModSystem.ShakeScreen`: the strength a player at
/// `dist` blocks receives, or `None` when it is at or below the 0.05 cut-off.
pub fn screenshake_strength(dist: f32, strength: f32, range: f32) -> Option<f32> {
    let str = ((range - dist) / dist).min(1.0) * strength;
    (str > 0.05).then_some(str)
}

pub fn custom_packet(channel_id: i32, message_id: i32, data: Vec<u8>) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::CUSTOM_PACKET),
        custom_packet: Some(proto::CustomPacket {
            channel_id: Some(channel_id),
            message_id: Some(message_id),
            data: Some(data),
        }),
        ..Default::default()
    }
}

pub fn inventory_contents(contents: proto::InventoryContents) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::INVENTORY_CONTENTS),
        inventory_contents: Some(contents),
        ..Default::default()
    }
}

pub fn inventory_update(update: proto::InventoryUpdate) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::INVENTORY_UPDATE),
        inventory_update: Some(update),
        ..Default::default()
    }
}

pub fn selected_hotbar_slot(slot: proto::SelectedHotbarSlot) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::SELECTED_HOTBAR_SLOT),
        selected_hotbar_slot: Some(slot),
        ..Default::default()
    }
}

pub fn roles(roles: proto::Roles) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::ROLES),
        roles: Some(roles),
        ..Default::default()
    }
}

pub fn land_claims(claims: proto::LandClaims) -> proto::Server {
    proto::Server {
        id: Some(proto::server_id::LAND_CLAIMS),
        land_claims: Some(claims),
        ..Default::default()
    }
}

pub fn default_player_data(
    client_id: i32,
    entity_id: i64,
    game_mode: i32,
    player_name: &str,
    player_uid: &str,
    spawn_x: i32,
    spawn_y: i32,
    spawn_z: i32,
) -> proto::PlayerData {
    proto::PlayerData {
        client_id: Some(client_id),
        entity_id: Some(entity_id),
        game_mode: Some(game_mode),
        move_speed: Some(64),       // SerializeFloat(1.0)
        picking_range: Some(6_400), // SerializeFloat(100.0)
        player_uid: Some(player_uid.to_string()),
        privileges: vec![
            "chat".to_string(),
            "move".to_string(),
            "build".to_string(),
            "useblock".to_string(),
        ],
        player_name: Some(player_name.to_string()),
        hotbar_slot_id: Some(0),
        spawnx: Some(spawn_x),
        spawny: Some(spawn_y),
        spawnz: Some(spawn_z),
        role_code: Some("survival".to_string()),
        ..Default::default()
    }
}

/// The survival mod's light response curves (1.22.7 `SurvivalConfig`).
///
/// The client turns a 0..31 light value into a color through these tables.
/// Sending zeros here makes every packed light level render as black, which
/// looks like "lighting is broken" even when the chunk light data is correct.
const SUN_LIGHT_LEVELS: [f32; 32] = [
    0.015, 0.176, 0.206, 0.236, 0.266, 0.296, 0.326, 0.356, 0.386, 0.416, 0.446, 0.476, 0.506,
    0.536, 0.566, 0.596, 0.626, 0.656, 0.686, 0.716, 0.746, 0.776, 0.806, 0.836, 0.866, 0.896,
    0.926, 0.956, 0.986, 1.0, 1.0, 1.0,
];

const BLOCK_LIGHT_LEVELS: [f32; 32] = [
    0.016, 0.146, 0.247, 0.330, 0.401, 0.463, 0.519, 0.569, 0.615, 0.656, 0.695, 0.730, 0.762,
    0.792, 0.820, 0.845, 0.868, 0.890, 0.910, 0.927, 0.944, 0.958, 0.972, 0.983, 0.993, 1.0, 1.0,
    1.0, 1.0, 1.0, 1.0, 1.0,
];

fn serialize_light_levels(levels: &[f32; 32]) -> Vec<i32> {
    levels.iter().map(|level| (level * 64.0) as i32).collect()
}

pub fn default_world_metadata(world_configuration: &[u8]) -> proto::WorldMetaData {
    proto::WorldMetaData {
        sun_brightness: Some(22),
        block_lightlevels: serialize_light_levels(&BLOCK_LIGHT_LEVELS),
        sun_lightlevels: serialize_light_levels(&SUN_LIGHT_LEVELS),
        world_configuration: if world_configuration.is_empty() {
            None
        } else {
            Some(world_configuration.to_vec())
        },
        sea_level: Some(110),
    }
}

pub fn default_roles() -> proto::Roles {
    // Include both the vanilla 1.22.7 role codes and the server's internal
    // aliases. Player data is currently persisted with aliases such as
    // `survival` and `admin`; the client resolves `ClientPlayer.Role` by code
    // and crashes with a null reference if the code is missing from this
    // packet. Privilege levels mirror the vanilla defaults.
    proto::Roles {
        roles: crate::roles::DEFAULT_PRIVILEGE_LEVELS
            .into_iter()
            .chain([("guest", -1)])
            .map(|(code, level)| proto::Role {
                code: Some(code.to_string()),
                // The official serializer writes the signed privilege level with
                // its uint32 writer, so -1 is five bytes of 0xFF rather than a
                // sign-extended 64-bit varint.
                privilege_level: Some(level as u32),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn bulk_debug_attributes_use_packet_62() {
        use prost::Message;
        let packet = entity_bulk_debug_attributes(vec![proto::EntityAttributes {
            entity_id: Some(7),
            data: Some(vec![1, 2, 3]),
        }]);
        let decoded = proto::Server::decode(encode(&packet).as_slice()).expect("decode");
        assert_eq!(decoded.id, Some(62));
        let bulk = decoded.bulk_entity_debug_attributes.expect("bulk debug");
        assert_eq!(bulk.full_updates[0].entity_id, Some(7));
        assert_eq!(bulk.full_updates[0].data.as_deref(), Some(&[1u8, 2, 3][..]));
    }

    #[test]
    fn default_roles_cover_internal_and_vanilla_codes() {
        let roles = default_roles();
        let codes: Vec<&str> = roles
            .roles
            .iter()
            .filter_map(|role| role.code.as_deref())
            .collect();
        for code in ["admin", "survival", "suplayer", "guest", "spectator"] {
            assert!(codes.contains(&code), "missing role {code}");
        }
        let guest = roles
            .roles
            .iter()
            .find(|role| role.code.as_deref() == Some("guest"))
            .expect("guest role");
        // Negative levels travel as uint32 on the official wire format.
        assert_eq!(guest.privilege_level, Some(u32::MAX));
    }

    #[test]
    fn player_death_unlimited_lives_uses_unsigned_wire_value() {
        let wire = encode(&player_death(7, -1));
        let decoded = proto::Server::decode(wire.as_slice()).unwrap();
        let death = decoded.player_death.expect("player death");
        assert_eq!(death.client_id, Some(7));
        assert_eq!(death.lives_left, Some(u32::MAX));
        assert!(
            wire.windows(6)
                .any(|window| window == [0x10, 0xff, 0xff, 0xff, 0xff, 0x0f]),
            "lives_left must use the 5-byte unsigned varint, not a signed 10-byte varint"
        );
    }

    #[test]
    fn player_ping_uses_vanilla_repeated_fields() {
        let wire = encode(&player_ping(vec![1, 2], vec![30, 40]));
        let decoded = proto::Server::decode(wire.as_slice()).unwrap();
        assert_eq!(decoded.id, Some(proto::server_id::PLAYER_PING));
        let ping = decoded.player_ping.expect("player ping");
        assert_eq!(ping.client_ids, vec![1, 2]);
        assert_eq!(ping.pings, vec![30, 40]);
    }

    #[test]
    fn goto_group_carries_the_group_id() {
        let wire = encode(&goto_group(42));
        let decoded = proto::Server::decode(wire.as_slice()).unwrap();
        assert_eq!(decoded.id, Some(proto::server_id::GOTO_GROUP));
        assert_eq!(
            decoded.goto_group.and_then(|group| group.group_id),
            Some(42)
        );
    }

    #[test]
    fn world_metadata_carries_light_response_tables() {
        let metadata = default_world_metadata(&[]);
        assert_eq!(metadata.sun_brightness, Some(22));
        assert_eq!(metadata.sea_level, Some(110));
        assert_eq!(metadata.block_lightlevels.len(), 32);
        assert_eq!(metadata.sun_lightlevels.len(), 32);
        assert_eq!(metadata.block_lightlevels[0], 1);
        assert_eq!(metadata.block_lightlevels[1], 9);
        assert_eq!(metadata.block_lightlevels[24], 63);
        assert_eq!(metadata.block_lightlevels[25], 64);
        assert_eq!(metadata.sun_lightlevels[0], 0);
        assert_eq!(metadata.sun_lightlevels[1], 11);
        assert_eq!(metadata.sun_lightlevels[29], 64);
    }

    #[test]
    fn identification_uses_the_default_dispatch_id() {
        let config = Config::parse_from(["vs-server"]);
        let packet = identification(&config, "save-id", &[1, 2, 3]);
        assert!(packet.id.is_none());
        let identification = packet.identification.unwrap();
        assert_eq!(identification.network_version.as_deref(), Some("1.22.6"));
        assert_eq!(identification.game_version.as_deref(), Some("1.22.7"));
        assert_eq!(identification.mods.len(), 3);
        assert_eq!(
            identification.world_configuration.as_deref(),
            Some(&[1, 2, 3][..])
        );
    }

    #[test]
    fn entity_position_uses_fixed_point() {
        let packet = entity_position(11, 512_000, 116, 512_000);
        assert_eq!(packet.id, Some(proto::server_id::SPAWN_POSITION));
        let position = packet.entity_position.unwrap();
        assert_eq!(position.entity_id, Some(11));
        assert_eq!(position.x, Some(512_000 * 16_384));
        assert_eq!(position.y, Some(116 * 16_384));
        assert_eq!(position.z, Some(512_000 * 16_384));
    }

    #[test]
    fn entity_position_update_uses_id_80() {
        let packet = entity_spawn_position(proto::EntityPosition {
            entity_id: Some(12),
            x: Some(1),
            ..Default::default()
        });
        assert_eq!(packet.id, Some(proto::server_id::ENTITY_SPAWN_POSITION));
    }

    #[test]
    fn exchange_block_frame_uses_packet_id_58() {
        let frame = exchange_block_frame(5, 70, 9, 1234, false);
        let decoded = proto::Server::decode(&frame[4..]).expect("server packet");
        assert_eq!(decoded.id, Some(58));
        // Field 58, length-delimited, carrying X/Y/Z/BlockType.
        let mut key = Vec::new();
        write_varint(&mut key, (58 << 3) | 2);
        assert!(frame.windows(key.len()).any(|w| w == key.as_slice()));
    }

    #[test]
    fn fluid_set_block_frame_uses_short_negative_varint() {
        let frame = set_block_frame(1, 100, -2, -12345, false);
        let mut expected = Vec::new();
        write_varint(&mut expected, (-12345i32) as u32 as u64);
        assert_eq!(expected.len(), 5);
        assert!(
            frame
                .windows(expected.len())
                .any(|window| window == expected.as_slice()),
            "fluid block id must use the game's 5-byte uint32 varint"
        );
        let mut sign_extended = Vec::new();
        write_varint(&mut sign_extended, (-12345i64) as u64);
        assert_eq!(sign_extended.len(), 10);
        assert!(
            !frame
                .windows(sign_extended.len())
                .any(|window| window == sign_extended.as_slice()),
            "prost's 10-byte negative int32 encoding must not be used"
        );
        let mut negative_z = Vec::new();
        write_varint(&mut negative_z, (-2i32) as u32 as u64);
        assert_eq!(negative_z.len(), 5);
        assert!(frame
            .windows(negative_z.len())
            .any(|window| window == negative_z.as_slice()));
    }

    #[test]
    fn raw_position_frame_keeps_negative_yaw_32_bit() {
        let frame = entity_spawn_position_frame(11, 100, 200, 300, -3215, -512, 7);
        let payload = &frame[4..];
        let server = proto::Server::decode(payload).unwrap();
        assert_eq!(server.id, Some(proto::server_id::ENTITY_SPAWN_POSITION));
        let position = server.entity_position.unwrap();
        assert_eq!(position.entity_id, Some(11));
        assert_eq!(position.yaw, Some(-3215));
        assert_eq!(position.pitch, Some(-512));
        assert_eq!(position.tick, Some(7));
        assert!(position.tags.is_some());
    }

    #[test]
    fn deletion_frame_uses_short_negative_client_id() {
        let frame = player_data_deletion_frame("player-uid");
        let payload = &frame[4..];
        let server = proto::Server::decode(payload).unwrap();
        assert_eq!(server.id, Some(proto::server_id::PLAYER_DATA));
        let data = server.player_data.unwrap();
        assert_eq!(data.client_id, Some(-99));
        assert_eq!(data.player_uid.as_deref(), Some("player-uid"));
        // The client rejects varints above 32 bits. -99 must be encoded in
        // five bytes (0x9d ff ff ff 0f), not ten.
        assert!(payload
            .windows(5)
            .any(|window| window == [0x9d, 0xff, 0xff, 0xff, 0x0f]));
    }

    #[test]
    fn block_and_calendar_packets_use_their_dispatch_ids() {
        let block = set_block(1, 2, 3, 4);
        assert_eq!(block.id, Some(proto::server_id::SET_BLOCK));
        assert_eq!(block.set_block.unwrap().block_type, Some(4));

        let calendar = calendar_update(100, 50);
        assert_eq!(calendar.id, Some(proto::server_id::CALENDAR_UPDATE));
        let update = calendar.calendarupdate.unwrap();
        assert_eq!(update.total_seconds, Some(100));
        assert_eq!(update.total_seconds_start, Some(50));

        let entities = block_entities(vec![proto::BlockEntity {
            classname: Some("Generic".into()),
            pos_x: Some(7),
            pos_y: Some(100),
            pos_z: Some(9),
            data: Some(vec![0]),
        }]);
        assert_eq!(entities.id, Some(proto::server_id::BLOCK_ENTITIES));
        let packet = entities.block_entities.unwrap();
        assert_eq!(packet.block_entitites.len(), 1);
        assert_eq!(packet.block_entitites[0].pos_x, Some(7));

        let query = query_answer(proto::ServerQueryAnswer {
            name: Some("Test".into()),
            player_count: Some(3),
            max_players: Some(10),
            ..Default::default()
        });
        assert_eq!(query.id, Some(proto::server_id::QUERY_ANSWER));
        assert_eq!(query.query_answer.unwrap().player_count, Some(3));

        let mode = mode_change(proto::PlayerMode {
            player_uid: Some("uid".into()),
            game_mode: Some(1),
            move_speed: Some(64),
            ..Default::default()
        });
        assert_eq!(mode.id, Some(proto::server_id::MODE_CHANGE));
        assert_eq!(mode.mode_change.unwrap().game_mode, Some(1));

        let damage = block_damage(1, 2, 3, 4, 32);
        assert_eq!(damage.id, Some(proto::server_id::BLOCK_DAMAGE));
        let damage = damage.block_damage.unwrap();
        assert_eq!(damage.pos_x, Some(1));
        assert_eq!(damage.facing, Some(4));
        assert_eq!(damage.damage, Some(32));
    }

    #[test]
    fn level_progress_uses_tag_two() {
        let packet = level_progress(99, "Loading spawn chunk...");
        let progress = packet.level_data_chunk.unwrap();
        assert_eq!(progress.percent_complete, Some(99));
    }

    #[test]
    fn bulk_position_frame_round_trips_over_tcp_fallback() {
        let first = position_entry_payload(
            11,
            100,
            200,
            300,
            -3215,
            -512,
            7,
            1,
            &PositionExtra::default(),
        );
        let second = position_entry_payload(
            12,
            400,
            500,
            600,
            1024,
            512,
            7,
            0,
            &PositionExtra::default(),
        );
        let entries = vec![std::sync::Arc::from(first), std::sync::Arc::from(second)];
        let frame = bulk_position_frame(&entries, false);
        let signed = i32::from_be_bytes(frame[..4].try_into().unwrap());
        assert!(signed > 0, "expected an uncompressed frame");
        let server = proto::Server::decode(&frame[4..]).unwrap();
        assert_eq!(server.id, Some(79));
        let udp = server.udp_packet.unwrap();
        assert_eq!(udp.id, Some(4));
        let bulk = udp.bulk_positions.unwrap();
        assert_eq!(bulk.entity_positions.len(), 2);
        let first = &bulk.entity_positions[0];
        assert_eq!(first.entity_id, Some(11));
        assert_eq!(first.yaw, Some(-3215));
        assert_eq!(first.pitch, Some(-512));
        assert_eq!(first.controls, Some(1));
        assert_eq!(first.tick, Some(7));
        assert!(first.tags.is_some());
        assert_eq!(bulk.entity_positions[1].entity_id, Some(12));
    }

    #[test]
    fn raw_udp_bulk_payload_round_trips_without_tcp_wrapper() {
        let first = position_entry_payload(
            11,
            100,
            200,
            300,
            -3215,
            -512,
            7,
            1,
            &PositionExtra::default(),
        );
        let second = position_entry_payload(
            12,
            400,
            500,
            600,
            1024,
            512,
            7,
            0,
            &PositionExtra::default(),
        );
        let entries = vec![std::sync::Arc::from(first), std::sync::Arc::from(second)];
        let raw = udp_bulk_payload(&entries);
        let udp = proto::UdpPacket::decode(raw.as_slice()).unwrap();
        assert_eq!(udp.id, Some(4));
        let bulk = udp.bulk_positions.unwrap();
        assert_eq!(bulk.entity_positions.len(), 2);
        assert_eq!(bulk.entity_positions[0].entity_id, Some(11));
        assert_eq!(bulk.entity_positions[0].yaw, Some(-3215));
        assert_eq!(bulk.entity_positions[1].entity_id, Some(12));
    }

    #[test]
    fn raw_udp_single_payload_round_trips() {
        let entry = position_entry_payload(
            11,
            100,
            200,
            300,
            1024,
            512,
            9,
            1,
            &PositionExtra::default(),
        );
        let raw = udp_single_payload(&entry);
        let udp = proto::UdpPacket::decode(raw.as_slice()).unwrap();
        assert_eq!(udp.id, Some(5));
        let position = udp.entity_position.unwrap();
        assert_eq!(position.entity_id, Some(11));
        assert_eq!(position.tick, Some(9));
    }

    #[test]
    fn tcp_fallback_wraps_the_same_raw_udp_packet() {
        let entry = position_entry_payload(
            11,
            100,
            200,
            300,
            1024,
            512,
            9,
            1,
            &PositionExtra::default(),
        );
        let raw = udp_single_payload(&entry);
        let frame = udp_tcp_frame(&raw, false);
        let server = proto::Server::decode(&frame[4..]).unwrap();
        assert_eq!(server.id, Some(79));
        let udp = server.udp_packet.unwrap();
        assert_eq!(udp.id, Some(5));
        assert_eq!(udp.entity_position.unwrap().entity_id, Some(11));
    }

    #[test]
    fn screenshake_matches_vanilla_falloff_and_wire_format() {
        // Within range/2 the factor saturates at 1.
        assert_eq!(screenshake_strength(4.0, 1.0, 16.0), Some(1.0));
        // (16 - 10) / 10 = 0.6.
        assert!((screenshake_strength(10.0, 1.0, 16.0).unwrap() - 0.6).abs() < 1e-6);
        // (16 - 15.5) / 15.5 ~ 0.032 is below the 0.05 cut-off.
        assert_eq!(screenshake_strength(15.5, 1.0, 16.0), None);
        let packet = screenshake(0.5).custom_packet.unwrap();
        assert_eq!(packet.channel_id, Some(SCREENSHAKE_CHANNEL));
        assert_eq!(packet.message_id, Some(0));
        let mut expected = vec![0x0d];
        expected.extend_from_slice(&0.5f32.to_le_bytes());
        assert_eq!(packet.data, Some(expected));
    }

    #[test]
    fn network_channels_use_unpacked_channel_ids() {
        // The official Cito serializer writes one tag-8 varint per channel id.
        // Prost defaults repeated int32 to packed tag-10, which the 1.22.7
        // client ignores; that breaks custom channels such as charselection.
        let packet = network_channels(proto::NetworkChannels {
            channel_ids: vec![1, 13, 21],
            channel_names: vec![
                "EntityAnims".to_string(),
                "charselection".to_string(),
                "beamplacer".to_string(),
            ],
            channel_udp_ids: vec![4, 13],
            channel_udp_names: vec!["weather".to_string(), "charselection".to_string()],
        });
        let bytes = packet.encode_to_vec();
        assert!(
            bytes.windows(2).any(|pair| pair == [0x08, 0x0d]),
            "channel id 13 must be encoded as an unpacked tag-8 varint"
        );
        assert!(
            bytes.windows(2).any(|pair| pair == [0x18, 0x0d]),
            "UDP channel id 13 must be encoded as an unpacked tag-24 varint"
        );
        assert!(
            !bytes.windows(2).any(|pair| pair == [0x0a, 0x0d]),
            "channel ids must not be packed"
        );
    }

    #[test]
    fn chunks_frame_accepts_pre_encoded_fields() {
        let chunk = crate::flatworld::build_flat_chunk(3, 4, 5, 100, 42);
        let field = std::sync::Arc::<[u8]>::from(chunk_field(&chunk));
        let frame = chunks_frame(&[field], false);
        let server = proto::Server::decode(&frame[4..]).unwrap();
        assert_eq!(server.id, Some(proto::server_id::CHUNKS));
        let chunks = server.chunks.unwrap();
        assert_eq!(chunks.chunks.len(), 1);
        assert_eq!(chunks.chunks[0].x, Some(3));
        assert_eq!(chunks.chunks[0].y, Some(4));
        assert_eq!(chunks.chunks[0].z, Some(5));
    }

    #[test]
    fn negative_map_region_coordinates_use_five_byte_varints() {
        let packet = map_region(proto::MapRegion {
            region_x: Some(0),
            region_z: Some(-1),
            landform_map: Some(proto::IntMap {
                data: vec![-5, 3],
                size: Some(2),
                ..Default::default()
            }),
            ..Default::default()
        });
        let payload = encode(&packet);
        // Vanilla WriteUInt32(-1) = FF FF FF FF 0F. Prost would sign-extend
        // to ten bytes and make the client's ReadUInt32 throw.
        assert!(
            payload
                .windows(6)
                .any(|window| window == [16, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F]),
            "RegionZ must be encoded as a five-byte 32-bit varint"
        );
        assert!(
            payload
                .windows(6)
                .any(|window| window == [8, 0xFB, 0xFF, 0xFF, 0xFF, 0x0F]),
            "IntMap.Data must be encoded as a five-byte 32-bit varint"
        );
        let decoded = proto::Server::decode(payload.as_slice()).unwrap();
        let region = decoded.map_region.unwrap();
        assert_eq!(region.region_z, Some(-1));
        assert_eq!(region.landform_map.unwrap().data, vec![-5, 3]);
    }

    #[test]
    fn negative_chunk_and_block_entity_coordinates_round_trip() {
        let chunk = proto::ServerChunk {
            x: Some(-1),
            y: Some(0),
            z: Some(-2),
            block_entities: vec![proto::BlockEntity {
                classname: Some("Test".to_string()),
                pos_x: Some(-10),
                pos_y: Some(70),
                pos_z: Some(-20),
                data: Some(vec![1, 2, 3]),
            }],
            ..Default::default()
        };
        let field = chunk_field(&chunk);
        let payload = chunks_frame(&[std::sync::Arc::from(field)], false);
        let decoded = proto::Server::decode(&payload[4..]).unwrap();
        let chunk = &decoded.chunks.unwrap().chunks[0];
        assert_eq!(chunk.x, Some(-1));
        assert_eq!(chunk.z, Some(-2));
        assert_eq!(chunk.block_entities[0].pos_x, Some(-10));
        assert_eq!(chunk.block_entities[0].pos_z, Some(-20));
        assert_eq!(
            chunk.block_entities[0].data.as_deref(),
            Some(&[1, 2, 3][..])
        );
    }

    #[test]
    fn negative_map_chunk_and_unload_coordinates_round_trip() {
        let map_chunk_data = proto::ServerMapChunk {
            chunk_x: Some(-12),
            chunk_z: Some(-34),
            ymax: Some(158),
            ..Default::default()
        };
        let encoded = frame(&map_chunk(map_chunk_data), false);
        let decoded = proto::Server::decode(&encoded[4..]).unwrap();
        let decoded = decoded.map_chunk.unwrap();
        assert_eq!(decoded.chunk_x, Some(-12));
        assert_eq!(decoded.chunk_z, Some(-34));

        let unload = proto::UnloadServerChunk {
            x: vec![-1, 2],
            y: vec![0, 1],
            z: vec![-3, 4],
        };
        let encoded = frame(
            &proto::Server {
                id: Some(proto::server_id::UNLOAD_SERVER_CHUNK),
                unload_chunk: Some(unload),
                ..Default::default()
            },
            false,
        );
        let decoded = proto::Server::decode(&encoded[4..]).unwrap();
        let decoded = decoded.unload_chunk.unwrap();
        assert_eq!(decoded.x, vec![-1, 2]);
        assert_eq!(decoded.z, vec![-3, 4]);
    }

    #[test]
    fn negative_chat_group_ids_use_five_byte_uint32_varints() {
        // Cito's Packet_ChatLineSerializer writes Groupid with WriteUInt32 and
        // the client reads it with ReadUInt32, which rejects 10-byte signed
        // varints. InfoLogChatGroup is -6 (0xFFFFFFFA).
        let line = proto::ChatLine {
            message: Some("x".to_string()),
            groupid: Some(-6i32 as u32),
            chat_type: Some(4),
            data: None,
        };
        let encoded = line.encode_to_vec();
        assert_eq!(
            encoded,
            vec![0x0A, 0x01, b'x', 0x10, 0xFA, 0xFF, 0xFF, 0xFF, 0x0F, 0x18, 0x04]
        );
        assert_eq!(
            proto::ChatLine::decode(encoded.as_slice()).unwrap().groupid,
            Some(-6i32 as u32)
        );
    }
}
