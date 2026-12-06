# Missing features and compatibility comments

This file is the canonical list of features that are not implemented or are
only approximated. Comments here explain *why* a feature is missing, what the
server does instead, and where a future implementation should start. When a
feature is implemented, remove its entry here and the matching
`missing feature:` comment in the source.

The server accepts both its own lower-case config keys and the vanilla
PascalCase `serverconfig.json` schema. Unknown vanilla keys are accepted so an
existing vanilla config can be dropped in without a parse failure; they are
reported once at startup and listed below.

## Vanilla `serverconfig.json` keys

### Mapped to working behavior

| Vanilla key | Rust behavior |
| --- | --- |
| `ServerName` | `server_name`; advertised in identification and query answers |
| `ServerDescription` | `server_description`; query-answer MOTD |
| `ServerUrl` | Stored, shown in `/serverconfig` and sent to the master server |
| `AdvertiseServer` | `advertise_server`; registers with `MasterserverUrl`, heartbeats every 120 s and unregisters on shutdown |
| `MasterserverUrl` | `masterserver_url`; base URL for register/heartbeat/unregister |
| `VhIdentifier` | `vh_identifier`; sent with the registration request |
| `WelcomeMessage` | Chat template on join; `{playername}` is substituted |
| `Ip`, `Port` | `bind`, `port` |
| `MaxClients` | `max_clients` |
| `GroupChatHistorySize`, `MaxOwnedGroupChannelsPerUser`, `NextPlayerGroupUid` | `group_chat_history_size`, `max_owned_group_channels`, `next_player_group_uid`; also mirrored by the canonical save's `.vcdbs` group snapshot |
| `Password` | `password` |
| `VerifyPlayerAuth` | `verify_player_auth` |
| `CompressPackets` | Inverse of `no_compress` |
| `WhitelistMode` | `On` enables the whitelist; `Off`/`Default` leave it disabled to avoid locking out an empty whitelist |
| `MaxChunkRadius` | `view_distance = MaxChunkRadius * 32` when no explicit `view_distance` is set |
| `AllowPvP` | `allow_pvp`; player-vs-player damage is rejected when false |
| `PassTimeWhenEmpty` | `pass_time_when_empty`; when false the calendar pauses with no ready players |
| `ChatRateLimitMs` | `chat_rate_limit_ms`; enforced per client |
| `StartupCommands` | Newline-separated console commands run once after startup |
| `DefaultRoleCode` | Resolves to an imported `Roles` code when present, otherwise to this server's role names (`suplayer`→`survival`, `crplayer`→`creative`, `sumod`/`crmod`→`moderator`, visitors→`guest`) |
| `PlayerHealthPoints` | `player_health_points`; base health before class/nutrition modifiers |
| `MapSizeX`, `MapSizeY`, `MapSizeZ` | `map_size_*`; advertised for flat worlds (official saves override from the save) |
| `WorldConfig.SaveFileLocation` | `save_file` when no explicit `save_file` is set |
| `WorldConfig.Seed` | `seed` when no explicit `seed` is set; non-numeric seeds are hashed |
| `WorldConfig.GameMode` | `game_mode` when no explicit `game_mode` is set |
| `WorldConfig.MapSizeY` | `map_size_y` when no explicit value is set |
| `WorldConfig.WorldConfiguration.playerHealthPoints` | `player_health_points` |
| `WorldConfig.WorldConfiguration.playerHungerSpeed` | `hunger_rate` |
| `WorldConfig.WorldConfiguration.playerHealthRegenSpeed` | `health_regen_speed` |
| `WorldConfig.WorldConfiguration.bodyTemperatureResistance` | `body_temp_resistance` |
| `WorldConfig.WorldConfiguration.harshWinters` | `harsh_winters` |
| `WorldConfig.WorldConfiguration.temporalStability` | `temporal_stability` |
| `WorldConfig.WorldConfiguration.temporalStorms` | `temporal_storms` |
| `WorldConfig.WorldConfiguration.gameMode` | `game_mode` |
| `WorldConfig.WorldConfiguration.allowLandClaiming` | `land_claims` |
| `AllowFireSpread`, `AllowFallingBlocks` | `allow_fire_spread`, `allow_falling_blocks` |
| `SkipEveryChunkRow`, `SkipEveryChunkRowWidth` | `skip_every_chunk_row`, `skip_every_chunk_row_width`; matching chunk-X rows are generated as empty sunlight-only chunks and are not exposed to collision, snow or random ticks |
| `BlockTickChunkRange`, `RandomBlockTicksPerChunk`, `BlockTickInterval`, `MaxMainThreadBlockTicks` | `worldsim` tick radius, samples per chunk per tick (scaled by calendar speed like `SpeedOfTime / 60`), tick interval and per-pass queue cap |
| `WorldConfig.WorldConfiguration.allowCropDeath` | `allow_crop_death` |
| `WorldConfig.WorldConfiguration.deathPunishment` | `death_punishment` (`drop`/`keep`) |
| `WorldConfig.WorldConfiguration.allowMap` | `allow_map` |
| `WorldConfig.WorldConfiguration.allowDeathwaypointing` | `allow_deathwaypointing` |
| `WorldConfig.WorldConfiguration.allowOneFreeClassChange` | Grants one free character reselection when the player has never confirmed a class |
| `WorldConfig.WorldConfiguration.allowClassChangeAfterMonths` | Grants a reselection after this many months; `-1` disables it |
| `WorldConfig.WorldConfiguration.propickNodeSearchRadius` | `propick_node_search_radius`; `0` disables node-search mode |
| `MaxClientsInQueue` | `max_clients_in_queue`; identified clients wait in a join queue and receive `Packet_QueuePacket` positions |
| `ClientConnectionTimeout` | `client_connection_timeout_secs`; idle TCP connections are disconnected after this many seconds (`0` disables) |
| `LoginFloodProtection`, `TemporaryIpBlockList` | `login_flood_protection`, `temporary_ip_block_list`; rapid login-token queries are rejected and repeat offenders can be temporarily blocked |
| `WarnClientsAfterAfkSeconds`, `KickClientsAfterAfkSeconds` | `warn_clients_after_afk_seconds`, `kick_clients_after_afk_seconds`; one-time AFK warning and kick, counting only `PlayerReady` and movement-key changes as activity |
| `AntiAbuse`, `AntiAbuseBufferSize`, `AntiAbuseTriggerOnBlockBreakCount`, `AntiAbuseTriggerOnDurationMs`, `AntiAbuseBlockBurstAbuseBanDays` | Block-break burst monitor: per-player ring buffer, 1 s window check, timed ban and disconnect (gamemode/controlserver exempt) |
| `Roles` | `Roles` is imported from `serverconfig.json`; `Code`, `Name`, `PrivilegeLevel`, `Privileges`, `DefaultGameMode`, `AutoGrant`, `LandClaimAllowance`, `LandClaimMaxAreas` and `Color` are parsed, imported codes join `/role list`, and `DefaultRoleCode` resolves to an imported code |
| `SpawnCapPlayerScaling` | `spawn_cap_player_scaling`; scales spawn caps per additional player in both the entity spawner and mob manager |
| `LogBlockBreakPlace` | `log_block_break_place`; writes `[Build]` entries to `Logs/server-build.log` for player block breaks and placements |
| `LogFileSplitAfterLine` | `log_file_split_after_line`; rotates the build log to `server-build-N.log` at the threshold |
| `HostedMode` | `hosted_mode`; `/wgen testmap` and `/wgen genmap` fail (`DisallowHosted`), `/wgen testvillage` replies with the hosted-mode message, and worldgen threads are capped at 4 (`GenTerra.maxThreads`) |
| `EntityDebugMode` | `entity_debug_mode`, toggled at runtime with `/entity debug <on\|off>`; each server frame sends every tracked mob's `DebugAttributes` ("Herd Id", "AI Tasks", "emotionstates") as `BulkEntityDebugAttributes` (server packet 62) |
| `TickTime` | `tick_time` (ms, default 33.333); sets the server frame length, and mob physics runs as fixed 1/30 s ticks from a frame-time accumulator that drops ticks beyond 400 ms, like `PhysicsManager` |
| `RepairMode` | `repair_mode`; scans the writable save at startup and deletes rows that fail chunk/mapchunk/mapregion deserialization |
| `AnalyzeMode` | `analyze_mode`; logs corrupt rows and continues without deleting them |
| `RegenerateCorruptChunks` | `regenerate_corrupt_chunks`; deletes corrupt rows so worldgen rebuilds them |
| `CorruptionProtection` | `corruption_protection`; enables SQLite `cell_size_check` on the save connections |
| `DieBelowDiskSpaceMb` | `die_below_disk_space_mb`; fatal at startup when free save-disk space is below the threshold (`-1` disables) |
| `DieAboveMemoryUsageMb` | `die_above_memory_usage_mb`; warns at 90% every 60 s and soft-stops above the limit (`-1` disables) |
| `DieAboveErrorCount` | `die_above_error_count`; counts `ERROR` log events and soft-stops above the threshold (`-1` disables) |
| `Upnp`, `UpnpInfiniteLifetime` | `upnp`, `upnp_infinite_lifetime`; tries NAT-PMP first and falls back to UPnP IGD, with TCP/UDP mappings, a 600 s UPnP lease (renewed every 540 s) or an infinite lease, and NAT-PMP one-hour leases renewed halfway. |

### Accepted but not implemented

These keys are accepted so a vanilla config parses. Each is reported in one
startup warning; the comment explains the missing subsystem.

| Vanilla key | Comment |
| --- | --- |
| `ModPaths`, `ModIdWhiteList`, `ModIdBlackList`, `DisableModSafetyCheck`, `DisableAutoRemap` | No vanilla mod loader, mod asset merge, or save remap support. Vanilla mods are intentionally unsupported; native Rust server modding is planned ([FAQ](../FAQ.md)). |
| `HostedModeAllowMods` | Only gates ModDB mod installs, and vanilla mods are unsupported. |
| `DefaultSpawn` | Obsolete in vanilla; spawns come from the save or `spawn_*` plus bed spawns. |
| `ConfigVersion`, `FileEditWarning`, `LastLaunchMods`, `LastLaunchPlaystyle`, `ServerIdentifier`, `ServerLanguage`, `ModDbUrl` | Metadata accepted for compatibility; values are preserved only in the file. |
| `WorldConfig.AllowCreativeMode` | Matches vanilla: the server does not gate creative mode; the value is consumed by the client UI. Roles/game mode remain the server-side control. |
| `WorldConfig.PlayStyle`, `WorldConfig.PlayStyleLangCode`, `WorldConfig.WorldType`, `WorldConfig.WorldName` | The official save or the flat-world startup mode determines the actual world. |
| Other `WorldConfig.WorldConfiguration` keys | **Cave-ins and temporal rifts are now simulated** (`caveIns`/`allowFallingBlocks`/`VS_CAVE_INS`, `temporalRifts`/`VS_TEMPORAL_RIFTS`); server-side bed sleeping is simulated (sleep flag, all-sleepers 17000x calendar boost, dawn/damage wake) while the bed mount/lying animation and sleep overlay are client-only and not replicated; other world rules are still not simulated. Land claiming, farming and weather have mapped options. |

## World generation and terrain

- **New-world terrain generation** — the climate, landform, geologic
  province, ocean, upheaval, forest, shrub, beach and biome maps are ported in
  `vs-worldgen` and match an official 1.22.7 MapRegion value-for-value. The
  `GenTerra` height/solidity pass, `GenBlockLayers`, rock strata and caves are
  also ported and match the official server's intermediate chunk dumps for
  chunk `16000/16000` (heightmaps, solid/fluid layers, block ids, ore maps,
  deposit vertical distortion and the complete TerrainFeatures pass including
  ores, cracked rock and loose surface deposits). Current status: terrain,
  caves, deposits, ponds, rivulets, snow, vegetation, structures, villages,
  cave-attached structures, hot springs, schematic decors, the surface-ruin
  moss pass, story-location/schematic generation and tiled dungeons are
  ported. The live server now has a native worldgen worker
  (`--worldgen` / `VS_WORLDGEN`) that generates chunks absent from the
  official save, installs their solid/fluid layers into the world block
  accessor, returns encoded `ServerChunk` fields plus generated map chunks,
  and writes generated sections into the writable `.vcdbs` so they survive a
  restart. Generated chunks now carry vanilla sunlight: the ported
  `ChunkIlluminator.Sunlight` + `SunlightFlood` passes write palette-compressed
  per-block light values, matching the official `16003/16003` fixture exactly
  on sky-facing and cave sections. Imported official chunks whose save rows
  have no light layer get a rain-height sunlight fallback instead of being
  served pitch black. Meteorite patches use the vanilla
  `BlockMeteorite.TryPlaceBlockForWorldGen` validation and crater excavation,
  so an impact never lands on a water surface. Wild beehives use the vanilla
  `BlockBeehive.TryPlaceBlockForWorldGen` rules (in-log hives and hives under
  branchy leaves) and spawn their `Beehive` block entity. The checked-in
  `serverconfig.json` enables it for this world. A startup smoke check
  (`VS_WORLDGEN_SMOKE=x,z`) compares cleanly against the official
  `16003/16003` fixture by block code; the fixture is still disabled by
  default until the known vegetation/story residuals and dungeon fixtures are
  closed.

  The live worker now uses the available cores by default: base columns,
  deposits, post-processing, vegetation, ponds, rivulets and chunk encoding
  run in parallel, and sunlight is computed in 3x3-chunk groups. The parallel
  vegetation/pond/rivulet passes use a write overlay and replay writes in the
  original chunk order; rare overlapping plants at chunk borders may resolve
  differently from a strict serial pass. Requested columns own the decoration
  pass; non-requested dependency columns still receive terrain, deposits,
  structures and ponds but skip vegetation and rivulets, matching vanilla
  `regenrange`. Set
  `VS_WORLDGEN_SERIAL_PASSES=1` (or the per-pass
  `VS_WORLDGEN_SERIAL_VEGETATION`, `VS_WORLDGEN_SERIAL_PONDS`,
  `VS_WORLDGEN_SERIAL_RIVULETS`) to restore the exact serial order for
  fixture work. Measured release timings: a full 9x9 request plus 3-chunk halo
  takes about 2.3-3.2 s, and an adjacent 1-chunk strip about 0.3 s; all
  terrain/deposit/vegetation worker threads are active during those passes.
  The vegetation pass is ported end-to-end and matches the official
  per-tree and single-chunk fixtures (chunk `16001/16001`) with **zero** block
  differences. This includes tree and shrub selection, `TreeGen`
  logs/leaves/moss/vines, forest-floor outline and levels, under-tree and
  on-tree patches, pre/post surface patches, and the exact vanilla
  `while (chance-- > rnd.NextFloat())` draw order. The key fix was that the
  loop condition always consumes one random float, even when the chance has
  already gone negative; missing that draw shifted all later under-tree
  patches. A fresh 6x6 spawn-area fixture (`/tmp/opencode/vswgen7`, region
  `1000/1000`, spawn at `512100,512100`) now replays every chunk in the
  official order. Base terrain, post-process, deposits, **all structures**,
  ponds and the `poststructures` stage match for the full 6x6 area. The
  multi-chunk vegetation replay initially diverged because the shrub map was
  being read as a 17x17/16 map; vanilla's `ShrubMap` is 33x33 with
  `InnerSize` 32 and `facS = 2.0`. Fixing that removed the tree/shrub
  divergence: chunk `16002/16002` now matches the official `postvegetation`
  stage exactly, `16002/16003` differs by one loose-stone patch and one rain
  height, and the center `16003/16003` by ten loose-stone/flint/meteorite/
  seashell patches and two rain heights. No tree or shrub placements differ.
  The remaining differences in that older fixture are in `genPatches`
  block-patch placement. Patch file order, per-file patch counts, patch
  fields, asset enumeration order and the `globalForestation=0` setting have
  all been verified against the official assets and save config.
  Multi-chunk vegetation replay is partly obscured by the server's parallel
  chunk generation: later chunks' dumps can include cross-chunk writes whose
  relative order differs from the logged order. Per-tree fixtures and the
  first fully ordered chunks remain the authoritative checks.
  `MapLayerWobbled` is ported for `MapRegion.BlockPatchMaps`. It was validated
  against `MapLayerWobbled` regenerated by the same official process that
  supplied the string hashes: all 15 maps for region `1000/1000` match with
  **zero** value differences. Vanilla persists these maps as map-region field
  16, so an existing save keeps the maps generated by the process that created
  it; `.NET` string hashes are randomized per process, so regenerating them
  from the current process cannot reproduce a stored region. `vs-server` now
  parses the stored maps (`OfficialWorld::block_patch_maps`), and
  `tools/extract_patch_maps.py` exports them for the worldgen harness. Loose
  stone patches have no `mapCode`, so the remaining vegetation loose-stone
  differences are patch RNG/order differences rather than density-map
  differences.
  `GenSnowLayer`, `GenTerraPostProcess`, `GenPonds` and `GenRivulets` are
  ported and validate with zero block/height differences against official
  stage dumps. `GenTerraPostProcess` was checked on chunks with real floating
  block deletions (including rain/terrain height updates). `GenPonds` was
  replayed over a 5x5 chunk neighbourhood in the official generation order and
  matched all nine interior chunks, including cross-chunk water writes and
  lake-bed blocks. `GenRivulets` matched all nine interior chunks over 25
  replayed chunks, proving its RNG and quantity formulas are exact.
  The base pipeline is also assembled in `crates/vs-worldgen/src/generator.rs`:
  map-region generation, `GenTerra`, rock strata, caves, block layers,
  post-process, deposits and ponds now run from scratch and match the official
  `postlayers`, `postprocess`, `postdeposits` and `postponds` stage dumps for
  chunk `16003/16003` with zero block/height differences. During this work the
  ore-map `PerlinWobble` base frequency was corrected to use vanilla's 32-bit
  `1f / scale` division before widening to double; all vanilla ore maps then
  matched the official `MapRegion` byte-for-byte. The embedded deposit data
  also applies the vanilla `surfaceCopperDeposits` default (0.12) patch.
  Runtime configuration patches are applied before these structures are
  parsed: `globalDepositSpawnRate`, `surfaceCopperDeposits`,
  `surfaceTinDeposits`, `loreContent` and the other server-side
  `WorldConfiguration` values produce the same merged assets as vanilla for
  non-default worlds.
  `GenStructures` and the shared `GenStructuresPosPass` selection are now
  ported in `structuregen.rs`. Schematic loading follows vanilla's readdir
  order (which determines the `rand.NextInt(schematicDatas.Length)` result),
  applies `OffsetY`, four-way `BottomCenter` rotations with the vanilla
  repack/normalization quirk, meta-block extraction, `spot` rock remaps,
  per-structure RNG seeding, the `strucRand` shuffle and chance loop, and
  `PlaceReplacingBlocks` with `ReplaceAllNoAir`/meta-filler behavior. The
  fresh-region fixture chunk `16000/16000` (structure
  `small10.json/lakes`, bounds `512006,101,512017`–`512022,113,512033`)
  now matches the official `preponds` stage with **zero** solid/fluid/height
  differences, including all 1719 structure block writes and the sampled
  granite rock remap. `GenStructuresPosPass` uses the same selection with
  `postPass: true`; its live integration is still pending.
  Surface placement is now ported: `TryGenerateAtSurface`,
  `TryGenerateRuinAtSurface`, `TryGenerateInShallowWater`,
  `PlaceRespectingBlockLayers` and `GetBlockLayerBlock` are implemented in
  `structuregen.rs`/`schematic.rs`. Structures whose `placement` field is
  omitted now correctly default to `SurfaceRuin`. It is validated against an
  official server with structures and vegetation disabled: the pre-state,
  `surface/housetiny/tiny10.json` (a `surrfaceruins`) and
  `surface/standalone/monument-s1.json` (a `raresurfaceruins`) all match with
  **zero solid/fluid differences**. This includes block-layer replacement,
  water displacement, plant removal above new solid ground, and the
  randomizer-to-layer-block resolution. The reference probe lives in
  `tools/wgen_probe/`.
  Schematic decors (`DecorIndices`/`DecorIds`), block-entity positions/raw
  tree/entity data and the surface-ruin moss pass are ported. The `witch-hut1` schema places all 63 decors at their packed
  positions and rotates them with the schematic; the `monument-s1` moss pass
  matches the official server exactly at all three decor positions/faces.
  Worldgen now carries each schematic's raw block-entity tree data at the
  packed block position; `monument-s1`'s 8 block entities match the official
  server's saved positions exactly. Schematic entity payloads are converted to
  the client sync layout, moved into world space, assigned stable ids, streamed
  with their chunk and written into generated `.vcdbs` rows. Entrance-rotation
  structures use `FindClearEntranceRotation`. The only vanilla blocks that set
  `CustomBlockLayerHandler` are the microblock/randomizer classes, and both
  are resolved here. The block randomizer in vanilla uses `api.World.Rand`
  (process-seeded) to pick its option; the port uses a position-seeded
  deterministic draw, which is reproducible for a given save but cannot match
  a different vanilla process's random choice.
  `GenHotSprings` is ported in `generator.rs`: `GenCaves` records the same
  `hotspringlocations` moddata (center and horizontal radius) and the pass
  applies the same surface checks, `prepareHotSpringBase` clearing,
  sludgy-gravel base and boiling-water pool, including manual rain/terrain
  heightmap updates. Bacteria decor placement (`hotspringbacteria-87deg` and
  the smooth 74/65/55-degree variants) is also ported, including existing
  decor reuse and the side-decor placement on fluid neighbours. A fresh 7x7 official spawn area recorded zero hot
  springs and the port agrees. Vanilla uses `api.World.Rand` (a thread-local
  `System.Random` seeded from `Environment.TickCount`) for the random
  gravel/bacteria decoration choices, so those choices are not reproducible
  across server processes; the port uses a deterministic `System.Random`
  stream seeded from the world seed and matches the deterministic pool/base
  geometry. Story-location generation (`DetermineStoryStructures` /
  `TryAddStoryLocation`) and the query rules (`GetBlockingStructureAt`,
  `near_structures_at`) are ported in `storygen.rs` / `story.rs`. A fresh
  1.22.7 fixture reproduces all six locations exactly: resonance archive,
  lazaret, village, devastation area, Tobias cave and treasure hunter, with
  matching centres, cuboids, radii and skip-generation flags. The imported
  save's stored locations match these values too once the sequential
  `strucRand.SetWorldSeed` quirk is reproduced. `vs-server` now parses the
  persisted `storystructurelocations` game-data entry (centres, cuboids,
  radii, `dirX`, `WorldgenHeight`, `RockBlockCode`, skip flags) through
  `OfficialWorld::story_locations`; the reference save decodes to the same
  six locations.
- `GenDevastationLayer` is ported for the present world (Terrain pass,
  after caves and before block layers): the cracked devastated-soil crater
  from `devastationcracks.png` and the sea-level-seeded noises, terrain/rain
  heightmap updates and devastation growth. Vanilla rolls the growth with
  the process-seeded `api.World.Rand`; the port uses a per-column
  `System.Random`. `SuppressSmoothing` exists but has nothing to hook into:
  vanilla only enables chunk-border smoothing when
  `savegame.CreatedWorldGenVersion != 3`, and every 1.22.7-created world is
  version 3, so a 1.22.7 server never applies it. Regenerating chunks in a
  pre-version-3 save remains unsupported. `DevaLocation` is sent on the
  `devastation` channel on join. Story-location structure lists
  (`worldgen/story/<code>/structures.json`) replace the global list inside
  a blocking story location, with `StoryLocationMaxAmount`,
  `StoryMaxFromCenter`, the `HasDevastationSoil` placement check and
  `SchematicsSpawned` counters (read from official saves and persisted in
  the Rust world save; not written back into official story moddata).
  Build-protected structures create their land claims (`BuildProtectionName`
  /`Desc`, `ProtectionLevel`, `AllowUseEveryone`, `AllowTraverseEveryone`).
- `ModSystemDevastationEffects` runs server side with `loreContent`:
  natural spawns within 800 blocks of the devastation centre are vetoed
  unless the entity type has `allowInDevastationArea`
  (`OnTrySpawnEntity`); every second players inside the effect radius get
  the `deva` `gliderSpeedMax`/`gliderLiftMax` stat modifiers and a 10%
  `trySpawnMobsForPlayer` roll (`config/mobextraspawns.json`
  `devastationAreaSpawns`, spawn-cap player scaling, 15 ground-dropped
  collision-tested tries, `origin=devastation` and `ignoreDaylightFlee`);
  the erel is loaded within 5000 blocks (stored erel, or a new
  `erel-corrupted` at sea level + 90 above the centre) and saved and
  despawned (`OutOfRange`) beyond. `ErelAnnoyedPacket` is sent on join
  and broadcast when the erel loads, is annoyed or calms down. The erel is
  kept in the Rust server state (`erel_entity`); an official save's binary
  `erelEntity` moddata is not decoded, so imported worlds get a fresh erel
  unless it was saved as a regular entity. `OnGetClimate` dries and
  tempers the server climate sample (rainfall, cloud overlay, temperature
  towards 17 °C) within ~870 blocks; the natural spawner's worldgen-mode
  climate lookup does not go through it, and server wind speed is not
  simulated, so `OnGetWindSpeed` has no server consumer. Client-side
  effects (fog, particles, music) are the client's own.
- Story schematic placement is ported (`BlockSchematicPartial.PlacePartial`,
  surface/`SurfaceRuin`/`UseWorldgenHeight` start heights, rock remapping,
  `ReplaceWithBlocklayers`, decor and block-entity payloads) together with the
  forced landform/climate windows (`GenMaps.forceLandform`,
  `forceNoUpheavel`, `ForceClimate`). Validated against a fresh official
  lazaret fixture by replaying the official pre-story chunk dump: the centre
  chunk has one non-grass block difference and the remaining diffs are the
  still-unreplayed story grass pass. Story grass uses the vanilla
  `GenBlockLayers.rnd` continuation and is implemented, but its fixture
  comparison is blocked on sourcing that RNG state from outside the official
  process.
  Story `SkipGenerationCategories` are now honoured by the caves,
  hot-springs, ponds and structures passes. This was the cause of the large
  base-terrain difference around lazaret: vanilla suppresses cave generation
  within 50 blocks of the story, while the port still carved it. Replaying
  the official pre-story lazaret chunk is now **block-for-block identical**
  (0 solid, 0 fluid) to the official dump, down from 2,288 differences. This
  includes fixing deposit `RoundRandom` to consume `LCGRandom.NextDouble`
  (vanilla) instead of `NextFloat`, deduplicating pending child deposits like
  vanilla's `Dictionary<BlockPos, DepositVariant>`, using the vanilla
  child-deposit surface chance formula, and keying child deposit placement by
  the parent's resolved **ore** blocks (`ChildDepositGenerator.ResolveAdd`)
  rather than by the host rock. Story `SkipGenerationCategories` now gate
  trees, shrubs, patches, ponds, rivulets, hot springs, caves and structures;
  stalag patches use the same patch category filter.
- Climate, ocean and upheaval wobble noise now evaluates vanilla's
  single-precision `1f / scale` base frequency before widening to double.
  This fixed a one-cell climate-map difference at region `985/997` and makes
  the base climate maps of all sampled regions identical to the official
  save. Story schematic generation and tiled dungeons are ported and run in
  the live worker. Runtime asset patches under `assets/*/patches` are applied
  to `blocklayers.json`, `deposits.json`, `blockpatches.json`,
  `structures.json` and `villages.json`, so non-default
  `globalDepositSpawnRate`, `surfaceCopperDeposits`, `surfaceTinDeposits`,
  `loreContent`, `globalForestation`, `globalPrecipitation` and `snowAccum`
  values match a vanilla world. Schematic entity payloads are decoded,
  re-positioned into world space, assigned stable worldgen ids, streamed in
  the chunk `Entities` lists and written back in generated `.vcdbs` rows.
  Entrance-rotation structures use vanilla `FindClearEntranceRotation`.
  The remaining known worldgen gaps are a rare cave/ore-content vug
  rejection difference in fresh regions, a small loose-stone/vegetation
  patch residual, and story-grass fixture replay (the implementation is
  present; the exact `GenBlockLayers.rnd` continuation from an official
  process is not recoverable from its save).
  Existing map regions are now treated as authoritative. `SavedMapRegion`
  decoding reads the landform, climate, forest, bush, biome, beach, upheaval,
  ocean, rock-strata, ore, vertical-distortion and block-patch maps plus the
  generated-structure list. The worker uses those layers for chunks generated
  later inside an existing region and replays recorded underground structures,
  surface ruins and village buildings at their exact saved bounding boxes.
  Regions generated by this server are written back to `mapregion` with the
  same layers and structure rows, so a restart regenerates later chunks with
  identical strata, ore density, patch maps and structures. The vanilla
  "missing province group" default was fixed: absent
  Sedimentary/Metamorphic/Igneous/Volcanic entries keep a scaled thickness of
  zero instead of the 99-block `MaxThickness` default, which had produced
  spurious kimberlite/phyllite strata in some regions. Cave partials now use
  `GenPartial`'s raw world seed for `chunkRand` (the `Seed + 123128` generator
  is the separate tunnel carver), cave branch/shaft iteration and shaft
  branch-level bookkeeping match vanilla, and the fast-sine table evaluates the
  angle in double precision like `Math.Sin`/`Math.Cos`. Nested schematic
  categories are enumerated recursively like `Assets.GetManyInCategory`, and
  village `TryGenerate` uses its per-village `LCGRandom`. Candidate cuboids
  follow vanilla's cached orientation objects: the first use of a 90/270
  degree orientation uses the packed unrotated `SizeX/SizeZ`, then the
  `Unpack`/`Pack` cycle permanently swaps them for later uses. The structure
  and village passes reproduce vanilla's indexed-FIFO TerrainFeatures order:
  requested columns are queued x-major, a pass above Terrain requires the 8
  neighbours to have reached the same pass, and blocked columns are requeued
  at the tail. That order drives both the village orientation-cache history
  and per-column deposit visibility.

  Fresh-region validation against current 1.22.7 `/wgen regenrange` requested
  chunks: chunk `16124/16124` now matches the vanilla oracle with **zero
  block or fluid differences**. The fixes were the alluvial gravel generator,
  source-column rain heights for deposit climate checks, peat/raw-clay
  `IBlockSoil` recognition, and `BlockSoilDeposit`'s below-deposit soil fill.
  Chunk `16125/16127`'s underground ruin blocks match exactly when the saved
  structure list is replayed; a fresh generation of the same chunk can still
  differ in cave volume and vegetation. Vanilla's per-region block-patch maps
  are seeded from process-randomized .NET string hashes, so aquatic
  plants/mushrooms differ between two vanilla processes; those cannot be
  reproduced for a brand-new region. Non-requested dependency chunks of
  `regenrange` skip decoration and are not valid vegetation oracles; the
  worker now skips decoration for those columns too.
  Fresh-region structure validation in a 9x9 `16128..16136` area now matches
  all 59 of vanilla's requested-area structures exactly, including all 12
  buildings of the `guild-city-main` village at their exact saved bounding
  boxes (chonky3, holy-garden1, both fountains, farmer-shed2,
  tiny16/40/6/1/12, aqueduct-section1/3) and the `small8` underground lake.
  Deposits are applied to the whole tile in parallel, but each column keeps a
  pre-deposit snapshot until its TerrainFeatures turn; a structure check that
  reads a neighbouring column before that column's pass sees the pre-deposit
  block, exactly like vanilla. This fixed the lake without accepting the extra
  quartz vugs that a blanket later-source ignore produced. Guild-city chunk
  block diffs are 15-37 blocks out of 262,144, all topsoil, vegetation,
  mushrooms or loose-stone residues rather than building blocks. The engine
  also reproduces the scheduler's 225-column TerrainFeatures order
  byte-for-byte for two independent `regenrange` areas.
  A second fresh 9x9 area (`16144..16152`) matches all 49 vanilla structures
  with no extra vugs. The former extra `vug-small1` came from testing the
  origin-adjusted placement start instead of vanilla's pre-adjustment target
  position in `WouldOverlapAt`. Placement now skips
  `meta-underground`/`meta-aboveground` and clears `meta-filler`/
  `meta-pathway` exactly like `BlockSchematic.Place`; structure replay is
  restricted to authoritative official regions so restarting a region written
  by this server no longer duplicates its saved structures.
  `jsonpatch.rs` implements the vanilla patch engine and validates every
  deposit variant against the official `depositparams.txt`.
  Note that `regenrange` cannot be used to validate structures: the map region
  remembers generated structures, and chunks intersecting them skip the
  normal structure pass. A fresh map region (or a save with the region
  deleted before the first chunk generation) is required for exact structure
  fixtures. The original imported save is not a valid oracle for regenerated
  structures: its spawn region contains structures (including a village house)
  that the current vanilla asset order does not select when the region is
  regenerated, so only freshly generated regions are compared against the
  structure generator. Existing chunks continue to be served from the save.
  Villages (`GenStructures.TryGenVillages` + `WorldGenVillage`) are ported in
  `villages.rs`: weighted building groups, quantity rolls, 30-attempt
  placement, terrain-difference and liquid checks, overlapping-structure
  checks, per-schematic quantities and final block-layer placement. Village
  schematics inherit `schematicYOffsets` from `structures.json`, use the
  per-village `LCGRandom(seed + index + 512)`, and track the cached
  orientation-pack mutation across village types. The fresh 9x9 fixture
  reproduces the full 12-building guild city. `TryGenerateUnderground`'s
  attached-to-cave branch is also ported (pathway grouping,
  `CanPlacePathwayAt`, rock search, pathway clearing).
  Use an official `.vcdbs` save or the flat world.
- **Non-overworld dimensions** — implemented for the timeswitch past
  (dimension 2). Chunks of every dimension are keyed by internal chunk Y
  (`cy + dimension * 1024`), block access and lighting use vanilla
  `InternalY`, and entity position packets strip the dimension. The
  `Timeswitch` mod system is ported: `timeswitchPos` moddata, the
  `devastationarea` story location as the past's centre (`SetPos`,
  `SetupDim2TowerGeneration`), `GenerateDim2ChunkColumn` terrain (dim-0
  heightmap + 9 with rock/soil/grass), the story schematic copied into the
  past once, `CopyBlocksToAltDimension`/`RelightAltDimension`, the
  "Past Dimension" land claim, `ForceSendChunkColumns`, the
  `PlayerEntryCheck` tick, `ActivateTimeSwitchServer` with every vanilla
  failure reason, `RaiseToTerrainSurface`, teleport particles/sounds, the
  `TimeSwitchState`/`DimensionSwitchForEntity` packets on the `timeswitch`
  channel and `/timeswitch toggle|start|setpos|copy|relight`. Saved entities
  of the past keep their dimension. Not ported: the devastation soil
  rewrite of `GenDevastationLayer` inside the past, entities stored in the
  devastation schematic, and writing `DidGenerateAdditional`
  back into the save's story-structure moddata (a past already present in
  the save is detected from its centre chunk instead). The ground check
  before a switch uses the server's last known player position rather than
  client `OnGround`. Mini-dimensions (dimension 1) belong to WorldEdit
  previews and vehicles, neither of which exist on this server; their
  chunks load like any other dimension but their entities are skipped.
- **Older chunk formats** — implemented. Chunk data version 0 (raw deflate
  `ushort` block/light arrays with packed `lightSat`) is unpacked like
  `ChunkData.OldStyleUnpack`/`PopulateFrom`, and versions 0 and 1 run
  `UpdateFluids` (`ForFluidsLayer` blocks move to the liquid layer,
  seaweed/crowfoot/reeds get their `RemapToLiquidsLayer` fluid). Saving such a
  chunk writes it back as version 2.
- **Chunk deletion/regeneration** — `/wgen` deletes `chunk`/`mapchunk`/`mapregion`
  rows from the writable save, drops the official reader caches, the process
  chunk cache and the worldgen worker's column/region caches, then regenerates
  the requested columns through the native worker. `/wgen region`,
  `/wgen regions` and `/wgen stitchclimate` write vanilla's `map-*.png` debug
  bitmaps (same pixels, stored-deflate PNG) into the working directory;
  landform colours are random per process as in vanilla, and `region animal`
  draws nothing because no 1.22.7 creature has a spawn map. `/wgen genmap`
  and `/wgen testmap` draw the same layers, including `initWorldGen`'s
  debug draws and the sticky `NoiseBase.Debug` flag that `testmap geoact` and
  the throwing `genmap forest` leave set. `genmap climate <fac>` draws the
  activity map without also changing the live climate generator's geologic
  activity as vanilla does. `testnoise` writes `noise.png`. `treemap`
  writes vanilla's mostly blank `treecoveragemap.png`; the rows Cairo reads
  past the 256x256 buffer are black here. `resolve-meta`/`rm` draws the wind
  map, as vanilla's misbound handler does. `tree` and `treelineup` grow
  generators through a live-world accessor whose reads are not staged.
  `delrock` and `delrockc` clear stone and soil from the solid layer of chunks
  a player has loaded and send each removal as a block update; vanilla instead
  fully relights the columns and resends the chunks. `/wgen testvillage` runs vanilla's 50 random `GenVillage`
  attempts at the caller's chunk against live-world copies of the surrounding
  columns and applies the changed blocks, decors and block entities; vanilla
  reads the height map and climate of whichever chunk was generated last,
  which this server replaces with the caller's chunk. `/wgen structures list` is
  implemented from the loaded `structures.json`, and `/wgen pos structures`
  walks the generated structure bounding boxes. `/wgen structures spawn` pastes
  at the looked-at block (server-side eye raytrace against block selection
  boxes) or the player's block position, using vanilla's per-placement paste
  path. Block layers, fluids, decors and schematic block entities are applied
  and broadcast; schematic entities are not spawned, the same as for natively
  generated chunks.
- **Modded saves/classes/assets** — unknown blocks, items, entities and custom
  block classes are unsupported.
- **Collision in captured replay worlds** — replay chunks are opaque bytes, so
  only flat and official-save modes have server-side collision.

## Blocks and world simulation

- **Block entities/containers** — chests, crates, bookshelves, tool racks,
  shelves, firepits, ovens, barrels, crocks, pie/cheese/curd-bundle blocks,
  querns and manually rotated anvils are server-simulated and persisted.
  Ovens bake dough, pies and other items through the vanilla
  `bakingProperties` stages, including `LargeItem`, per-slot bake levels and
  carrying pie contents/top-crust/bake-level into the next stage. Signs store/edit text and pigment color and
  are sent through block-entity packets. Modern trapdoors store attached face,
  rotation and open state in the `.vcdbs` server state, send a `TrapDoor` block entity,
  drive server collision from the open/closed hitbox and use that state for
  room retention. Mechanical networks use the vanilla
  connector faces, gear ratios, torque/resistance equations and source target
  speeds; pulverizers and helve hammers use their decompiled tick intervals.
  Fired crucibles smelt alloy/single-metal loads with the vanilla melting
  point/duration rules and tool/ingot molds use the vanilla fill and hardening
  thresholds. Tool racks and display cases are simulated with their vanilla
  in-world slot/hit/rotation rules. Chiseled/microblock cuboids, collision,
  placement, drops and voxel packet 1010 edits are simulated. Chisel flip
  (tool mode 5, mirrored across the axis orthogonal to the player's facing)
  and rename (packet 1002) are implemented. Microblock snow cover follows
  `BlockMicroBlock`/`BEBehaviorMicroblockSnowCover`: accumulation exchanges
  `chiseledblock`/`microblock` to their `-snow` variant (keeping the shape)
  when the top face is almost solid, the snow level reads 0.5, voxel edits
  rebuild `snowcuboids`/`groundSnowCuboids` with the vanilla greedy scan,
  rotation transforms both lists, a flip clears them and uncovers the block,
  a non-rain-permeable block above uncovers it, ground snow is dropped when
  the block below loses its solid top, and covered blocks melt one level per
  game tick above 4 °C. Block-face decor is simulated from the vanilla
  `BlockBehaviorDecor` rules: sides, face variants, N/S-W/E orientation,
  solid/`allowOverlays`/`canAttachToAnything` support checks, replacement of
  the previous decor (with its drop), chunk `SetDecors` broadcasts, decor
  drops when the parent block or face is broken, and chiseled-block
  `decorIds` placement/removal with knife right-click. Specialized block
  entities now include item piles (ingot/plate/plank/firewood/peat), mold and
  scroll racks, antler mounts, tapestries, plant containers, troughs, skeps
  and beehives (harvest timer and pickup), berry/fruiting-bush growth stages,
  dynamic fruit trees (procedural branch growth, dormancy/vernalization,
  flowering/fruiting/ripe foliage and harvest), fruit presses, transient
  decay (eggs/carcasses), bombs with block/entity explosions, torch holders,
  lantern glass/liner swaps, hoppers/chutes (item-flow transport), labeled
  chests, stone-coffin cementation, locust-nest spawning, omok tables,
  command/ticker/conditional blocks, rift wards with rift suppression,
  lightning-rod attraction, the static/return/corpse teleporters and the
  beehive kiln, boiler, condenser and bellows forge air supply. The remaining
  specialized entities are tracked below. Support beams are simulated: the client `beamplacer` channel (21)
  drives begin/complete placement with 4x4 or Ctrl 16x16 grid snapping,
  Shift 15-degree rotation snapping and the 20-block length cap; segments
  append to `BlockSupportBeam` and chiseled block entities, consume
  `ceil(length)` items, drop beam items when the selected segment is broken,
  remove the block when its last beam goes, persist in the `.vcdbs` (with
  save/client block-id remapping) and stream with their
  chunks. Server-side collision uses `BEBehaviorSupportBeam.GetCollisionBoxes`
  (a 1/3-block cube at each beam start, clamped across the nearest face).
  Per-beam `RemainingResistance` is client-side decal state in vanilla
  (`OnGettingBroken` uses `capi`), so it has no server counterpart.
- **Container inventories** — implemented for chests/crates/bookshelves,
  tool racks, display cases and the crafting stations: GUI open (where
  applicable), slot clicks, shift moves, flips, drops and persistence. Openable-container GUIs tunnel their slot packets
  (7/8/9 Activate/Move/Flip) through block-entity packets; these are routed to
  the same station inventory handlers. `InventoryPerPlayer` loot containers
  are supported: blocked insertion, per-player remaining counts, GUI/tree
  `Quantities`/`PlayerQuantities`, direct crate take/bulk rules and persistence.
  Block reinforcement and padlock locks are implemented and persisted in the
  `.vcdbs` server state; official-save chunk `reinforcements` moddata is decoded and
  imported once per chunk, with imported chunk keys persisted so removed
  reinforcements do not reappear. Chest/crate type-specific slot counts and
  crate in-world interaction are now applied. Tool-rack and shelf in-world
  interactions follow the vanilla slot/group formulas.
- **Coverable mechanical blocks** — axles support `BlockBehaviorCoverable`:
  Ctrl + right-click with a wrench in the offhand places a cube block cover,
  persists the `wallStack`, sends the vanilla generic block entity, uses the
  cover for full-cube collision and room heat retention, and drops the cover
  when the axle is broken.
- **Dynamic light** — block and fluid edits queue vanilla
  `UpdateLightingTask`s that a relight thread drains every 10 ms through a
  port of `ServerSystemRelight.ProcessLightingTask` and the incremental
  `ChunkIlluminator` passes (`UpdateSunLight`, `PlaceBlockLight`,
  `RemoveBlockLight`, `UpdateBlockLight`, coloured HSV blending). Relit
  layers start from each loaded chunk's own light, answer server sunlight
  queries and are written back to the `.vcdbs` light/light_sat/lightPositions
  fields. The official client still relights `SetBlock` edits itself.
- **Calendar climate** — `ModTemperature` and the weather system's
  precipitation noise are ported: latitude from the seeded
  `NoiseClimateRealistic`, yearly/day-night temperature variation, the
  yearly/daily temperatures noises and the 3D precipitation simplex. Snow
  melt/freeze, crop fast-forward growth, body temperature, wetness and shelf
  ripening now sample this calendar-time climate instead of the old fixed
  108-day approximation. The climate map lookup uses the vanilla padded
  bilinear byte interpolation.
- **Fluids** — the vanilla `FiniteSpreadingLiquid` behavior is ported:
  delayed updates (`spreadDelay`), liquid-barrier heights, upward refill,
  downward-path BFS, source merging from two horizontal/three diagonal
  sources, per-cell flow direction, falling columns, level lowering,
  water/lava obsidian/basalt collision with steam and sizzle,
  `multiplySpread: false` path selection, and `carver: true` rivulet
  carving (path search, falling water columns, muddy gravel beds and
  recursive carving). Solid and fluid layers are now stored and saved
  separately like vanilla `ChunkData`, fluid edits are broadcast with the
  negative `Packet_ServerSetBlock` encoding, water freezes into lake ice
  below the block's `freezingPoint`, lake ice melts back into water, and
  dropped items float, take water drag and follow liquid `pushVector`
  currents. Item buoyancy reads the fluid layer directly, so reeds, lilies or
  other solid-layer plants do not hide the water and make cattail drops sink. Ground items ignite in lava and take fire damage; water
  extinguishes them. Held buckets/jugs/bowls fill from fluid blocks and placed
  buckets with the vanilla capacity/transfer sizes, pour with Ctrl and place
  the configured spilled block, and watering cans refill from water blocks or
  placed buckets and water farmland while held.
- **Falling blocks** — `UnstableFalling` sand, gravel, soil and snow fall one
  block per simulation tick and settle on solid terrain or fluid/plants.
- **Cave-ins** — unstable rock, cracked rock and ore blocks run the vanilla
  `BlockBehaviorUnstableRock` neighbour search after a block is broken:
  horizontal/vertical support search, `unstableRockStabilization` attributes,
  instability probability, the `collapseChance` roll, nearest-unstable-block
  flood fill, one Y layer every 200 ms and the recursive neighbour checks.
  Falling cave-in blocks spawn as `blockfalling` entities with the collapsed
  block and apply the vanilla `18 * |motionY| * impactDamageMul` crushing
  damage to players and mobs in the landing block. Support beams stabilize
  cave-ins with the vanilla `GetStableMostBeam` 3D segment distance and
  stable-endpoint rule. Falling cave-in blocks also use the vanilla
  `canFallSideways` direction shuffle/opposite guard and the three-step
  `hopUpHeight` retry; when the landing cell stays blocked, the entity drops
  the block's configured drops and block-entity contents like
  `EntityBlockFalling.DropItems`. `caveIns` defaults to the world config and
  is also available as `VS_CAVE_INS`.
- **Block ticks** — random ticks grow crops and saplings, dry/moisten farmland,
  freeze exposed still water and melt snow/ice, decay leaves away from logs,
  extinguish/spread fire, ignite combustible blocks next to lava, and apply
  `transientProps` so lit torches and oil lamps convert to their burned-out
  variants after 48 in-game hours. Snow layers use the vanilla
  `(temperature - 0.5) / (15 - 10*rainfall)` melt probability and lake/glacier
  ice uses `(temperature - 2) / 20`; solid `snowblock` has no random melt tick.
  Seasonal snow accumulation is ported from
  `WeatherSimulationSnowAccum`/`WeatherSimulationRegion`: each weather region
  stores a one-year ring of hourly 2x2x2 temperature/rainfall snapshots, map
  chunks keep their vanilla `SnowAccum` column array, and the 100 ms queue
  applies the interpolated delta with the vanilla `snowlayer`/`snowblock`
  cover variants, `MurmurHash3Mod` depth jitter, `Replaceable` gate and
  `PerformSnowLevelUpdate` material/first-code-part checks. Snow depth
  persists in the `.vcdbs` snow accumulator blob. When native worldgen persists a new
  `mapregion` row it invalidates the official reader's cached map-region,
  region-generation and climate-map entries, so newly generated regions use
  their real climate maps for temperature, rainfall and snow instead of the
  fallback sampler.
- **Farming** — farmland carries vanilla block-entity state (N/P/K,
  slow-release fertilizer, original fertility, moisture, growth timer,
  roomness, frost/heat damage flags and `cropAttrs`). Growth uses the vanilla
  3-4 in-game-hour fast-forward loop, calendar/config values
  (`daysPerMonth`, `hoursPerDay`, `cropGrowthRateMul`,
  `fertilityRecoverySpeed`, `allowUndergroundFarming`, `processCrops`,
  `allowCropDeath`), nutrient growth rates, chunk-edge-aware moisture search
  within four blocks, rainfall, sunlight/temperature pausing, fertilizer and
  weed rules. Crop damage creates `DeadCrop` block entities with the crop
  stack and death reason; dead-crop and live-crop drops use vanilla damage
  multipliers with seed exemptions. Pumpkin crops use
  `PumpkinCropBehavior`, spawning and growing `PumpkinVine` block entities,
  vines, blooming stages, withered stages and pumpkin fruits. Greenhouse
  `roomness` is detected from an enclosed room with more skylit than
  non-skylit columns. Farmland, dead-crop and pumpkin-vine state persists in the `.vcdbs`
  entity-state blob and is sent to clients. Animals with a
  matching `creatureDiet` find nearby crops, path to them and consume one
  portion, leaving a `DeadCrop` block entity with death reason `Eaten`.
  Remaining: exact fertilizer overlay texture generation is client-side only.
- **Remaining specialized block entities** — the story-owned
  `TobiasTeleporter` cave link, the worldgen-time `WorldgenHook` handler,
  entity-based `Conditional` expressions (the `isBlock` form is implemented),
  exact command-block `/wait` scheduling,
  static-translocator gate-structure discovery (the server links nearby
  loaded translocators instead), and client-only multiblock hint/particle
  animations are not simulated. Their save data is preserved and streamed to
  clients. The item/plant/rack/bomb/steel/fruit-tree/teleporter entities
  listed above are simulated server-side.
- **Orientation variants** — logs choose their axis from the clicked face;
  stairs, beams, shelves and other variant blocks rotate from the player's
  facing. Quarter-log (`BlockLogSection`) placement follows vanilla's 2x2
  neighbour, bark-face and alternating vertical-offset rules, and schematic
  rotation now rotates pillar/log axis variants, log-section rotation tokens
  and two-letter quadrant variants using the vanilla per-class rules.
  Trapdoors/doors use their block-entity state; arbitrary modded variant
  families are not covered.
- **Tree felling** — breaking a natural log with an `ItemAxe` runs the vanilla
  `FindTree` traversal over `treeFellingGroupCode`/`treeFellingGroupSpreadIndex`
  and removes the connected logs plus the adjacent leaf group that touches the
  most logs. Logs drop at full quantity, branchy/leaf drops use the vanilla
  0.8/0.7 and 1.0/0.85 multipliers, and the axe loses one durability per log
  and stops felling further logs if it breaks. Placed logs without a felling
  group are still chopped one block at a time, matching vanilla.
- **Tool requirements/break resistance** — mining tier is enforced from the
  held item's `miningTier`. Break completion is checked against the vanilla
  `Block.Resistance / mining speed` formula, with a round-trip tolerance.
- **Decor breaking/drops** — decor break mode updates the chunk decor
  dictionary through `SetDecors`, removes the selected face, drops items and
  persists edits in the `.vcdbs` server state.
- **Mechanical power** — oriented connector masks discover waterwheel,
  windmill, creative-rotor, consumer (axle arm, grinding wheel, quern),
  transmission, axle, spur/angled/large gear, brake, toggle and Archimedes-screw
  nodes in loaded chunks. Network speed uses the vanilla
  `MechanicalNetwork.updateNetwork` equations, per-node geared ratios,
  `GetTorque`/`GetResistance` values and the vanilla 5.5 large-gear ratio.
  Discovery follows vanilla `MechPowerPath`/`GetMechPowerExits` rules for
  spur-gear side loops, angled-gear turn directions and large-gear side gears,
  and a component can contain more than one directed rotor network.
  Network IDs are sequential and speed/angle/available torque/resistance carry
  across block additions, removals, splits, merges, clutch changes and chunk
  unloading instead of resetting. The simulation runs on the vanilla 20 ms
  clock: angle every tick, `updateNetwork` every fifth tick, broadcast every
  fortieth tick and overheat/smoke every tenth tick. Nodes above 4.5 node speed
  emit the vanilla smoke particle payload; overheat accumulates above 5.5.
  Waterwheel flow is sampled with the vanilla 8-point `CheckWater` geometry,
  rapidwater flow speed, push vectors and rapid-water replacement; windmill
  target speed and sail torque use the vanilla values and wind-pattern JSON.
  Creative rotors expose the vanilla `p`/`s` power and speed settings and play
  the toggle sound. Pulverizers use the vanilla 200 ms crusher cadence, 3x
  speed multiplier, cap-tier check and `CrushingProperties` quantity
  distributions. Helve hammers use the vanilla 25 ms accumulation rate,
  obstruction test and toggle geometry. Brakes persist their engaged state and
  apply the vanilla 0..3 resistance ramp. Clutch/transmission engagement is
  wired: a transmission only bridges while a facing clutch is engaged.
  Mechanical network IDs, ratios, directions (`turnDirFromFacing`), gearing
  (`g`), `vsmechnetwork` animation packets and client block-entity requests are
  implemented. Mechanical placement selects the vanilla variant from adjacent
  connectors for rotors/waterwheels/creative rotors, axles, transmissions,
  toggles, brakes, pulverizers, spur gears, angled gears and clutches.
  Large gears build the vanilla 3x3 fake-block footprint, convert orthogonal
  angled gears to cage gears, redirect fake-cell breaking to the center and
  restore peg gears/fake cells on removal; gears placed on fake cells use the
  outward-axle cage orientation. Waterwheels use the vanilla seven-stage
  `RightClickConstructable` build flow: new wheels start at stage 0, consume
  the stage's support beams/planks/resin/nails from the hotbar, store the
  wood/metal wildcards, support creative+Ctrl material skipping, send
  `currentStage`/`wildcards` to the client, produce no mechanical power until
  the launch stage completes, and drop the 0.8-ratio construction materials
  when broken. Wind speed comes from the region weather simulation. Windmill
  sail obstruction is checked on the vanilla one-second timer, drops the
  vanilla `sailStack` item and clears all sails.

## Items, crafting and survival

- **Grid crafting** — implemented 1:1 from the 12,995-recipe ServerAssets
  registry: vanilla fast-search candidate order, shaped/shapeless matching,
  `*:*` tag ingredients, allowed/skip variants, exact attribute subsets,
  tool durability and breaking, `ReturnedStack`, copy/merge attributes,
  average durability, wearable condition/repair (`repairMat`), nugget metal
  units, slab placement mode, fishing-pole bait, quenchable `buffs`,
  liquid-container content requirements/consumption, pie slicing, chiseled
  block combining and shift crafting.
- **Crafted-food freshness** — `CarryOverFreshness` transition-state data is
  written to perishable grid outputs, oven-baked and cooking-pot outputs. Food
  spoils in player inventories, shelves, station inventories and ground items,
  including recursively through cooked-container, crock and liquid contents.
  Sealed crocks use the vanilla 0.1 (recipe) / 0.25 (plain) contained spoilage
  multipliers and 0.85 when open; hot food above 75°C pauses perish spoilage.
- **Clayforming** — implemented: surface placement, recipe selection, 16x16x16
  voxel add/remove/copy, clay replenishment, completion and persistence.
  Completion follows `BlockEntityClayForm.CheckIfFinished`: `GroundStorable`
  outputs become the vanilla `groundstorage` block (single-center, quadrant,
  half or stacking layout), single block outputs are placed in the form
  position, and other stacks go to the inventory/dropped items.
- **Smithing/anvil/quenching** — implemented core anvil work: placing ingots
  and work items, anvil-tier checks, heat-gated hammering, recipe
  auto-selection and 1001/1002/1003 packets, voxel hit/upset/split, rotation,
  recipe completion and work-item return, blister-steel voxel generation and
  the helve-hammer workable modes. Two-part anvil assembly is implemented:
  a placed base half accepts powdered borax (attribute or `flux` tag), then a
  matching-metal hot top half, and twelve hammer strikes weld the parts into a
  tiered anvil (with vanilla collision shrinking until the top is fitted).
  Carrying a hot (>250 C) item with tongs in the offhand wears the tongs by
  one point on anvil/forge/ground-storage collection. Holding a hot item over
  a non-lava cooling liquid runs the vanilla 20 ms quench loop at 200 C/s
  toward the liquid's cooling temperature. Iron/steel tool heads now run the
  full `CollectibleBehaviorQuenchable` state machine: 815-1050 C quench range,
  550-700 C temper range, 0.25/1.0-hour settle windows, 5% shatter chance per
  quench plus the per-tick will-break roll, quench iterations and the
  `powervalue`/`durationbonus` attack-power, mining-speed and max-durability
  buffs. Passive cooling is swept at 1 Hz from player inventories. The full
  anvil mesh/selection-box presentation is client-driven from the voxel tree.
- **Bloomery** — the clay bloomery accepts smeltable nuggets (melting point
  1000-1500 C) and charcoal/coke fuel, stores fuel/ore/output in its three
  slots, places chimneys, ignites through the held firestarter/torch path and
  smelts after ten in-game hours. Fuel is consumed, the ore is reduced by the
  vanilla smelted ratio, iron blooms start at 900 C, and breaking a burning
  bloomery drops only fuel and output. Burn state, inventories and timers are
  sent as the vanilla `Bloomery` block entity and persist in the `.vcdbs`
  server state.
- **Ground storage/campfire construction** — `GroundStorable` items use their
  vanilla stacking capacity/transfer quantities. Shift-right-clicking a solid
  block with firewood creates the vanilla `groundstorage` pile; plain right
  click takes the transfer quantity back and removes an emptied pile. A full
  firewood pile plus shift-held dry grass creates `firepit-construct1`, then
  four `firepitConstructable` items advance construct1-4 to the cold firepit
  with the vanilla four-firewood fuel stack. Construction, pile edits and
  official-save piles are sent as `GroundStorage`/`Firepit` block entities so
  the client never sees a block without its block-entity inventory.
  Piles of `burnHoursPerItem` items (firewood, aged firewood, planks, bamboo
  stakes, peat) are ignitable when the first slot burns above 200 C:
  `BlockGroundStorage.OnTryIgniteBlock` returns `IgniteNow` at 1.5 s and
  `TryIgnite` sets `burning`/`lastTickTotalHours`. A burning pile runs the
  vanilla 10 s `OnBurningTickServer`: shuffled faces, ignition of a
  neighbouring pile (stopping with 75% chance), `TrySpreadTo` fire spread
  with a 50% roll when `AllowFireSpread` is on, one item per
  `burnHoursPerItem` and `SetBlock(0)` when the pile is gone. Burning piles
  radiate heat strength 10 and light neighbouring coal piles first. Not
  ported: the pile's own `BEBehaviorBurning`, which vanilla only starts when fire spreads
  onto an already-burning pile, stays idle; and a burning pile does not
  `TryIgnite` an adjacent pit kiln (vanilla's `BlockEntityPitKiln` is a
  ground-storage subclass).
- **Coal piles** — `ItemCoal` (lignite, bituminous coal, anthracite)
  follows `ItemPileable.OnHeldInteractStart`: Shift right-click adds to a
  clicked pile or constructs a `coalpile` (`BlockCoalPile.Construct`, two
  items or a creative clone capped at 16), skipping the vanilla block-entity
  exclusions, and a failed construct falls back to ground storage.
  `BlockEntityItemPile.OnPlayerInteract`, `TryPutItem` (temperature
  averaging) and `TryTakeItem` delegate to the pile above, start a new pile
  on a full one and remove an empty pile. The `CoalPile` block entity
  round-trips `inventory`, `burning`, `lastTickTotalHours`, `isCokable` and
  `isExternallyTicked`; layers give a `layers / 8` collision box; a pile
  rests only on a solid top or a full pile, breaks otherwise, and falls with
  its block-entity state. Firestarters and torches ignite it with the
  ground-storage timing; a burning pile drops nothing when broken, ignores
  plain right-clicks, gives heat strength 10, is extinguished beside
  `smothersFire` blocks or liquids and runs the 10 s burning tick (neighbour
  ignition, one item per two hours, coke conversion after 12 hours inside a
  `TestCokable` oven with heat strength 0). A burning pile costs 10000 to
  path through for land creatures and humanoids, and `OnEntityCollide`
  burns touching creatures and players for 1 fire damage at most once a
  second (`lastCoalBurnTick`) with a 12.5% ignite roll (players catch fire;
  creatures have no fire state). The same server-side collide/inside
  dispatch (`ai::collide`, fed by the creature physics tick and a 30 Hz
  remote-player sweep from the last to the received position) covers hot
  tool and ingot molds, burning forges and `BlockDamageOnTouch` spikes and
  cacti (impact damage and the sprint-into roll). After every player
  interaction and merge, `TriggerPileChanged` rolls `layers - 4` (against
  open space, a lower neighbouring pile or a lower pile column) out of four
  per side and `TryPartialCollapse` sheds two items as a falling pile
  (`DoRemoveBlock = false`, may fall sideways) carrying the block-entity
  state; it lands as a new pile, merges into a pile it hits
  (`CanAcceptFallOnto`/`MergeWith`, overflow constructs a two-item pile
  above) or drops its items. Not ported: the server-side lift of a player
  standing inside a growing pile (the client resolves that itself), and a
  falling pile's block-entity tree is neither sent to clients nor saved
  with the entity.
- **Cooking/firepits/ovens/barrels** — firepit fuel, temperature, item heating,
  direct open-fire smelting (meat and similar), cooking-pot cooking (four
  cooking slots, lowest-slot temperature, `GetMeltingDuration`, `CooksInto`,
  cooked/dirtied pot variants and `BlockCookedContainer.SetContents`),
  barrel sealing and timed recipes with vanilla quantity/litre multipliers and
  leftover consumed ingredients, staged oven baking, crucible
  alloy/single-metal smelting and tool/ingot mold casting are implemented.
  Ignition switches the firepit block to the vanilla `lit`/`extinct`/`cold`
  variants, and an empty firepit at temperature uses the vanilla quarter fuel
  rate. Both the firestarter and held lit torches (`CanIgnite` block behavior)
  ignite a fuelled firepit after the vanilla three-second held use; as in
  `ItemFirestarter.OnHeldInteractStop`, a firestarter release only succeeds
  on a 25% `world.Rand` roll (torches always succeed).
  Combustible `burnDuration`/`meltingDuration` values are decoded from the
  game's ×64 fixed-point wire values back to seconds, so food and metal
  smelting use the vanilla durations.
- **Food simulation** — hunger/saturation/nutrition categories, exact
  `BlockMeal.GetContentNutritionProperties` scaling, `saturationLossDelay`,
  health/intoxication/psychedelic effects, `eatenStack` returns, food poisoning,
  raw/cooked meat, bread, pies, meals in bowls/crocks/cooked pots, liquid
  nutrition (`nutritionPropsPerLitre` and `WhenInMeal`), drinking from
  `canDrinkFrom` containers, and perishable spoilage are implemented.
  Plain-food health changes use the item's
  `eatHealthEffectDurationSec`/`eatHealthEffectTicks` DoT attributes; meals
  apply their summed health immediately like `BlockMeal.Consume`. Cheese
  includes curdled milk, cottage cheese, linen curd bundles (stick, squeeze,
  salt, raw-cheese pickup), salted/waxed raw-cheese ripening on shelves into
  cheddar, cheese-block slicing and waxed-cheese conversion. Ripening in a
  room with at least one exit and sunlight below 2 produces blue cheese,
  matching `ItemCheese.OnTransitionNow`.
- **Item temperature/smelting/casting** — item temperature attributes cool
  over game time, firepits heat/smelt items, anvil work enforces the workable
  temperature, fired crucibles alloy/smelt metal loads, and tool/ingot molds
  accept poured metal. Mold fill uses the vanilla 2-units-per-step cadence and
  hardening uses the vanilla 0.3x melting-point threshold.
- **Armor/equipment stats** — implemented from
  `ModSystemWearableStats.handleDamaged`: one hit rolls head/body/legs armor,
  applies `flatDamageReduction` and `relativeProtection` with the vanilla
  per-tier losses and `highDamageTierResistant` halving, then wears that piece
  with the `armorDurabilityLoss` stat. Melee and projectile hits carry their
  item/projectile damage tier. Clothing uses `condition` with the vanilla
  `min(maxWarmth, condition * 2 * maxWarmth)` warmth formula, movement wear
  (`hours/1296`), rain/head protection, and the full wearable `statModifiers`
  blend (`walkspeed`, `hungerrate`, `healingeffectivness`,
  `rangedWeaponsAcc/Speed`, `canEat`) including broken-piece rules.
- **Shields** — passive and sneak-active shield protection is implemented for
  melee attacks (and projectiles when the attacker position is known). It
  uses the vanilla `shield.protectionChance` active/passive values, the
  60-degree front arc, `damageAbsorption`/`damageAbsorptionByType`, per-hit
  shield durability and the offhand/active hand slots. The vanilla
  `shieldBlockL/R` entity animation packet, the type-resolved light/heavy
  block sound and the damage-log chat notification are sent. The vertical
  attack-angle case is matched from the source position and player pitch.
- **Full item-use behaviors** — food, tools, querns, containers and wearable
  equipment work. `HealingItem` bandages/poultices apply their configured
  health as a vanilla damage-over-time effect split over
  `ticks`/`effectdurationsec` after `applicationtimesec` (adjusted by
  `healingeffectivness`), consume one item, play the vanilla applied sound,
  and Ctrl+right-click another player or animal in range to heal it instead of
  the user. Can-revive items revive a dead player and the client receives the
  vanilla revive entity packet, attributes and `futureHealth`/DoT bytes.
  Right-clicking a wearable flips it into its `clothesCategory` character slot
  (shift bypasses), initializes looted clothing condition and refreshes the
  blended stats. Editable books and paper are implemented through the
  `editablebook` channel (22): opening with a writing tool in the off hand,
  saving/signing text and title with the vanilla length caps, and transcribing
  a signed book onto parchment with the author/transcriber attributes.
- **Tool wear** — applied on block breaking, melee hits, bow shots and sling
  shots; the bow/sling lose one durability per release. Thrown spears are
  consumed and become recoverable projectiles, matching `ItemSpear`. Melee
  wear is gated by the item's `damagedBy` list (`Attacking`).
- **Projectiles** — arrows, spears, sling stones and hand-thrown items run
  vanilla `EntityBehaviorPassivePhysics` at 1/30 s (vanilla motion units,
  drag/gravity factors, `CollisionTester`, buoyancy and flowing-water push),
  the `EntityProjectile` / `EntityThrownStone` / `EntityThrownItem` impact
  rules, vanilla spawn offsets and per-entity position ticks. Stuck
  projectiles stay as collectible entities. Aim dispersion follows
  `EntityBehaviorAimingAccuracy` (draw ramp, moving/sprint penalties).
  Hits follow `Entity.ReceiveDamage` on creatures and players
  (`onHurt`/`onHurtCounter`, `kbdir` knockback from the projectile with
  `Weight * |motion| * 10` or `YDirKnockbackDiv = 3` for thrown stones, 500 ms
  creature `invulnerable`). Throw/release, impact, thud and hit-confirm
  sounds and `StackCubeParticles` debris match vanilla. Players get the same
  500 ms `invulnerable` activity after a hit above 0.05 (bypassed by
  `IgnoreInvFrames` sources: thrown stones, fall damage and AI melee/ranged
  attacks by default) and collect no items while it runs; the spear strike
  sound uses the thrower's `voicepitch` modifier.
- **Prospecting pick** — density and node-search modes are implemented from
  `ItemProspectingPick`, `ProPickWorkSpace` and the disc/child deposit
  generators. Density mode uses the three-sample spread rule (minimum 3-block
  contribution, 20-block reset), reads the saved `MapRegion.OreMaps` with the
  vanilla `GetUnpaddedColorLerped` sampling and prints the vanilla
  `Found {n} traces` chat with handbook links and ‰ values. Node search walks
  the configured `propickNodeSearchRadius` cube and reports trace/small/medium/
  large/very-large/huge amounts. Ore/stone blocks broken with the pick drop
  nothing, durability costs are 1/2 for density/node mode, and readings are
  sent as the `ores` worldmap layer and persisted in the native
  `oreMapMarkers-<uid>` StoreData key (ProtoBuf.NET `List<PropickReading>`,
  byte-verified against the shipped assembly). The density column is
  `ProPickWorkSpace.GetRockColumn`: default rock up to the saved
  `WorldGenTerrainHeightMap`, `GenRockStrataNew.genBlockColumn` with the
  region's saved geologic-province and rock-strata maps, then
  `GenDeposits.GeneratePartial(.., 0, 0)` for the own chunk only. The propick
  generator's `chunkRand` is never position-seeded on this path, so its state
  carries across readings exactly as in vanilla. Caves, soil and player edits
  never appear in the reading.
- **Health regeneration/fall/environmental damage** — regeneration follows
  `EntityBehaviorHealth.ApplyRegenAndHunger`: `0.000333333 * playerHealthRegenSpeed`
  per game-second, scaled by `saturation / (maxSaturation * 0.75)` and consuming
  75 saturation per health point. Hunger follows the vanilla 10-second cycle
  with sprint, idle and cold `resistcold` modifiers; intoxication and
  psychedelic decay at 0.005/s. Body temperature uses the vanilla wind, sprint
  and wetness terms, rain-map exposure and ten-second frostbite check. Fall
  damage uses the vanilla `EntityBehaviorHealth.OnFallToGround`
  threshold/motion-loss formula and tracks fast falls via the server position
  version instead of treating every large Y drop as a teleport. Underwater
  breathing follows `EntityBehaviorBreathe`: `lungCapacity` oxygen, an eye
  check against liquid surfaces and `asphyxiating` block collision boxes,
  1000/s drain, 10000/s regeneration and a 0.5 hp suffocation hit every 0.75 s
  through the watched `oxygen` tree the client HUD reads. Mob fire/lava damage
  is implemented. Players standing in
  lava ignite, non-lava liquids or the vanilla 12-second timeout extinguish
  them, and burning players take 0.5 damage per second through the watched
  `onFire` attribute used by the client flame overlay.
- **Sleep/beds** — right-clicking a bed head sets the respawn point and
  `/sleep` skips night to morning. Vanilla sleep voting and bed occupation are
  not modelled.

## Players and game rules

- **Creative/spectator temporal stability** — creative and spectator players
  are held at 100% stability, receive empty rift lists so the client-side rift
  renderer cannot drain them, do not spawn rifts and receive an inactive
  temporal-storm payload with no storm chat notices or storm mobs. Rift
  weather and the storm schedule still run server-wide.
- **Hunger/body temperature/wetness/temporal stability** — implemented with
  the vanilla 4-octave 3D simplex stability noise sampled at one eightieth of
  the world coordinate; and
  persisted; see the approximations section below.
- **Land claiming** — implemented with `/land` and the vanilla
  `allowLandClaiming` world-config option. Claim permissions protect block
  building/breaking and container/station use; per-player and per-group grants
  (`grant`/`revoke`, `grantgroup`/`revokegroup`) use the vanilla access flags
  and serialize group permissions in the save/map packet. Reinforcement and
  locks are not.
- **Character classes** — implemented with traits, gear, and class recipes;
  `extraTraits` are not granted by any command.
- **Waypoints** — implemented through `/waypoint` (`deathwp`, `add`, `addp`,
  `addat`, `addati`, `modify`, `remove`, `list`) and `/tpwp`. The vanilla
  `playerMapMarkers_v2` StoreData payload is byte-compatible ProtoBuf.NET
  `List<Waypoint>`, legacy `playerMapMarkers` JSON is migrated, and the
  `worldmap` channel sends the `waypoints` layer on join/map open/view
  changes. Death markers, per-player `deathWaypointing` moddata,
  `allowMap` and `allowDeathwaypointing` are implemented. Group-shared
  markers are visible through the existing player-group memberships.
- **Player groups** — implemented through `/group` and `/groupinvite`:
  create, disband/confirm, invite/accept, open join policy, rename, leave,
  kick, op/deop, admin add/remove, list/info and group chat. Groups persist in
  the `.vcdbs` server state; the vanilla `PlayerGroups`/`PlayerGroup` packets populate
  the client's group chat tabs and history.
- **Trading/economy** — the vanilla `EntityTradingHumanoid` buy/sell UI is
  implemented for traders and villagers from the shipped
  `config/tradelists/*` assets (also checked in under `data/tradelists` for a
  source checkout). The 41-slot `InventoryTrader` layout, buying/selling cart
  activation, stock and price `NatFloat` rolls, seven-day restock/wealth
  simulation, currency (`gear-rusty`) asset counting and change, shift-click
  cart moves, flips, close-time cart drops, dialogue `opentrade`,
  `tradingPlayerUID` interaction range and the packet 1000/1001/1212 plus
  packet 1234 inventory sync all mirror 1.22.7. `traderInventory` and
  `lastRefreshTotalDays` are imported from and written back to official
  `.vcdbs` entity blobs. The 1.22.7 auction-house tab
  (`ModSystemAuction`) is implemented too: `auctionHouse` pricing/duration
  config, enter/leave/purchase/retrieve/place, the one-slot staging inventory,
  debt, five-second expiry, list/debt/response custom-channel packets and the
  official `auctionsData` StoreData blob (with save-id remapping) are ported.
  `ItemLocatorMap` treasure trades port `ModSystemStructureLocator`:
  `OnTryTrade` checks for a fresh map-region generated structure within 350
  blocks, and `OnDidTrade` stamps `positionX/Y/Z` and `regionX/Z` on the
  bought map and appends the location to the region's `consumedStrucLocPos`
  moddata, which is saved in the mapregion row. The legacy
  `consumedStructureLocations` index list is honoured. Structures generated
  by the worldgen worker are added to the map region of the chunk that
  generated them and appended to that region's saved row as each tile is
  generated.
- **NPC activities/dialogue** — villager/trader activity schedules, dialogue
  triggers and the trade/auction UI are implemented. `ActivateBlockAction`
  (center-order search, door/trapdoor `opened` args, container lid open/close),
  `MountBlockAction`/`UnmountAction` on beds (seat position, `mountedOn`
  watched tree, `sleep` animation, vanilla unmount placement, unmount on
  cancel), `SetVarAction` and the `Variable`, `Mounted` and `TemporalStorm`
  conditions are ported. `VariablesModSystem` global/group/player variables
  are saved as `dialogueData` and sent on the `variable` channel on join;
  `/debug clearvariables` clears them. Vanilla assets only use entity scope;
  group scope needs a `groupCode` watched attribute that no vanilla entity
  sets (vanilla throws there), so here it reads as unset and writes nothing.
- **Live auth-server validation** — the code path exists but has not been
  validated with a real account.
- **Class change policy** — implemented from `CharacterSystem`: a player who
  already selected a character may only change it with
  `/player <name> allowcharselonce` (or in creative mode); every other live
  `CharacterSelectionPacket` is rejected with the vanilla permission message.
  On join the server grants the vanilla free change: one free selection when
  `allowOneFreeClassChange` is on and no selection is recorded, or a new
  selection once `allowClassChangeAfterMonths` has elapsed since the last
  selection/first join. First-join and last-selection timestamps persist in the
  world state.

## Mobs and AI

- **Vanilla creature engine** — every non-boss creature with `taskai` +
  `controlledphysics` (446 entity types; everything except traders,
  villagers, erel and eidolon) runs a port of the 1.22.7 classes in
  `crates/vs-server/src/ai/`, driven at the vanilla server frame rate
  (33.3 ms): `EntityBehaviorEmotionStates`, `EntityBehaviorTaskAI`
  (`WaypointsTraverser`, then `AiTaskManager` with 8 slots, priorities,
  `PriorityForCancel`, shuffle, cooldowns in ms and in-game hours, emotion /
  generation / light / temperature / day-time-frame preconditions),
  `EntityBehaviorRepulseAgents`, `EntityBehaviorFloatUpWhenStuck`,
  `EntityBehaviorDespawn` and one 1/30 s `EntityBehaviorControlledPhysics`
  tick (wind, on-ground, in-liquid, in-air, gravity, drag and knockback
  modules, `CollisionTester` push-out, step-up, climbing, swimming and
  `OnFallToGround` fall damage). Pathfinding is the vanilla `AStar` /
  `PathNodeSet` with traversal costs, async searches completing on the next
  tick and the vanilla stuck detection.
  Ported tasks: `wander`, `idle`, `lookaround`, `getoutofwater`,
  `fleeentity`, `seekentity`, `meleeattack`, `stayclosetoentity`,
  `followleadholder`, `seekfoodandeat`, `seekblockandlay`, `useinventory`,
  `throwatentity`, `stayinrange`, `turretmode`, `bellalarm`, `cometoowner`,
  the targeting-entity / jealous / guarded variants, the five butterfly
  tasks and the three fish tasks. Vanilla quirks are kept (for example the
  `seekentity` target aliasing that suppresses re-pathing after the first
  synchronous path, and the never-applied `stayclosetoentity` stuck
  cooldown).
  Daylight uses a port of `GameCalendar.GetDayLightStrength` (survival-mod
  solar angles, moon ephemeris and phase brightness, `sunlight.png` colour
  ramp; server `SunsetMod` is 0). Burning firepits/pit kilns and hot molds
  feed `GetTraversalCost`. Async path searches run on an `ai-pathfinding`
  worker thread and the spawner on an `entity-spawner` thread, like
  vanilla's `PathfindingAsync` and `SpawnerOffthread`.
  Sunlight comes from the saved chunk light layers (sky exposure for
  chunks without one), and the spawner uses the saved
  `WorldGenTerrainHeightMap`. One-shot animations end like the
  `ServerAnimator` would: `Stop`/`EaseOut` shape animations are removed after
  one iteration of `QuantityFrames` at 30 fps x speed (timing extracted from
  the client shapes into `data/entity-ai.json`).
  Remaining approximations: blocks edited after load are not relit
  server-side; block-light misses fall back to a nearby-emitter scan while
  the region builds in the background; ray traces use collision boxes for
  selection boxes.
- **Animal behaviors** — official `grow`, `multiply`, `multiplybase`,
  `milkable`, `pettable`, `ropetieable`, `ownable`, `rideable`, `breathe`,
  `deaddecay`, `despawn`, `harvestable` and `rightclickpickup` configurations
  are loaded per variant. Babies grow into their configured adults; females
  become pregnant and give birth to configured offspring; generation is
  inherited and gates ropes/riding; goats and sheep can be milked; right-click
  pickup, petting, rope leading, basic riding and medallion ownership work.
  Chicken egg laying uses `seekblockandlay` with hen boxes or ground nests;
  fertile eggs carry the chick code, generation and herd id, incubate while a
  hen is on the nest and hatch into chicks. Saddles, bridles and other
  `rideableaccessories`/`attachable` wearables can be attached and removed
  (Ctrl/Shift + right-click), riding requires the configured saddle and
  bridle, and untamed animals throw the rider after the configured number of
  saddle breaks. Ropes create a client-simulated cloth rope between the lead
  holder and the animal. Breeding cooldown UI, exact attachment-point
  selection for every wearable and full vanilla cloth constraint/physics are
  still simplified.
- **Real ranged mob attacks** — `throwatentity`, `turretmode` and feather
  attacks spawn actual projectiles with per-task damage and release timing.
- **Boss mechanics** — eidolon damage scaling by nearby survival players,
  thrown-boulder immunity, zero knockback and per-hurt-player drop
  duplication are ported from `EntityEidolon`. `AiTaskEidolonSlam` (boulder
  volley, locust summon below half health, 9-block ground slam, per-player
  drops) and `AiTaskEidolonMeleeAttack` (6-block cleave with half knockback,
  4.25-block reach, no turning) are ported as AI tasks. The eidolon starts
  on the `inactive` idle task (`EntityEidolon.Initialize`), ignores all damage
  while dormant, stays despawn-proof, and wakes when a survival player comes
  within 12 blocks; `/entity starttask|stoptask <id> inactive` can also toggle
  the dormant state. The erel now runs `flywander`, `flycircle`,
  `flycircleifentity`, `flycircletarget`, `flyswoopattack`, `flydiveattack`
  and `firefeathersattack` (all seven flight tasks), uses its 1024-block
  simulation range/always-active flag, applies the nearby-survival-player
  damage divisor and protects its last health point. At 2% health it plays
  the annoyed sound, starts the `defeat` animation, activates `flyleave` and
  resets after 14 in-game days. Tower boss mode gates dive/feather attacks
  and halves their cooldowns inside 70 blocks of the erel's spawn point,
  hides the health bar below spawn height + 70, halves damage outside 100
  blocks and stops attacks beyond 600 blocks; the actual devastation tower
  marker is not available in this save format, so the erel's spawn point is
  used as the tower position when the save has no `devastationarea` story
  location (otherwise `DevaLocationPresent`/`DevaLocationPast` by the erel's
  dimension, as vanilla). Dimension handling is ported: `flycircle` stops
  when its centre leaves the erel's dimension and flies at the dimension's
  height, `flycircleifentity` requires the same dimension,
  `flycircletarget` also searches the other dimension, measures targets
  moved into its own dimension and returns the erel to the present
  (`ChangeDimension(0)` with its teleport particles/sounds and the
  `DimensionSwitchForEntity` packet), `flyswoopattack` computes paths in
  dimension 0 (moving the erel there like vanilla) and refreshes only in
  the target's dimension, and `flydiveattack` tracks only same-dimension
  targets. The swoop/dive time-switch fields are unused in 1.22.7. The eidolon slam sends the vanilla `screenshake` channel
  packet (`ShakeScreen(pos, 1, 16)` falloff, 0.05 cut-off).
- **Mob animation trees** — movement/attack animations come from the active
  AI task (Walk/Canter/Run/attack-withwindup), with metadata speed overrides,
  hurt blending, the death animation and join-time state. Hurt/death sounds
  and vanilla entity-cube decay particles are sent. Idle sounds remain
  client-side, as in vanilla.
- **Mob persistence/saved animals** — live mobs and retained corpses are
  persisted in the `.vcdbs` server state, including generation, pregnancy,
  milk/growth timers, owner, lead/mount state, wearables, mouth/antler
  inventories, oxygen, sleeping/riding state and AI intent, target, emotion,
  active task and activity offset. The same watched attributes are written
  into the vanilla `.vcdbs` entity blobs, and the activity system's
  `lastActivity` goes into the blob's `Entity.Attributes` tree. As in
  vanilla, in-progress activities and the AI's last attacker are not
  persisted (vanilla keeps both in memory only). Alive animals in an official `.vcdbs` are imported on the first
  run; opaque/dead classes are preserved byte-for-byte.
- **Natural spawning** — `ServerSystemEntitySpawner` is ported: 7x7 chunk
  spawn areas per player refreshed every 10 s, per-type spawn states (chance
  roll, `MaxQuantity` with `SpawnCapPlayerScaling` 0.5 and per-type scaling,
  `MaxQuantityByGroup`, per-player area caps), shuffled Y slices, herd-size
  `NatFloat` groups with companions, surface heightmap tries, Y-range,
  climate/forest/shrub matching, inside/solid-ground checks, habitat size,
  `SystemTemporalStability.CanSpawnNearby` light and distance rules, the
  hostile grace period and one herd id per group, at the vanilla 250 ms
  cadence on its own thread. `mob_cap` stays as a hard safety bound.
  `CanSpawnNearby` now reads the player's real temporal stability.
- **Advanced tasks** — follow-lead-holder, stay-close-to-entity, owner follow,
  seek-block-and-lay, ranged/turret tasks, day-time-frame idles, stop-on-hurt,
  herd alarm, guard/jealous target selection, line-of-sight checks,
  `useinventory`, `mouthinventory`/`collectitems` pickup and villager/trader
  activity schedules and dialogue triggers are implemented. Some
  boss-specific scripted task phases are simplified.
- **Line of sight/entity repulsion** — `hasDirectContact` performs the
  vanilla three-height ray test (against collision boxes), and
  `EntityBehaviorRepulseAgents` is ported (touch distances, size ratio,
  on-ground triple push, clamped push vector). `ellipsoidalrepulseagents`
  (sailed boats) is ported as vanilla's `ICustomRepulseBehavior`: the boat's
  yaw-rotated, offset 2D ellipse with its Y band pushes mobs out using
  `-(1 - dist)`, the size ratio / 1.5 and the on-ground ×10 factor. Player
  push from boats stays client-side, as in vanilla.
- **Mob fall damage/drowning/burning/equipment/item collection** — fall
  damage, suffocation/drowning, fire/lava damage, corpse decay, loose-item
  eating, crop eating, `mouthinventory`/`collectitems` pickup and mob
  wearables are implemented. No vanilla creature declares the
  `bodytemperature` behavior (players only), so mobs have no body
  temperature to simulate. A few equipment-specific interactions are not
  ported.
- **Corpse harvesting** — Shift+hold with a knife now uses the vanilla
  `GetKnifeHarvestingSpeed` duration (4 s for a copper knife), generates drops
  into the carcass inventory, damages the knife by 3 and exposes the vanilla
  `harvestableContents-<entityId>` dialog for taking stacks. Move/flip packets
  against that inventory are applied to the carcass and the player inventory
  instead of bouncing the stack back. Emptied, closed
  carcasses decay with cube particles and place the `decayedBlock` (bones)
  in place or on the first replaceable N/E/S/W neighbour; unharvested
  corpses decay without spawning loot. Drops follow `GenerateDrops`:
  harvestable `drops` NatFloat quantities with `RoundRandom`,
  `animalLootDropRate` (unless `isMechanical`), `dropModbyStat`, `tool`,
  `lastDrop`, max-stack splitting and `quantitySlots`, scaled by the
  death-cause multiplier (crushed/fall 0.5, acid 0.25, killed by another
  creature `deathByMultiplier`/0.4). Food drops scale with `animalWeight`,
  which spawns at 0.66–0.86, grows after meals and drops in cold months of
  starvation under `harshWinters`. Harvest time uses `animalHarvestingTime`.

## Persistence and save compatibility

- **Player save store** — when a writable `.vcdbs` exists, the vanilla
  `playerdata` rows are canonical for inventories, characters, game modes,
  move speeds, spawns, join positions and survival. Join positions are
  imported back from `playerdata` on boot. If the vanilla write fails, player
  fallback records are carried inside the official `vsEntityState` moddata
  and are dropped once a later vanilla write succeeds.
- **One save file** — all runtime state now lives in `world/world.vcdbs`.
  Terrain, chunks, block entities, entities, mapchunks, mapregions, gamedata
  and playerdata use their official protobuf/SQLite schemas. Weather is the
  per-map-region `weatherState` moddata; snow and rain use the native
  `ServerMapChunk` fields; rifts, rift weather and temporal storms use
  `SaveGame.StoreData` keys. Server-only runtime snapshots use
  `vsWorldState`/`vsEntityState` StoreData; the earlier proprietary
  `vsserver` table is read once during migration and dropped. Older
  `world.json`, `entities.json` and `snow.bin` sidecars are imported once and
  deleted after a successful write. The source `.vcdbs` is never modified.
- **Generated microblock materials** — schematic microblocks using the
  `meta-blocklayer` material drop unused entries after the layer cuboids are
  replaced or removed. Vanilla keeps the entry, which can crash the 1.22.7
  client in `MeshData.AddColorMapIndex` while tesselating (#5156/#5172).
  This is a client-crash workaround, not a geometry change.
- **Ground items, mobs, projectiles and generic entities** — live mobs, item
  entities, projectiles and supported generic entities are written into the
  vanilla chunk entity lists.
  The same save's server-state blob keeps a fresh mirror for AI state and
  recovery. Mob AI intent/emotion and item claim flags reset; projectiles
  owned by a pre-restart client lose their owner id.
- **Saved entities** — living animals, dropped item entities, projectiles with
  a recoverable stack, boats, boat constructions and elevators are imported
  from the official save's chunk entity lists on the first run (then tracked
  in the `.vcdbs` entity-state blob). Every other entity is retained as an opaque,
  byte-for-byte save blob: dead/corpse entities, falling blocks mid-flight,
  armor stands, mechanical entities, butterflies, unknown classes and
  stack-less thrown items all survive import, client sync and save writes.
  Opaque entities are not simulated until a dedicated manager exists.
- **Block-entity state** — anvils, firepits/stoves, ovens, barrels, containers,
  shelves, crocks, meal/pie/cheese/curd blocks, ground-storage piles,
  pulverizers, helve hammers, molds, signs, doors, knapping surfaces, clay
  forms, farmland, dead crops, pumpkin vines and hen boxes (including eggs and
  incubation state) are simulated and persisted,
  including item/block id translation to the save's own id table. Other block
  entities are forwarded as opaque client data.
- **Map heightmaps and block light** — the runtime rain-height map follows
  vanilla `BlockAccessorBase.UpdateRainHeightMap`: solid/fluid edits raise,
  lower or rescan the affected column using `Block.RainPermeable`, and the
  overrides persist in the `.vcdbs` server state. Snow accumulation columns are reset or
  seeded with the new block's snow level through the vanilla
  `UpdateSnowAccumMap` rule. World-generation terrain height maps remain the
  source save's, as in vanilla; saved light layers of edited chunks are
  rewritten from the server relighting port.
- **Mob AI state** — intent, target, emotion, active task and durable behavior
  state are serialized, along with `lastActivity`. As in vanilla, active
  villager activities and the last attacker are not. Dead corpses and unsupported entity classes are persisted as opaque
  blobs rather than simulated.
- **Offline entity simulation** — matches vanilla: `ServerSystemCalendar`
  resumes from the saved `TotalGameSeconds`, so no game time passes while the
  server is offline and restored mobs/items/projectiles have nothing to catch
  up on.
- **Other dimensions** — the timeswitch past is implemented (see
  "Non-overworld dimensions" above); mini-dimensions are not applicable.
- **Modded assets** — unsupported.

## Networking, scaling and operations

- **UDP custom network channels** — player and entity positions use the
  vanilla UDP datagrams; player entries share the eight-position
  `BulkEntityPosition` batches with non-player entities. `UdpPacket{Id=6}` custom channel messages are
  registered, dispatched and sent in both directions, with the
  `Packet_Client{Id=35}`/`Server{Id=79}` TCP fallback and UDP channel
  advertisement in `NetworkChannels`. Entity animations remain on the TCP
  `EntityAnims` channel because that is what the 1.22.7 client registers.
- **Keepalive, ping and UDP fallback** — the server sends the vanilla one-second `Ping` keepalive, handles `PingReply`, measures round-trip time, broadcasts `PlayerPing` for every connected client every five seconds, disconnects after the vanilla 15 s ping timeout, and switches a silent UDP channel to TCP position packets with `RequestPositionTCP` after 30 s, matching `ServerSystemNotifyPing`.
- **IPv6 dual-stack** — TCP and UDP bind to `[::]` (IPv6 wildcard) with IPv6-only disabled when the configured address is `0.0.0.0`, so IPv4 and IPv6 clients share the same port like vanilla's `IPAddress.IPv6Any`; hosts without IPv6 fall back to IPv4.
- **Admission queue/per-client bandwidth budget** — implemented: `MaxClientsInQueue` queues identified clients with `Packet_QueuePacket` positions, `ClientConnectionTimeout` enforces idle TCP timeouts, `client_bandwidth_bytes_per_sec` applies a per-client outbound token bucket (default unlimited), and `WarnClientsAfterAfkSeconds`/`KickClientsAfterAfkSeconds` provide the vanilla AFK warning and kick timers.
- **Zone actors, cross-zone handoff, multi-node placement** — single process.
- **1k-player/256-visible production validation** — not yet demonstrated at
  production load.
- **Generic non-mob entity spawning** — `/entity spawn` supports boats, boat
  constructions, elevators and falling block entities, including their
  class-specific sync/save payloads, gravity/collision, boat buoyancy,
  falling-block landing with vanilla impact damage, despawn and persistence.
  Selection boxes map to the
  vanilla seats (sailed `LeftSeatAP`/`RightSeatAP`, raft
  `FrontSeatAP`/`BackSeatAP`), both seats can carry a player, and the first
  occupied controllable seat drives. Mounting sends the vanilla `mountedOn`
  and `seatdata` watched attributes, sneak dismounts, a raft with no passengers
  is picked up by Shift + right click into its `ItemBoat` stack, and the saw's
  `EntityDeconstructTool` knocks a boat down into its `deconstructDrops` /
  `deconstructDropsByType`, including any attached accessories. Right-clicking
  `LowerMastAP` cycles the three sail positions. Ctrl + right click on a
  `rideableaccessories` attachment point attaches the held anchor, lantern,
  figurehead, ratlines, storage container, plaque or shield (matching the
  slot's `forCategoryCodes`), updates the `wearablesInv` watched tree so the
  client renders it, and Ctrl + empty hand detaches it. Attached
  `boatseat-*` items register an extra seat at their storage attachment point
  (`attachableseat-*`), and occupying that seat blocks its removal.
  Entity-attached storage containers keep their contents in the item stack and
  drop them on detach/deconstruction. Baskets and chests open in place through
  the `AttachableToEntity` entity packets (`slot << 11 | 1001` opens
  `mountedbaginv-{slot}-{entityId}`, wrapped slot clicks, flips and Shift +
  click inserts edit the stack's `backpack.slots`), crates put (Shift, + Ctrl
  for the whole stack) and take (+ Ctrl for the whole stack) like
  `BlockCrate`, and a non-empty container refuses `OnTryDetach`. While a player is seated the server mirrors vanilla
  `EntityBoat.updateBoatAngleAndMotion`/`SeatsToMotion`: forward/back oar
  strokes (reversed when the oar is pulled backwards), left/right turn,
  `speedMultiplier`, `swimmingOffsetY`, the `requiresPaddlingTool` hand check,
  sail thrust, land nudge restrictions and the client-authoritative mount
  position relay. Holding a `boat-*` item places the matching entity on the
  targeted face. Elevators use the vanilla
  `EntityElevator.updatePosition` speed/ramp, registered control heights,
  `CallElevator`, Up/Down lever stop selection, two `baseseat-*` seats and the
  3x3 `meta-collider` floor at stops; the `isMovingUp`/`isMovingDown` watched
  attributes drive the client's gear animation and travel sound.
  `/dev elevator sen|sbn|list` binds an elevator entity, a control block and
  its network; control block entities are written to the save and adopted on
  chunk load. In-world boat construction is
  server-simulated: `ItemRoller` validates the rotated ground/clearance/water
  site, consumes five rollers and spawns `boatconstruction-sailed-*`; each
  right-click resolves the entity's vanilla stage ingredients (including the
  stored wood wildcard), consumes hotbar stacks, updates `currentStage` /
  `wildcards`, Shift-empty-hand deconstructs back into rollers, and the launch
  stage plays the two-second `launch` animation before spawning
  `boat-sailed-<wood>` at the animated offset (with the vanilla
  `createdByPlayername`/`createdByPlayerUID` attributes) and resetting the
  site. Classes with dedicated item/projectile payloads use their existing
  managers; agent entities use `/spawnmob`.
- **LAN discovery/mod database** — LAN clients discover servers through the existing UDP query answer; `/allowlan` gates non-loopback connections at runtime. There is no mod database (mod support is intentionally unsupported). Command macros are implemented in `crates/vs-server/src/macros.rs` and `servermacros.json`.
- **Chunk force-loading** — `/chunk forceload <x1> <z1> <x2> <z2>` generates every column in the inclusive rectangle and keeps it in the process chunk cache, matching vanilla `LoadChunkColumnFast(KeepLoaded)`.
- **`/weather`** — reports the active region pattern, transition blend, wind,
  event and precipitation; supports `setprecip`, `setprecipa`, `cloudypos`,
  `acp`, `lp`, `t`, `c`, `set`, `setir`, `setw`, `setev` and `stoprain`.
  Weather particles/events are rendered client-side from the state packets.

## Command stubs

All previously registered stubs now have working implementations except the
one below. `/land`, `/sleep`, `/group`, `/groupinvite`, `/macro`,
`/chunk forceload`, `/npc`, `/npcs` and the operational `/wgen` subcommands
are implemented.

- `/moddb` — no mod installation (mod support is intentionally unsupported).

`/npc` and `/npcs` port `NpcControl` for `EntityAnimalBot`/`EntityPlayerBot`
(`playerbot` and the `animalbot-*` entity types): right-click selection, the command list and executing queue
(`tp`, `goto`, `navigate`, `playanim`, `lookat`), looping, `upd`, `remove`,
`setname`, `copyskin`, persistence as `commandQueue`/`loop`/`currentCommand`,
playerbot spawn gear, held-item idle animations and the creative sneak-click
inventory clear. `/npcs startallrandom` starts every bot immediately instead
of after vanilla's random 0–200 ms callback delay.

## Approximations in implemented systems

- **Weather** — a region weather simulation now reproduces pattern, wind and
  weather-event selection with the vanilla LCG and sends `WeatherState`,
  weather-pattern assets, config, cloud-height and lightning-flash packets on
  channel 5. Precipitation drives wetness and windmills. Snow accumulation uses
  the vanilla hourly region snapshots and per-chunk accumulators; the
  per-chunk depths persist in the `.vcdbs` snow accumulator blob, while the
  hourly snapshot ring itself is rebuilt for the offline gap after a restart.
  Region weather state, RNG seeds and transition progress persist in the
  `.vcdbs` server state.
- **Prospecting chat group** — `ChatLine.Groupid` is encoded as a uint32
  (5-byte varint for negative info/damage-log groups), matching Cito's
  `WriteUInt32`/`ReadUInt32` pair.
- **Heat sources** — `IHeatSource` is resolved like `Block.GetInterface`:
  the `HeatSource` behavior's `heatStrength` (fire 10, lava 12, ember 6,
  boiling water 3), delegating to the block entity when the block has one,
  then firepit (10 burning / 0.25 smoldering), oven, forge, bloomery and pit
  kiln strengths, and 10 for burning ground-storage piles and for burning
  coal piles outside a coke oven.
- **Temporal storms** — local stability uses the exact vanilla stability
  noise, the vanilla `velocity / 200` / `velocity / 800` drain/regain rates
  and the vanilla storm subtraction when a storm is active. The storm
  schedule is ported from `SystemTemporalStability.onTempStormTick`: the
  persisted `temporalStormData` moddata is decoded from the save, resumed,
  advanced every two seconds, written back on save, and sent to clients on the
  `temporalstability` channel with the vanilla approaching/imminent/waning
  chat notices. An active storm now ends on its own `stormActiveTotalDays`
  even when the next storm is already scheduled. During a storm the `trySpawnMobs`/`trySpawnForPlayer` flow is
  ported: per-group population caps, variant/rare spawn rolls, the 45-block
  mob census, surface placement, heavy-storm bosses, daylight-flee immunity
  and storm-end despawn. Temporal rifts now follow the vanilla
  `riftweather.json` activity patterns, the 2 s/3 s ticks, per-player caps,
  terrain/block-light/liquid placement checks, lifetime and despawn rules,
  the `rifts` (19) and `riftWeather` (20) channels and the nearby-rift
  stability drain; rifts persist in the `.vcdbs` server state. `/dweather [reset]` reports
  or resets the pattern. The pattern's drifter spawn-cap multiplier, rift
  lightning/glitch visuals and block-light misses before the light map is
  built are still approximations.
- **Food/cooking** — shelves and display cases now use vanilla per-transition
  rates: Perish 1, Ripen from the room/climate/sunlight `GetPerishRate`
  formula, and Dry/Melt 2 in enclosed rooms or 0.5 in open rooms. Room
  skylight/exits and cooling walls are rebuilt from the block scan, including
  the vanilla `GetRetention` overrides for farmland, glass panes, open/closed
  doors, airtight trapdoors, chiseled microblocks and coverable axle walls.
  Raw-cheese shelf presentation follows the generic shelf inventory. `canDrinkFrom` is honoured
  but no base-game survival liquid container sets it in 1.22.7 assets.
