# Rusty Story

Rusty Story is a from-scratch, protocol-compatible Vintage Story 1.22.7 server
written in Rust. It is built from a reverse-engineered protocol specification
and validated against the official game client, server and save format.

The workspace crates and built binary keep their historical `vs-*` names
(`vs-server`, `vs-worldgen`, ...); "Rusty Story" is the project name.

## Status

Rusty Story is in active development and already runs the official Vintage
Story 1.22.7 client against official `.vcdbs` saves.

* **Implemented:** protocol/login, native save read/write, chunk and map
  streaming, survival and inventory, crafting and stations, containers, land
  claims, waypoints and prospecting, core mobs and combat, persistence, metrics and
  load tooling.
* **Partial:** native worldgen edge cases, dynamic lighting, scripted boss
  phases, locator-map consumption persistence and uncommon villager actions,
  and large-scale production validation.
* **Pending:** native Rust server modding, additional dimensions and the
  1k/256 and 5k/512 production targets. Vanilla Vintage Story mods are
  intentionally not supported; see [FAQ.md](FAQ.md).

See [docs/features.md](docs/features.md) for the complete feature list and
[docs/missing-features.md](docs/missing-features.md) for compatibility details.

## Community

Join the Rusty Story Discord: <https://discord.gg/sMA225FpX>

## Layout

```
crates/vs-proto/       generated protobuf messages
crates/vs-wire/        TCP framing + zstd
crates/vs-assets/      asset registry and vsxtool
crates/vs-server/      the Rusty Story server
docs/protocol/         protocol specification (start here)
docs/features.md       feature list and implementation status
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

./RUN.sh                  # official: your .vcdbs if present, else a new generated world
./RUN.sh fresh 12345      # new generated world with seed 12345
./RUN.sh fresh random     # new generated world with a server-chosen seed
./RUN.sh flat             # generated flat world, radius 2
./RUN.sh flat 3           # generated flat world, radius 3
./RUN.sh official /saves/MyWorld.vcdbs   # official save
./LOADTEST.sh attach   # put 300 synthetic players on the running server
./BENCHMARK.sh --clients 200 --duration 120  # Rust vs vanilla CSV summary
```

`./RUN.sh` uses an existing official save when it finds one and otherwise
generates a new world from the seed in `serverconfig.json`. Pass a numeric seed
directly (`./RUN.sh fresh 12345`, `./RUN.sh official 12345` or `VS_SEED=12345`)
to choose one. `./RUN.sh fresh random` lets the server pick a random seed,
saves it to `<world_dir>/world.seed` (`world/world.seed` by default), and
reuses it on later starts; the previous world directory is kept as a
timestamped backup. Generated chunks are deterministic from the seed, while block
edits, players and world state persist in the world directory. Use
`VS_WORLD_DIR=world-seed-12345` to keep multiple generated worlds separate.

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
asset frame, and writes `server.log` from inside the server process. In a real
terminal it also enables the interactive footer: a live status line above a
`vs>` command prompt, with logs scrolling above both. The status line updates in
place and never clears a command that is being typed. Command history and
cursor editing are available with the arrow keys. Pass `--no-tui` or set
`VS_NO_TUI=true` for plain log output.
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

See [docs/features.md](docs/features.md) for feature status and
[docs/missing-features.md](docs/missing-features.md) for current limits.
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
