# Features and status

Status legend:

* **Implemented** — working and covered by tests or vanilla round-trip validation.
* **Partial** — usable, but compatibility or coverage gaps remain.
* **Missing** — not implemented.

See [missing-features.md](missing-features.md) for detailed limitations and
approximations.

## Protocol and networking

| Feature | Status | Notes |
| --- | --- | --- |
| TCP framing, zstd, protobuf | Implemented | Big-endian framing, compression and negative-int workarounds |
| Official client login and join | Implemented | Token query, identification, RequestJoin, world load and ClientPlaying |
| Official `ServerAssets` registry | Partial | Frame ingestion and `vsxtool` implemented; full asset generation from vanilla JSON is not |
| Chat, server commands and terminal console | Implemented | Broadcast/group chat, stdin-only console, `/macro` server macros and the command surface |
| UDP movement with TCP fallback | Implemented | Token handshake, position batching and fallback after timeout |
| Custom channels | Implemented | Waypoints, world map, prospecting, entity/block-entity and station channels |
| Server browser query | Implemented | Query answers, master-server registration/heartbeat and unregister |
| Mod loading and mod assets | Not planned (vanilla) | Vanilla mods and modded save classes are intentionally unsupported; native Rust server modding is planned ([FAQ](../FAQ.md)) |

## World, assets and persistence

| Feature | Status | Notes |
| --- | --- | --- |
| Official `.vcdbs` loading | Implemented | Terrain, chunks, map data, block entities, players, entities and save metadata |
| Native `.vcdbs` writing | Implemented | Block edits, entities, players, weather, snow, rifts, waypoints and server state |
| Chunk/map/decor streaming | Implemented | Official MapChunks/MapRegions, light, decor and block-entity data |
| Player data import | Implemented | Inventory, spawn, game mode, move speed and survival state |
| Flat-world generation | Implemented | Development/test world with generated chunks and map data |
| Native worldgen | Partial | Terrain, caves, deposits, structures, villages, dungeons and vegetation ported; residual block-patch/story-grass differences remain |
| Worldgen commands (`/wgen`) | Partial | `del`/`delr`/`delrange`/`pregen`/`regen`/`regenk`/`regenc`/`regenrange`, `decopass`/`autogen`/`gt` and `pos` (including `structures`) implemented; `structures list` implemented; bitmap map dumps, `testvillage` and structure spawn are not |
| Server-side lighting | Partial | Saved sunlight and worldgen sunlight are served; dynamic relighting is limited |
| Modded dimensions and world types | Missing | Overworld save format only |
| Save repair and corruption tools | Implemented | Startup repair/analyze scan, corrupt-row deletion, regeneration and SQLite cell-size checks |

## Gameplay

| Feature | Status | Notes |
| --- | --- | --- |
| Block breaking, placing and drops | Implemented | Mining tiers, tool wear, orientation, decor and persistence |
| Inventory and equipment | Implemented | Hotbar, backpack contents, character slots, shift/click/wheel interactions |
| Containers and stations | Implemented | Chests, crates, bookshelves, tool racks, barrels, firepits, ovens, anvils and molds |
| Grid crafting and clayforming | Implemented | Vanilla recipe order, tags, tools, durability, returns and shift crafting |
| Smithing and metalworking | Implemented | Anvil recipes, quench/temper, crucibles, alloys and casting |
| Food, cooking and spoilage | Implemented | Nutrition, meals, pies, crocks, perishables and container rules |
| Survival systems | Implemented | Hunger, body temperature, wetness, temporal stability, classes and traits |
| Land claims and permissions | Implemented | `/land`, protection, groups and persistence |
| Waypoints, map and prospecting | Implemented | Native marker storage, map layers, ore readings and propick node search |
| Mobs, animals and combat | Partial | Vanilla AI, spawning, gear and combat implemented, including the dormant eidolon wake/immunity cycle, eidolon damage scaling, drop duplication, cleave melee and the rock-fall slam with locust summons, and the erel flight/swoop/dive/feather tasks plus annoyed/flyleave and tower-range gating; erel dimension switching and some uncommon actions remain |
| Villagers and trading | Implemented | Local buy/sell GUI, trade lists, stock/price rolls, currency, restock, persistence, dialogue triggers, the auction house and official-save treasure locator maps |
| Mechanical power and vehicles | Implemented | Networks, pulverizers, helve hammers and brakes; boats (raft/sailed, two base seats, oars, sails, pickup, saw deconstruction, item placement, rideable storage/seat/shield accessories), boat construction with the vanilla launch animation, and elevators with the gear/latch sync are implemented |
| Chiseling and microblocks | Partial | Chiseled block entities stream and persist; server-side microblock simulation is limited |
| Beds, sleep and respawn | Implemented | Bed spawn points, `/sleep` and death respawn |
| Multiplayer state sync | Implemented | Positions, held items, animation, attributes, health and equipment |
| Modded gameplay content | Missing | Vanilla 1.22.7 content only |

## Operations and scale

| Feature | Status | Notes |
| --- | --- | --- |
| Metrics and diagnostics | Implemented | Per-tick metrics, `/survival`, `/serverconfig`, save/chunk diagnostics |
| Configuration | Implemented | Lower-case config plus vanilla `serverconfig.json` mapping |
| Autosave and graceful shutdown | Implemented | Periodic saves and SIGINT/SIGTERM save path |
| Load-test harness | Implemented | Synthetic clients, random movement, block edits and UDP mode |
| 1,000 players / 256 visible | Missing | Architecture prepared; production validation not completed |
| 5,000 players / 512 visible | Missing | Requires larger hardware and further zone work |
| Keepalive, ping and UDP fallback | Implemented | 1 s `Ping`, RTT, `PlayerPing` broadcast, 15 s timeout, 30 s UDP-to-TCP fallback |
| IPv6 dual-stack | Implemented | `[::]` TCP/UDP bind with IPv4-mapped clients and IPv4 fallback |
| Admission control and AFK handling | Implemented | Join queue, login flood protection, temporary IP blocks, idle TCP timeout and vanilla AFK warning/kick timers |
| UPnP port mapping | Implemented | IGD discovery, TCP/UDP mappings, 600 s lease renewal and `/upnp` |
| Resource shutdown guards | Implemented | Disk-space startup check, 90%/100% memory warning/soft-stop and error-count soft-stop |
| Custom vanilla roles | Implemented | `Roles` from `serverconfig.json` drive privilege checks, `/role` listing and `DefaultRoleCode` |
| Bed sleeping | Implemented | Bed interaction sets the spawn and sleep flag; all non-spectator sleepers accelerate the calendar to dawn; damage wakes the player (lying animation/client overlay not replicated) |
| Anti-abuse monitor | Implemented | `AntiAbuse` block-break burst detection with ring buffer, timed ban and disconnect (`Basic` range checks remain server-specific) |
| Block audit log | Implemented | `LogBlockBreakPlace` writes `Logs/server-build.log` with vanilla line shape and rotation |
| Master-server advertisement | Implemented | Vanilla register/heartbeat (120 s)/unregister against `MasterserverUrl` |
| Zone actors and cross-zone handoff | Missing | Mobs/entities are not yet split into independent zone simulations |
| Chunk force-loading | Implemented | `/chunk forceload <x1> <z1> <x2> <z2>` generates and pins columns for the process lifetime |
| LAN connection toggle | Implemented | `/allowlan` admits or rejects non-loopback peers at runtime |

## Validation and tooling

| Feature | Status | Notes |
| --- | --- | --- |
| Protocol schema and capture probes | Implemented | ILSpy/schema generation, handshake capture and frame validation |
| Automated tests | Implemented | Rust workspace tests, worldgen references and native save round trips |
| Vanilla worldgen comparison | Implemented | Region maps, terrain and selected chunks compared against 1.22.7 fixtures |
| Official-client visual validation | Partial | Connection and gameplay tested; large-scale and visual parity checks remain |
| Continuous integration | Implemented | GitHub Actions builds and tests the workspace |
