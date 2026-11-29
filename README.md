# Rusty Story

Rusty Story is a from-scratch, protocol-compatible Vintage Story 1.22.7 server
written in Rust. It is built from a reverse-engineered protocol specification
and validated against the official game client, server and save format.

The workspace crates and built binary keep their historical `vs-*` names
(`vs-server`, `vs-worldgen`, ...); "Rusty Story" is the project name.

## Status

Phase 0 is complete:

* [x] Decompiled all five shipped assemblies with ILSpy 11.2
* [x] Extracted the exact 1.22.7 protobuf schema from metadata
* [x] Generated packet id tables and a machine-readable schema
* [x] Recovered TCP framing, compression, limits and auth flow
* [x] Captured a real handshake + full join and validated the schema against them
* [x] Documented the join state machine and asset model

Phase 1 is implemented:

* [x] Rust workspace: `vs-proto`, `vs-wire`, `vs-server`
* [x] Big-endian framing, zstd, protobuf codec
* [x] Login token, identification, ServerReady
* [x] RequestJoin, world-load sequence, ClientLoaded, ClientPlaying
* [x] Optional fixture asset/world replay for real-client testing
* [x] End-to-end capture validation with zero unknown fields

See [docs/phase1.md](docs/phase1.md).

Phase 2 has started:

* [x] `vs-assets` crate and `vsxtool`
* [x] Asset id/code registry from the official `ServerAssets` frame
* [x] Standalone `data/serverassets.frame` and `--assets-frame`
* [x] 14 KB minimal flat-world asset frame (`tools/assets/build_minimal_assets.py`)
* [ ] Vanilla JSON asset loader and real `ServerAssets` generation
* [ ] Game-compatible negative-`int32` encoder

See [docs/phase2.md](docs/phase2.md).

Phase 3 has started:

* [x] Experimental flat-world chunk generator (`--flat-world`)
* [x] Game-compatible block palette + bit-packed zstd layer
* [x] Full-sunlight empty chunks and surface light approximation
* [x] Generated flat MapChunks with 32x32 heightmaps
* [x] Generated placeholder MapRegions with official map dimensions
* [x] TCP position fallback and chunk streaming on chunk crossings
* [x] Chunk de-duplication and unload packets for streamed chunks
* [x] Basic chat echo over TCP
* [x] Dedicated writer task with 10-second server pings
* [x] Server-side capture validation
* [x] Real climate/forest/landform MapRegion data from official saves
* [ ] Real-client rendering check of the flat world

See [docs/phase3.md](docs/phase3.md).

Phase 4 has started:

* [x] Shared world state and per-connection player entities
* [x] Block breaking and placing with `SetBlock` broadcasts
* [x] Survival mode by default with a crafting/gathering starting kit
* [x] Block drops into the player inventory
* [x] Placement consumes blocks in survival mode
* [x] Simple tool durability on block breaking
* [x] Persistent hotbar, backpack, character, mouse and crafting-grid slots
* [x] Clayforming from the 88 vanilla `clayformingrecipes`, with persisted
  16x16x16 voxel forms, recipe selection and clay replenishment
* [x] Anvil smithing from the 290 vanilla `smithingrecipes`, including work
  items, voxel hits/upsets/splits, recipe selection, rotation and completion
* [x] Firepit fuel, heating, open-fire smelting and cooking-pot recipes; timed
  barrel recipes, sealing and liquid outputs
* [x] 1:1 vanilla grid crafting from the 12,995 ServerAssets recipes:
  vanilla fast-search order, shaped/shapeless rules, tags, exact attribute
  subsets, tools/durability and breaking, returned stacks, attribute
  copy/merge, average durability, slab mode, nugget counts, armor repair,
  fishing bait, quenchable buffs, liquid-container contents, pie slicing,
  chiseled-block combining, food-freshness carry-over and shift crafting
* [x] Creative inventory parsing and server-side hotbar tracking
* [x] Every block in the creative menu can be selected and placed
* [x] Block edit persistence in the writable `.vcdbs`
* [x] Background world simulation: random crop/sapling/leaf/fire ticks,
  finite water/lava spreading/receding, falling sand/gravel/snow,
  snow/ice melt, seasonal snow accumulation, torch burnout, farmland moisture
  and rain
* [x] Server-side chests, crates, bookshelves and tool racks with open/close,
  slot moves, shift transfers, drops and persistence; official-save container
  inventories are adopted without modifying the save
* [x] Mining-tier/tool gating, log/stairs/beam placement orientation and
  chunk decor breaking/drops
* [x] Cattail/papyrus/tule/sedge harvesting: knife/sickle/scythe leaves the
  harvested root block, roots drop separately, and harvested reeds regrow
* [x] Vanilla-shaped land claims with `/land`, claim protection, permissions,
  persistence and the `allowLandClaiming` world-config switch
* [x] Sign text/pigment editing and persistence through the vanilla sign
  block-entity packets
* [x] Vanilla-formula mechanical networks, pulverizer/helve-hammer timing,
  oriented gear ratios and brakes, plus crucible alloy smelting and
  tool/ingot mold fill/hardening and casting
* [x] Vanilla item pickup cadence/range and player-drop delay; thrown stones,
  slings, arrows and spears use the vanilla projectile speeds/gravity and
  spawn visible recoverable projectile entities
* [x] Oven baking stages, perishable spoilage, armor mitigation, melee tool
  wear, fall/drowning damage, bed spawns and `/sleep`, and manual quern
  grinding
* [x] Live mob, ground-item, projectile and knapping-surface persistence in
  the writable `.vcdbs` server state, restored on startup
* [x] Player spawn, position, held-item and despawn sync
* [x] Broadcast chat and join/leave notices
* [x] Ticking calendar broadcast to clients
* [x] Autosave, Ctrl-C/SIGTERM save
* [x] Health, melee and projectile damage, death, gear drops and respawn
* [x] Ground item entities with gravity, merging and pickup
* [x] Character skin selection, persistence and equipment sync
* [x] Entity attributes/tags and walk/idle animation controls
* [x] Official Vintage Story save (`.vcdbs`) terrain loading
* [x] Official MapChunk/MapRegion, decor and block-entity streaming
* [x] Official player data import (inventory, spawn, game mode, move speed)
* [x] Flat-world and official-save server-side player collision
* [x] UDP movement handshake/input with TCP fallback
* [x] Hunger, nutrition, body temperature, wetness, temporal stability,
  character classes and food consumption
* [x] Saved entity (animal/dropped-item) loading from official saves
* [ ] Collision for captured/replay chunks and richer block behavior

See [docs/phase4.md](docs/phase4.md).

Phase 5 scalability work is in progress:

* [x] Bounded per-connection outbound queues with snapshot coalescing
* [x] Shared encoded/compressed broadcast frames (`Arc<[u8]>`)
* [x] Spatial interest management with a 256-player visible cap
* [x] Observer-sharded snapshot workers, one batched TCP bulk-position frame
* [x] Chunk cache, missing-chunk-only generation, batch frame reuse
* [x] Chunk-indexed block edits and off-thread autosave
* [x] Event-driven global player roster for the player list
* [x] Optional CPU pinning with NUMA topology logging
* [x] Synthetic `vs-load` protocol load harness
* [x] UDP movement transport with token handshake and TCP fallback
* [ ] Official-client validation of dynamic spawn/despawn and 256 visible players
* [ ] Zone actors for mobs/entities and cross-zone handoff
* [ ] Production admission control

See [docs/scalability.md](docs/scalability.md).

## Layout

```
crates/vs-proto/       generated protobuf messages
crates/vs-wire/        TCP framing + zstd
crates/vs-assets/      asset registry and vsxtool
crates/vs-server/      the Rusty Story server
docs/protocol/         protocol specification (start here)
docs/phase1.md         Phase 1 status and limitations
docs/phase2.md         Phase 2 asset-registry status
docs/phase3.md         Phase 3 flat-world chunk experiment
docs/phase4.md         survival/inventory/crafting behavior
docs/scalability.md    interest management, snapshot workers and load testing
docs/server-config.md  serverconfig.json keys and precedence
docs/server-commands.md chat and terminal command reference
docs/missing-features.md   per-feature missing/compatibility comments
docs/benchmarking.md   Rust vs vanilla performance benchmark
docs/connect-official-client.md  official-client connection recipe
fixtures/              captured packet sessions
tools/schema-gen/      regenerate the schema from VintagestoryLib.dll
tools/probe/           capture/validate handshakes
reference/             decompiled tree + artifact hashes (decompiled/ is local)
extracted/             unpacked server tarball (local, gitignored)
```

## Quick start

Read [docs/protocol/README.md](docs/protocol/README.md), then:

```bash
# One-time local asset extraction. The generated frame is not committed.
make assets

./RUN.sh          # auto: your .vcdbs if present, else the replay capture
./RUN.sh flat     # generated flat world, radius 2
./RUN.sh flat 3   # generated flat world, radius 3
./RUN.sh official /saves/MyWorld.vcdbs   # official save
./LOADTEST.sh attach   # put 300 synthetic players on the running server
./BENCHMARK.sh --clients 200 --duration 120  # Rust vs vanilla CSV summary
```

To load a real official save, put `world.vcdbs` in `world/` (or make it the
only `.vcdbs` in `Saves/` or the working directory) or set `"save_file"` in
`serverconfig.json`:

```bash
VS_SAVE_FILE=/saves/MyWorld.vcdbs ./target/release/vs-server
# or edit serverconfig.json: "save_file": "/saves/MyWorld.vcdbs"
```

The source `.vcdbs` is never modified. On first use the server creates a
writable copy at `world/world.vcdbs`; terrain, chunks, entities, player rows
and server-only state are all written back into that same file. There are no
`world.json`, `entities.json` or `snow.bin` sidecars: legacy files from older
builds are imported once and deleted after a successful save. `chunk_radius`
(default 4) controls how many chunks are streamed around each player.

If the writable world directory already contains state for a player, that
state wins over a newly supplied source save. For a clean import (especially
if `world/` has flat-world test edits), use a separate directory:

```bash
VS_WORLD_DIR=world-official ./RUN.sh official
```

Builds before the block-id remap fix stored official inventory item ids
untranslated. When upgrading an existing official-world `world_dir`, start it
with a fresh directory so player inventories are imported again with the
corrected ids. This does not affect the flat-world `world/` directory.

Server settings are read from [`serverconfig.json`](serverconfig.json) by
default; command-line flags and environment variables override it. The loader
accepts the official PascalCase vanilla `serverconfig.json` schema as well as
the lower-case Rust keys, so an existing vanilla config can be used directly.
See [docs/server-config.md](docs/server-config.md) and
[docs/missing-features.md](docs/missing-features.md) for the key mapping and
every accepted-but-unimplemented key. Use
`./target/release/vs-server --config other.json` for a different file.

`RUN.sh` builds the release binary if needed, checks the fixture and full
asset frame, writes `server.log`, and forwards Ctrl-C to the server.
Use `RUST_LOG=debug ./RUN.sh replay` for detailed packet logs.
See [docs/scalability.md](docs/scalability.md) for load-test options.

The server prints a compact `metrics:` line every 5 seconds with connected
players, CPU, memory, network rates, snapshot throughput and queue pressure.
It also reports `udp=` connected datagram clients, `items=` live ground items,
and cumulative `hits=`, `deaths=` and `picks=` counters.

Every chat line starting with `/` is a command. When the server runs in a
terminal, stdin is also an interactive command console with a `vs>` prompt and
full privileges. See [docs/server-commands.md](docs/server-commands.md) for
the complete command reference, roles and privileges.

Set `VS_STATS_INTERVAL=0` to disable it, or use a different interval in
seconds. Per-client and chunk-streaming logs are `DEBUG`; use
`RUST_LOG=vs_server=debug` to see them.

The metrics line includes `fds=open/soft-limit`. For 1,000 clients, raise the
file descriptor limit if your shell defaults to 1024:

```bash
ulimit -n 65536
```

`RUN.sh` and `LOADTEST.sh` raise it automatically up to the hard limit.

## Gameplay

The server starts in **survival** mode with a starting kit (copper tools,
logs, planks, sticks, food, torches, stone and an equipped backpack with
contents). Basic features:

* break blocks to spawn their vanilla drops as ground item entities, then
  collect them within two blocks (set `"item_drops": false` to add drops
  directly to the inventory instead)
* placing blocks consumes them; block breaking wears tools
* full player inventory persistence (hotbar, four bag equipment slots, bag
  contents, character, mouse, crafting grid) in the writable `.vcdbs`
* working backpacks: equip a bag, move items into its content slots, and
  shift-click to/from bag contents; contents travel with the bag
* 3x3 grid crafting using the vanilla `gridrecipes` registry
* other players are spawned and despawned by visibility, moved at 30 Hz in
  batched snapshots and capped at 256 visible players per client
* the player list is global: every online player is replayed to a joining
  client, and role, game-mode, move-speed, spawn and privilege changes are
  broadcast to all clients
* health, melee/arrow combat, death drops and respawn; the character selection
  dialog controls skin/voice and is persisted per player UID
* right-click picks up loose sticks, stones, flints, ores and boulders and
  removes the block, matching the survival `RightClickPickup` behavior. The
  picked stack is placed in a free slot other than the active hand so you can
  keep collecting different loose items
* flint and knappable stone knapping: shift-right-click a block with flint to
  place a knapping surface, select a recipe and chip the 16x16 work item
* mined block drops spawn as individual vanilla-style item entities at the
  block center and can be collected immediately
* thrown spears consume one spear, fly as server-authoritative projectiles,
  deal their item damage and drop the spear where they land
* hunger and five nutrition categories, body temperature, wetness and
  temporal stability with vanilla-style watched attributes, health penalties,
  regeneration, freezing/starvation/temporal damage and persistence
* the six vanilla character classes and 26 traits: class gear is equipped,
  trait stats such as walk speed, max health, hunger rate and melee/ranged
  damage are applied, class-exclusive recipes respect their trait, and the
  selection persists across restarts
* food eating consumes the held item and applies saturation, nutrition,
  health, intoxication and psychedelic effects
* living mobs: 519 vanilla entity variants are loadable from
  `data/entity-ai.json`, including animals, drifters, locusts, shivers, bells,
  bowtorn, traders and villagers. Natural spawning, chase/flee/attack/idle/
  wander/follow/get-out-of-water/fish/butterfly AI, player and mob damage,
  death, loot drops and despawn timers are server-authoritative. Use
  `/spawnmob <code> [count]`, `/moblist [filter]` and `/clearmobs [radius]`.
  Regenerate the catalog with `tools/gen_entity_ai.sh` after changing the
  extracted client entity JSON.
* UDP movement input (same port as TCP) with automatic TCP fallback after
  10 seconds without a UDP handshake
* every 1.22.7 client dispatch id is handled, including mode requests, move
  keys, tool modes, block damage and runtime settings
* chat is broadcast to everyone
* the day/night calendar advances and is sent to clients every second
* `/block <code-or-id>` puts any block from the asset registry in your inventory
* a full chat/terminal command surface with roles and privileges: `/help`,
  `/give`, `/tp`, `/gamemode`, `/time`, `/kick`, `/ban`, `/whitelist`, `/op`,
  `/role`, `/player`, `/spawnmob`, `/moblist`, `/clearmobs`, `/survival`,
  `/class`, `/save`, `/stop` and more — see
  [docs/server-commands.md](docs/server-commands.md)

```bash
./RUN.sh flat                 # survival flat world with persistence
VS_GAME_MODE=creative ./RUN.sh flat
VS_WORLD_DIR=my-world ./RUN.sh flat
```

Official saves load terrain chunks in the real 32x32x32 layer format, decode
the block layer for collision, and stream the saved MapChunks/MapRegions,
decorations and block entities. The save's `BlockIDs`/`ItemIDs` tables are used
to translate its runtime ids to this server's `ServerAssets` ids, so worlds
created with a different asset load order render correctly. Player inventories,
bed spawns, last logout positions, character skin/class/voice, hunger, body
temperature, wetness, temporal stability, current health, game modes and move
speeds are imported for UIDs the Rust world has not seen yet. Hunger, body
temperature, wetness and temporal stability are persisted per player in the
writable `.vcdbs`. Live mobs (including retained corpses), ground items,
projectiles, knapping surfaces, player positions and the full survival state
are persisted in the same save's server-state table and restored on startup;
current health is restored after the class and nutrition maximum-health
calculation. On the first run against an official `.vcdbs`, living animals and
dropped item entities are imported from the save's chunk entity lists;
non-AI variants, armor stands and stale entities without health data are
skipped. Living mobs are also spawned
naturally or created with `/spawnmob`.
Chiseled/microblock block entities are forwarded to the client but not
simulated on the server.

Players now spawn on the flat-world surface with server-side collision. Every
block uses its actual collision boxes from the game assets, including slabs,
stairs, fences, chests and trapdoors; dropped items rest on those surfaces and
arrows stop against them. Doors, trapdoors and fence gates open and close with
right-click. Legacy two-block doors stay in sync on both halves, and newer
block-entity doors (sleek doors and large gates) get their full multiblock
footprint plus per-door facing/opened state, so the upper cells collide while
closed and can be clicked to open. The first join opens the character
creation dialog; afterwards the selected skin, class and voice settings are
restored before the client loads its own player data, so the dialog is skipped
on reconnects. They are persisted in the writable `.vcdbs` and sent to other
players. Block drops appear as ground item
entities and are collected within two blocks. Bows fire server-authoritative
arrows. UDP movement is enabled by default; set `VS_UDP=0` (or
`"udp": false`) to force TCP.

For UDP load testing:

```bash
./RUN.sh flat
target/release/vs-load --clients 200 --spread 60 --duration 20 --udp --count-entities
target/release/vs-load --clients 50 --spread 12 --duration 10 --udp --attack --join-concurrency 1
```

Bots decode the server's map-chunk heightmaps and walk on the actual surface
with a random wander (`--wander`). They also break and place random surface
blocks; use `--edit-rate` (`0` disables) and `--edit-radius` to tune that.

See [docs/phase4.md](docs/phase4.md) for details and current limits.

For the full end-to-end status see [docs/phase1.md](docs/phase1.md).
For the official-client recipe see
[docs/connect-official-client.md](docs/connect-official-client.md).

Verify the checked-in schema against the shipped assembly:

```bash
python3 -m venv .venv
. .venv/bin/activate
pip install -r tools/schema-gen/requirements.txt

.venv/bin/python tools/schema-gen/generate_schema.py \
  --dll extracted/VintagestoryLib.dll \
  --proto docs/protocol/vintage_story_1.22.7.proto \
  --ids docs/protocol/packet-ids.md \
  --json docs/protocol/schema-1.22.7.json \
  --check
```

Capture the handshake from a running server:

```bash
.venv/bin/python tools/probe/capture_handshake.py \
  --port 42420 --out fixtures/1.22.7-handshake
```

## Key facts

| Fact | Value |
| --- | --- |
| Transport | TCP, port 42420, no TLS |
| Frame header | 4-byte big-endian int; high bit = zstd-compressed |
| Compression | zstd level -3, threshold 1460 bytes |
| Initial packet limit | 5000 bytes |
| Post-identification limit | 1,000,000 bytes (creative: unlimited) |
| Envelope | protobuf; `Client.Id` tag 1, `Server.Id` tag 90, default 1 |
| Network version | `1.22.6` |
| Game version | `1.22.7` |
| Assets | one `ServerAssets` packet, not files |

## License

Copyright (C) 2026 Rusty Story contributors.

This project is free software: you can redistribute it and/or modify it under
the terms of the GNU General Public License as published by the Free Software
Foundation, version 3 only. It is distributed in the hope that it will be
useful, but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the `LICENSE` file for
the complete terms.

## Legal

Vintage Story is a trademark of Anego Studios. Vintage Story game code, assets,
saves and other third-party content are not licensed under the GPLv3 and are
not distributed by this repository.

`extracted/`, `extracted-client/` and `reference/decompiled/` contain
copyrighted Vintage Story artifacts. They are local interoperability references
and are gitignored, as are `*.vcdbs` saves, `world/` and captured server logs.

Some tracked JSON catalogs (`data/entity-ai.json`,
`data/character-classes.json`, `data/weather-assets.json` and the data under
`crates/vs-worldgen/data/`) are interoperability data derived from the official
game installation. The GPLv3 license applies to the original Rust code,
protocol documentation, schema and tools in this repository, not to those
third-party-derived data files. Regenerate them from a legitimately obtained
Vintage Story installation when required; see `data/README.md` and
`tools/gen_*.sh`.
