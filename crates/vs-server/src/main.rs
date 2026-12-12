mod ai;
mod player_tracking;
mod auction;
mod aiming;
mod binary;
mod antiabuse;
mod blocklog;
mod blocks;
mod chunkcache;
mod claims;
mod commandblocks;
mod climate;
mod collision;
mod commands;
mod config;
mod console_ui;
mod crafting;
mod creative;
mod fixtures;
mod flatmaps;
mod flatworld;
mod fruittree;
mod food;
mod generic_entities;
mod groups;
mod heartbeat;
mod heating;
mod item_entities;
mod itemflow;
mod light;
mod macros;
mod mechanical;
mod metalworking;
mod metalworks;
mod metrics;
mod monitor;
mod microblock;
mod mob_activities;
mod mobs;
mod npc;
mod official;
mod outbound;
mod outfits;
mod packets;
mod pmp;
mod persistence;
mod positions;
mod projectiles;
mod debugmap;
mod devastation;
mod dimensions;
mod extra;
mod raytrace;
mod relight;
mod repair;
mod roles;
mod prospecting;
mod rifts;
mod server_store;
mod session;
mod snow;
mod spawner;
mod spoilage;
mod stations;
mod storms;
mod support_beams {
    pub use vs_worldgen::support_beams::*;
}
mod teleporters;
mod timeswitch;
mod survival;
mod trading;
mod treeattr {
    pub use vs_treeattr::*;
}
mod udp;
mod variables;
mod upnp;
mod vcdb;
mod visibility;
mod waypoints;
mod weather;
mod wireedit;
mod world;
mod worldgen;
mod worldsim;

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpListener;
use tracing::{debug, info, warn};
use vs_assets::AssetRegistry;

use crate::config::Config;
use crate::fixtures::Fixtures;
use crate::metrics::Metrics;
use crate::session::ServerState;
use crate::udp::UdpServer;
use crate::visibility::VisibilityHub;
use crate::world::World;

fn configure_allocator() {
    // The server uses short-lived generation/save buffers from many Tokio and
    // worldgen threads. glibc's default one-arena-per-thread policy retains
    // large freed blocks, which made an idle server look several GiB larger.
    // A small arena count keeps per-thread contention low while allowing
    // `malloc_trim` to return generation caches on idle unload.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        // A fixed threshold turns off glibc's dynamic mmap threshold. Without
        // it, freeing one large worldgen buffer raises the threshold to
        // 32 MiB, after which 128 KiB chunk layers and 1 MiB column layers
        // come from the arena heap and fragment it instead of going back to
        // the OS when they are freed. Measured with 8 bots: ~12% lower
        // average RSS and ~200 MiB lower peak, with the same chunk throughput.
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
    }
}

fn trim_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

fn main() -> Result<()> {
    configure_allocator();
    // Capture whether the seed was explicitly chosen before `apply_file`
    // populates VS_SEED from serverconfig.json.
    let seed_explicit = std::env::var_os("VS_SEED").is_some()
        || std::env::args()
            .skip(1)
            .any(|arg| arg == "--seed" || arg.starts_with("--seed="));
    // Apply the optional JSON config before tracing/runtime startup so
    // environment updates happen while the process is still single-threaded.
    let loaded = match config::apply_file() {
        Ok(loaded) => loaded,
        Err(err) => {
            eprintln!("server config error: {err:#}");
            std::process::exit(2);
        }
    };

    let config = Config::parse();
    console_ui::init(config.log_file.as_deref(), config.no_tui);

    match &loaded.path {
        Some(path) => info!(
            "loaded server config {} ({} setting(s) applied)",
            path.display(),
            loaded.applied
        ),
        None => info!("no serverconfig.json found; using defaults"),
    }
    for warning in &loaded.warnings {
        warn!("config: {warning}");
    }

    let (soft_fds, hard_fds) = raise_fd_limit();
    let needed_fds = config.max_clients as u64
        + config.max_clients_in_queue as u64
        + 160;
    if soft_fds < needed_fds {
        warn!(
            "file descriptor soft limit is {soft_fds} (hard {hard_fds}) but max_clients needs about {needed_fds}; \
             raise it with `ulimit -n {needed_fds}` or LimitNOFILE in the service unit"
        );
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run(config, seed_explicit));
    console_ui::restore();
    result
}

/// Raise the soft file descriptor limit to the hard limit.
///
/// Each TCP client needs one descriptor, and the load generator opens one per
/// synthetic client in a single process, so the common 1024 soft limit fails
/// at around 1,000 connections.
fn raise_fd_limit() -> (u64, u64) {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        warn!("could not read RLIMIT_NOFILE");
        return (0, 0);
    }
    let hard = limit.rlim_max as u64;
    let soft = limit.rlim_cur as u64;
    let target = if hard == libc::RLIM_INFINITY as libc::rlim_t {
        1_048_576
    } else {
        hard.min(1_048_576)
    };
    if soft >= target {
        info!("file descriptor limit: soft={soft} hard={hard}");
        return (soft, hard);
    }
    let updated = libc::rlimit {
        rlim_cur: target as libc::rlim_t,
        rlim_max: limit.rlim_max,
    };
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &updated) } == 0 {
        info!("raised file descriptor soft limit: {soft} -> {target} (hard {hard})");
        (target, hard)
    } else {
        warn!(
            "could not raise file descriptor limit from {soft} to {target}; \
             raise it with `ulimit -n` or LimitNOFILE"
        );
        (soft, hard)
    }
}

fn find_official_save(config: &Config) -> Option<std::path::PathBuf> {
    if let Some(path) = &config.save_file {
        return Some(path.clone());
    }
    let world_save = config.world_dir.join("world.vcdbs");
    if world_save.is_file() {
        return Some(world_save);
    }
    find_single_save(&config.world_dir)
        .or_else(|| find_single_save(std::path::Path::new("Saves")))
        .or_else(|| find_single_save(std::path::Path::new(".")))
}

/// Return a directory's only `.vcdbs` file, if it has exactly one.
fn find_single_save(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let saves: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("vcdbs"))
        })
        .collect();
    (saves.len() == 1).then(|| saves[0].clone())
}

fn sqlite_uri_path(path: &std::path::Path) -> String {
    let mut out = String::with_capacity(path.as_os_str().len() + 16);
    for byte in path.to_string_lossy().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Prepare the writable vanilla save copy. The user's source `.vcdbs` is
/// never opened read-write; a consistent VACUUM copy is made in the world
/// directory on first use.
fn prepare_vanilla_save(
    config: &Config,
    source: Option<std::path::PathBuf>,
) -> Result<Option<std::path::PathBuf>> {
    let target = config.world_dir.join("world.vcdbs");
    if target.is_file() {
        return Ok(Some(target));
    }
    let Some(source) = source else {
        return Ok(None);
    };
    if source == target {
        return Ok(Some(target));
    }
    std::fs::create_dir_all(&config.world_dir)
        .with_context(|| format!("create world dir {}", config.world_dir.display()))?;
    // A previous interrupted copy can leave sidecars without the main file.
    let _ = std::fs::remove_file(format!("{}-wal", target.display()));
    let _ = std::fs::remove_file(format!("{}-shm", target.display()));
    // Open immutable when the source has no WAL. This guarantees that even
    // SQLite's read-only sidecar files are never created next to the user's
    // save. If a WAL exists, it must be read through a normal read-only
    // connection so uncheckpointed pages are visible.
    let wal = std::path::PathBuf::from(format!("{}-wal", source.display()));
    let wal_has_data = wal.metadata().map(|meta| meta.len() > 0).unwrap_or(false);
    let source_connection = if wal_has_data {
        rusqlite::Connection::open_with_flags(&source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("open official save {}", source.display()))?
    } else {
        let uri = format!("file:{}?immutable=1", sqlite_uri_path(&source));
        rusqlite::Connection::open_with_flags(
            &uri,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
        )
        .with_context(|| format!("open official save {}", source.display()))?
    };
    let target_text = target.to_string_lossy().into_owned();
    source_connection
        .execute("VACUUM INTO ?1", rusqlite::params![target_text])
        .with_context(|| format!("copy official save to {}", target.display()))?;
    info!(
        "created writable vanilla save copy {} from {}",
        target.display(),
        source.display()
    );
    Ok(Some(target))
}

pub(crate) async fn save_vanilla_state(state: Arc<ServerState>) {
    let vanilla = state
        .vanilla_save
        .read()
        .expect("vanilla save lock")
        .clone();
    let Some(vanilla) = vanilla else {
        return;
    };
    let world = Arc::clone(&state.world);
    match tokio::task::spawn_blocking(move || vanilla.save(&state)).await {
        Ok(Ok(_)) => world.set_player_json_enabled(false),
        Ok(Err(err)) => {
            warn!("vanilla save failed: {err:#}");
            world.set_player_json_enabled(true);
        }
        Err(err) => {
            warn!("vanilla save task failed: {err}");
            world.set_player_json_enabled(true);
        }
    }
}

/// Save world and entity state before a console or shutdown exit.
async fn save_before_exit(state: Arc<ServerState>) {
    let save_state = Arc::clone(&state);
    if let Ok(Err(err)) =
        tokio::task::spawn_blocking(move || persistence::save_state(&save_state)).await
    {
        warn!("entity save on shutdown failed: {err:#}");
    }
    save_vanilla_state(Arc::clone(&state)).await;
    let world = Arc::clone(&state.world);
    if let Ok(Err(err)) = tokio::task::spawn_blocking(move || world.save()).await {
        warn!("world save on shutdown failed: {err:#}");
    }
}

fn random_world_seed() -> i32 {
    use std::io::Read;
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        let mut bytes = [0u8; 4];
        if file.read_exact(&mut bytes).is_ok() {
            // Packet_ServerIdentification.Seed is read by the client with
            // ProtocolParser.ReadUInt32. A negative protobuf int32 uses a
            // ten-byte varint and crashes that reader, so keep generated
            // seeds in the 31-bit positive range.
            let value = (u32::from_ne_bytes(bytes) & 0x7fff_ffff) as i32;
            if value != 0 {
                return value;
            }
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut value = nanos ^ ((std::process::id() as u64) << 32) ^ 0x9e37_79b9_7f4a_7c15;
    value ^= value >> 30;
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^= value >> 31;
    let seed = (value as u32 & 0x7fff_ffff) as i32;
    if seed == 0 {
        1
    } else {
        seed
    }
}

fn read_world_seed(path: &std::path::Path) -> Option<i32> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse::<i32>().ok())
}

fn write_world_seed(path: &std::path::Path, seed: i32) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create world dir {}", parent.display()))?;
    }
    std::fs::write(path, format!("{seed}\n"))
        .with_context(|| format!("write world seed {}", path.display()))?;
    Ok(())
}

fn resolve_world_seed(config: &mut Config, official: bool, seed_explicit: bool) {
    if official {
        if config.random_seed {
            warn!(
                "random seed ignored: the official save supplies world seed {}",
                config.seed
            );
        }
        return;
    }
    let seed_path = config.world_dir.join("world.seed");
    if config.random_seed {
        if let Some(seed) = read_world_seed(&seed_path) {
            config.seed = seed;
            info!(
                "using saved random world seed {} from {}",
                seed,
                seed_path.display()
            );
            return;
        }
        config.seed = random_world_seed();
        match write_world_seed(&seed_path, config.seed) {
            Ok(()) => info!(
                "generated random world seed {} (saved to {})",
                config.seed,
                seed_path.display()
            ),
            Err(err) => warn!("generated random world seed {}: {err:#}", config.seed),
        }
        return;
    }
    if seed_explicit {
        match write_world_seed(&seed_path, config.seed) {
            Ok(()) => info!(
                "using explicit world seed {} (saved to {})",
                config.seed,
                seed_path.display()
            ),
            Err(err) => warn!("using explicit world seed {}: {err:#}", config.seed),
        }
        return;
    }
    if let Some(seed) = read_world_seed(&seed_path) {
        config.seed = seed;
        info!(
            "using saved world seed {} from {}",
            seed,
            seed_path.display()
        );
    }
}

async fn run(mut config: Config, seed_explicit: bool) -> Result<()> {
    if config.new_world {
        // `--new-world` always means native worldgen, with no save file loaded
        // and no flat/replay placeholder terrain.
        config.worldgen = true;
        config.flat_world = false;
        config.replay_world = false;
    }
    if config.flat_world || config.replay_world {
        // Flat and replay modes ship their own terrain; never start native
        // worldgen from a config that also enables it.
        config.worldgen = false;
    }
    let source_save = if config.new_world {
        None
    } else {
        find_official_save(&config)
    };
    let official_path = if config.new_world {
        info!("starting a new world; existing .vcdbs saves are ignored");
        None
    } else {
        prepare_vanilla_save(&config, source_save)?
    };
    if let Some(path) = official_path.as_deref() {
        if config.repair_mode || config.analyze_mode || config.regenerate_corrupt_chunks {
            let report = crate::repair::scan(
                path,
                &crate::repair::RepairMode {
                    repair: config.repair_mode,
                    analyze: config.analyze_mode || config.repair_mode,
                    regenerate: config.regenerate_corrupt_chunks,
                },
            )?;
            info!(
                "save scan: {} chunks, {} corrupt chunks, {} corrupt map chunks, {} corrupt map regions, {} repaired",
                report.chunks_scanned,
                report.bad_chunks,
                report.bad_map_chunks,
                report.bad_map_regions,
                report.repaired
            );
        }
    }
    let mut fixtures = Fixtures::load(config.fixture_dir.as_deref())?;

    // Prefer the standalone asset frame; fall back to the capture.
    let assets = if config.assets_frame.is_file() {
        let frame = std::fs::read(&config.assets_frame)?;
        fixtures.frames.insert(19, vec![frame.clone().into()]);
        Some(AssetRegistry::from_frame(&frame)?)
    } else if fixtures.has_frame(19) {
        let frame = fixtures.frame(19).unwrap();
        Some(AssetRegistry::from_frame(frame)?)
    } else {
        None
    };

    if fixtures.has_frame(19) {
        info!(
            "loaded fixture ServerAssets frame ({} wire bytes)",
            fixtures.frame(19).unwrap().len()
        );
    } else {
        warn!(
            "no fixture assets loaded; run with --fixture-dir fixtures/1.22.7-join to bootstrap a real client"
        );
    }

    if let Some(assets) = &assets {
        info!("asset registry:\n{}", assets.summary());
    }

    if fixtures.player_entity.is_none() {
        warn!(
            "no captured player entity template; other players will not be visible. \
             Run with --fixture-dir fixtures/1.22.7-playing (RUN.sh does this)."
        );
    }

    // Official saves are opened after the asset frame is available: 1.22.7
    // world files store a BlockIDs/ItemIDs table that maps the save's
    // runtime ids to asset codes, and we remap those to this server's ids.
    let official = match official_path.as_deref() {
        Some(path) => Some(Arc::new(official::OfficialWorld::open(
            path,
            assets.as_ref(),
        )?)),
        None => None,
    };
    if let Some(official) = &official {
        official.set_corruption_protection(config.corruption_protection);
        config.flat_world = false;
        config.replay_world = false;
        let info = official.info();
        config.seed = info.seed.unwrap_or(config.seed);
        config.map_size_x = info.map_size_x;
        config.map_size_y = info.map_size_y;
        config.map_size_z = info.map_size_z;
        if let Some((x, y, z)) = official.spawn_position() {
            config.spawn_x = x;
            config.spawn_y = y;
            config.spawn_z = z;
        }
        if let Some(version) = &info.last_saved_game_version {
            if !version.starts_with("1.22.7") {
                warn!(
                    "official save was last written by Vintage Story {version}; this server targets 1.22.7 assets and protocol"
                );
            }
        }
        info!(
            "official world: {} ({}, {}, saved by {}, {} chunks, spawn {}/{}/{}, seed {})",
            official.path().display(),
            info.world_name.as_deref().unwrap_or("unnamed"),
            info.play_style.as_deref().unwrap_or("unknown play style"),
            info.last_saved_game_version
                .as_deref()
                .unwrap_or("unknown version"),
            official.chunk_count(),
            config.spawn_x,
            config.spawn_y,
            config.spawn_z,
            config.seed
        );
    }
    resolve_world_seed(&mut config, official.is_some(), seed_explicit);
    if config.seed < 0 {
        // The wire format is a uint32 varint; protobuf int32 would encode a
        // negative value as ten bytes and make the official client exit with
        // "Got larger VarInt than 32 bit unsigned".
        let seed = (config.seed & i32::MAX).max(1);
        warn!(
            "negative world seed {} is not supported by the client protocol; using {}",
            config.seed, seed
        );
        config.seed = seed;
        if official.is_none() {
            let _ = write_world_seed(&config.world_dir.join("world.seed"), config.seed);
        }
    }
    info!(
        "world mode: flat={} replay={} spawn={}/{}/{}",
        config.flat_world, config.replay_world, config.spawn_x, config.spawn_y, config.spawn_z
    );

    let store_path = if config.new_world {
        crate::server_store::path_for_new_world(&config.world_dir)
    } else {
        crate::server_store::path_for_world(&config.world_dir)
    };
    let world = Arc::new(if config.new_world {
        World::load_new(&config.world_dir, config.compress_packets())
    } else {
        World::load(&config.world_dir, config.compress_packets())
    });
    // Older builds wrote player rows into world.json before the vanilla save
    // succeeded. Remember whether the loaded legacy state still carries them
    // so the first save can write a compact world blob.
    let json_had_player_state = world.player_inventory_count() > 0;
    if config.whitelist {
        world.set_whitelist_enabled(true);
    }
    let native_persistence = official
        .as_ref()
        .is_some_and(|official| official.mod_data("vsNativePersistence").is_some());
    if let Some(official) = &official {
        world.set_official(Arc::clone(official));
        if native_persistence {
            if let Some(data) = official.mod_data("vsWorldState") {
                if let Err(err) = world.restore_save_bytes(&data) {
                    warn!("could not restore native world state: {err:#}");
                }
            }
        }
        if let Some(data) = official.mod_data("rifts") {
            let native = crate::rifts::decode_saved_rifts(&data);
            if !native.is_empty() || world.rifts().is_empty() {
                world.set_rifts(native);
            }
        }
        if let Some(data) = official.mod_data("riftweather") {
            if let Some(weather) = crate::rifts::decode_saved_rift_weather(&data) {
                world.set_rift_weather(weather);
            }
        }
        if let Some(data) = official.mod_data("playerMapMarkers_v2") {
            match crate::waypoints::decode_list(&data) {
                Ok(waypoints) => {
                    info!(
                        "loaded {} waypoint(s) from playerMapMarkers_v2",
                        waypoints.len()
                    );
                    world.set_waypoints(waypoints);
                }
                Err(err) => warn!("could not decode playerMapMarkers_v2: {err:#}"),
            }
        } else if let Some(data) = official.mod_data("playerMapMarkers") {
            match crate::waypoints::decode_legacy_json(&data) {
                Ok(waypoints) => {
                    info!(
                        "loaded {} legacy waypoint(s) from playerMapMarkers",
                        waypoints.len()
                    );
                    world.set_waypoints(waypoints);
                }
                Err(err) => warn!("could not decode legacy playerMapMarkers: {err:#}"),
            }
        }
        let death_settings: std::collections::HashMap<String, bool> = official
            .player_moddata("deathWaypointing")
            .into_iter()
            .filter_map(|(uid, data)| {
                crate::waypoints::decode_bool_moddata(&data).map(|value| (uid, value))
            })
            .collect();
        if !death_settings.is_empty() {
            info!("loaded {} death waypoint setting(s)", death_settings.len());
            world.set_death_waypointing_settings(death_settings);
        }
        if world.all_claims().is_empty() && !official.info().land_claims.is_empty() {
            let claims = official.info().land_claims.clone();
            info!("imported {} land claim(s) from official save", claims.len());
            world.set_claims(claims);
        }
        let info = official.info();
        if let Some(total) = info.total_seconds {
            let start = info.total_seconds_start.unwrap_or(total);
            world.set_time(total, start);
        }
        let existing_blocks = world.block_count();
        let existing_inventories = world.player_inventory_count();
        let stats = official.import_player_data(&world);
        if existing_blocks > 0 || existing_inventories > 0 {
            warn!(
                "official save loaded with existing Rust state in {} ({} block edits, {} inventories); \
                 use a separate --world-dir for a clean official-world import",
                world.path().display(),
                existing_blocks,
                existing_inventories
            );
        }
        info!(
            "official player data: {} player(s), {} inventories, {} spawns, {} positions, {} characters, {} survivals, {} game modes, {} move speeds ({} in save)",
            stats.players,
            stats.inventories,
            stats.spawns,
            stats.positions,
            stats.characters,
            stats.survivals,
            stats.game_modes,
            stats.move_speeds,
            official.player_count()
        );
    }
    if let Some(assets) = assets.as_ref() {
        let repaired = blocks::repair_doors(&world, assets);
        if repaired > 0 {
            info!("repaired {repaired} missing door half/halves in saved block edits");
        }
    }
    info!(
        "world: {} ({} block edits, {} saved players, {} in-game seconds)",
        world.path().display(),
        world.block_count(),
        world.player_inventory_count(),
        world.total_seconds()
    );

    let metrics = Arc::new(Metrics::default());
    let assets = assets.map(Arc::new);
    // Open the writable vanilla save before worldgen starts: generated chunks
    // are written into the same save and become ordinary official chunks on
    // the next restart.
    let vanilla_save = if let Some(path) = official_path.as_deref() {
        match crate::vcdb::VanillaSave::open(
            path,
            official
                .as_ref()
                .and_then(|official| official.player_entity_template()),
        ) {
            Ok(save) => {
                save.set_corruption_protection(config.corruption_protection);
                Some(Arc::new(save))
            }
            Err(err) => {
                warn!("vanilla save writer disabled: {err:#}");
                None
            }
        }
    } else {
        None
    };
    if vanilla_save.is_some() {
        // From this point the writable `.vcdbs` playerdata is canonical. If a
        // save fails later the autosave restores the JSON fallback.
        world.set_player_json_enabled(false);
        if json_had_player_state {
            info!(
                "legacy world state still carries player rows; the next save writes them to playerdata only"
            );
            world.mark_dirty();
        }
    }
    let mut worldgen_handle = None;
    if config.worldgen {
        match assets.clone() {
            Some(assets) => match worldgen::WorldGenHandle::start(
                config.clone(),
                assets,
                official.clone(),
                vanilla_save.clone(),
                Arc::clone(&world),
            ) {
                Ok(handle) => {
                    // A fresh world has no saved spawn height. Ask the
                    // terrain pass for the surface before the first player
                    // joins.
                    if official.is_none() {
                        let x = config.spawn_x;
                        let z = config.spawn_z;
                        let surface_handle = handle.clone();
                        match tokio::task::spawn_blocking(move || surface_handle.surface_y(x, z))
                            .await
                        {
                            Ok(Some(y)) => {
                                config.spawn_y = y;
                                info!("worldgen spawn surface is {x}/{y}/{z}");
                            }
                            Ok(None) => {
                                warn!("worldgen could not sample spawn surface at {x}/{z}")
                            }
                            Err(err) => warn!("worldgen spawn surface task failed: {err}"),
                        }
                    }
                    // Manual smoke hook: `VS_WORLDGEN_SMOKE=x,z` generates
                    // one chunk column during startup. Useful before a client
                    // session when validating a new world fixture.
                    if let Ok(spec) = std::env::var("VS_WORLDGEN_SMOKE") {
                        let sections = (config.map_size_y / 32).max(1);
                        let mut columns = Vec::new();
                        for part in spec.split(';') {
                            let Some((x, z)) = part.split_once(',') else {
                                continue;
                            };
                            let (Ok(x), Ok(z)) = (x.parse::<i32>(), z.parse::<i32>()) else {
                                continue;
                            };
                            columns.push((x, z));
                        }
                        if !columns.is_empty() {
                            let started = std::time::Instant::now();
                            let keys: Vec<_> = columns
                                .iter()
                                .flat_map(|&(x, z)| (0..sections).map(move |y| (x, y, z)))
                                .collect();
                            let smoke_handle = handle.clone();
                            let generated =
                                tokio::task::spawn_blocking(move || smoke_handle.chunks(&keys))
                                    .await
                                    .unwrap_or_default();
                            let mut generated = generated.into_iter();
                            for (x, z) in columns {
                                let mut ready = 0;
                                for _ in 0..sections {
                                    if generated.next().flatten().is_some() {
                                        ready += 1;
                                    }
                                }
                                info!("worldgen smoke chunk {x}/{z}: {ready}/{sections} sections");
                            }
                            info!(
                                "worldgen smoke {} column(s) in {:?}",
                                spec.split(';').count(),
                                started.elapsed()
                            );
                        }
                    }
                    worldgen_handle = Some(Arc::new(handle));
                    info!(
                        "native worldgen enabled (seed {}, assets {}, halo {})",
                        config.seed,
                        config.worldgen_assets.display(),
                        config.worldgen_halo
                    );
                }
                Err(err) => warn!("native worldgen disabled: {err:#}"),
            },
            None => warn!("native worldgen requires a ServerAssets frame"),
        }
    }
    let udp = if config.udp {
        match UdpServer::start(
            &config.bind,
            config.port,
            Arc::clone(&world),
            Arc::clone(&metrics),
            assets.clone(),
            config.clone(),
        )
        .await
        {
            Ok(server) => Some(server),
            Err(err) => {
                warn!("UDP transport disabled: {err:#}");
                None
            }
        }
    } else {
        info!("UDP movement transport disabled by configuration");
        None
    };

    let state = Arc::new(ServerState::new(
        config.clone(),
        fixtures,
        assets,
        Arc::clone(&world),
        metrics,
        udp.clone(),
    ));
    state.upnp.attach_state(&state);
    if let Some(message) = crate::monitor::startup_disk_error(&state) {
        tracing::error!("{message}");
        std::process::exit(1);
    }
    state.mobs.set_item_entities(Arc::clone(&state.entities));
    state.mobs.set_generic_entities(Arc::clone(&state.generic));
    {
        let weak = Arc::downgrade(&state);
        state.mobs.set_animal_weight_climate(
            state.config.harsh_winters,
            Arc::new(move |p, days| {
                weak.upgrade().map_or(15.0, |s| {
                    crate::climate::get(&s).sample_at_days(&s, p, days).temperature
                })
            }),
        );
    }
    {
        // Vanilla AI climate (`GetClimateAt(..., ForSuppliedDate_TemperatureOnly)`)
        // and the farmland food POI registry.
        let weak = Arc::downgrade(&state);
        state.mobs.set_climate_source(Arc::new(move |p| {
            let Some(s) = weak.upgrade() else {
                return crate::mobs::ClimateAt {
                    temperature: 15.0,
                    wind_speed: 0.0,
                    precipitation: 0.0,
                };
            };
            crate::mobs::ClimateAt {
                temperature: crate::climate::get(&s).sample(&s, p).temperature,
                wind_speed: s.weather.wind_speed_at(&s, p).unwrap_or(0.0),
                precipitation: s.weather.precipitation_at(&s, p).unwrap_or(0.0),
            }
        }));
        // Started after the sources below are registered (see end of block).
        let weak = Arc::downgrade(&state);
        state
            .mobs
            .set_block_state_source(Arc::new(move |pos, total_hours| {
                // `BlockEntityFirepit.IsBurning` (fuelBurnTime > 0), lit pit kilns,
                // and `BlockEntityToolMold/IngotMold` metal temperature.
                let s = weak.upgrade()?;
                let station = s.stations.station(pos)?;
                let data = station.data();
                use crate::stations::StationKind;
                match data.kind {
                    StationKind::Firepit => Some((data.fuel_burn_time > 0.0, 20.0)),
                    StationKind::PitKiln => Some((data.pitkiln_lit, 20.0)),
                    // `BlockCoalPile.GetTraversalCost`: `IsBurning`.
                    StationKind::CoalPile => Some((data.gs_burning, 20.0)),
                    // `BlockForge.OnEntityCollide`: `IsBurning`.
                    StationKind::Forge => Some((data.forge_burning, 20.0)),
                    StationKind::Mold => Some((
                        false,
                        data.molten_metal
                            .as_ref()
                            .map(|m| crate::heating::stack_temperature(m, total_hours))
                            .unwrap_or(20.0),
                    )),
                    _ => None,
                }
            }));
        let weak = Arc::downgrade(&state);
        state.mobs.set_daylight_source(Arc::new(move |_x, z| {
            let Some(s) = weak.upgrade() else { return 1.0 };
            let climate = crate::climate::get(&s);
            crate::ai::daylight::day_light_strength(
                crate::ai::daylight::CalendarState {
                    total_days: climate.total_days(s.world.total_seconds()),
                    days_per_year: climate.days_per_year,
                },
                climate.latitude(z),
            )
        }));
        let weak = Arc::downgrade(&state);
        state
            .mobs
            .set_farmland_source(Arc::new(move |center, range| {
                weak.upgrade()
                    .map(|s| s.worldsim.farmland_positions_near(center, range))
                    .unwrap_or_default()
            }));
        state.mobs.enable_async_pathfinding();
        state.mobs.start_spawner_thread();
    }
    if let Some(udp) = &udp {
        udp.set_position_queue(Arc::clone(&state.position_queue));
        udp.set_state(Arc::clone(&state));
    }
    if let Some(handle) = worldgen_handle {
        state.chunks.set_worldgen(handle);
    }
    if !config.replay_world {
        // `Timeswitch.StartServerSide`/`OnSaveGameLoaded` and the worldgen
        // `SetPos` at the devastation area, then `PlayerEntryCheck` every
        // 500 ms.
        state.timeswitch.init(&state).await;
        let timeswitch_state = Arc::clone(&state);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(500));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                timeswitch_state.timeswitch.tick(&timeswitch_state).await;
            }
        });
        // `ModSystemDevastationEffects.OnGameTickServer` every second.
        let devastation_state = Arc::clone(&state);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let state = Arc::clone(&devastation_state);
                let _ = tokio::task::spawn_blocking(move || state.devastation.tick(&state)).await;
            }
        });
    }
    if config.flat_world && !config.replay_world {
        // Vanilla registers `GenMaps` for superflat too: flat worlds get real
        // climate/forest/landform/geo/ocean region maps.
        let maps = Arc::new(crate::flatmaps::FlatRegionMaps::new(&config));
        state.world.set_flat_maps(Arc::clone(&maps));
        state.chunks.set_flat_maps(maps);
    }
    if !config.replay_world {
        if let Some(assets) = state.assets.as_deref() {
            // `ServerSystemRelight`: relight edited blocks on a separate
            // thread every 10 ms, seeded from the loaded chunks' light.
            let props = crate::relight::LightProps::from_assets(assets);
            let source_world = Arc::clone(&state.world);
            let source_chunks = Arc::clone(&state.chunks);
            let source: crate::relight::ChunkFieldSource = Arc::new(move |key| {
                source_world
                    .official_chunk_field(key)
                    .or_else(|| source_chunks.loaded_chunk_field(key))
            });
            state.world.light_store.configure(
                props,
                source,
                (config.map_size_x, config.map_size_y, config.map_size_z),
                22,
            );
            let relight_world = Arc::clone(&state.world);
            std::thread::Builder::new()
                .name("relight".to_string())
                .spawn(move || loop {
                    relight_world.light_store.process(&relight_world);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                })
                .expect("spawn relight thread");
        }
    }
    if let Some(save) = vanilla_save {
        *state.vanilla_save.write().expect("vanilla save lock") = Some(save);
    }
    let saved_entities_path = store_path.clone();
    let legacy_entities_dir = (!config.new_world).then_some(config.world_dir.as_path());
    let saved_entities = if native_persistence {
        official
            .as_ref()
            .and_then(|official| official.mod_data("vsEntityState"))
            .map(|data| persistence::decode_state(&data))
            .transpose()
            .and_then(|saved| {
                if saved.is_some() {
                    Ok(saved)
                } else {
                    persistence::load_from_store(&store_path, legacy_entities_dir)
                }
            })
    } else {
        persistence::load_from_store(&store_path, legacy_entities_dir)
    };
    match saved_entities {
        Ok(Some(saved)) => {
            // The entity snapshot is written more often than the world
            // blob, so its player positions are the freshest ones after a
            // crash.
            state.world.merge_last_positions(&saved.positions);
            state.world.merge_player_survival(&saved.player_survival);
            state.stations.restore(&saved.stations);
            state.weather.restore_regions(saved.weather.clone());
            state.groups.restore(saved.groups.clone());
            if official.is_none() {
                if let Some(auctions) = saved.auctions.clone() {
                    state.auctions.restore_data(auctions);
                }
            }
            let year_hours = state.climate().days_per_year * state.climate().hours_per_day;
            state.weather.clamp_restored_snow(&state, year_hours);
            for pos in state.stations.all_positions() {
                if let Some(station) = state.stations.station(pos) {
                    if station.data().kind == crate::stations::StationKind::AnvilPart {
                        let has_top = station.data().inventory.get(2).is_some_and(Option::is_some);
                        state.world.set_anvil_part_top(pos, has_top);
                    }
                    if station.data().kind == crate::stations::StationKind::CoalPile {
                        let layers = crate::stations::coal_pile_layers(&station.data());
                        state.world.set_coal_pile_layers(pos, layers);
                    }
                }
            }
            state.mobs.restore(&saved.mobs);
            state.devastation.restore_saved_erel(saved.erel_entity.clone());
            state.entities.restore(&saved.items);
            state.projectiles.restore(&saved.projectiles);
            state.generic.restore(&saved.generic);
            state.mobs.restore_nests(&saved.nests);
            state.worldsim.restore_farmland(&saved.farmland);
            let dead_crops: Vec<(i32, i32, i32, i32, i32)> = saved
                .dead_crops
                .iter()
                .map(|crop| {
                    (
                        crop.x,
                        crop.y,
                        crop.z,
                        crop.crop_block_id,
                        crop.death_reason,
                    )
                })
                .collect();
            state.worldsim.restore_dead_crops(&dead_crops);
            let pumpkin_vines: Vec<_> = saved
                .pumpkin_vines
                .iter()
                .map(|vine| {
                    (
                        vine.x,
                        vine.y,
                        vine.z,
                        vine.total_hours_next_stage,
                        vine.can_bloom,
                        vine.pumpkin_hours,
                        vine.pumpkin_growth_tries,
                        vine.parent.0,
                        vine.parent.1,
                        vine.parent.2,
                        vine.preferred_dir,
                        vine.internal_stage,
                    )
                })
                .collect();
            state.worldsim.restore_pumpkin_vines(&pumpkin_vines);
            state.restore_knapping_surfaces(&saved.knapping_surfaces);
            // Upgrade snapshots written before opaque entity preservation.
            // Only entities the first import could not represent are added,
            // so live mobs/items/projectiles/boats are never duplicated.
            if !saved.raw_entities_imported {
                if let Some(official) = &official {
                    let raw = persistence::from_official_raw(&official.saved_entities(), |code| {
                        state.mobs.definition(code).is_some()
                    });
                    if !raw.is_empty() {
                        state.generic.restore(&raw);
                        info!(
                            "imported {} opaque entit(ies) from official save into existing snapshot",
                            raw.len()
                        );
                        // The next native save writes this snapshot into
                        // `vsEntityState`; do not create the legacy side table.
                    }
                }
            }
            if !saved.mobs.is_empty()
                || !saved.items.is_empty()
                || !saved.projectiles.is_empty()
                || !saved.generic.is_empty()
                || !saved.farmland.is_empty()
                || !saved.dead_crops.is_empty()
                || !saved.pumpkin_vines.is_empty()
                || !saved.knapping_surfaces.is_empty()
            {
                info!(
                    "loaded entity snapshot {}: {} mob(s), {} item(s), {} projectile(s), {} knapping surface(s)",
                    saved_entities_path.display(),
                    saved.mobs.len(),
                    saved.items.len(),
                    saved.projectiles.len(),
                    saved.knapping_surfaces.len()
                );
                if !saved.generic.is_empty() {
                    info!(
                        "restored {} generic entit(ies) from {}",
                        saved.generic.len(),
                        saved_entities_path.display()
                    );
                }
                if !saved.farmland.is_empty() {
                    info!(
                        "restored {} farmland block(s) from {}",
                        saved.farmland.len(),
                        saved_entities_path.display()
                    );
                }
                if !saved.dead_crops.is_empty() {
                    info!(
                        "restored {} dead crop(s) from {}",
                        saved.dead_crops.len(),
                        saved_entities_path.display()
                    );
                }
                if !saved.pumpkin_vines.is_empty() {
                    info!(
                        "restored {} pumpkin vine(s) from {}",
                        saved.pumpkin_vines.len(),
                        saved_entities_path.display()
                    );
                }
            }
        }
        Ok(None) => {
            if let Some(official) = &official {
                // First run against an official save: copy every entity out
                // of the save's chunk lists. Unknown/dead classes are retained
                // as opaque blobs instead of being dropped. Subsequent runs
                // read the state stored inside the same `.vcdbs`.
                let imported = persistence::from_official(&official.saved_entities(), |code| {
                    state.mobs.definition(code).is_some()
                });
                state.mobs.restore(&imported.mobs);
                state.entities.restore(&imported.items);
                state.generic.restore(&imported.generic);
                if !imported.mobs.is_empty()
                    || !imported.items.is_empty()
                    || !imported.projectiles.is_empty()
                    || !imported.generic.is_empty()
                {
                    info!(
                        "imported {} mob(s), {} ground item(s), {} projectile(s) and {} generic/opaque entit(ies) from official save",
                        imported.mobs.len(),
                        imported.items.len(),
                        imported.projectiles.len(),
                        imported.generic.len()
                    );
                    // The first native save persists this snapshot in
                    // `vsEntityState`; no legacy side table is created.
                }
            }
        }
        Err(err) => warn!(
            "could not load entity snapshot {} ({err:#}); starting with no live entities",
            saved_entities_path.display()
        ),
    }
    if let Some(official) = &official {
        if official.mod_data("vsNativePersistence").is_some() {
            let weather = official.weather_states();
            if !weather.is_empty() {
                state.weather.restore_native(&state, weather);
            }
            let snow = official.snow_states();
            if !snow.is_empty() {
                state.snow.restore_native(snow);
            }
            info!(
                "native persistence: {} weather region(s), {} snow chunk(s)",
                state.weather.region_count(),
                state.snow.chunk_count()
            );
        }
    }
    // One-time migration from older builds: fold every JSON sidecar into the
    // writable `.vcdbs` and remove the files only after each write succeeded.
    let legacy_world = config.world_dir.join("world.json");
    let legacy_entities = config.world_dir.join("entities.json");
    let legacy_snow = config.world_dir.join("snow.bin");
    if legacy_world.exists() || legacy_entities.exists() || legacy_snow.exists() {
        info!(
            "migrating legacy JSON sidecars into {}",
            saved_entities_path.display()
        );
        let vanilla = state
            .vanilla_save
            .read()
            .expect("vanilla save lock")
            .clone();
        if let Some(vanilla) = vanilla {
            let save_state = Arc::clone(&state);
            match tokio::task::spawn_blocking(move || vanilla.save(&save_state)).await {
                Ok(Ok(_)) => {
                    for path in [&legacy_world, &legacy_entities, &legacy_snow] {
                        if path.exists() {
                            if let Err(err) = std::fs::remove_file(path) {
                                warn!("could not remove migrated {}: {err}", path.display());
                            }
                        }
                    }
                    info!("legacy JSON sidecars removed; .vcdbs is now self-contained");
                }
                Ok(Err(err)) => warn!("legacy sidecar migration save failed: {err:#}"),
                Err(err) => warn!("legacy sidecar migration task failed: {err}"),
            }
        } else {
            match persistence::save_state(&state) {
                Ok(()) => {}
                Err(err) => warn!("entity sidecar migration failed: {err:#}"),
            }
            match state.world.save() {
                Ok(()) => {}
                Err(err) => warn!("world sidecar migration failed: {err:#}"),
            }
            if !legacy_world.exists() && !legacy_entities.exists() && !legacy_snow.exists() {
                info!("legacy JSON sidecars removed; .vcdbs is now self-contained");
            }
        }
    }
    if let Some(creative) = &state.creative {
        info!(
            "creative inventory: {} tabs, {} item stacks",
            creative.tab_count(),
            creative.stack_count()
        );
    }
    info!(
        "crafting stations: {} smithing, {} cooking, {} barrel and {} alloy recipes",
        state.stations.smithing.all().len(),
        state.stations.cooking.all().len(),
        state.stations.barrel.all().len(),
        state.stations.alloy.all().len()
    );
    info!(
        "world simulation: random ticks, crops, saplings, fire, fluids, gravity, snow/ice, farmland and containers active"
    );
    if let Some(crafting) = &state.crafting {
        info!("loaded {} grid recipes", crafting.len());
    }
    if let Some(clayforming) = &state.clayforming {
        info!("loaded {} clay forming recipes", clayforming.len());
    }
    let _visibility = VisibilityHub::start(
        Arc::clone(&world),
        &config,
        Arc::clone(&state.metrics),
        Arc::clone(&state.positions),
        Arc::clone(&state.position_queue),
        Arc::clone(&state.entities),
        Arc::clone(&state.mobs),
        Arc::clone(&state.generic),
        Arc::clone(&state.projectiles),
    );
    metrics::spawn_reporter(Arc::clone(&state), config.stats_interval);

    // Vanilla StartupCommands: run console commands once after all subsystems
    // are online and before accepting clients.
    if !state.config.startup_commands.trim().is_empty() {
        for line in state.config.startup_commands.lines() {
            let line = line.trim().trim_start_matches('/');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let outcome = crate::commands::execute_console(&state, line).await;
            for reply in &outcome.replies {
                info!("startup command: {reply}");
            }
            if let Some(code) = outcome.shutdown {
                if !outcome.hard {
                    save_before_exit(Arc::clone(&state)).await;
                }
                console_ui::restore();
                std::process::exit(code);
            }
        }
    }

    let address = crate::config::bind_address(&config.bind, config.port);
    let listener = match TcpListener::bind(&address).await {
        Ok(listener) => listener,
        // Some hosts disable IPv6. Fall back to the old IPv4 wildcard rather
        // than refusing to start.
        Err(err) if config.bind == "0.0.0.0" => {
            warn!("dual-stack TCP bind on {address} failed: {err}; using 0.0.0.0");
            TcpListener::bind(format!("0.0.0.0:{}", config.port)).await?
        }
        Err(err) => return Err(err.into()),
    };
    info!(
        "Vintage Story 1.22.7 compatible server listening on {} (network version 1.22.6)",
        listener.local_addr()?
    );

    // Server console: every stdin line is a command with full privileges.
    info!("stdin command console ready: type /help (commands do not need a slash)");
    let console_state = Arc::clone(&state);
    if console_ui::is_active() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _ = console_ui::spawn_input(tx);
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let line = match event {
                    console_ui::InputEvent::Line(line) => line,
                    console_ui::InputEvent::Eof => break,
                };
                let line = line.trim().trim_start_matches('/').to_string();
                if line.is_empty() {
                    continue;
                }
                let outcome = commands::execute_console(&console_state, &line).await;
                for reply in &outcome.replies {
                    console_ui::log_line(reply);
                }
                if let Some(code) = outcome.shutdown {
                    if !outcome.hard {
                        save_before_exit(Arc::clone(&console_state)).await;
                    }
                    console_ui::restore();
                    std::process::exit(code);
                }
            }
        });
    } else {
        tokio::spawn(async move {
            let interactive_console = unsafe {
                libc::isatty(libc::STDIN_FILENO) == 1 && libc::isatty(libc::STDOUT_FILENO) == 1
            };
            let mut lines = BufReader::new(tokio::io::stdin()).lines();
            if interactive_console {
                print!("vs> ");
                let _ = std::io::stdout().flush();
            }
            loop {
                let line = match lines.next_line().await {
                    Ok(Some(line)) => line,
                    Ok(None) => break,
                    Err(err) => {
                        warn!("console input failed: {err}");
                        break;
                    }
                };
                let line = line.trim().trim_start_matches('/').to_string();
                if line.is_empty() {
                    if interactive_console {
                        print!("vs> ");
                        let _ = std::io::stdout().flush();
                    }
                    continue;
                }
                let outcome = commands::execute_console(&console_state, &line).await;
                for reply in &outcome.replies {
                    println!("{reply}");
                }
                if let Some(code) = outcome.shutdown {
                    if !outcome.hard {
                        save_before_exit(Arc::clone(&console_state)).await;
                    }
                    console_ui::restore();
                    std::process::exit(code);
                }
                if interactive_console {
                    print!("vs> ");
                    let _ = std::io::stdout().flush();
                }
            }
        });
    }

    // Generated block columns are the largest bounded-memory consumer: every
    // requested chunk keeps its full solid+fluid arrays forever. Retain the
    // columns around players (plus the exact columns of live entities), and
    // release the rest back to the allocator every few seconds.
    let memory_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let player_chunks: Vec<(i32, i32)> = memory_state
                .world
                .players()
                .iter()
                .map(|player| {
                    let p = player.position();
                    (
                        (p.x / crate::flatworld::CHUNK_SIZE as f64).floor() as i32,
                        (p.z / crate::flatworld::CHUNK_SIZE as f64).floor() as i32,
                    )
                })
                .collect();
            let mut centers: Vec<(i32, i32, i32)> = player_chunks
                .iter()
                .map(|(x, z)| (*x, *z, 4))
                .collect();
            let mut push_entity = |position: crate::world::Position| {
                let cx = (position.x / crate::flatworld::CHUNK_SIZE as f64).floor() as i32;
                let cz = (position.z / crate::flatworld::CHUNK_SIZE as f64).floor() as i32;
                let near_player = player_chunks
                    .iter()
                    .any(|(px, pz)| (cx - *px).abs() <= 7 && (cz - *pz).abs() <= 7);
                centers.push((cx, cz, if near_player { 1 } else { 0 }));
            };
            for id in memory_state.entities.item_ids() {
                if let Some(position) = memory_state.entities.item_position(id) {
                    push_entity(position);
                }
            }
            for id in memory_state.mobs.ids() {
                if let Some(position) = memory_state.mobs.position(id) {
                    push_entity(position);
                }
            }
            for id in memory_state.generic.ids() {
                if let Some(position) = memory_state.generic.position(id) {
                    push_entity(position);
                }
            }
            for id in memory_state.projectiles.ids() {
                if let Some(position) = memory_state.projectiles.position(id) {
                    push_entity(position);
                }
            }
            let dropped = memory_state.world.retain_generated_columns(&centers);
            if dropped > 0 {
                debug!("released {dropped} generated chunk column(s)");
                trim_allocator();
            }
            // Chunks a client already holds are never requested again, so a
            // player walking back into a released area would otherwise find
            // air (and no spawners) there server-side.
            if let Some(handle) = memory_state.chunks.worldgen_handle() {
                let mut missing = Vec::new();
                for (px, pz) in &player_chunks {
                    for x in px - 4..=px + 4 {
                        for z in pz - 4..=pz + 4 {
                            if !memory_state.world.has_generated_column(x, z)
                                && !missing.contains(&(x, z))
                            {
                                missing.push((x, z));
                            }
                        }
                    }
                }
                handle.reinstall(missing);
            }
        }
    });

    // Ground-item simulation and pickup. Vanilla's `PhysicsManager` sends
    // entity positions at 15 Hz (two 30 Hz physics ticks per send), and the
    // client's `EntityBehaviorInterpolatePosition` plays each packet over
    // 1/15 s per tick step, so items must be sent on the same cadence.
    let item_state = Arc::clone(&state);
    tokio::spawn(async move {
        const ITEM_SEND_INTERVAL: f64 = 1.0 / 15.0;
        let mut interval = tokio::time::interval(Duration::from_secs_f64(ITEM_SEND_INTERVAL));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let step = item_state.entities.step(ITEM_SEND_INTERVAL);
            for (position, frame) in step.updated {
                item_state.world.broadcast_around(
                    position,
                    crate::positions::TRACKING_RANGE,
                    frame,
                    None,
                );
            }
            for position in step.extinguished {
                // `PlaySoundAt("sounds/effect/extinguish", X + 0.5, Y + 0.75,
                // Z + 0.5, null, false, 16)`.
                let frame: Arc<[u8]> = packets::frame(
                    &packets::sound(
                        "sounds/effect/extinguish",
                        position.x + 0.5,
                        position.y + 0.75,
                        position.z + 0.5,
                        1.0,
                        16.0,
                        1.0,
                        0,
                    ),
                    item_state.config.compress_packets(),
                )
                .into();
                item_state
                    .world
                    .broadcast_around(position, 16.0, frame, None);
            }
            for (id, _, next, motion) in step.moved {
                if let Some(payload) = item_state.entities.position_payload(id) {
                    item_state.position_queue.push_entity(
                        id,
                        next,
                        crate::positions::TRACKING_RANGE,
                        Arc::clone(&payload),
                    );
                    if motion == (0.0, 0.0, 0.0) {
                        // The spawn packet travels over TCP while the fall is
                        // streamed over UDP. A fast drop can land before the
                        // client has even created the entity, so every UDP
                        // update is discarded and the item stays at its spawn
                        // position forever. Send the final resting position
                        // over TCP after the spawn packet, where ordering is
                        // guaranteed.
                        let frame: Arc<[u8]> =
                            packets::entity_position_payload_frame(&payload).into();
                        item_state.world.broadcast_around(
                            next,
                            crate::positions::TRACKING_RANGE,
                            frame,
                            None,
                        );
                    }
                }
            }
            for id in step.expired {
                let position = item_state.entities.item_position(id).unwrap_or_default();
                item_state.entities.remove_item(id);
                let frame: Arc<[u8]> = packets::frame(
                    &packets::entity_despawn(vec![id], 6),
                    item_state.config.compress_packets(),
                )
                .into();
                item_state
                    .world
                    .broadcast_around(position, 64.0, frame, None);
            }
            for (id, client_id, stack) in item_state
                .entities
                .pickup_candidates(ITEM_SEND_INTERVAL as f32)
            {
                let position = item_state.entities.item_position(id).unwrap_or_default();
                if session::deliver_item_pickup(&item_state, client_id, stack).await {
                    item_state.entities.remove_item(id);
                    item_state
                        .metrics
                        .item_pickups
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let frame: Arc<[u8]> = packets::frame(
                        &packets::entity_despawn(vec![id], 3),
                        item_state.config.compress_packets(),
                    )
                    .into();
                    item_state
                        .world
                        .broadcast_around(position, 64.0, frame, None);
                } else {
                    item_state.entities.release_claim(id);
                }
            }
        }
    });

    // Held-item water quenching advances on the vanilla 20 ms clock.
    let quench_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(20));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            session::tick_quenches(&quench_state).await;
        }
    });

    // Vanilla `SystemRemotePlayerTracking`: world map player markers.
    let tracker_state = Arc::clone(&state);
    tokio::spawn(async move {
        let tracker = player_tracking::PlayerTracker::new();
        let mut interval =
            tokio::time::interval(Duration::from_millis(player_tracking::TICK_MS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            tracker.tick(&tracker_state);
        }
    });

    // Region weather simulation. Vanilla ticks every 200 ms and sends a
    // WeatherState whenever a pattern, wind pattern or weather event changes.
    let weather_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(200));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            weather_state.weather.tick(&weather_state);
        }
    });

    // Vanilla temporal storm schedule (`onTempStormTick`, every 2 s).
    let storm_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            storm_state.storms.tick(&storm_state);
        }
    });

    // Rift weather uses the vanilla 2 s cadence; rift spawn/despawn runs on
    // the vanilla 3 s timer.
    let rift_weather_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            rift_weather_state.rifts.tick_weather(&rift_weather_state);
        }
    });
    let rift_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            rift_state.rifts.tick_rifts(&rift_state);
        }
    });
    // Vanilla sends the nearby rift list when a player changes chunk. The
    // client uses it for the local temporal-stability target, so a stale list
    // makes the stability gear disagree with the server.
    let rift_chunk_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            rift_chunk_state
                .rifts
                .tick_player_chunks(&rift_chunk_state);
        }
    });

    // Mechanical networks use the vanilla 20 ms server tick: angles advance
    // every tick, `updateNetwork` runs every fifth tick and network state is
    // broadcast every fortieth tick (MechanicalNetwork.ServerTick).
    let mechanical_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(20));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            mechanical_state.mechanical.tick(&mechanical_state, 0.02);
        }
    });

    // Perishable food in player inventories, station inventories and ground
    // item entities. Ten-second cadence is enough for in-game-hour clocks.
    let spoilage_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(10));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            spoilage_state.spoilage.tick(&spoilage_state);
        }
    });

    // Auction house expiry tick (`ModSystemAuction.TickAuctions`, 5 s).
    let auction_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            crate::session::tick_auctions(&auction_state);
        }
    });

    // Vanilla `ServerSystemKickAfkPlayers` ticks every second and only counts
    // `PlayerReady` plus movement-key changes as activity.
    let afk_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            crate::session::tick_afk(&afk_state);
        }
    });

    // Hunger, body temperature, wetness, temporal stability and class stats.
    // One-second cadence keeps attribute traffic small while matching the
    // vanilla HUD update rate.
    let survival_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            crate::metalworking::tick(&survival_state);
            crate::survival::tick(&survival_state);
        }
    });

    // Vanilla `EntityBehaviorBreathe`: oxygen drains at 1000/s underwater and
    // regenerates at 10000/s, with a 0.5 hp suffocation hit every 0.75 s once
    // empty. Runs at the server frame rate so the damage cadence matches.
    let oxygen_state = Arc::clone(&state);
    tokio::spawn(async move {
        let frame_seconds = f64::from(oxygen_state.config.tick_time.max(1.0)) / 1000.0;
        let mut interval = tokio::time::interval(Duration::from_secs_f64(frame_seconds));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            crate::survival::tick_oxygen(&oxygen_state);
            session::extinguish_swimming_torches(&oxygen_state);
        }
    });

    // Creative/spectator clients simulate temporal stability locally; keep
    // their watched value pinned so rifts or low-stability areas cannot drain
    // them between the one-second survival ticks.
    let creative_stability_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            crate::survival::stabilize_creative(&creative_stability_state);
        }
    });

    // Living entities: vanilla task AI and controlled physics. Runs at the
    // vanilla server frame rate (`TickTime` 33.3 ms): one entity tick and one
    // 1/30 s physics tick per frame.
    let mob_state = Arc::clone(&state);
    tokio::spawn(async move {
        // `ServerMain` sleeps `TickTime - lastServerTick` per frame; the
        // `PhysicsManager` accumulates frame time into fixed 1/30 s ticks and
        // drops ticks beyond 400 ms.
        let frame_seconds = f64::from(mob_state.config.tick_time.max(1.0)) / 1000.0;
        let mut interval = tokio::time::interval(Duration::from_secs_f64(frame_seconds));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut physics_accum = 0.0f64;
        let mut last_frame = std::time::Instant::now();
        loop {
            interval.tick().await;
            let now = std::time::Instant::now();
            physics_accum += now.duration_since(last_frame).as_secs_f64();
            last_frame = now;
            if physics_accum > 0.4 {
                physics_accum %= 0.4;
            }
            let ticks_to_do = (physics_accum * 30.0 + 1e-6).floor() as u32;
            physics_accum = (physics_accum - f64::from(ticks_to_do) / 30.0).max(0.0);
            mob_state.mobs.set_storm_strength(mob_state.storms.strength());
            for (pos, opened, close_ms, entity_id) in mob_state.mobs.take_block_activations() {
                crate::blocks::activate_block(&mob_state, pos, opened, close_ms, entity_id);
            }
            if mob_state.mobs.entity_debug_mode() {
                for (entity_id, data) in mob_state.mobs.debug_attribute_trees() {
                    mob_state.position_queue.push_debug_attributes(entity_id, data);
                }
            }
            for _ in 0..ticks_to_do {
            let step = mob_state.mobs.step(1.0 / 30.0);
            for (entity_id, crop) in step.eaten {
                if mob_state.worldsim.consume_crop_portion(&mob_state, crop) {
                    mob_state.mobs.on_ate(entity_id, 1.0);
                }
            }
            for (mob_id, item_id) in step.eaten_items {
                if let Some((position, data)) = mob_state.entities.consume_one(item_id) {
                    if let Some(data) = data {
                        mob_state.position_queue.push_attribute_full(item_id, data);
                    } else {
                        let frame: Arc<[u8]> = packets::frame(
                            &packets::entity_despawn(vec![item_id], 6),
                            mob_state.config.compress_packets(),
                        )
                        .into();
                        mob_state
                            .world
                            .broadcast_around(position, 96.0, frame, None);
                    }
                    mob_state.mobs.on_ate(mob_id, 1.0);
                }
            }
            for (id, _, next, _) in step.moved {
                if let Some(payload) = mob_state.mobs.position_payload(id) {
                    mob_state.position_queue.push_entity(
                        id,
                        next,
                        crate::positions::TRACKING_RANGE,
                        payload,
                    );
                }
            }
            for attack in step.attacks {
                if let Some(target) = mob_state.world.player(attack.target_client_id) {
                    session::apply_mob_attack(&mob_state, &target, &attack);
                }
            }
            for (client_id, block_code, hit) in step.player_contacts {
                if let Some(target) = mob_state.world.player(client_id) {
                    session::apply_block_contact_damage(&mob_state, &target, &block_code, &hit);
                }
            }
            for (stack, position) in step.loot {
                let spawn = crate::world::Position {
                    y: position.y + 0.3,
                    ..position
                };
                let outcome =
                    mob_state
                        .entities
                        .spawn_item_unmerged(stack, spawn, (0.0, 0.18, 0.0));
                mob_state
                    .metrics
                    .item_spawns
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if let Some(frame) = outcome.spawn_frame {
                    mob_state
                        .world
                        .broadcast_around(outcome.position, 96.0, frame, None);
                } else if let Some(frame) = outcome.update_frame {
                    mob_state
                        .world
                        .broadcast_around(outcome.position, 96.0, frame, None);
                }
            }
            for animation in step.animations {
                let payload = crate::mobs::animation_payload(animation.entity_id, &animation.codes);
                mob_state
                    .position_queue
                    .push_animation(animation.entity_id, payload);
            }
            for (entity_id, client_id) in step.trade_closed {
                if let Some(player) = mob_state.world.player(client_id) {
                    let frame: Arc<[u8]> = packets::frame(
                        &packets::entity_packet(entity_id, 1212, None),
                        mob_state.config.compress_packets(),
                    )
                    .into();
                    player.outbound.push(crate::outbound::Outbound::Frame(frame));
                }
            }
            for (id, _position, data) in step.attributes {
                mob_state.position_queue.push_attribute_full(id, data);
            }
            for (id, position, hitbox_x, hitbox_y) in step.particles {
                let frame = crate::mobs::decay_particle_frame(
                    position,
                    id,
                    hitbox_x,
                    hitbox_y,
                    mob_state.config.compress_packets(),
                );
                mob_state
                    .world
                    .broadcast_around(position, 96.0, frame, None);
            }
            for (id, position) in step.despawned {
                let frame: Arc<[u8]> = packets::frame(
                    &packets::entity_despawn(vec![id], 6),
                    mob_state.config.compress_packets(),
                )
                .into();
                mob_state
                    .world
                    .broadcast_around(position, 96.0, frame, None);
            }
            for (position, code) in step.block_changes {
                crate::session::place_decayed_block(&mob_state, position, &code);
            }
            for (code, position, behavior) in step.spawned {
                mob_state
                    .mobs
                    .spawn_with_behavior(&code, position, Some(behavior));
            }
            for projectile in step.projectiles {
                // AiTaskThrowAtEntity/TurretMode: `ProjectileStack =
                // new ItemStack(GetItem("stone-granite"))`.
                // `EntityThrownStone.FromBytes` requires the stack.
                let stack = vs_proto::ItemStack {
                    item_class: Some(1),
                    item_id: mob_state
                        .assets
                        .as_deref()
                        .and_then(|assets| assets.item_by_code("stone-granite"))
                        .and_then(|item| item.item_id),
                    stack_size: Some(1),
                    attributes: None,
                };
                let speed = projectile.speed;
                let mut spawn = projectiles::ProjectileSpawn::new(
                    0,
                    projectile.owner_entity_id,
                    &projectile.entity_type,
                    stack,
                    projectile.position,
                    (
                        projectile.direction.0 * speed,
                        projectile.direction.1 * speed,
                        projectile.direction.2 * speed,
                    ),
                    projectile.damage,
                );
                // Creature projectiles are not collectible
                // (`ProjectileJsonConfig` from the task, `Collectible` false).
                spawn.collectible = false;
                let spawned = mob_state.projectiles.spawn(spawn, Some(&mob_state.mobs));
                mob_state
                    .world
                    .broadcast_around(spawned.position, 128.0, spawned.frame, None);
            }
            for (id, position) in step.died {
                let frame: Arc<[u8]> = packets::frame(
                    &packets::entity_despawn(vec![id], 0),
                    mob_state.config.compress_packets(),
                )
                .into();
                mob_state
                    .world
                    .broadcast_around(position, 96.0, frame, None);
            }
            }
        }
    });

    // Generic non-mob entities: boats, boat constructions, elevators and
    // falling block entities. Vanilla runs entity physics at 10 Hz.
    let generic_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(100));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let step = generic_state.generic.step(0.1);
            for (id, _, next, _) in step.moved {
                let tick = generic_state.world.next_tick();
                if let Some(payload) = generic_state.generic.position_payload(id, tick) {
                    generic_state.position_queue.push_entity(
                        id,
                        next,
                        crate::positions::TRACKING_RANGE,
                        payload,
                    );
                }
            }
            for (pos, block_id) in step.block_edits {
                generic_state
                    .world
                    .broadcast_block_edit(pos, block_id, None);
                generic_state.worldsim.on_block_change(&generic_state, pos);
            }
            for landing in step.pile_landings {
                crate::session::land_falling_coal_pile(&generic_state, landing);
            }
            for (pos, block_id) in step.falling_drops {
                crate::session::drop_falling_block_items(&generic_state, pos, block_id);
            }
            for (pos, damage) in step.impacts {
                for player in generic_state.world.players() {
                    if !player.alive.load(std::sync::atomic::Ordering::Acquire) {
                        continue;
                    }
                    let p = player.position();
                    if p.x >= f64::from(pos.0)
                        && p.x < f64::from(pos.0 + 1)
                        && p.y >= f64::from(pos.1)
                        && p.y < f64::from(pos.1 + 1)
                        && p.z >= f64::from(pos.2)
                        && p.z < f64::from(pos.2 + 1)
                    {
                        crate::session::apply_environmental_damage(
                            &generic_state,
                            &player,
                            "a falling block",
                            damage,
                        );
                    }
                }
                generic_state.mobs.damage_in_cuboid(pos, damage);
            }
            for (id, position) in step.despawned {
                let frame: Arc<[u8]> = packets::frame(
                    &packets::entity_despawn(vec![id], 7),
                    generic_state.config.compress_packets(),
                )
                .into();
                generic_state
                    .world
                    .broadcast_around(position, 96.0, frame, None);
            }
        }
    });

    // World simulation: random block ticks, falling blocks, fluid flow,
    // crops, saplings, fire and snow/ice. Scheduled work is limited to chunks
    // around online players, so idle servers do almost no work.
    let worldsim_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(100));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            worldsim_state.worldsim.tick(&worldsim_state, 0.1);
        }
    });

    // Held crucible pours step every 20 ms on the server clock, like vanilla
    // ServerSystemInventory.OnUsingTick.
    let pour_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(20));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            crate::session::tick_mold_pours(&pour_state).await;
        }
    });

    // Command blocks run their queued lines on the console command parser.
    let commandblock_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(50));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let pending = {
                let mut queue = commandblock_state
                    .pending_block_commands
                    .lock()
                    .expect("block command queue");
                std::mem::take(&mut *queue)
            };
            for (line, pos) in pending {
                let outcome =
                    crate::commands::execute_block(&commandblock_state, &line, pos).await;
                if !outcome.replies.is_empty() {
                    tracing::debug!(
                        "command block at {}/{}/{} '{}': {}",
                        pos.0,
                        pos.1,
                        pos.2,
                        line,
                        outcome.replies.join(" | ")
                    );
                }
            }
        }
    });

    // Creative spawners use the vanilla 2 s block-entity cadence.
    let spawner_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            crate::spawner::tick(&spawner_state);
        }
    });

    // Firepits/ovens/barrels run at the vanilla block-entity cadence (10 Hz).
    // Only stations whose visible state changed emit a block-entity update.
    let station_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(100));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let Some(assets) = station_state.assets.as_deref() else {
                continue;
            };
            let mut changed = station_state
                .stations
                .step(&station_state.world, assets, 0.1);
            changed.extend(crate::extra::step(&station_state, 0.1));
            changed.extend(crate::itemflow::step(&station_state, 0.1));
            changed.extend(
                station_state
                    .stations
                    .step_charcoal_pits(&station_state, 0.1),
            );
            station_state
                .stations
                .step_burning_ground_storage(&station_state, 0.1);
            for pos in station_state
                .stations
                .step_burning_coal_piles(&station_state, 0.1)
            {
                crate::session::refresh_coal_pile(&station_state, pos);
            }
            for pos in changed {
                station_state
                    .stations
                    .finish_fired_pit_kiln(&station_state, assets, pos);
                crate::session::update_firepit_burn_state(&station_state, pos);
                let id = crate::blocks::effective_block_id(&station_state, pos);
                let Some(code) = assets.block(id).and_then(|block| block.code.clone()) else {
                    continue;
                };
                let Some(entity) = station_state.stations.block_entity(pos, assets, &code) else {
                    continue;
                };
                let frame: Arc<[u8]> = packets::frame(
                    &packets::block_entities(vec![entity]),
                    station_state.config.compress_packets(),
                )
                .into();
                station_state.world.broadcast_around(
                    world::Position {
                        x: pos.0 as f64 + 0.5,
                        y: pos.1 as f64 + 0.5,
                        z: pos.2 as f64 + 0.5,
                        yaw: 0.0,
                        pitch: 0.0,
                    },
                    64.0,
                    frame,
                    None,
                );
            }
        }
    });

    // Projectile flight, hit detection, collection and removal. Runs at the
    // vanilla physics rate (`PhysicsManager.tickInterval` = 1/30 s); every
    // moved projectile gets one position update per tick with its own tick
    // counter, which the client's position interpolation depends on.
    let projectile_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_micros(33_333));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            // `EntityBehaviorAimingAccuracy.OnGameTick` for aiming players.
            for client_id in projectile_state.aiming.aiming_clients() {
                if let Some(player) = projectile_state.world.player(client_id) {
                    let speed_mul = session::held_ranged_speed_mul(&projectile_state, &player);
                    projectile_state
                        .aiming
                        .tick(&player, projectiles::PHYSICS_DT, speed_mul);
                }
            }
            let step = projectile_state
                .projectiles
                .step(Some(&projectile_state.mobs));
            let compress = projectile_state.config.compress_packets();
            for (id, _position, data) in step.attributes {
                projectile_state.position_queue.push_attribute_full(id, data);
            }
            for (id, position, payload) in step.positions {
                projectile_state.position_queue.push_entity(
                    id,
                    position,
                    crate::positions::TRACKING_RANGE,
                    payload,
                );
            }
            for effect in step.effects {
                match effect {
                    projectiles::ProjectileEffect::Sound {
                        path,
                        position,
                        range,
                        volume,
                    } => {
                        let frame: Arc<[u8]> = packets::frame(
                            &packets::sound(
                                path, position.x, position.y, position.z, 1.0, range, volume, 0,
                            ),
                            compress,
                        )
                        .into();
                        projectile_state.world.broadcast_around(
                            position,
                            f64::from(range),
                            frame,
                            None,
                        );
                    }
                    projectiles::ProjectileEffect::CubeParticles {
                        position,
                        stack,
                        radius,
                        quantity,
                        scale,
                        velocity,
                    } => {
                        let data = projectiles::stack_cube_particles_data(
                            position, &stack, radius, quantity, scale, velocity,
                        );
                        let frame: Arc<[u8]> =
                            packets::frame(&packets::spawn_particles("stackcubes", data), compress)
                                .into();
                        projectile_state
                            .world
                            .broadcast_around(position, 128.0, frame, None);
                    }
                }
            }
            // `PlaySoundFor(hitNotifySound, FiredBy.Player, false, 24)` when
            // the hit dealt damage.
            let notify_hit = |attacker: i32| {
                if let Some(shooter) = projectile_state.world.player(attacker) {
                    let frame: Arc<[u8]> = packets::frame(
                        &packets::sound("sounds/player/projectilehit", 0.0, 0.0, 0.0, 1.0, 24.0, 1.0, 0),
                        compress,
                    )
                    .into();
                    shooter.outbound.push(crate::outbound::Outbound::Frame(frame));
                }
            };
            for (_, victim, attacker, damage_type, hit) in step.hits {
                if session::apply_projectile_hit(&projectile_state, victim, attacker, damage_type, hit)
                {
                    notify_hit(attacker);
                }
            }
            for (_, mob, attacker, owner, hit) in step.mob_hits {
                if projectile_state
                    .mobs
                    .damage_from_projectile(mob, attacker, owner, hit)
                    && hit.damage > 0.0
                {
                    notify_hit(attacker);
                }
            }
            for (id, position, reason) in step.despawned {
                let frame: Arc<[u8]> =
                    packets::frame(&packets::entity_despawn(vec![id], reason), compress).into();
                projectile_state
                    .world
                    .broadcast_around(position, 128.0, frame, None);
            }
            for (id, client_id, stack) in step.collect {
                let delivered =
                    session::deliver_item_pickup(&projectile_state, client_id, stack).await;
                if let Some(position) = projectile_state.projectiles.finish_collect(id, delivered)
                {
                    let frame: Arc<[u8]> = packets::frame(
                        &packets::entity_despawn(vec![id], projectiles::DESPAWN_PICKED_UP),
                        compress,
                    )
                    .into();
                    projectile_state
                        .world
                        .broadcast_around(position, 128.0, frame, None);
                }
            }
        }
    });
    let clock_world = Arc::clone(&world);
    let time_scale = config.time_scale;
    let pass_time_when_empty = config.pass_time_when_empty;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            let players = clock_world.players();
            let mut sleeping = 0usize;
            let mut awake = 0usize;
            for player in &players {
                if !player.is_ready() || player.game_mode() == 3 {
                    continue;
                }
                if player.is_sleeping() {
                    sleeping += 1;
                } else {
                    awake += 1;
                }
            }
            let all_sleeping = sleeping > 0 && awake == 0;
            let time_of_day = clock_world.total_seconds().rem_euclid(86_400);
            if all_sleeping && (6 * 3600..20 * 3600).contains(&time_of_day) {
                // `ModSleeping.WakeAllPlayers` at dawn.
                for player in &players {
                    player.set_sleeping(false);
                }
            }
            let all_sleeping = all_sleeping
                && !(6 * 3600..20 * 3600).contains(&time_of_day);
            // `ModSleeping.FastTick`: SetTimeSpeedModifier("sleeping", up to
            // 17000) while every non-spectator player is in bed.
            let sleep_boost = if all_sleeping { 17_000 } else { 0 };
            let scale = clock_world.effective_time_scale(time_scale) + sleep_boost;
            let has_players = players.iter().any(|player| player.is_ready());
            if scale > 0 && (pass_time_when_empty || has_players) {
                clock_world.advance(scale);
            }
            let packet = packets::calendar_update(
                clock_world.total_seconds(),
                clock_world.total_seconds_start(),
            );
            clock_world.broadcast(&packet, None);
        }
    });

    // Vanilla `PlayerAntiAbuseMonitor` ticks every second.
    let anti_abuse_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let compress = anti_abuse_state.config.compress_packets();
            anti_abuse_state.anti_abuse.check(&anti_abuse_state.world, compress);
        }
    });

    // Vanilla runs snow accumulation on its own 100 ms thread and enqueues all
    // loaded map chunks every three seconds.
    let snow_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(100));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ticks = 0u32;
        loop {
            interval.tick().await;
            ticks = ticks.wrapping_add(1);
            let state = Arc::clone(&snow_state);
            let enqueue = ticks % 30 == 0;
            let _ = tokio::task::spawn_blocking(move || {
                if enqueue {
                    state.snow.enqueue_around_players(&state);
                }
                state.snow.tick(&state, 10);
            })
            .await;
        }
    });

    // Autosave world edits and the live entity snapshot off the async runtime.
    let save_state = Arc::clone(&state);
    let save_interval = config.save_interval.max(1);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(save_interval));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Tokio's first tick is immediate. Wait one full interval before the
        // first autosave so startup and initial joins are not competing with a
        // full world write.
        interval.tick().await;
        loop {
            interval.tick().await;
            let save_entities_state = Arc::clone(&save_state);
            match tokio::task::spawn_blocking(move || persistence::save_state(&save_entities_state))
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => warn!("entity save failed: {err:#}"),
                Err(err) => warn!("entity save task failed: {err}"),
            }
            let vanilla = save_state
                .vanilla_save
                .read()
                .expect("vanilla save lock")
                .clone();
            if let Some(vanilla) = vanilla {
                let state = Arc::clone(&save_state);
                match tokio::task::spawn_blocking(move || vanilla.save(&state)).await {
                    Ok(Ok(_)) => {
                        save_state.world.set_player_json_enabled(false);
                        save_state.world.mark_dirty();
                    }
                    Ok(Err(err)) => {
                        warn!("vanilla save failed: {err:#}");
                        save_state.world.set_player_json_enabled(true);
                        save_state.world.mark_dirty();
                    }
                    Err(err) => {
                        warn!("vanilla save task failed: {err}");
                        save_state.world.set_player_json_enabled(true);
                        save_state.world.mark_dirty();
                    }
                }
            }
            let world = Arc::clone(&save_state.world);
            match tokio::task::spawn_blocking(move || world.save_if_dirty()).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => warn!("world save failed: {err:#}"),
                Err(err) => warn!("world save task failed: {err}"),
            }
        }
    });

    if state.config.upnp {
        state.upnp.start();
    }
    crate::monitor::start(Arc::clone(&state));
    crate::heartbeat::start(Arc::clone(&state));
    crate::session::spawn_player_ping_broadcast(Arc::clone(&state));
    crate::session::spawn_stream_retry(Arc::clone(&state));

    // Save on Ctrl-C / SIGTERM because RUN.sh execs this process directly.
    let ctrl_state = Arc::clone(&state);
    tokio::spawn(async move {
        wait_for_shutdown().await;
        ctrl_state.master_server.unregister().await;
        ctrl_state.upnp.shutdown().await;
        let save_ctrl_state = Arc::clone(&ctrl_state);
        if let Ok(Err(err)) =
            tokio::task::spawn_blocking(move || persistence::save_state(&save_ctrl_state)).await
        {
            warn!("entity save on shutdown failed: {err:#}");
        }
        save_vanilla_state(Arc::clone(&ctrl_state)).await;
        let world = Arc::clone(&ctrl_state.world);
        match tokio::task::spawn_blocking(move || world.save()).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => warn!("world save on shutdown failed: {err:#}"),
            Err(err) => warn!("world save task on shutdown failed: {err}"),
        }
        console_ui::restore();
        std::process::exit(0);
    });

    loop {
        let (socket, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(err) if matches!(err.raw_os_error(), Some(libc::EMFILE) | Some(libc::ENFILE)) => {
                warn!(
                    "accept failed: {err}; file descriptor limit reached. \
                     Raise it with `ulimit -n` or LimitNOFILE; retrying"
                );
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            Err(err) if err.raw_os_error() == Some(libc::ECONNABORTED) => continue,
            Err(err) => return Err(err.into()),
        };
        if !state.allow_lan.load(std::sync::atomic::Ordering::Relaxed) && !peer.ip().is_loopback()
        {
            debug!("rejecting LAN connection from {peer:?}: /allowlan is off");
            drop(socket);
            continue;
        }
        if state.login_flood.is_blocked(peer.ip()) {
            debug!("rejecting connection from {peer:?}: temporary IP block");
            drop(socket);
            continue;
        }
        if !state.try_admit() {
            warn!("rejecting connection from {peer:?}: server is full");
            drop(socket);
            continue;
        }
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            if let Err(err) = session::handle_connection(socket, Arc::clone(&state)).await {
                let text = err.to_string();
                if text.contains("connection writer closed")
                    || text.contains("Broken pipe")
                    || text.contains("Connection reset")
                {
                    tracing::debug!("connection from {peer:?} ended: {err:#}");
                } else {
                    warn!("connection from {peer:?} ended with error: {err:#}");
                }
            }
            state.release_connection();
        });
    }
}

async fn wait_for_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = sigterm.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
