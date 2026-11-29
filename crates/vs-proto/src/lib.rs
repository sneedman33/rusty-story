//! Generated Vintage Story 1.22.7 protobuf messages.
//!
//! The schema is generated from `docs/protocol/vintage_story_1.22.7.proto`,
//! which in turn is extracted from `VintagestoryLib.dll`.

include!(concat!(env!("OUT_DIR"), "/packet.rs"));

/// Client dispatch ids (`Packet_ClientIdEnum`).
pub mod client_id {
    pub const PLAYER_IDENTIFICATION: i32 = 1;
    pub const PING_REPLY: i32 = 2;
    pub const BLOCK_PLACE_OR_BREAK: i32 = 3;
    pub const CHAT_LINE: i32 = 4;
    pub const ACTIVATE_INVENTORY_SLOT: i32 = 7;
    pub const MOVE_ITEMSTACK: i32 = 8;
    pub const FLIP_ITEMSTACKS: i32 = 9;
    pub const CREATE_ITEMSTACK: i32 = 10;
    pub const REQUEST_JOIN: i32 = 11;
    pub const SPECIAL_KEY: i32 = 12;
    pub const SELECTED_HOTBAR_SLOT: i32 = 13;
    pub const LEAVE: i32 = 14;
    pub const SERVER_QUERY: i32 = 15;
    pub const ENTITY_INTERACTION: i32 = 17;
    pub const REQUEST_MODE_CHANGE: i32 = 20;
    pub const MOVE_KEY_CHANGE: i32 = 21;
    pub const BLOCK_ENTITY_PACKET: i32 = 22;
    pub const ENTITY_PACKET: i32 = 31;
    pub const CUSTOM_PACKET: i32 = 23;
    pub const HAND_INTERACTION: i32 = 25;
    pub const CLIENT_LOADED: i32 = 26;
    pub const SET_TOOL_MODE: i32 = 27;
    pub const BLOCK_DAMAGE: i32 = 28;
    pub const CLIENT_PLAYING: i32 = 29;
    pub const INV_OPEN_CLOSE: i32 = 30;
    pub const RUNTIME_SETTING: i32 = 32;
    pub const LOGIN_TOKEN_QUERY: i32 = 33;
    pub const REQUEST_POSITION_TCP: i32 = 34;
    pub const UDP_PACKET: i32 = 35;
}

/// Server dispatch ids (`Packet_ServerIdEnum`).
pub mod server_id {
    pub const SERVER_IDENTIFICATION: i32 = 1;
    pub const PING: i32 = 2;
    pub const PLAYER_PING: i32 = 3;
    pub const LEVEL_INITIALIZE: i32 = 4;
    pub const LEVEL_DATA_CHUNK: i32 = 5;
    pub const LEVEL_FINALIZE: i32 = 6;
    pub const SET_BLOCK: i32 = 7;
    pub const CHAT_LINE: i32 = 8;
    pub const DISCONNECT_PLAYER: i32 = 9;
    pub const CHUNKS: i32 = 10;
    pub const UNLOAD_SERVER_CHUNK: i32 = 11;
    pub const INVENTORY: i32 = 12;
    pub const CALENDAR: i32 = 13;
    pub const MAP_CHUNK: i32 = 17;
    pub const SOUND: i32 = 18;
    pub const SERVER_ASSETS: i32 = 19;
    pub const WORLD_META_DATA: i32 = 21;
    pub const QUERY_ANSWER: i32 = 28;
    pub const SERVER_REDIRECT: i32 = 29;
    pub const INVENTORY_CONTENTS: i32 = 30;
    pub const INVENTORY_UPDATE: i32 = 31;
    pub const INVENTORY_DOUBLE_UPDATE: i32 = 32;
    pub const ENTITY: i32 = 33;
    pub const ENTITY_SPAWN: i32 = 34;
    pub const ENTITY_DESPAWN: i32 = 36;
    pub const ENTITY_ATTRIBUTES: i32 = 37;
    pub const ENTITY_ATTRIBUTE_UPDATE: i32 = 38;
    pub const ENTITY_PACKET: i32 = 67;
    pub const ENTITIES: i32 = 40;
    pub const PLAYER_DATA: i32 = 41;
    pub const MAP_REGION: i32 = 42;
    pub const BLOCK_ENTITY_MESSAGE: i32 = 44;
    pub const PLAYER_DEATH: i32 = 45;
    pub const MODE_CHANGE: i32 = 46;
    pub const SET_BLOCKS: i32 = 47;
    pub const BLOCK_ENTITIES: i32 = 48;
    pub const PLAYER_GROUPS: i32 = 49;
    pub const PLAYER_GROUP: i32 = 50;
    pub const SPAWN_POSITION: i32 = 51;
    pub const HIGHLIGHT_BLOCKS: i32 = 52;
    pub const SELECTED_HOTBAR_SLOT: i32 = 53;
    pub const CUSTOM_PACKET: i32 = 55;
    pub const NETWORK_CHANNELS: i32 = 56;
    pub const GOTO_GROUP: i32 = 57;
    pub const EXCHANGE_BLOCK: i32 = 58;
    pub const STOP_MOVEMENT: i32 = 59;
    pub const ENTITY_BULK_ATTRIBUTES: i32 = 60;
    pub const SPAWN_PARTICLES: i32 = 61;
    pub const ENTITY_BULK_DEBUG_ATTRIBUTES: i32 = 62;
    pub const SET_BLOCKS_NO_RELIGHT: i32 = 63;
    pub const BLOCK_DAMAGE: i32 = 64;
    pub const AMBIENT: i32 = 65;
    pub const NOTIFY_SLOT: i32 = 66;
    pub const INGAME_ERROR: i32 = 68;
    pub const INGAME_DISCOVERY: i32 = 69;
    pub const SET_BLOCKS_MINIMAL: i32 = 70;
    pub const SET_DECORS: i32 = 71;
    pub const REMOVE_BLOCK_LIGHT: i32 = 72;
    pub const SERVER_READY: i32 = 73;
    pub const UNLOAD_MAP_REGION: i32 = 74;
    pub const LAND_CLAIMS: i32 = 75;
    pub const ROLES: i32 = 76;
    pub const TOKEN_ANSWER: i32 = 77;
    pub const REQUEST_POSITION_TCP: i32 = 78;
    pub const UDP_PACKET: i32 = 79;
    pub const ENTITY_SPAWN_POSITION: i32 = 80;
    pub const DID_RECEIVE_UDP: i32 = 81;
    pub const QUEUE: i32 = 82;
    pub const CALENDAR_UPDATE: i32 = 83;
}
