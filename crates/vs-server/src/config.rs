use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::{Context, Result};
use clap::Parser;
use serde::Deserialize;

/// The `WorldConfig.WorldConfiguration` object from the server config file,
/// used to apply vanilla `patches/*.json` to worldgen assets. Vanilla stores
/// these values as strings; JSON patches copy them into typed fields.
static WORLD_CONFIGURATION: OnceLock<serde_json::Map<String, serde_json::Value>> = OnceLock::new();

/// `WorldConfig.WorldConfiguration` for runtime asset patches.
pub fn world_configuration() -> serde_json::Map<String, serde_json::Value> {
    WORLD_CONFIGURATION.get().cloned().unwrap_or_default()
}

fn set_world_configuration(value: Option<&serde_json::Value>) {
    let map = value
        .and_then(serde_json::Value::as_object)
        .cloned()
        .unwrap_or_default();
    let _ = WORLD_CONFIGURATION.set(map);
}

/// Format a TCP/UDP bind address. Vanilla binds `IPv6Any` with dual mode when
/// the configured address is the wildcard `0.0.0.0`, so IPv4 and IPv6 clients
/// share the same port.
pub fn bind_address(bind: &str, port: u16) -> String {
    if bind == "0.0.0.0" {
        format!("[::]:{port}")
    } else if bind.contains(':') && !bind.starts_with('[') {
        format!("[{bind}]:{port}")
    } else {
        format!("{bind}:{port}")
    }
}

/// Rusty Story: protocol-compatible Vintage Story 1.22.7 server.
#[derive(Debug, Clone, Parser)]
#[command(name = "vs-server", version, about)]
pub struct Config {
    /// JSON config file. CLI flags and environment variables override it.
    #[arg(long, env = "VS_CONFIG", default_value = "serverconfig.json")]
    pub config: PathBuf,

    /// Address to bind.
    #[arg(long, env = "VS_BIND", default_value = "0.0.0.0")]
    pub bind: String,

    /// TCP port.
    #[arg(long, env = "VS_PORT", default_value_t = 42420)]
    pub port: u16,

    /// Name shown in the server list and identification packet.
    #[arg(
        long,
        env = "VS_SERVER_NAME",
        default_value = "Rusty Story"
    )]
    pub server_name: String,

    /// Server description shown in server dashboards and query answers.
    #[arg(long, env = "VS_SERVER_DESCRIPTION", default_value = "")]
    pub server_description: String,

    /// Optional public server URL. Accepted for vanilla config compatibility.
    #[arg(long, env = "VS_SERVER_URL", default_value = "")]
    pub server_url: String,

    /// Register with the public Vintage Story master server.
    #[arg(long, env = "VS_ADVERTISE_SERVER", default_value_t = false)]
    pub advertise_server: bool,

    /// Master server API base URL (vanilla `MasterserverUrl`).
    #[arg(
        long,
        env = "VS_MASTERSERVER_URL",
        default_value = "http://masterserver.vintagestory.at/api/v1/servers/"
    )]
    pub masterserver_url: String,

    /// Vanilla `VhIdentifier` sent with the master-server registration.
    #[arg(long, env = "VS_VH_IDENTIFIER", default_value = "")]
    pub vh_identifier: String,

    /// Shut down when free save-disk space drops below this many MiB (-1 off).
    #[arg(long, env = "VS_DIE_BELOW_DISK_SPACE_MB", default_value_t = 400)]
    pub die_below_disk_space_mb: i64,

    /// Shut down when resident memory exceeds this many MiB (-1 off).
    #[arg(long, env = "VS_DIE_ABOVE_MEMORY_USAGE_MB", default_value_t = 50_000)]
    pub die_above_memory_usage_mb: i64,

    /// Shut down after this many logged errors (-1 off).
    #[arg(long, env = "VS_DIE_ABOVE_ERROR_COUNT", default_value_t = 100_000)]
    pub die_above_error_count: i64,

    /// Vanilla `HostedMode`: disables world-generation debug maps, test
    /// villages and `/debug expclang`, and limits worldgen threads to 4.
    #[arg(long, env = "VS_HOSTED_MODE", default_value_t = false)]
    pub hosted_mode: bool,

    /// Vanilla `EntityDebugMode`: send entity debug attributes to clients.
    #[arg(long, env = "VS_ENTITY_DEBUG_MODE", default_value_t = false)]
    pub entity_debug_mode: bool,

    /// Vanilla `TickTime`: server frame length in milliseconds.
    #[arg(long, env = "VS_TICK_TIME", default_value_t = 33.333_332)]
    pub tick_time: f32,

    /// Vanilla `RepairMode`: scan the save and delete corrupt rows at startup.
    #[arg(long, env = "VS_REPAIR_MODE", default_value_t = false)]
    pub repair_mode: bool,

    /// Vanilla `AnalyzeMode`: log corrupt save rows without deleting them.
    #[arg(long, env = "VS_ANALYZE_MODE", default_value_t = false)]
    pub analyze_mode: bool,

    /// Vanilla `RegenerateCorruptChunks`: delete corrupt rows so worldgen rebuilds them.
    #[arg(long, env = "VS_REGENERATE_CORRUPT_CHUNKS", default_value_t = false)]
    pub regenerate_corrupt_chunks: bool,

    /// Vanilla `CorruptionProtection`: enable SQLite cell-size checks.
    #[arg(long, env = "VS_CORRUPTION_PROTECTION", default_value_t = true)]
    pub corruption_protection: bool,

    /// Vanilla `SpawnCapPlayerScaling`: extra spawn cap per additional player.
    #[arg(long, env = "VS_SPAWN_CAP_PLAYER_SCALING", default_value_t = 0.5)]
    pub spawn_cap_player_scaling: f32,

    /// Vanilla `AntiAbuse`: `Off` or `Basic` (block-break burst monitor).
    #[arg(long, env = "VS_ANTI_ABUSE", default_value = "Off")]
    pub anti_abuse: String,

    /// Vanilla `AntiAbuseBufferSize`: ring-buffer size per player.
    #[arg(long, env = "VS_ANTI_ABUSE_BUFFER_SIZE", default_value_t = 100)]
    pub anti_abuse_buffer_size: usize,

    /// Vanilla `AntiAbuseTriggerOnBlockBreakCount`.
    #[arg(
        long,
        env = "VS_ANTI_ABUSE_TRIGGER_ON_BLOCK_BREAK_COUNT",
        default_value_t = 40
    )]
    pub anti_abuse_trigger_on_block_break_count: usize,

    /// Vanilla `AntiAbuseTriggerOnDurationMs`.
    #[arg(
        long,
        env = "VS_ANTI_ABUSE_TRIGGER_ON_DURATION_MS",
        default_value_t = 2000
    )]
    pub anti_abuse_trigger_on_duration_ms: i64,

    /// Vanilla `AntiAbuseBlockBurstAbuseBanDays`.
    #[arg(
        long,
        env = "VS_ANTI_ABUSE_BLOCK_BURST_ABUSE_BAN_DAYS",
        default_value_t = 14.0
    )]
    pub anti_abuse_block_burst_abuse_ban_days: f64,

    /// Log block break/place events to `Logs/server-build.log`.
    #[arg(long, env = "VS_LOG_BLOCK_BREAK_PLACE", default_value_t = false)]
    pub log_block_break_place: bool,

    /// Rotate the build log after this many lines.
    #[arg(long, env = "VS_LOG_FILE_SPLIT_AFTER_LINE", default_value_t = 500_000)]
    pub log_file_split_after_line: u64,

    /// Welcome chat template. `{playername}` is replaced with the player name.
    #[arg(long, env = "VS_WELCOME_MESSAGE", default_value = "")]
    pub welcome_message: String,

    /// Role assigned to players without a persisted role.
    #[arg(long, env = "VS_DEFAULT_ROLE", default_value = "survival")]
    pub default_role: String,

    /// Base player health before class and nutrition modifiers.
    #[arg(long, env = "VS_PLAYER_HEALTH_POINTS", default_value_t = 15.0)]
    pub player_health_points: f32,

    /// World width in blocks advertised to clients.
    #[arg(long, env = "VS_MAP_SIZE_X", default_value_t = 1_024_000)]
    pub map_size_x: i32,

    /// World height in blocks.
    #[arg(long, env = "VS_MAP_SIZE_Y", default_value_t = 256)]
    pub map_size_y: i32,

    /// World length in blocks advertised to clients.
    #[arg(long, env = "VS_MAP_SIZE_Z", default_value_t = 1_024_000)]
    pub map_size_z: i32,

    /// Allow players to damage other players.
    #[arg(long, env = "VS_ALLOW_PVP", default_value_t = true)]
    pub allow_pvp: bool,

    /// Keep the world clock running when no player is connected.
    #[arg(long, env = "VS_PASS_TIME_WHEN_EMPTY", default_value_t = false)]
    pub pass_time_when_empty: bool,

    /// Enable land claims and claim protection.
    #[arg(long, env = "VS_LAND_CLAIMS", default_value_t = true)]
    pub land_claims: bool,

    /// Maximum claimed volume per player, in cubic blocks.
    #[arg(long, env = "VS_LAND_CLAIM_ALLOWANCE", default_value_t = 100_000)]
    pub land_claim_allowance: i64,

    /// Maximum number of separate claims per player.
    #[arg(long, env = "VS_LAND_CLAIM_MAX_AREAS", default_value_t = 8)]
    pub land_claim_max_areas: usize,

    /// Minimum edge length of a claimed cuboid.
    #[arg(long, env = "VS_LAND_CLAIM_MIN_SIZE", default_value_t = 1)]
    pub land_claim_min_size: i32,

    /// Enable fire spread and burnout.
    #[arg(long, env = "VS_ALLOW_FIRE_SPREAD", default_value_t = true)]
    pub allow_fire_spread: bool,

    /// Enable sand/gravel/soil/snow falling-block simulation.
    #[arg(long, env = "VS_ALLOW_FALLING_BLOCKS", default_value_t = true)]
    pub allow_falling_blocks: bool,

    /// Enable unstable-rock cave-ins (vanilla `caveIns: on`).
    #[arg(long, env = "VS_CAVE_INS", default_value_t = false)]
    pub cave_ins: bool,

    /// Vanilla temporal rift mode: `visible` or `off`.
    #[arg(long, env = "VS_TEMPORAL_RIFTS", default_value = "visible")]
    pub temporal_rifts: String,

    /// Let crops die from cold/heat exposure.
    #[arg(long, env = "VS_ALLOW_CROP_DEATH", default_value_t = true)]
    pub allow_crop_death: bool,

    /// Vanilla `deathPunishment`: `drop` or `keep`.
    #[arg(long, env = "VS_DEATH_PUNISHMENT", default_value = "drop")]
    pub death_punishment: String,

    /// Vanilla `allowMap`: show and manage map waypoints.
    #[arg(long, env = "VS_ALLOW_MAP", default_value_t = true)]
    pub allow_map: bool,

    /// Vanilla `mapHideOtherPlayers`: hide other players on the world map.
    #[arg(long, env = "VS_MAP_HIDE_OTHER_PLAYERS", default_value_t = false)]
    pub map_hide_other_players: bool,

    /// Vanilla `mapPlayerRenderDistance`: how far away, in blocks, other
    /// players still show on the world map. Negative shows them everywhere.
    #[arg(
        long,
        env = "VS_MAP_PLAYER_RENDER_DISTANCE",
        default_value_t = 1000.0,
        allow_hyphen_values = true
    )]
    pub map_player_render_distance: f64,

    /// Vanilla `mapShowGroupPlayers`: always show group members on the map.
    #[arg(long, env = "VS_MAP_SHOW_GROUP_PLAYERS", default_value_t = true, action = clap::ArgAction::Set)]
    pub map_show_group_players: bool,

    /// Vanilla `allowDeathwaypointing`: allow automatic death waypoints.
    #[arg(long, env = "VS_ALLOW_DEATHWAYPOINTING", default_value_t = true)]
    pub allow_deathwaypointing: bool,

    /// Vanilla `propickNodeSearchRadius`; 0 disables node-search mode.
    #[arg(long, env = "VS_PROPICK_NODE_SEARCH_RADIUS", default_value_t = 6)]
    pub propick_node_search_radius: i32,

    /// Vanilla `MaxMainThreadBlockTicks`: cap on queued block ticks per pass.
    #[arg(long, env = "VS_MAX_MAIN_THREAD_BLOCK_TICKS", default_value_t = 10_000)]
    pub max_main_thread_block_ticks: usize,

    /// Vanilla `BlockTickChunkRange`: chunk radius that receives random ticks.
    #[arg(long, env = "VS_BLOCK_TICK_CHUNK_RANGE", default_value_t = 5)]
    pub block_tick_chunk_range: i32,

    /// Vanilla `RandomBlockTicksPerChunk`: samples per chunk per block tick.
    #[arg(long, env = "VS_RANDOM_BLOCK_TICKS_PER_CHUNK", default_value_t = 16)]
    pub random_block_ticks_per_chunk: u32,

    /// Vanilla `SkipEveryChunkRow`: skip generation for chunk-X rows (debug).
    #[arg(long, env = "VS_SKIP_EVERY_CHUNK_ROW", default_value_t = 0)]
    pub skip_every_chunk_row: i32,

    /// Vanilla `SkipEveryChunkRowWidth`: generated rows between skipped rows.
    #[arg(long, env = "VS_SKIP_EVERY_CHUNK_ROW_WIDTH", default_value_t = 0)]
    pub skip_every_chunk_row_width: i32,

    /// Vanilla `BlockTickInterval`: milliseconds between block simulation ticks.
    #[arg(long, env = "VS_BLOCK_TICK_INTERVAL", default_value_t = 300)]
    pub block_tick_interval_ms: i64,

    /// Newline-separated console commands run once after startup.
    #[arg(long, env = "VS_STARTUP_COMMANDS", default_value = "")]
    pub startup_commands: String,

    /// Append server logs to this file in addition to the terminal.
    #[arg(long, env = "VS_LOG_FILE")]
    pub log_file: Option<PathBuf>,

    /// Disable the interactive footer console and use plain log lines.
    #[arg(long, env = "VS_NO_TUI", default_value_t = false)]
    pub no_tui: bool,

    /// Minimum milliseconds between chat messages from one client.
    #[arg(long, env = "VS_CHAT_RATE_LIMIT_MS", default_value_t = 1000)]
    pub chat_rate_limit_ms: u64,

    /// Maximum admitted clients.
    #[arg(long, env = "VS_MAX_CLIENTS", default_value_t = 1024)]
    pub max_clients: usize,

    /// Maximum identified clients that may wait in the join queue.
    #[arg(long, env = "VS_MAX_CLIENTS_IN_QUEUE", default_value_t = 0)]
    pub max_clients_in_queue: usize,

    /// Disconnect a TCP client after this many seconds without a packet.
    /// 0 disables the idle timeout.
    #[arg(long, env = "VS_CLIENT_CONNECTION_TIMEOUT", default_value_t = 150)]
    pub client_connection_timeout_secs: u64,

    /// Disconnect clients that issue login-token queries faster than twice a second.
    #[arg(long, env = "VS_LOGIN_FLOOD_PROTECTION", default_value_t = false)]
    pub login_flood_protection: bool,

    /// Keep a temporary in-memory block list for login flood offenders.
    #[arg(long, env = "VS_TEMPORARY_IP_BLOCK_LIST", default_value_t = false)]
    pub temporary_ip_block_list: bool,

    /// Per-client outbound bandwidth budget in bytes per second. 0 is unlimited.
    #[arg(long, env = "VS_CLIENT_BANDWIDTH_BYTES_PER_SEC", default_value_t = 0)]
    pub client_bandwidth_bytes_per_sec: usize,

    /// Warn players after this many seconds without movement-key activity.
    /// 0 disables the warning.
    #[arg(long, env = "VS_WARN_CLIENTS_AFTER_AFK_SECONDS", default_value_t = 0)]
    pub warn_clients_after_afk_seconds: u64,

    /// Kick players after this many seconds without movement-key activity.
    /// 0 disables AFK tracking entirely, matching vanilla.
    #[arg(long, env = "VS_KICK_CLIENTS_AFTER_AFK_SECONDS", default_value_t = 0)]
    pub kick_clients_after_afk_seconds: u64,

    /// Vanilla `GroupChatHistorySize`: lines kept per player group.
    #[arg(long, env = "VS_GROUP_CHAT_HISTORY_SIZE", default_value_t = 20)]
    pub group_chat_history_size: usize,

    /// Vanilla `MaxOwnedGroupChannelsPerUser`.
    #[arg(long, env = "VS_MAX_OWNED_GROUP_CHANNELS", default_value_t = 10)]
    pub max_owned_group_channels: usize,

    /// Vanilla `NextPlayerGroupUid` used when no saved groups exist.
    #[arg(long, env = "VS_NEXT_PLAYER_GROUP_UID", default_value_t = 1)]
    pub next_player_group_uid: i32,

    /// Validate MpToken with the Vintage Story auth server.
    ///
    /// This build only implements the offline path. Keep this false for local
    /// testing; a true value rejects players with a clear message.
    #[arg(long, env = "VS_VERIFY_PLAYER_AUTH", default_value_t = false)]
    pub verify_player_auth: bool,

    /// Ignore malformed client packets instead of disconnecting.
    ///
    /// Useful while bringing up a new client version; strict mode is enabled
    /// with --strict-packets.
    #[arg(long, env = "VS_IGNORE_BAD_PACKETS", default_value_t = true)]
    pub ignore_bad_packets: bool,

    /// Disconnect on a malformed client packet.
    #[arg(long, env = "VS_STRICT_PACKETS", default_value_t = false)]
    pub strict_packets: bool,

    /// Optional server password sent in ClientIdentification.
    #[arg(long, env = "VS_PASSWORD")]
    pub password: Option<String>,

    /// Require every non-local player to be on the whitelist.
    #[arg(long, env = "VS_WHITELIST", default_value_t = false)]
    pub whitelist: bool,

    /// View distance advertised in LevelInitialize.
    #[arg(long, env = "VS_VIEW_DISTANCE", default_value_t = 384)]
    pub view_distance: i32,

    /// World seed advertised in ServerIdentification.
    #[arg(long, env = "VS_SEED", default_value_t = 1921699228)]
    pub seed: i32,

    /// Generate a random seed for a new world and persist it in
    /// `world_dir/world.seed`. Ignored when an official save supplies a seed.
    #[arg(long, env = "VS_RANDOM_SEED", default_value_t = false)]
    pub random_seed: bool,

    /// Generate missing chunks with the native Vintage Story worldgen port.
    ///
    /// When enabled, chunks absent from the loaded official save are generated
    /// by `vs-worldgen` instead of the flat placeholder world. Off by default
    /// until the remaining fixture gaps are closed.
    #[arg(long, env = "VS_WORLDGEN", default_value_t = false)]
    pub worldgen: bool,

    /// Root of the extracted 1.22.7 asset tree used by worldgen
    /// (`survival/worldgen/...`).
    #[arg(long, env = "VS_WORLDGEN_ASSETS", default_value = "extracted/assets")]
    pub worldgen_assets: PathBuf,

    /// Chunk neighbourhood used by worldgen passes that write across chunk
    /// borders. Vanilla uses three chunks for structures and vegetation.
    #[arg(long, env = "VS_WORLDGEN_HALO", default_value_t = 3)]
    pub worldgen_halo: i32,

    /// Sea level used by the terrain and structure passes.
    #[arg(long, env = "VS_SEA_LEVEL", default_value_t = 110)]
    pub sea_level: i32,

    /// `worldClimate` setting (`realistic` is the shipped standard world).
    #[arg(long, env = "VS_WORLD_CLIMATE", default_value = "realistic")]
    pub world_climate: String,

    /// `startingClimate` used to seed the climate map.
    #[arg(long, env = "VS_STARTING_CLIMATE", default_value = "temperate")]
    pub starting_climate: String,

    /// Share of the map covered by land.
    #[arg(long, env = "VS_LANDCOVER", default_value_t = 0.975)]
    pub landcover: f32,

    /// Ocean scale factor.
    #[arg(long, env = "VS_OCEANSCALE", default_value_t = 5.0)]
    pub oceanscale: f32,

    /// Upheaval commonness.
    #[arg(long, env = "VS_UPHEAVEL_COMMONNESS", default_value_t = 0.3)]
    pub upheavel_commonness: f32,

    /// Landform scale.
    #[arg(long, env = "VS_LANDFORM_SCALE", default_value_t = 1.0)]
    pub landform_scale: f32,

    /// Distance from pole to equator in blocks.
    #[arg(long, env = "VS_POLAR_EQUATOR_DISTANCE", default_value_t = 100_000)]
    pub polar_equator_distance: i32,

    /// Global temperature offset.
    #[arg(long, env = "VS_GLOBAL_TEMPERATURE", default_value_t = 1.0)]
    pub global_temperature: f32,

    /// Global precipitation multiplier.
    #[arg(long, env = "VS_GLOBAL_PRECIPITATION", default_value_t = 1.0)]
    pub global_precipitation: f32,

    /// Vanilla `snowAccum`: generate the worldgen snow layer.
    #[arg(long, env = "VS_SNOW_ACCUM", default_value_t = true, action = clap::ArgAction::Set)]
    pub snow_accum: bool,

    /// Geologic activity multiplier.
    #[arg(long, env = "VS_GEOLOGIC_ACTIVITY", default_value_t = 0.05)]
    pub geologic_activity: f32,

    /// Global forestation modifier.
    #[arg(long, env = "VS_GLOBAL_FORESTATION", default_value_t = 0.0)]
    pub global_forestation: f32,

    /// Disable outbound packet compression.
    #[arg(long, env = "VS_NO_COMPRESS", default_value_t = false)]
    pub no_compress: bool,

    /// Enable the UDP movement and entity-position transport.
    ///
    /// Player positions use `UdpPacket{Id=5}`, non-player entities use
    /// `UdpPacket{Id=4, BulkPositions}`, and clients that request fallback use
    /// `Server{Id=79}` over TCP. Set `VS_UDP=false` (or `"udp": false` in
    /// serverconfig.json) to force TCP for every client.
    #[arg(long, env = "VS_UDP", default_value_t = true)]
    pub udp: bool,

    /// Seconds without UDP traffic before an idle, fully joined client is
    /// switched to TCP. Vanilla uses a 30 s UDP timeout; any datagram from the
    /// client (keepalive, position or custom channel) refreshes it.
    #[arg(long, env = "VS_UDP_TIMEOUT", default_value_t = 30)]
    pub udp_timeout_secs: u64,

    /// Try UPnP IGD port forwarding for TCP and UDP on startup.
    #[arg(long, env = "VS_UPNP", default_value_t = false)]
    pub upnp: bool,

    /// Use an infinite UPnP lease instead of the vanilla 600-second lease.
    #[arg(long, env = "VS_UPNP_INFINITE_LIFETIME", default_value_t = false)]
    pub upnp_infinite_lifetime: bool,

    /// Spawn block drops as ground item entities instead of adding them
    /// directly to the breaker's inventory.
    #[arg(long, env = "VS_ITEM_DROPS", default_value_t = true)]
    pub item_drops: bool,

    /// Generated mob definition catalog (health, drops, spawn rules, AI).
    #[arg(long, env = "VS_ENTITY_AI_FILE", default_value = "data/entity-ai.json")]
    pub entity_ai_file: PathBuf,

    /// Enable natural mob spawning around players.
    #[arg(long, env = "VS_MOB_SPAWNING", default_value_t = true)]
    pub mob_spawning: bool,

    /// Maximum number of living mobs in the world.
    #[arg(long, env = "VS_MOB_CAP", default_value_t = 400)]
    pub mob_cap: usize,

    /// Maximum living mobs within 128 blocks of one player.
    #[arg(long, env = "VS_MOBS_PER_PLAYER", default_value_t = 24)]
    pub mobs_per_player: usize,

    /// Generated character class and trait catalog.
    #[arg(
        long,
        env = "VS_CHARACTER_CLASSES_FILE",
        default_value = "data/character-classes.json"
    )]
    pub character_classes_file: PathBuf,

    /// Enable hunger, body temperature, wetness and temporal stability.
    #[arg(long, env = "VS_SURVIVAL_ENABLED", default_value_t = true)]
    pub survival_enabled: bool,

    /// Hunger drain multiplier.
    #[arg(long, env = "VS_HUNGER_RATE", default_value_t = 1.0)]
    pub hunger_rate: f32,

    /// Health regeneration multiplier.
    #[arg(long, env = "VS_HEALTH_REGEN_SPEED", default_value_t = 1.0)]
    pub health_regen_speed: f32,

    /// Ambient temperature (C) at which an unclothed player starts cooling.
    #[arg(long, env = "VS_BODY_TEMP_RESISTANCE", default_value_t = 0.0)]
    pub body_temp_resistance: f32,

    /// Vanilla `lungCapacity` world setting: player oxygen capacity.
    #[arg(long, env = "VS_LUNG_CAPACITY", default_value_t = 40_000)]
    pub lung_capacity: i32,

    /// Apply freezing damage and harsher winter cooling.
    #[arg(long, env = "VS_HARSH_WINTERS", default_value_t = true)]
    pub harsh_winters: bool,

    /// Enable temporal stability drain and glitch effects.
    #[arg(long, env = "VS_TEMPORAL_STABILITY", default_value_t = true)]
    pub temporal_stability: bool,

    /// Temporal storm frequency: off, veryrare, rare, sometimes, often, veryoften.
    #[arg(long, env = "VS_TEMPORAL_STORMS", default_value = "sometimes")]
    pub temporal_storms: String,

    /// Enforce recipe `requiresTrait` class restrictions.
    #[arg(long, env = "VS_CLASS_EXCLUSIVE_RECIPES", default_value_t = true)]
    pub class_exclusive_recipes: bool,

    /// ServerAssets wire frame to serve instead of the capture.
    #[arg(
        long,
        env = "VS_ASSETS_FRAME",
        default_value = "data/serverassets.frame"
    )]
    pub assets_frame: PathBuf,

    /// Optional capture directory used as a development bootstrap.
    ///
    /// If set, the server loads the small payloads and the captured
    /// ServerAssets frame from that directory. This is intended for testing
    /// against a real client while the asset pipeline is being built.
    #[arg(long, env = "VS_FIXTURE_DIR")]
    pub fixture_dir: Option<PathBuf>,

    /// Generate a flat world instead of replaying captured chunks.
    #[arg(long, env = "VS_FLAT_WORLD", default_value_t = false)]
    pub flat_world: bool,

    /// Ground height for --flat-world.
    #[arg(long, env = "VS_GROUND_Y", default_value_t = 100)]
    pub ground_y: i32,

    /// Chunk radius around spawn for --flat-world.
    #[arg(long, env = "VS_FLAT_RADIUS", default_value_t = 2)]
    pub flat_radius: i32,

    /// Chunk radius streamed around each player for official-save worlds.
    ///
    /// This is the equivalent of the server's view distance. Every chunk in
    /// the square is sent on join and after crossing a chunk border, so larger
    /// values cost noticeably more bandwidth and memory.
    #[arg(long, env = "VS_CHUNK_RADIUS", default_value_t = 6)]
    pub chunk_radius: i32,

    /// Official Vintage Story save game (`.vcdbs`) to load.
    ///
    /// When set, the server loads terrain chunks from the official SQLite
    /// save instead of generating a flat world. The save is opened read-only;
    /// block edits and world time are stored in the writable `.vcdbs`.
    #[arg(long, env = "VS_SAVE_FILE")]
    pub save_file: Option<PathBuf>,

    /// Ignore every existing `.vcdbs` save and start a new native-worldgen
    /// world. The seed comes from `--seed`/`VS_SEED` or the world config.
    #[arg(long, env = "VS_NEW_WORLD", default_value_t = false)]
    pub new_world: bool,

    /// Replay captured MapRegion/Chunks frames after ClientPlaying.
    ///
    /// This is a development snapshot mode: it lets a real client render the
    /// captured spawn area before the Rust world generator exists.
    #[arg(long, env = "VS_REPLAY_WORLD", default_value_t = false)]
    pub replay_world: bool,

    /// Spawn X coordinate.
    #[arg(long, env = "VS_SPAWN_X", default_value_t = 512000)]
    pub spawn_x: i32,

    /// Spawn Y coordinate.
    #[arg(long, env = "VS_SPAWN_Y", default_value_t = 116)]
    pub spawn_y: i32,

    /// Spawn Z coordinate.
    #[arg(long, env = "VS_SPAWN_Z", default_value_t = 512000)]
    pub spawn_z: i32,

    /// Player game mode: survival, creative, or guest.
    ///
    /// Survival is the default and enables gathering, inventory and crafting.
    /// Use creative for unlimited blocks.
    #[arg(
        long,
        env = "VS_GAME_MODE",
        default_value = "survival",
        value_parser = ["survival", "creative", "guest"]
    )]
    pub game_mode: String,

    /// Directory for the saved world (block edits and time).
    #[arg(long, env = "VS_WORLD_DIR", default_value = "world")]
    pub world_dir: PathBuf,

    /// In-game seconds advanced per real second.
    ///
    /// 30 matches the official default calendar speed of 0.5 (one in-game
    /// minute per two real seconds).
    #[arg(long, env = "VS_TIME_SCALE", default_value_t = 30)]
    pub time_scale: i64,

    /// Seconds between world autosaves.
    #[arg(long, env = "VS_SAVE_INTERVAL", default_value_t = 300)]
    pub save_interval: u64,

    /// Maximum bytes buffered for one connection before it is disconnected.
    #[arg(
        long,
        env = "VS_OUTBOUND_QUEUE_BYTES",
        default_value_t = 8 * 1024 * 1024
    )]
    pub outbound_queue_bytes: usize,

    /// Entity position snapshots per second.
    #[arg(long, env = "VS_SNAPSHOT_HZ", default_value_t = 30)]
    pub snapshot_hz: u32,

    /// Maximum number of other players visible to one client.
    ///
    /// The official client's default entity tracking range is only 128 blocks;
    /// a cap above the number of players inside that range has no effect.
    #[arg(long, env = "VS_VISIBLE_PLAYERS", default_value_t = 256)]
    pub visible_players: usize,

    /// Horizontal distance, in blocks, at which another player becomes visible.
    #[arg(long, env = "VS_TRACKING_RANGE", default_value_t = 128)]
    pub tracking_range: i32,

    /// Spatial cell size, in blocks, used by the visibility index.
    #[arg(long, env = "VS_CELL_SIZE", default_value_t = 64)]
    pub cell_size: i32,

    /// Number of visibility/snapshot worker threads. 0 selects automatically.
    #[arg(long, env = "VS_SNAPSHOT_WORKERS", default_value_t = 0)]
    pub snapshot_workers: usize,

    /// Ticks between full position refreshes for entities that stopped moving.
    #[arg(long, env = "VS_HEARTBEAT_TICKS", default_value_t = 150)]
    pub heartbeat_ticks: u32,

    /// Pin visibility worker threads to distinct CPU cores.
    ///
    /// Use `numactl`/`taskset` for the I/O runtime on production machines;
    /// this only controls the dedicated simulation threads.
    #[arg(long, env = "VS_PIN_CORES", default_value_t = false)]
    pub pin_cores: bool,

    /// Seconds between full metric lines in the log. 0 disables metrics.
    #[arg(long, env = "VS_STATS_INTERVAL", default_value_t = 5)]
    pub stats_interval: u64,

    /// Comma-separated player names or UIDs that always get the admin role.
    ///
    /// The console command `/op <player>` can also promote a player at runtime;
    /// this setting is useful for headless first-start provisioning.
    #[arg(long, env = "VS_ADMINS", default_value = "")]
    pub admins: String,
}

impl Config {
    pub fn compress_packets(&self) -> bool {
        !self.no_compress
    }

    pub fn game_mode_id(&self) -> i32 {
        match self.game_mode.as_str() {
            "guest" => 0,
            "survival" => 1,
            _ => 2,
        }
    }
}

/// Result of applying an optional JSON config file.
pub struct LoadedConfig {
    pub path: Option<PathBuf>,
    pub applied: usize,
    /// Vanilla config keys that were accepted but do not map to a Rust
    /// subsystem yet. The full per-feature comments live in
    /// `docs/missing-features.md`.
    pub warnings: Vec<String>,
}

/// Load `--config` / `VS_CONFIG` / `serverconfig.json` into the environment.
///
/// The file is applied as environment variables before clap parses the command
/// line, so the precedence is:
///
/// `command-line flags > real environment variables > config file > defaults`
///
/// This also runs before the Tokio runtime is created, so updating the process
/// environment is single-threaded.
pub fn apply_file() -> Result<LoadedConfig> {
    let (path, explicit) = match config_path_from_args() {
        Some(path) => (path, true),
        None => match std::env::var_os("VS_CONFIG") {
            Some(path) if !path.is_empty() => (PathBuf::from(path), true),
            _ => (PathBuf::from("serverconfig.json"), false),
        },
    };

    if !path.is_file() {
        if explicit {
            anyhow::bail!("config file does not exist: {}", path.display());
        }
        return Ok(LoadedConfig {
            path: None,
            applied: 0,
            warnings: Vec::new(),
        });
    }

    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("read config file {}", path.display()))?;
    let file: FileConfig = serde_json::from_str(&text)
        .with_context(|| format!("parse config file {}", path.display()))?;
    if let Some(world) = &file.world_config {
        set_world_configuration(world.world_configuration.as_ref());
    }

    let mut applied = 0usize;
    let mut warnings = Vec::new();
    if let Some(roles) = &file.roles {
        match crate::roles::install(roles) {
            Ok(count) => {
                applied += count;
            }
            Err(err) => warnings.push(format!("Roles ignored: {err}")),
        }
    }
    if let Some(log) = &file.log {
        if !log.is_empty() && set_if_absent("RUST_LOG", log.clone()) {
            applied += 1;
        }
    }

    // RUN.sh passes an explicit world mode. Let that mode win over the file
    // instead of ending up with both flat_world and replay_world enabled.
    let cli_flat = cli_has_flag("--flat-world");
    let cli_replay = cli_has_flag("--replay-world");

    applied += usize::from(apply_value("VS_BIND", &file.bind));
    applied += usize::from(apply_value("VS_PORT", &file.port));
    applied += usize::from(apply_value("VS_SERVER_NAME", &file.server_name));
    applied += usize::from(apply_value(
        "VS_SERVER_DESCRIPTION",
        &file.server_description,
    ));
    applied += usize::from(apply_value("VS_SERVER_URL", &file.server_url));
    applied += usize::from(apply_value("VS_ADVERTISE_SERVER", &file.advertise_server));
    applied += usize::from(apply_value("VS_MASTERSERVER_URL", &file.masterserver_url));
    applied += usize::from(apply_value("VS_VH_IDENTIFIER", &file.vh_identifier));
    applied += usize::from(apply_value(
        "VS_DIE_BELOW_DISK_SPACE_MB",
        &file.die_below_disk_space_mb,
    ));
    applied += usize::from(apply_value(
        "VS_DIE_ABOVE_MEMORY_USAGE_MB",
        &file.die_above_memory_usage_mb,
    ));
    applied += usize::from(apply_value(
        "VS_DIE_ABOVE_ERROR_COUNT",
        &file.die_above_error_count,
    ));
    applied += usize::from(apply_value("VS_REPAIR_MODE", &file.repair_mode));
    applied += usize::from(apply_value("VS_HOSTED_MODE", &file.hosted_mode));
    applied += usize::from(apply_value(
        "VS_ENTITY_DEBUG_MODE",
        &file.entity_debug_mode,
    ));
    applied += usize::from(apply_value("VS_TICK_TIME", &file.tick_time));
    applied += usize::from(apply_value("VS_ANALYZE_MODE", &file.analyze_mode));
    applied += usize::from(apply_value(
        "VS_REGENERATE_CORRUPT_CHUNKS",
        &file.regenerate_corrupt_chunks,
    ));
    applied += usize::from(apply_value(
        "VS_CORRUPTION_PROTECTION",
        &file.corruption_protection,
    ));
    applied += usize::from(apply_value(
        "VS_SPAWN_CAP_PLAYER_SCALING",
        &file.spawn_cap_player_scaling,
    ));
    applied += usize::from(apply_value("VS_ANTI_ABUSE", &file.anti_abuse));
    applied += usize::from(apply_value(
        "VS_ANTI_ABUSE_BUFFER_SIZE",
        &file.anti_abuse_buffer_size,
    ));
    applied += usize::from(apply_value(
        "VS_ANTI_ABUSE_TRIGGER_ON_BLOCK_BREAK_COUNT",
        &file.anti_abuse_trigger_on_block_break_count,
    ));
    applied += usize::from(apply_value(
        "VS_ANTI_ABUSE_TRIGGER_ON_DURATION_MS",
        &file.anti_abuse_trigger_on_duration_ms,
    ));
    applied += usize::from(apply_value(
        "VS_ANTI_ABUSE_BLOCK_BURST_ABUSE_BAN_DAYS",
        &file.anti_abuse_block_burst_abuse_ban_days,
    ));
    applied += usize::from(apply_value(
        "VS_LOG_BLOCK_BREAK_PLACE",
        &file.log_block_break_place,
    ));
    applied += usize::from(apply_value(
        "VS_LOG_FILE_SPLIT_AFTER_LINE",
        &file.log_file_split_after_line,
    ));
    applied += usize::from(apply_value("VS_WELCOME_MESSAGE", &file.welcome_message));
    applied += usize::from(apply_value(
        "VS_PLAYER_HEALTH_POINTS",
        &file.player_health_points,
    ));
    applied += usize::from(apply_value("VS_MAP_SIZE_X", &file.map_size_x));
    applied += usize::from(apply_value("VS_MAP_SIZE_Y", &file.map_size_y));
    applied += usize::from(apply_value("VS_MAP_SIZE_Z", &file.map_size_z));
    applied += usize::from(apply_value("VS_ALLOW_PVP", &file.allow_pvp));
    applied += usize::from(apply_value(
        "VS_PASS_TIME_WHEN_EMPTY",
        &file.pass_time_when_empty,
    ));
    applied += usize::from(apply_value("VS_LAND_CLAIMS", &file.land_claims));
    applied += usize::from(apply_value(
        "VS_LAND_CLAIM_ALLOWANCE",
        &file.land_claim_allowance,
    ));
    applied += usize::from(apply_value(
        "VS_LAND_CLAIM_MAX_AREAS",
        &file.land_claim_max_areas,
    ));
    applied += usize::from(apply_value(
        "VS_LAND_CLAIM_MIN_SIZE",
        &file.land_claim_min_size,
    ));
    applied += usize::from(apply_value("VS_ALLOW_FIRE_SPREAD", &file.allow_fire_spread));
    applied += usize::from(apply_value(
        "VS_ALLOW_FALLING_BLOCKS",
        &file.allow_falling_blocks,
    ));
    applied += usize::from(apply_value("VS_CAVE_INS", &file.cave_ins));
    applied += usize::from(apply_value("VS_TEMPORAL_RIFTS", &file.temporal_rifts));
    applied += usize::from(apply_value("VS_ALLOW_CROP_DEATH", &file.allow_crop_death));
    applied += usize::from(apply_value("VS_DEATH_PUNISHMENT", &file.death_punishment));
    applied += usize::from(apply_value("VS_ALLOW_MAP", &file.allow_map));
    applied += usize::from(apply_value(
        "VS_MAP_HIDE_OTHER_PLAYERS",
        &file.map_hide_other_players,
    ));
    applied += usize::from(apply_value(
        "VS_MAP_PLAYER_RENDER_DISTANCE",
        &file.map_player_render_distance,
    ));
    applied += usize::from(apply_value(
        "VS_MAP_SHOW_GROUP_PLAYERS",
        &file.map_show_group_players,
    ));
    applied += usize::from(apply_value(
        "VS_ALLOW_DEATHWAYPOINTING",
        &file.allow_deathwaypointing,
    ));
    applied += usize::from(apply_value(
        "VS_PROPICK_NODE_SEARCH_RADIUS",
        &file.propick_node_search_radius,
    ));
    applied += usize::from(apply_value(
        "VS_MAX_MAIN_THREAD_BLOCK_TICKS",
        &file.max_main_thread_block_ticks,
    ));
    applied += usize::from(apply_value(
        "VS_SKIP_EVERY_CHUNK_ROW",
        &file.skip_every_chunk_row,
    ));
    applied += usize::from(apply_value(
        "VS_SKIP_EVERY_CHUNK_ROW_WIDTH",
        &file.skip_every_chunk_row_width,
    ));
    applied += usize::from(apply_value(
        "VS_BLOCK_TICK_INTERVAL",
        &file.block_tick_interval_ms,
    ));
    applied += usize::from(apply_value(
        "VS_BLOCK_TICK_CHUNK_RANGE",
        &file.block_tick_chunk_range,
    ));
    applied += usize::from(apply_value(
        "VS_RANDOM_BLOCK_TICKS_PER_CHUNK",
        &file.random_block_ticks_per_chunk,
    ));
    applied += usize::from(apply_value(
        "VS_CHAT_RATE_LIMIT_MS",
        &file.chat_rate_limit_ms,
    ));
    applied += usize::from(apply_value("VS_STARTUP_COMMANDS", &file.startup_commands));
    applied += usize::from(apply_path("VS_LOG_FILE", &file.log_file));
    applied += usize::from(apply_value("VS_NO_TUI", &file.no_tui));
    applied += usize::from(apply_value("VS_MAX_CLIENTS", &file.max_clients));
    applied += usize::from(apply_value(
        "VS_MAX_CLIENTS_IN_QUEUE",
        &file.max_clients_in_queue,
    ));
    applied += usize::from(apply_value(
        "VS_CLIENT_CONNECTION_TIMEOUT",
        &file.client_connection_timeout,
    ));
    applied += usize::from(apply_value(
        "VS_LOGIN_FLOOD_PROTECTION",
        &file.login_flood_protection,
    ));
    applied += usize::from(apply_value(
        "VS_TEMPORARY_IP_BLOCK_LIST",
        &file.temporary_ip_block_list,
    ));
    applied += usize::from(apply_value(
        "VS_CLIENT_BANDWIDTH_BYTES_PER_SEC",
        &file.client_bandwidth_bytes_per_sec,
    ));
    applied += usize::from(apply_value(
        "VS_WARN_CLIENTS_AFTER_AFK_SECONDS",
        &file.warn_clients_after_afk_seconds,
    ));
    applied += usize::from(apply_value(
        "VS_KICK_CLIENTS_AFTER_AFK_SECONDS",
        &file.kick_clients_after_afk_seconds,
    ));
    applied += usize::from(apply_value(
        "VS_GROUP_CHAT_HISTORY_SIZE",
        &file.group_chat_history_size,
    ));
    applied += usize::from(apply_value(
        "VS_MAX_OWNED_GROUP_CHANNELS",
        &file.max_owned_group_channels,
    ));
    applied += usize::from(apply_value(
        "VS_NEXT_PLAYER_GROUP_UID",
        &file.next_player_group_uid,
    ));
    applied += usize::from(apply_value(
        "VS_VERIFY_PLAYER_AUTH",
        &file.verify_player_auth,
    ));
    applied += usize::from(apply_value(
        "VS_IGNORE_BAD_PACKETS",
        &file.ignore_bad_packets,
    ));
    applied += usize::from(apply_value("VS_STRICT_PACKETS", &file.strict_packets));
    applied += usize::from(apply_value("VS_PASSWORD", &file.password));
    applied += usize::from(apply_value("VS_WHITELIST", &file.whitelist));
    if file.whitelist.is_none() {
        if let Some(mode) = &file.whitelist_mode {
            let enabled = match mode {
                serde_json::Value::Bool(value) => *value,
                serde_json::Value::Number(value) => value.as_i64() == Some(2),
                serde_json::Value::String(value) => {
                    value.eq_ignore_ascii_case("on") || value == "2"
                }
                _ => false,
            };
            if set_if_absent("VS_WHITELIST", enabled.to_string()) {
                applied += 1;
            }
        }
    }
    applied += usize::from(apply_value("VS_VIEW_DISTANCE", &file.view_distance));
    if file.view_distance.is_none() {
        if let Some(radius) = file.max_chunk_radius {
            let view = radius.clamp(1, 4096) * 32;
            if set_if_absent("VS_VIEW_DISTANCE", view.to_string()) {
                applied += 1;
            }
        }
    }
    applied += usize::from(apply_value("VS_SEED", &file.seed));
    applied += usize::from(apply_value("VS_WORLDGEN", &file.worldgen));
    applied += usize::from(apply_value("VS_RANDOM_SEED", &file.random_seed));
    applied += usize::from(apply_path("VS_WORLDGEN_ASSETS", &file.worldgen_assets));
    applied += usize::from(apply_value("VS_WORLDGEN_HALO", &file.worldgen_halo));
    applied += usize::from(apply_value("VS_SEA_LEVEL", &file.sea_level));
    applied += usize::from(apply_value("VS_WORLD_CLIMATE", &file.world_climate));
    applied += usize::from(apply_value("VS_STARTING_CLIMATE", &file.starting_climate));
    applied += usize::from(apply_value("VS_LANDCOVER", &file.landcover));
    applied += usize::from(apply_value("VS_OCEANSCALE", &file.oceanscale));
    applied += usize::from(apply_value(
        "VS_UPHEAVEL_COMMONNESS",
        &file.upheavel_commonness,
    ));
    applied += usize::from(apply_value("VS_LANDFORM_SCALE", &file.landform_scale));
    applied += usize::from(apply_value(
        "VS_POLAR_EQUATOR_DISTANCE",
        &file.polar_equator_distance,
    ));
    applied += usize::from(apply_value(
        "VS_GLOBAL_TEMPERATURE",
        &file.global_temperature,
    ));
    applied += usize::from(apply_value(
        "VS_GLOBAL_PRECIPITATION",
        &file.global_precipitation,
    ));
    applied += usize::from(apply_value("VS_SNOW_ACCUM", &file.snow_accum));
    applied += usize::from(apply_value("VS_GEOLOGIC_ACTIVITY", &file.geologic_activity));
    applied += usize::from(apply_value(
        "VS_GLOBAL_FORESTATION",
        &file.global_forestation,
    ));
    applied += usize::from(apply_value("VS_NO_COMPRESS", &file.no_compress));
    if file.no_compress.is_none() {
        if let Some(compress) = file.compress_packets {
            if set_if_absent("VS_NO_COMPRESS", (!compress).to_string()) {
                applied += 1;
            }
        }
    }
    applied += usize::from(apply_value("VS_UDP", &file.udp));
    applied += usize::from(apply_value("VS_UDP_TIMEOUT", &file.udp_timeout_secs));
    applied += usize::from(apply_value("VS_UPNP", &file.upnp));
    applied += usize::from(apply_value(
        "VS_UPNP_INFINITE_LIFETIME",
        &file.upnp_infinite_lifetime,
    ));
    applied += usize::from(apply_value("VS_ITEM_DROPS", &file.item_drops));
    applied += usize::from(apply_path("VS_ENTITY_AI_FILE", &file.entity_ai_file));
    applied += usize::from(apply_path(
        "VS_CHARACTER_CLASSES_FILE",
        &file.character_classes_file,
    ));
    applied += usize::from(apply_value("VS_SURVIVAL_ENABLED", &file.survival_enabled));
    applied += usize::from(apply_value("VS_HUNGER_RATE", &file.hunger_rate));
    applied += usize::from(apply_value(
        "VS_HEALTH_REGEN_SPEED",
        &file.health_regen_speed,
    ));
    applied += usize::from(apply_value(
        "VS_BODY_TEMP_RESISTANCE",
        &file.body_temp_resistance,
    ));
    applied += usize::from(apply_value("VS_LUNG_CAPACITY", &file.lung_capacity));
    applied += usize::from(apply_value("VS_HARSH_WINTERS", &file.harsh_winters));
    applied += usize::from(apply_value(
        "VS_TEMPORAL_STABILITY",
        &file.temporal_stability,
    ));
    applied += usize::from(apply_value("VS_TEMPORAL_STORMS", &file.temporal_storms));
    applied += usize::from(apply_value(
        "VS_CLASS_EXCLUSIVE_RECIPES",
        &file.class_exclusive_recipes,
    ));
    applied += usize::from(apply_value("VS_MOB_SPAWNING", &file.mob_spawning));
    applied += usize::from(apply_value("VS_MOB_CAP", &file.mob_cap));
    applied += usize::from(apply_value("VS_MOBS_PER_PLAYER", &file.mobs_per_player));
    applied += usize::from(apply_path("VS_ASSETS_FRAME", &file.assets_frame));
    applied += usize::from(apply_path("VS_FIXTURE_DIR", &file.fixture_dir));
    if !cli_replay {
        applied += usize::from(apply_value("VS_FLAT_WORLD", &file.flat_world));
    }
    applied += usize::from(apply_value("VS_GROUND_Y", &file.ground_y));
    applied += usize::from(apply_value("VS_FLAT_RADIUS", &file.flat_radius));
    applied += usize::from(apply_value("VS_CHUNK_RADIUS", &file.chunk_radius));
    if !cli_flat {
        applied += usize::from(apply_value("VS_REPLAY_WORLD", &file.replay_world));
    }
    applied += usize::from(apply_value("VS_SPAWN_X", &file.spawn_x));
    applied += usize::from(apply_value("VS_SPAWN_Y", &file.spawn_y));
    applied += usize::from(apply_value("VS_SPAWN_Z", &file.spawn_z));
    applied += usize::from(apply_value("VS_GAME_MODE", &file.game_mode));
    applied += usize::from(apply_path("VS_SAVE_FILE", &file.save_file));
    applied += usize::from(apply_value("VS_NEW_WORLD", &file.new_world));
    applied += usize::from(apply_path("VS_WORLD_DIR", &file.world_dir));
    applied += usize::from(apply_value("VS_TIME_SCALE", &file.time_scale));
    applied += usize::from(apply_value("VS_SAVE_INTERVAL", &file.save_interval));
    applied += usize::from(apply_value(
        "VS_OUTBOUND_QUEUE_BYTES",
        &file.outbound_queue_bytes,
    ));
    applied += usize::from(apply_value("VS_SNAPSHOT_HZ", &file.snapshot_hz));
    applied += usize::from(apply_value("VS_VISIBLE_PLAYERS", &file.visible_players));
    applied += usize::from(apply_value("VS_TRACKING_RANGE", &file.tracking_range));
    applied += usize::from(apply_value("VS_CELL_SIZE", &file.cell_size));
    applied += usize::from(apply_value("VS_SNAPSHOT_WORKERS", &file.snapshot_workers));
    applied += usize::from(apply_value("VS_HEARTBEAT_TICKS", &file.heartbeat_ticks));
    applied += usize::from(apply_value("VS_PIN_CORES", &file.pin_cores));
    applied += usize::from(apply_value("VS_STATS_INTERVAL", &file.stats_interval));
    applied += usize::from(apply_value("VS_ADMINS", &file.admins));

    // Vanilla nested WorldConfig. Explicit Rust keys win because every setter
    // below uses set_if_absent after the flat keys above.
    if let Some(world) = &file.world_config {
        if file.save_file.is_none() {
            if let Some(location) = &world.save_file_location {
                if !location.is_empty() && set_if_absent("VS_SAVE_FILE", location.clone()) {
                    applied += 1;
                }
            }
        }
        if file.seed.is_none() {
            if let Some(seed) = world.seed.as_ref().and_then(vanilla_seed) {
                if set_if_absent("VS_SEED", seed.to_string()) {
                    applied += 1;
                }
            }
        }
        if file.game_mode.is_none() {
            if let Some(mode) = &world.game_mode {
                if let Some(mode) = normalize_game_mode(mode) {
                    if set_if_absent("VS_GAME_MODE", mode.to_string()) {
                        applied += 1;
                    }
                }
            }
        }
        if file.map_size_y.is_none() {
            if let Some(size) = world.map_size_y {
                if set_if_absent("VS_MAP_SIZE_Y", size.to_string()) {
                    applied += 1;
                }
            }
        }
        if let Some(world_config) = &world.world_configuration {
            let mut unsupported = Vec::new();
            apply_world_configuration(&file, world_config, &mut applied, &mut unsupported);
            if !unsupported.is_empty() {
                warnings.push(format!(
                    "WorldConfig.WorldConfiguration settings not simulated: {} (see docs/missing-features.md)",
                    unsupported.join(", ")
                ));
            }
        }
    }

    if let Some(code) = &file.default_role_code {
        let mapped = map_vanilla_role(code);
        if set_if_absent("VS_DEFAULT_ROLE", mapped.clone()) {
            applied += 1;
        }
        if !crate::roles::canonical(code).is_some()
            && !matches!(
            code.to_ascii_lowercase().as_str(),
            "suplayer"
                | "crplayer"
                | "sumod"
                | "crmod"
                | "suvisitor"
                | "crvisitor"
                | "admin"
                | "moderator"
                | "creative"
                | "survival"
                | "guest"
                | "spectator"
        )
        {
            warnings.push(format!(
                "unknown DefaultRoleCode '{code}' mapped to this server's '{mapped}' role"
            ));
        }
    }

    // Every unrecognized top-level key is accepted for vanilla compatibility.
    // Metadata is intentionally silent; all other keys are summarized once.
    let mut ignored: Vec<String> = file
        .extra
        .keys()
        .filter(|key| !key.starts_with('_') && !is_vanilla_metadata(key))
        .cloned()
        .collect();
    ignored.sort();
    if !ignored.is_empty() {
        warnings.push(format!(
            "vanilla serverconfig keys accepted but not implemented: {} (per-key comments in docs/missing-features.md)",
            ignored.join(", ")
        ));
    }

    Ok(LoadedConfig {
        path: Some(path),
        applied,
        warnings,
    })
}

fn config_path_from_args() -> Option<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        if argument == "--config" {
            return args.next().map(PathBuf::from);
        }
        if let Some(value) = argument.strip_prefix("--config=") {
            return Some(PathBuf::from(value));
        }
    }
    None
}

fn cli_has_flag(flag: &str) -> bool {
    std::env::args().skip(1).any(|argument| argument == flag)
}

fn set_if_absent(key: &str, value: String) -> bool {
    if std::env::var_os(key).is_some() {
        return false;
    }
    std::env::set_var(key, value);
    true
}

fn apply_value<T: ToString>(key: &str, value: &Option<T>) -> bool {
    match value {
        Some(value) => {
            let text = value.to_string();
            !text.is_empty() && set_if_absent(key, text)
        }
        None => false,
    }
}

fn apply_path(key: &str, value: &Option<PathBuf>) -> bool {
    match value {
        Some(value) if !value.as_os_str().is_empty() => {
            set_if_absent(key, value.to_string_lossy().into_owned())
        }
        _ => false,
    }
}

fn json_f32(value: &serde_json::Value) -> Option<f32> {
    match value {
        serde_json::Value::Number(value) => value.as_f64().map(|value| value as f32),
        serde_json::Value::String(value) => value.parse().ok(),
        _ => None,
    }
}

fn json_on_off(value: &serde_json::Value) -> Option<bool> {
    json_bool(value).or_else(|| match value.as_str()?.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" => Some(true),
        "off" | "false" | "no" => Some(false),
        _ => None,
    })
}

fn json_bool(value: &serde_json::Value) -> Option<bool> {
    match value {
        serde_json::Value::Bool(value) => Some(*value),
        serde_json::Value::String(value) => match value.to_ascii_lowercase().as_str() {
            "true" | "on" | "1" => Some(true),
            "false" | "off" | "0" => Some(false),
            _ => None,
        },
        serde_json::Value::Number(value) => Some(value.as_i64().unwrap_or(0) != 0),
        _ => None,
    }
}

fn vanilla_seed(value: &serde_json::Value) -> Option<i32> {
    match value {
        serde_json::Value::Number(value) => value.as_i64().map(|value| value as i32),
        serde_json::Value::String(value) => value.parse::<i32>().ok().or_else(|| {
            // Match the vanilla fallback: non-numeric seeds are hashed.
            let mut hash: u32 = 2_166_136_261;
            for byte in value.bytes() {
                hash ^= byte as u32;
                hash = hash.wrapping_mul(16_777_619);
            }
            Some(hash as i32)
        }),
        _ => None,
    }
}

fn normalize_game_mode(value: &str) -> Option<&'static str> {
    match value.to_ascii_lowercase().as_str() {
        "survival" | "1" => Some("survival"),
        "creative" | "2" => Some("creative"),
        "guest" | "0" => Some("guest"),
        _ => None,
    }
}

pub(crate) fn map_vanilla_role(code: &str) -> String {
    if let Some(imported) = crate::roles::canonical(code) {
        return imported;
    }
    match code.to_ascii_lowercase().as_str() {
        "admin" => "admin",
        "sumod" | "crmod" | "moderator" => "moderator",
        "crplayer" | "creative" => "creative",
        "suvisitor" | "crvisitor" | "visitor" | "guest" => "guest",
        "spectator" => "spectator",
        _ => "survival",
    }
    .to_string()
}

fn is_vanilla_metadata(key: &str) -> bool {
    matches!(
        key,
        "ConfigVersion"
            | "FileEditWarning"
            | "LastLaunchMods"
            | "LastLaunchPlaystyle"
            | "ServerIdentifier"
            | "VhIdentifier"
            | "ServerLanguage"
            | "MasterserverUrl"
            | "ModDbUrl"
            | "DefaultSpawn"
            | "Seed"
            | "WorldName"
    )
}

fn apply_world_configuration(
    file: &FileConfig,
    value: &serde_json::Value,
    applied: &mut usize,
    unsupported: &mut Vec<String>,
) {
    let Some(object) = value.as_object() else {
        return;
    };
    for (key, value) in object {
        let known = matches!(
            key.as_str(),
            "playerHealthPoints"
                | "playerHungerSpeed"
                | "playerHealthRegenSpeed"
                | "bodyTemperatureResistance"
                | "lungCapacity"
                | "harshWinters"
                | "temporalStability"
                | "temporalStorms"
                | "classExclusiveRecipes"
                | "gameMode"
                | "allowLandClaiming"
                | "allowCropDeath"
                | "deathPunishment"
                | "allowMap"
                | "mapHideOtherPlayers"
                | "mapPlayerRenderDistance"
                | "mapShowGroupPlayers"
                | "allowDeathwaypointing"
                | "propickNodeSearchRadius"
                | "allowFallingBlocks"
                | "caveIns"
                | "temporalRifts"
                | "worldClimate"
                | "landcover"
                | "oceanscale"
                | "upheavelCommonness"
                | "geologicActivity"
                | "landformScale"
                | "polarEquatorDistance"
                | "globalTemperature"
                | "globalPrecipitation"
                | "snowAccum"
                | "startingClimate"
                | "globalForestation"
        );
        let target = match key.as_str() {
            "worldClimate" if file.world_climate.is_none() => value
                .as_str()
                .map(|value| ("VS_WORLD_CLIMATE", value.to_string())),
            "startingClimate" if file.starting_climate.is_none() => value
                .as_str()
                .map(|value| ("VS_STARTING_CLIMATE", value.to_string())),
            "landcover" if file.landcover.is_none() => {
                json_f32(value).map(|value| ("VS_LANDCOVER", value.to_string()))
            }
            "oceanscale" if file.oceanscale.is_none() => {
                json_f32(value).map(|value| ("VS_OCEANSCALE", value.to_string()))
            }
            "upheavelCommonness" if file.upheavel_commonness.is_none() => {
                json_f32(value).map(|value| ("VS_UPHEAVEL_COMMONNESS", value.to_string()))
            }
            "geologicActivity" if file.geologic_activity.is_none() => {
                json_f32(value).map(|value| ("VS_GEOLOGIC_ACTIVITY", value.to_string()))
            }
            "landformScale" if file.landform_scale.is_none() => {
                json_f32(value).map(|value| ("VS_LANDFORM_SCALE", value.to_string()))
            }
            "polarEquatorDistance" if file.polar_equator_distance.is_none() => value
                .as_i64()
                .map(|value| ("VS_POLAR_EQUATOR_DISTANCE", (value as i32).to_string())),
            "globalTemperature" if file.global_temperature.is_none() => {
                json_f32(value).map(|value| ("VS_GLOBAL_TEMPERATURE", value.to_string()))
            }
            "globalPrecipitation" if file.global_precipitation.is_none() => {
                json_f32(value).map(|value| ("VS_GLOBAL_PRECIPITATION", value.to_string()))
            }
            "snowAccum" if file.snow_accum.is_none() => {
                json_bool(value).map(|value| ("VS_SNOW_ACCUM", value.to_string()))
            }
            "globalForestation" if file.global_forestation.is_none() => {
                json_f32(value).map(|value| ("VS_GLOBAL_FORESTATION", value.to_string()))
            }
            "playerHealthPoints" if file.player_health_points.is_none() => {
                json_f32(value).map(|value| ("VS_PLAYER_HEALTH_POINTS", value.to_string()))
            }
            "playerHungerSpeed" if file.hunger_rate.is_none() => {
                json_f32(value).map(|value| ("VS_HUNGER_RATE", value.to_string()))
            }
            "playerHealthRegenSpeed" if file.health_regen_speed.is_none() => {
                json_f32(value).map(|value| ("VS_HEALTH_REGEN_SPEED", value.to_string()))
            }
            "bodyTemperatureResistance" if file.body_temp_resistance.is_none() => {
                json_f32(value).map(|value| ("VS_BODY_TEMP_RESISTANCE", value.to_string()))
            }
            "lungCapacity" if file.lung_capacity.is_none() => value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
                .map(|value| ("VS_LUNG_CAPACITY", (value as i32).to_string())),
            "harshWinters" if file.harsh_winters.is_none() => {
                json_bool(value).map(|value| ("VS_HARSH_WINTERS", value.to_string()))
            }
            "temporalStability" if file.temporal_stability.is_none() => {
                json_bool(value).map(|value| ("VS_TEMPORAL_STABILITY", value.to_string()))
            }
            "temporalStorms" if file.temporal_storms.is_none() => value
                .as_str()
                .map(|value| ("VS_TEMPORAL_STORMS", value.to_string())),
            "classExclusiveRecipes" if file.class_exclusive_recipes.is_none() => {
                json_bool(value).map(|value| ("VS_CLASS_EXCLUSIVE_RECIPES", value.to_string()))
            }
            "gameMode" if file.game_mode.is_none() => value
                .as_str()
                .and_then(normalize_game_mode)
                .map(|value| ("VS_GAME_MODE", value.to_string())),
            "allowLandClaiming" if file.land_claims.is_none() => {
                json_bool(value).map(|value| ("VS_LAND_CLAIMS", value.to_string()))
            }
            "allowCropDeath" if file.allow_crop_death.is_none() => {
                json_bool(value).map(|value| ("VS_ALLOW_CROP_DEATH", value.to_string()))
            }
            "deathPunishment" if file.death_punishment.is_none() => value
                .as_str()
                .filter(|value| matches!(*value, "drop" | "keep"))
                .map(|value| ("VS_DEATH_PUNISHMENT", value.to_string())),
            "allowMap" if file.allow_map.is_none() => {
                json_bool(value).map(|value| ("VS_ALLOW_MAP", value.to_string()))
            }
            "mapHideOtherPlayers" if file.map_hide_other_players.is_none() => {
                json_bool(value).map(|value| ("VS_MAP_HIDE_OTHER_PLAYERS", value.to_string()))
            }
            "mapPlayerRenderDistance" if file.map_player_render_distance.is_none() => value
                .as_f64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
                .map(|value| ("VS_MAP_PLAYER_RENDER_DISTANCE", value.to_string())),
            "mapShowGroupPlayers" if file.map_show_group_players.is_none() => {
                json_bool(value).map(|value| ("VS_MAP_SHOW_GROUP_PLAYERS", value.to_string()))
            }
            "allowDeathwaypointing" if file.allow_deathwaypointing.is_none() => {
                json_bool(value).map(|value| ("VS_ALLOW_DEATHWAYPOINTING", value.to_string()))
            }
            "propickNodeSearchRadius" if file.propick_node_search_radius.is_none() => value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
                .map(|value| ("VS_PROPICK_NODE_SEARCH_RADIUS", (value as i32).to_string())),
            "allowFallingBlocks" if file.allow_falling_blocks.is_none() => {
                json_bool(value).map(|value| ("VS_ALLOW_FALLING_BLOCKS", value.to_string()))
            }
            "caveIns" if file.cave_ins.is_none() => {
                json_on_off(value).map(|value| ("VS_CAVE_INS", value.to_string()))
            }
            "temporalRifts" if file.temporal_rifts.is_none() => value
                .as_str()
                .filter(|value| matches!(*value, "visible" | "off"))
                .map(|value| ("VS_TEMPORAL_RIFTS", value.to_string())),
            _ => {
                if !known {
                    unsupported.push(key.clone());
                }
                None
            }
        };
        if let Some((env, text)) = target {
            if set_if_absent(env, text) {
                *applied += 1;
            }
        }
    }
}

#[derive(Debug, Deserialize, Default)]
struct FileConfig {
    #[serde(default, rename = "_readme")]
    #[allow(dead_code)]
    readme: Option<serde_json::Value>,
    #[serde(default)]
    log: Option<String>,
    #[serde(default)]
    log_file: Option<PathBuf>,
    #[serde(default)]
    no_tui: Option<bool>,
    #[serde(default, alias = "Ip")]
    bind: Option<String>,
    #[serde(default, alias = "Port")]
    port: Option<u16>,
    #[serde(default, alias = "ServerName")]
    server_name: Option<String>,
    #[serde(default, alias = "ServerDescription")]
    server_description: Option<String>,
    #[serde(default, alias = "ServerUrl")]
    server_url: Option<String>,
    #[serde(default, alias = "AdvertiseServer")]
    advertise_server: Option<bool>,
    #[serde(default, alias = "MasterserverUrl")]
    masterserver_url: Option<String>,
    #[serde(default, alias = "VhIdentifier")]
    vh_identifier: Option<String>,
    #[serde(default, alias = "DieBelowDiskSpaceMb")]
    die_below_disk_space_mb: Option<i64>,
    #[serde(default, alias = "DieAboveMemoryUsageMb")]
    die_above_memory_usage_mb: Option<i64>,
    #[serde(default, alias = "DieAboveErrorCount")]
    die_above_error_count: Option<i64>,
    #[serde(default, alias = "RepairMode")]
    repair_mode: Option<bool>,
    #[serde(default, alias = "HostedMode")]
    hosted_mode: Option<bool>,
    #[serde(default, alias = "EntityDebugMode")]
    entity_debug_mode: Option<bool>,
    #[serde(default, alias = "TickTime")]
    tick_time: Option<f32>,
    #[serde(default, alias = "AnalyzeMode")]
    analyze_mode: Option<bool>,
    #[serde(default, alias = "RegenerateCorruptChunks")]
    regenerate_corrupt_chunks: Option<bool>,
    #[serde(default, alias = "CorruptionProtection")]
    corruption_protection: Option<bool>,
    #[serde(default, alias = "SpawnCapPlayerScaling")]
    spawn_cap_player_scaling: Option<f32>,
    #[serde(default, alias = "AntiAbuse")]
    anti_abuse: Option<String>,
    #[serde(default, alias = "AntiAbuseBufferSize")]
    anti_abuse_buffer_size: Option<usize>,
    #[serde(default, alias = "AntiAbuseTriggerOnBlockBreakCount")]
    anti_abuse_trigger_on_block_break_count: Option<usize>,
    #[serde(default, alias = "AntiAbuseTriggerOnDurationMs")]
    anti_abuse_trigger_on_duration_ms: Option<i64>,
    #[serde(default, alias = "AntiAbuseBlockBurstAbuseBanDays")]
    anti_abuse_block_burst_abuse_ban_days: Option<f64>,
    #[serde(default, alias = "LogBlockBreakPlace")]
    log_block_break_place: Option<bool>,
    #[serde(default, alias = "LogFileSplitAfterLine")]
    log_file_split_after_line: Option<u64>,
    #[serde(default, alias = "WelcomeMessage")]
    welcome_message: Option<String>,
    #[serde(default, alias = "MaxClients")]
    max_clients: Option<usize>,
    #[serde(default, alias = "MaxClientsInQueue")]
    max_clients_in_queue: Option<usize>,
    #[serde(default, alias = "ClientConnectionTimeout")]
    client_connection_timeout: Option<u64>,
    #[serde(default, alias = "LoginFloodProtection")]
    login_flood_protection: Option<bool>,
    #[serde(default, alias = "TemporaryIpBlockList")]
    temporary_ip_block_list: Option<bool>,
    #[serde(default)]
    client_bandwidth_bytes_per_sec: Option<usize>,
    #[serde(default, alias = "WarnClientsAfterAfkSeconds")]
    warn_clients_after_afk_seconds: Option<u64>,
    #[serde(default, alias = "KickClientsAfterAfkSeconds")]
    kick_clients_after_afk_seconds: Option<u64>,
    #[serde(default, alias = "GroupChatHistorySize")]
    group_chat_history_size: Option<usize>,
    #[serde(default, alias = "MaxOwnedGroupChannelsPerUser")]
    max_owned_group_channels: Option<usize>,
    #[serde(default, alias = "NextPlayerGroupUid")]
    next_player_group_uid: Option<i32>,
    #[serde(default, alias = "VerifyPlayerAuth")]
    verify_player_auth: Option<bool>,
    #[serde(default)]
    ignore_bad_packets: Option<bool>,
    #[serde(default)]
    strict_packets: Option<bool>,
    #[serde(default, alias = "Password")]
    password: Option<String>,
    #[serde(default)]
    whitelist: Option<bool>,
    #[serde(default, alias = "WhitelistMode")]
    whitelist_mode: Option<serde_json::Value>,
    #[serde(default)]
    view_distance: Option<i32>,
    #[serde(default, alias = "MaxChunkRadius")]
    max_chunk_radius: Option<i32>,
    #[serde(default)]
    seed: Option<i32>,
    #[serde(default)]
    random_seed: Option<bool>,
    #[serde(default)]
    worldgen: Option<bool>,
    #[serde(default)]
    worldgen_assets: Option<PathBuf>,
    #[serde(default)]
    worldgen_halo: Option<i32>,
    #[serde(default)]
    sea_level: Option<i32>,
    #[serde(default)]
    world_climate: Option<String>,
    #[serde(default)]
    starting_climate: Option<String>,
    #[serde(default)]
    landcover: Option<f32>,
    #[serde(default)]
    oceanscale: Option<f32>,
    #[serde(default)]
    upheavel_commonness: Option<f32>,
    #[serde(default)]
    landform_scale: Option<f32>,
    #[serde(default)]
    polar_equator_distance: Option<i32>,
    #[serde(default)]
    global_temperature: Option<f32>,
    global_precipitation: Option<f32>,
    snow_accum: Option<bool>,
    #[serde(default)]
    geologic_activity: Option<f32>,
    #[serde(default)]
    global_forestation: Option<f32>,
    #[serde(default)]
    no_compress: Option<bool>,
    #[serde(default, alias = "CompressPackets")]
    compress_packets: Option<bool>,
    #[serde(default)]
    udp: Option<bool>,
    #[serde(default)]
    udp_timeout_secs: Option<u64>,
    #[serde(default, alias = "Upnp")]
    upnp: Option<bool>,
    #[serde(default, alias = "UpnpInfiniteLifetime")]
    upnp_infinite_lifetime: Option<bool>,
    #[serde(default)]
    item_drops: Option<bool>,
    #[serde(default)]
    entity_ai_file: Option<PathBuf>,
    #[serde(default)]
    character_classes_file: Option<PathBuf>,
    #[serde(default)]
    survival_enabled: Option<bool>,
    #[serde(default)]
    hunger_rate: Option<f32>,
    #[serde(default)]
    health_regen_speed: Option<f32>,
    #[serde(default)]
    body_temp_resistance: Option<f32>,
    #[serde(default, alias = "LungCapacity")]
    lung_capacity: Option<i32>,
    #[serde(default)]
    harsh_winters: Option<bool>,
    #[serde(default)]
    temporal_stability: Option<bool>,
    #[serde(default)]
    temporal_storms: Option<String>,
    #[serde(default)]
    class_exclusive_recipes: Option<bool>,
    #[serde(default)]
    mob_spawning: Option<bool>,
    #[serde(default)]
    mob_cap: Option<usize>,
    #[serde(default)]
    mobs_per_player: Option<usize>,
    #[serde(default)]
    assets_frame: Option<PathBuf>,
    #[serde(default)]
    fixture_dir: Option<PathBuf>,
    #[serde(default)]
    flat_world: Option<bool>,
    #[serde(default)]
    ground_y: Option<i32>,
    #[serde(default)]
    flat_radius: Option<i32>,
    #[serde(default)]
    chunk_radius: Option<i32>,
    #[serde(default)]
    save_file: Option<PathBuf>,
    #[serde(default)]
    new_world: Option<bool>,
    #[serde(default)]
    replay_world: Option<bool>,
    #[serde(default)]
    spawn_x: Option<i32>,
    #[serde(default)]
    spawn_y: Option<i32>,
    #[serde(default)]
    spawn_z: Option<i32>,
    #[serde(default, alias = "GameMode")]
    game_mode: Option<String>,
    #[serde(default)]
    world_dir: Option<PathBuf>,
    #[serde(default)]
    time_scale: Option<i64>,
    #[serde(default)]
    save_interval: Option<u64>,
    #[serde(default)]
    outbound_queue_bytes: Option<usize>,
    #[serde(default)]
    snapshot_hz: Option<u32>,
    #[serde(default)]
    visible_players: Option<usize>,
    #[serde(default)]
    tracking_range: Option<i32>,
    #[serde(default)]
    cell_size: Option<i32>,
    #[serde(default)]
    snapshot_workers: Option<usize>,
    #[serde(default)]
    heartbeat_ticks: Option<u32>,
    #[serde(default)]
    pin_cores: Option<bool>,
    #[serde(default)]
    stats_interval: Option<u64>,
    #[serde(default)]
    admins: Option<String>,
    #[serde(default, alias = "DefaultRoleCode")]
    default_role_code: Option<String>,
    #[serde(default, alias = "PlayerHealthPoints")]
    player_health_points: Option<f32>,
    #[serde(default, alias = "MapSizeX")]
    map_size_x: Option<i32>,
    #[serde(default, alias = "MapSizeY")]
    map_size_y: Option<i32>,
    #[serde(default, alias = "MapSizeZ")]
    map_size_z: Option<i32>,
    #[serde(default, alias = "AllowPvP")]
    allow_pvp: Option<bool>,
    #[serde(default, alias = "PassTimeWhenEmpty")]
    pass_time_when_empty: Option<bool>,
    #[serde(default)]
    land_claims: Option<bool>,
    #[serde(default)]
    land_claim_allowance: Option<i64>,
    #[serde(default)]
    land_claim_max_areas: Option<usize>,
    #[serde(default)]
    land_claim_min_size: Option<i32>,
    #[serde(default, alias = "AllowFireSpread")]
    allow_fire_spread: Option<bool>,
    #[serde(default, alias = "AllowFallingBlocks")]
    allow_falling_blocks: Option<bool>,
    #[serde(default, alias = "CaveIns")]
    cave_ins: Option<bool>,
    #[serde(default, alias = "TemporalRifts")]
    temporal_rifts: Option<String>,
    #[serde(default)]
    allow_crop_death: Option<bool>,
    death_punishment: Option<String>,
    #[serde(default)]
    allow_map: Option<bool>,
    #[serde(default)]
    map_hide_other_players: Option<bool>,
    #[serde(default)]
    map_player_render_distance: Option<f64>,
    #[serde(default)]
    map_show_group_players: Option<bool>,
    #[serde(default)]
    allow_deathwaypointing: Option<bool>,
    #[serde(default, alias = "PropickNodeSearchRadius")]
    propick_node_search_radius: Option<i32>,
    #[serde(default, alias = "MaxMainThreadBlockTicks")]
    max_main_thread_block_ticks: Option<usize>,
    #[serde(default, alias = "SkipEveryChunkRow")]
    skip_every_chunk_row: Option<i32>,
    #[serde(default, alias = "SkipEveryChunkRowWidth")]
    skip_every_chunk_row_width: Option<i32>,
    #[serde(default, alias = "BlockTickInterval")]
    block_tick_interval_ms: Option<i64>,
    #[serde(default, alias = "BlockTickChunkRange")]
    block_tick_chunk_range: Option<i32>,
    #[serde(default, alias = "RandomBlockTicksPerChunk")]
    random_block_ticks_per_chunk: Option<u32>,
    #[serde(default, alias = "ChatRateLimitMs")]
    chat_rate_limit_ms: Option<u64>,
    #[serde(default, alias = "StartupCommands")]
    startup_commands: Option<String>,
    #[serde(default, alias = "Roles")]
    roles: Option<serde_json::Value>,
    #[serde(default, alias = "WorldConfig")]
    world_config: Option<VanillaWorldConfig>,
    /// Vanilla keys that are accepted for compatibility but have no matching
    /// Rust subsystem yet. Comments are emitted at startup and listed in
    /// `docs/missing-features.md`.
    #[serde(flatten)]
    extra: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
#[allow(dead_code)]
struct VanillaWorldConfig {
    #[serde(default)]
    seed: Option<serde_json::Value>,
    #[serde(default)]
    save_file_location: Option<String>,
    #[serde(default)]
    world_name: Option<String>,
    #[serde(default)]
    game_mode: Option<String>,
    #[serde(default)]
    map_size_y: Option<i32>,
    #[serde(default)]
    world_configuration: Option<serde_json::Value>,
    #[serde(default)]
    play_style: Option<String>,
    #[serde(default)]
    world_type: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_block_simulation_and_skip_keys() {
        let file: FileConfig = serde_json::from_str(
            r#"{
                "BlockTickInterval": 150,
                "BlockTickChunkRange": 4,
                "RandomBlockTicksPerChunk": 8,
                "MaxMainThreadBlockTicks": 5000,
                "SkipEveryChunkRow": 3,
                "SkipEveryChunkRowWidth": 2
            }"#,
        )
        .unwrap();
        assert_eq!(file.block_tick_interval_ms, Some(150));
        assert_eq!(file.block_tick_chunk_range, Some(4));
        assert_eq!(file.random_block_ticks_per_chunk, Some(8));
        assert_eq!(file.max_main_thread_block_ticks, Some(5000));
        assert_eq!(file.skip_every_chunk_row, Some(3));
        assert_eq!(file.skip_every_chunk_row_width, Some(2));
    }

    #[test]
    fn parses_anti_abuse_keys() {
        let file: FileConfig = serde_json::from_str(
            r#"{
                "AntiAbuse": "Basic",
                "AntiAbuseBufferSize": 50,
                "AntiAbuseTriggerOnBlockBreakCount": 20,
                "AntiAbuseTriggerOnDurationMs": 1500,
                "AntiAbuseBlockBurstAbuseBanDays": 7.5
            }"#,
        )
        .unwrap();
        assert_eq!(file.anti_abuse.as_deref(), Some("Basic"));
        assert_eq!(file.anti_abuse_buffer_size, Some(50));
        assert_eq!(file.anti_abuse_trigger_on_block_break_count, Some(20));
        assert_eq!(file.anti_abuse_trigger_on_duration_ms, Some(1500));
        assert_eq!(file.anti_abuse_block_burst_abuse_ban_days, Some(7.5));
    }

    #[test]
    fn imports_custom_vanilla_roles_and_default_role_code() {
        crate::roles::reset();
        let file: FileConfig = serde_json::from_str(
            r#"{
                "Roles": [
                    {"Code": "builder", "Name": "Builder", "Privileges": ["chat", "build"]}
                ],
                "DefaultRoleCode": "builder"
            }"#,
        )
        .unwrap();
        let roles = file.roles.as_ref().expect("roles parsed");
        assert_eq!(crate::roles::install(roles).unwrap(), 1);
        assert_eq!(map_vanilla_role("builder"), "builder");
        assert_eq!(map_vanilla_role("suplayer"), "survival");
        crate::roles::reset();
    }

    #[test]
    fn parses_partial_server_config() {
        let file: FileConfig = serde_json::from_str(
            r#"{
                "_readme": ["note"],
                "port": 42421,
                "visible_players": 512,
                "flat_world": true,
                "chunk_radius": 6,
                "save_file": "saves/world.vcdbs",
                "new_world": true,
                "log_file": "test.log",
                "no_tui": true,
                "random_seed": true,
                "pin_cores": false
            }"#,
        )
        .unwrap();
        assert_eq!(file.port, Some(42421));
        assert_eq!(file.visible_players, Some(512));
        assert_eq!(file.flat_world, Some(true));
        assert_eq!(file.chunk_radius, Some(6));
        assert_eq!(
            file.save_file.as_deref(),
            Some(std::path::Path::new("saves/world.vcdbs"))
        );
        assert_eq!(file.new_world, Some(true));
        assert_eq!(
            file.log_file.as_deref(),
            Some(std::path::Path::new("test.log"))
        );
        assert_eq!(file.no_tui, Some(true));
        assert_eq!(file.random_seed, Some(true));
        assert_eq!(file.pin_cores, Some(false));
        assert_eq!(file.max_clients, None);
    }

    #[test]
    fn accepts_unknown_server_config_keys_for_vanilla_compatibility() {
        let file: FileConfig = serde_json::from_str(r#"{"typo": 1}"#).unwrap();
        assert_eq!(file.extra.get("typo"), Some(&serde_json::json!(1)));
    }

    #[test]
    fn parses_vanilla_server_config_keys() {
        let file: FileConfig = serde_json::from_str(
            r#"{
                "ConfigVersion": "1.10",
                "ServerName": "Vanilla Save",
                "ServerDescription": "A vanilla config",
                "ServerUrl": "https://example.invalid",
                "WelcomeMessage": "Hi {playername}",
                "Ip": "127.0.0.1",
                "Port": 42421,
                "MaxClients": 32,
                "MaxClientsInQueue": 7,
                "ClientConnectionTimeout": 90,
                "LoginFloodProtection": true,
                "TemporaryIpBlockList": true,
                "client_bandwidth_bytes_per_sec": 524288,
                "WarnClientsAfterAfkSeconds": 60,
                "KickClientsAfterAfkSeconds": 900,
                "VerifyPlayerAuth": true,
                "CompressPackets": false,
                "WhitelistMode": "On",
                "MaxChunkRadius": 6,
                "AllowPvP": false,
                "PassTimeWhenEmpty": true,
                "ChatRateLimitMs": 500,
                "StartupCommands": "/time set 12\n/weather",
                "DefaultRoleCode": "crplayer",
                "MapSizeX": 512000,
                "MapSizeY": 192,
                "MapSizeZ": 512000,
                "Upnp": true,
                "UpnpInfiniteLifetime": true,
                "WorldConfig": {
                    "SaveFileLocation": "saves/vanilla.vcdbs",
                    "Seed": "12345",
                    "WorldName": "Vanilla World",
                    "MapSizeY": 256,
                    "PlayStyle": "surviveandbuild",
                    "WorldConfiguration": {
                        "playerHealthPoints": "20",
                        "playerHungerSpeed": "0.5",
                        "temporalStability": true,
                        "harshWinters": "false",
                        "temporalStorms": "often",
                        "propickNodeSearchRadius": "4"
                    }
                }
            }"#,
        )
        .unwrap();
        assert_eq!(file.server_name.as_deref(), Some("Vanilla Save"));
        assert_eq!(file.bind.as_deref(), Some("127.0.0.1"));
        assert_eq!(file.port, Some(42421));
        assert_eq!(file.max_clients, Some(32));
        assert_eq!(file.max_clients_in_queue, Some(7));
        assert_eq!(file.client_connection_timeout, Some(90));
        assert_eq!(file.login_flood_protection, Some(true));
        assert_eq!(file.temporary_ip_block_list, Some(true));
        assert_eq!(file.client_bandwidth_bytes_per_sec, Some(524288));
        assert_eq!(file.warn_clients_after_afk_seconds, Some(60));
        assert_eq!(file.kick_clients_after_afk_seconds, Some(900));
        assert_eq!(file.compress_packets, Some(false));
        assert_eq!(file.max_chunk_radius, Some(6));
        assert_eq!(file.allow_pvp, Some(false));
        assert_eq!(file.pass_time_when_empty, Some(true));
        assert_eq!(file.chat_rate_limit_ms, Some(500));
        assert_eq!(file.default_role_code.as_deref(), Some("crplayer"));
        assert_eq!(file.map_size_y, Some(192));
        assert_eq!(file.upnp, Some(true));
        assert_eq!(file.upnp_infinite_lifetime, Some(true));
        assert!(!file.extra.contains_key("Upnp"));
        assert!(!file.extra.contains_key("UpnpInfiniteLifetime"));
        assert!(file.extra.contains_key("ConfigVersion"));
        let world = file.world_config.unwrap();
        assert_eq!(
            world.save_file_location.as_deref(),
            Some("saves/vanilla.vcdbs")
        );
        assert_eq!(world.map_size_y, Some(256));
        let config = world.world_configuration.unwrap();
        assert_eq!(
            config.get("playerHealthPoints"),
            Some(&serde_json::json!("20"))
        );
    }

    #[test]
    fn maps_vanilla_roles_and_seeds() {
        assert_eq!(map_vanilla_role("suplayer"), "survival");
        assert_eq!(map_vanilla_role("crplayer"), "creative");
        assert_eq!(map_vanilla_role("sumod"), "moderator");
        assert_eq!(map_vanilla_role("admin"), "admin");
        assert_eq!(map_vanilla_role("suvisitor"), "guest");
        assert_eq!(vanilla_seed(&serde_json::json!("12345")), Some(12345));
        assert!(vanilla_seed(&serde_json::json!("not-a-number")).is_some());
        assert_eq!(normalize_game_mode("creative"), Some("creative"));
    }
}
