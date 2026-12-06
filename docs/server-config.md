# Server configuration

The server reads `serverconfig.json` from the working directory by default.
Use another file with:

```bash
./target/release/vs-server --config my-server.json
# or
VS_CONFIG=my-server.json ./RUN.sh flat
```

Precedence, highest first:

1. command-line flags
2. real environment variables
3. the JSON config file
4. built-in defaults

That means `VS_PORT=42430 ./RUN.sh flat` overrides `"port"` in the file, and
`--port 42440` overrides both.

The config is applied before the Tokio runtime starts, so a restart is
required after editing it. Unknown keys are accepted for vanilla
compatibility, reported once at startup, and documented in
[missing-features.md](missing-features.md). `_readme` is ignored and can hold
free-form notes.

`RUN.sh` passes explicit mode flags: `--replay-world` for `replay`,
`--flat-world` for `flat`, and `--new-world --worldgen` for `fresh` or when
`official` has no save to load. Those flags win over
`flat_world`/`replay_world`/`new_world` in the file so every mode keeps
working.

## Vanilla compatibility

The loader accepts the official PascalCase `serverconfig.json` schema as well
as the lower-case keys above. Mapped vanilla keys include `ServerName`,
`ServerDescription`, `ServerUrl`, `WelcomeMessage`, `Ip`, `Port`,
`MaxClients`, `Password`, `VerifyPlayerAuth`, `CompressPackets`,
`WhitelistMode`, `MaxChunkRadius`, `AllowPvP`, `PassTimeWhenEmpty`,
`ChatRateLimitMs`, `StartupCommands`, `DefaultRoleCode`, `Upnp`,
`UpnpInfiniteLifetime`, `MaxClientsInQueue`, `ClientConnectionTimeout`,
`LoginFloodProtection`, `TemporaryIpBlockList`, `WarnClientsAfterAfkSeconds`,
`KickClientsAfterAfkSeconds`, `PlayerHealthPoints`, `MapSizeX/Y/Z`, and the
nested `WorldConfig` fields
`SaveFileLocation`, `Seed`, `GameMode`, `MapSizeY`, and supported
`WorldConfiguration` values (including `classExclusiveRecipes`).

All other vanilla keys are accepted so an existing file parses. They are
reported once at startup and every one is explained in
[missing-features.md](missing-features.md). Examples include
`AdvertiseServer`, mod paths, block-tick settings, custom `Roles`, and
resource-based shutdown guards.

## Keys

| Key | Type | Default | Meaning |
| --- | --- | ---: | --- |
| `log` | string | `vs_server=info,info` | `RUST_LOG` filter; real `RUST_LOG` wins |
| `bind` / `Ip` | string | `0.0.0.0` | Listen address |
| `port` / `Port` | integer | `42420` | TCP port |
| `server_name` / `ServerName` | string | `Rusty Story` | Public server name |
| `server_description` / `ServerDescription` | string | empty | Query-answer MOTD |
| `server_url` / `ServerUrl` | string | empty | Stored for compatibility; no master-server heartbeat |
| `welcome_message` / `WelcomeMessage` | string | empty | Join chat template; `{playername}` is replaced |
| `default_role` / `DefaultRoleCode` | string | `survival` | Role for players without a persisted role; vanilla codes are mapped |
| `player_health_points` / `PlayerHealthPoints` | number | `15` | Base health before class/nutrition modifiers |
| `map_size_x/y/z` / `MapSizeX/Y/Z` | integer | `1024000/256/1024000` | Advertised flat-world map size; official saves override it |
| `allow_pvp` / `AllowPvP` | bool | `true` | Allow player-vs-player damage |
| `pass_time_when_empty` / `PassTimeWhenEmpty` | bool | `false` | Keep the calendar running with no ready players |
| `chat_rate_limit_ms` / `ChatRateLimitMs` | integer | `1000` | Minimum interval between chat messages per client |
| `startup_commands` / `StartupCommands` | string | empty | Newline-separated console commands run once after startup |
| `log_file` / `VS_LOG_FILE` | path | unset | Append logs to this file as well as the terminal |
| `no_tui` / `VS_NO_TUI` | bool | `false` | Disable the interactive footer console and use plain log lines |
| `max_clients_in_queue` / `MaxClientsInQueue` | integer | `0` | Identified clients allowed to wait in the join queue |
| `client_connection_timeout_secs` / `ClientConnectionTimeout` | integer | `150` | Idle TCP timeout in seconds; `0` disables |
| `login_flood_protection` / `LoginFloodProtection` | bool | `false` | Reject login-token queries more often than twice per second |
| `temporary_ip_block_list` / `TemporaryIpBlockList` | bool | `false` | Temporarily block IPs that repeatedly trip login flood protection |
| `client_bandwidth_bytes_per_sec` | integer | `0` | Per-client outbound bandwidth budget; `0` is unlimited |
| `warn_clients_after_afk_seconds` / `WarnClientsAfterAfkSeconds` | integer | `0` | Warn once after this many seconds without movement-key activity; `0` disables |
| `kick_clients_after_afk_seconds` / `KickClientsAfterAfkSeconds` | integer | `0` | Kick after this many seconds without movement-key activity; `0` disables AFK tracking |
| `upnp` / `Upnp` | bool | `false` | Request UPnP IGD port mappings for TCP and UDP on startup |
| `upnp_infinite_lifetime` / `UpnpInfiniteLifetime` | bool | `false` | Use an infinite UPnP lease instead of 600 seconds |
| `max_clients` / `MaxClients` | integer | `1024` | Maximum admitted connections |
| `verify_player_auth` / `VerifyPlayerAuth` | bool | `false` | Validate MpToken with the auth server |
| `ignore_bad_packets` | bool | `true` | Ignore malformed client packets |
| `strict_packets` | bool | `false` | Disconnect on malformed packets |
| `password` / `Password` | string | unset | Optional server password |
| `whitelist` | bool | `false` | Enable the whitelist at startup (live-toggle with `/whitelist on`) |
| `WhitelistMode` | string | `Off` | `On` enables the whitelist; `Off`/`Default` leave it disabled |
| `admins` | string | unset | Comma-separated names or UIDs that always get the admin role |
| `view_distance` | integer | `384` | View distance advertised in LevelInitialize |
| `MaxChunkRadius` | integer | unset | Vanilla alias: `view_distance = MaxChunkRadius * 32` when explicit view_distance is absent |
| `seed` | integer | `1921699228` | Seed advertised in ServerIdentification |
| `random_seed` | bool | `false` | Use the saved random seed in `world_dir/world.seed`, generating one when the file is absent |
| `no_compress` | bool | `false` | Disable outbound compression |
| `CompressPackets` | bool | unset | Vanilla inverse alias for `no_compress` |
| `udp` | bool | `true` | Enable the UDP movement and entity-position channel (same port as TCP) |
| `item_drops` | bool | `true` | Spawn block drops as ground item entities |
| `entity_ai_file` | path | `data/entity-ai.json` | Generated mob catalog |
| `mob_spawning` | bool | `true` | Natural mob spawning |
| `mob_cap` | integer | `400` | Global living-mob limit |
| `mobs_per_player` | integer | `24` | Living mobs within 128 blocks per player |
| `character_classes_file` | path | `data/character-classes.json` | Classes, traits and class gear |
| `survival_enabled` | bool | `true` | Hunger, body temperature, wetness and temporal stability |
| `hunger_rate` | number | `1.0` | Hunger drain multiplier |
| `health_regen_speed` | number | `1.0` | Health regeneration multiplier |
| `death_punishment` | string | `drop` | Vanilla `deathPunishment`: `drop` or `keep` inventory on death |
| `allow_map` | bool | `true` | Vanilla `allowMap`: allow the world map and waypoint commands |
| `allow_deathwaypointing` | bool | `true` | Vanilla `allowDeathwaypointing`: create automatic death waypoints |
| `body_temp_resistance` | number | `0.0` | Ambient C at which an unclothed player starts cooling |
| `lung_capacity` | integer | `40000` | Vanilla `lungCapacity`: player oxygen capacity |
| `harsh_winters` | bool | `true` | Freezing damage and stronger winter cooling |
| `temporal_stability` | bool | `true` | Stability drain, glitches and instability damage |
| `temporal_storms` | string | `sometimes` | `off`, `veryrare`, `rare`, `sometimes`, `often`, `veryoften` |
| `class_exclusive_recipes` | bool | `true` | Enforce `requiresTrait` class recipe restrictions |

UDP uses the same numeric port as TCP, but it is a separate socket. For a
remote server, forward both `42420/tcp` and `42420/udp`.
| `assets_frame` | path | `data/serverassets.frame` | Captured ServerAssets frame |
| `fixture_dir` | path | `fixtures/1.22.7-playing` | Capture used for join templates |
| `flat_world` | bool | `false` | Generate the flat world |
| `ground_y` | integer | `100` | Flat world surface height |
| `flat_radius` | integer | `2` | Flat chunk radius in 32-block chunks |
| `chunk_radius` | integer | `4` | Official-save chunk radius in 32-block chunks |
| `worldgen` | bool | `false` | Generate missing chunks with native worldgen |
| `worldgen_assets` | path | `extracted/assets` | Extracted 1.22.7 asset tree for worldgen |
| `worldgen_halo` | integer | `1` | Chunk neighbourhood for cross-chunk passes; set `3` for strict fixture parity |

For generated worlds, the server writes `world_dir/world.seed` whenever a
random or explicitly supplied seed is used. Later starts reuse that file so the
terrain does not change; delete it or pass another `--seed` to choose a new
seed. Official `.vcdbs` saves always keep their own seed.

Native worldgen is initialized only when a missing chunk or map region needs
generation. Its schematic caches are released after `VS_WORLDGEN_IDLE_SECS`
seconds without a request (default `300`; `0` disables idle unloading).

Worldgen uses all available CPU cores by default for base terrain, deposits,
post-processing, vegetation, ponds, rivulets, sunlight and chunk encoding.
`VS_WORLDGEN_THREADS` caps the pool size; `VS_WORLDGEN_BASE_THREADS` and
`VS_WORLDGEN_DEPOSIT_THREADS` override the terrain/deposit pools separately.
Set `VS_WORLDGEN_SERIAL_PASSES=1` to run vegetation, ponds, rivulets and
sunlight in the original strict serial order (useful for fixture comparisons).
| `sea_level` | integer | `110` | Worldgen sea level |
| `landcover`, `oceanscale`, `upheavel_commonness`, `landform_scale`, `polar_equator_distance`, `global_temperature`, `geologic_activity` | number | 1.22.7 defaults | Worldgen map parameters |
| `replay_world` | bool | `false` | Replay the captured world |
| `save_file` | path | unset | Official `.vcdbs` save to load read-only |
| `new_world` | bool | `false` | Ignore existing saves and generate a new native-worldgen world |
| `spawn_x` | integer | `512000` | Spawn X |
| `spawn_y` | integer | `116` | Spawn Y |
| `spawn_z` | integer | `512000` | Spawn Z |
| `game_mode` | string | `survival` | `survival`, `creative`, or `guest` |
| `world_dir` | path | `world` | Block edits and player inventories |
| `time_scale` | integer | `30` | In-game seconds per real second |
| `save_interval` | integer | `300` | Seconds between autosaves (vanilla default) |
| `outbound_queue_bytes` | integer | `8388608` | Per-client slow-peer cap |
| `snapshot_hz` | integer | `30` | Position snapshots per second |
| `visible_players` | integer | `256` | Maximum visible players per client |
| `tracking_range` | integer | `128` | Interest range in blocks |
| `cell_size` | integer | `64` | Spatial grid cell size |
| `snapshot_workers` | integer | `0` | Visibility threads; 0 = 3/4 of available cores (1..32) |
| `heartbeat_ticks` | integer | `150` | Ticks between idle position refreshes |
| `pin_cores` | bool | `false` | Pin visibility workers to CPUs |
| `stats_interval` | integer | `5` | Seconds between full metrics lines in the log; 0 disables metrics. The footer status refreshes every second |

`new_world` forces native worldgen and ignores `save_file`, `world/world.vcdbs`
and the automatic `Saves/`/working-directory lookup. Use it with `seed` to
create a repeatable new world; block edits and player state still live in
`world_dir`.

If `save_file` is unset, the server looks for `world/world.vcdbs`, then the
only `.vcdbs` in the world directory, `Saves/`, or the working directory.

## Common edits

Load an official save (the Rust world keeps edits, players and time):

```json
{
  "save_file": "/saves/MyWorld.vcdbs",
  "world_dir": "world-myworld",
  "chunk_radius": 4
}
```

```json
{
  "port": 42430,
  "max_clients": 1200,
  "visible_players": 512,
  "snapshot_hz": 30,
  "snapshot_workers": 8
}
```

Run without metrics:

```json
{
  "stats_interval": 0
}
```

Verbose connection/chunk logs:

```json
{
  "log": "vs_server=debug,info"
}
```

Captured replay world:

```json
{
  "flat_world": false,
  "replay_world": true,
  "spawn_y": 116
}
```
