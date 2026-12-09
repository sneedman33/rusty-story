# Rusty Story

Rusty Story is a from-scratch, protocol-compatible Vintage Story 1.22.7 server
written in Rust. It is built from a reverse-engineered protocol specification
and validated against the official game client, server and save format.


## Status

Rusty Story is in active development and already runs the official Vintage
Story 1.22.7 client against official `.vcdbs` saves.

* **Implemented:** protocol/login, native save read/write, chunk and map
  streaming, survival and inventory, crafting, smithing and stations,
  containers, land claims, waypoints and prospecting, trading with the
  auction house and treasure locator maps, mechanical power, boats and
  elevators, chiseled blocks and microblocks, mobs and combat including
  boss phases, dynamic block lighting, the timeswitch past dimension,
  persistence, metrics and load tooling.
* **Partial:** native worldgen edge cases (residual block-patch and
  story-grass differences), some uncommon mob actions, and large-scale
  production validation.
* **Pending:** native Rust server modding, zone-actor scaling and the
  1k/256 and 5k/512 production targets. Vanilla Vintage Story mods are
  intentionally not supported; see [FAQ.md](FAQ.md).

See [docs/features.md](docs/features.md) for the complete feature list and
[docs/missing-features.md](docs/missing-features.md) for compatibility details.
The repository layout and protocol key facts are in
[docs/repository.md](docs/repository.md).

## Community

Join the Rusty Story Discord: <https://discord.gg/sMA225FpX>

## Quick start

Read [docs/protocol/README.md](docs/protocol/README.md), then:

```bash
# One-time local asset extraction. The generated frame is not committed.
make assets

./RUN.sh                  # official: your .vcdbs if present, else a new generated world
./RUN.sh fresh 12345      # new generated world with seed 12345
./RUN.sh fresh random     # new generated world with a server-chosen seed
./RUN.sh flat             # generated flat world, radius 2
./RUN.sh flat 3           # generated flat world, radius 3
./RUN.sh official /saves/MyWorld.vcdbs   # official save
./LOADTEST.sh attach   # put 300 synthetic players on the running server
./BENCHMARK.sh --clients 200 --duration 120  # Rust vs vanilla CSV summary
```

`RUN.sh` builds the release binary if needed, checks the fixtures and asset
frame, writes `server.log`, and in an interactive terminal gives you a `vs>`
command console with a live status line (`--no-tui` or `VS_NO_TUI=true` for
plain logs). Server settings come from
[`serverconfig.json`](serverconfig.json), overridable by command-line flags
and environment variables — see [docs/server-config.md](docs/server-config.md).

The source `.vcdbs` is never modified: on first use the server creates a
writable copy at `world/world.vcdbs`, and terrain, entities and player state
are all written back into that same file. Use `VS_WORLD_DIR=...` to keep
multiple generated worlds separate; `./RUN.sh fresh random` persists its
chosen seed in `<world_dir>/world.seed` and reuses it on later starts. Worlds
created by builds older than the block-id remap fix should be started with a
fresh world directory so inventories are imported with corrected ids.

The server prints a compact `metrics:` line every 5 seconds (`VS_STATS_INTERVAL`
to tune); see [docs/scalability.md](docs/scalability.md) for load testing, and
[docs/server-commands.md](docs/server-commands.md) for the chat/terminal
command reference.

## Benchmarks

`./BENCHMARK.sh` runs Rusty Story and the stock Vintage Story 1.22.7 dedicated
server one after the other. On a 4-thread laptop CPU (Intel i5-4210H, 8 GB RAM)
with a fresh world from seed `1747390210` — the same seed on both servers — and
100 synthetic UDP clients for 5 minutes, followed by a world-generation phase.
Both servers ran native worldgen from the same 1.22.7 game assets:

| | Rusty Story | vanilla 1.22.7 |
| --- | --- | --- |
| fresh-world startup | **3.7 s** | 41–60 s |
| peak RSS under load | **1,393 MB** | 3,903 MB |
| CPU during load | 3.29 cores mean (3.83 peak) | **2.48 cores** mean (2.98 peak) |
| clients joined, kept on UDP | 100/100 | 100/100 |
| world generation | **19.3 chunks/s** (26 ms/chunk) | 5.7 chunks/s (157 ms/chunk) |
| world-gen CPU | **0.51 cores** mean (0.89 peak) | 0.89 cores mean (1.38 peak) |
| world-gen peak RSS | **1,132 MB** | 1,564 MB |

Rust sides uses more CPU during the load phase (its worldgen runs on up to four
dedicated threads and it pushes more chunk/entity updates per second) but keeps
roughly a third of vanilla's memory and generates terrain ~3.4× faster per wall
second.

Notes: earlier runs of this benchmark were invalid — on the vanilla side every
synthetic client crashed its character-selection handler (a missing `SkinParts`
map in `vs-load`'s selection packet, now fixed), and on the Rusty Story side
the worldgen asset bundle was missing, so the server silently fell back to
placeholder terrain instead of native worldgen. The harness now uses the
vanilla server's asset directory when the configured bundle is absent. The
numbers above are from the first run where both servers generated and served a
real world to all 100 bots. Method, shorter runs, and history are in
[docs/benchmarking.md](docs/benchmarking.md).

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

See [docs/features.md](docs/features.md) for feature status and
[docs/missing-features.md](docs/missing-features.md) for current limits.
For the official-client recipe see
[docs/connect-official-client.md](docs/connect-official-client.md). Protocol
key facts live in [docs/repository.md](docs/repository.md).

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
