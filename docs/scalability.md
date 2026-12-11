# Scaling architecture

Target: **1,000 connected players with up to 256 visible players per client**.
The 14-core machine is a development/load-test box; production capacity should
be measured on 32-64+ cores with a 10-25 Gbps NIC.

The old server used a global `RwLock<World>`, O(players) broadcasts,
O(players²) movement, per-recipient encoding/compression, unbounded queues and
full-radius chunk regeneration. The current architecture replaces all of those hot paths.

## Data path

```text
client TCP reader
  -> session task (protocol, inventory, chunks)
  -> PlayerHandle position atomics          (no lock)

visibility ticker (1 task, 30 Hz)
  -> immutable TickSnapshot
  -> pre-encoded EntityPosition bytes (once per moved player per tick)
  -> bounded channel per worker

visibility workers (N threads, sharded by client id)
  -> per-observer spatial query + nearest-256 selection
  -> PlayerData / EntitySpawn / EntityDespawn on visibility changes
  -> one batched BulkEntityPosition frame per observer
  -> per-connection bounded queue

connection writer task
  -> coalesces queued frames into one socket write
```

### Outbound queues

`OutboundQueue` is a bounded, ordered queue per connection:

* reliable frames (spawns, despawns, inventory, chunks, chat) are never dropped;
* position snapshots are coalescible and are replaced by newer snapshots;
* exceeding `VS_OUTBOUND_QUEUE_BYTES` closes the connection instead of growing
  memory without bound;
* the writer drains up to 1024 frames / 4 MiB per socket write.

### Shared frames

`World::broadcast` encodes and compresses a packet once and shares the
`Arc<[u8]>` wire frame with every recipient. Captured fixture frames are also
stored as `Arc<[u8]>`, so the 1.5 MiB `ServerAssets` frame is not copied per
join.

`PlayerData`, `EntitySpawn` and player-data deletion frames are pre-encoded once
per player and reused every time that player becomes visible.

### Position snapshots

Each tick the visibility ticker:

1. drains the latest client player positions and moving non-player entities
   from the position queues;
2. detects server-side moves and teleports and encodes those as a fallback;
3. hands one immutable snapshot to the visibility workers.

Workers send player positions as `UdpPacket{Id=5}` datagrams and batch
non-player entities into `UdpPacket{Id=4, BulkPositions}` datagrams with at
most eight entries each. The same payload is wrapped in `Server{Id=79}` when a
client has requested TCP fallback; the official limit of eight positions per
datagram applies only to UDP. Each observer's transport is resolved once per
tick and, on Linux, all of its datagrams for that tick leave in `sendmmsg`
calls of up to 64 instead of one `sendto` each.

### Visibility

* 64-block cells (`VS_CELL_SIZE`) indexed per tick;
* 128-block tracking range (`VS_TRACKING_RANGE`);
* hard cap of 256 visible players (`VS_VISIBLE_PLAYERS`);
* existing visible players keep their slot until they leave a 1.15x hysteresis
  radius; a clearly closer newcomer can displace the farthest kept player;
* observers are sharded by client id across `VS_SNAPSHOT_WORKERS` dedicated
  OS threads (0 = 3/4 of the available cores, clamped to 1..32).

No observer worker takes a global lock, and no observer is tied to a world
zone, so all 1,000 players can stand in one hotspot.

### Chunks

`ChunkCache` stores encoded `ServerChunk` field bytes and compressed batch
frames:

* a chunk is generated once per process, on the blocking pool;
* only chunks the client has not received are built/sent;
* identical join batches are reused across clients;
* map chunks and map regions are cached as complete frames;
* block edits are stored per chunk, so replaying edits into a new chunk only
  touches that chunk.

Native worldgen keeps per-block properties in a table indexed by block id,
caches deposit distortion noise per chunk column, and encodes block layers
with a fast-hash palette. Hot `floor` casts use an inline helper
(`vs_worldgen::fastmath::FloorI32`), because baseline x86-64 has no rounding
instruction and `f64::floor` is a library call there. The sunlight pass
checks neighbour light before it looks up block absorption.

### Startup memory

Most idle memory is parsed assets that stay resident. Identical parsed
values are shared rather than copied:

* mob catalog fields (`tasks`, `behaviors`, animations, `props`, ...) are
  parsed once per distinct JSON text and shared through `Arc`;
* block attribute trees in the AI `BlockTable` are shared the same way;
* schematic block codes are shared `SchematicCode` handles (24-byte blocks).

Rotated structure, village and dungeon schematics (about 150 MB) are the
largest remaining item.

### Persistence

Autosave and shutdown save run on the blocking pool instead of stalling a
Tokio runtime worker. Block edits are chunk-indexed in memory.

### CPU placement / NUMA

`VS_PIN_CORES=true` pins visibility workers to distinct CPUs, interleaving NUMA
nodes when sysfs exposes them. The startup log reports the detected topology.

For production:

* run under `numactl` or `taskset` to place the I/O runtime;
* enable NPS/SNC in BIOS if you want real NUMA nodes, then benchmark against
  NPS1/SNC-off; do not assume one is always faster;
* keep NIC queues and IRQs on the node used by the network tasks;
* per-node memory binding of long-lived player state is a later step; the
  current allocator is process-wide.

## Configuration

| Variable | Default | Meaning |
| --- | ---: | --- |
| `VS_MAX_CLIENTS` | 1024 | Maximum admitted connections |
| `VS_VISIBLE_PLAYERS` | 256 | Cap on other players visible to one client |
| `VS_TRACKING_RANGE` | 128 | Horizontal/3D visibility range in blocks |
| `VS_SNAPSHOT_HZ` | 30 | Position snapshots per second |
| `VS_HEARTBEAT_TICKS` | 150 | Ticks between idle-position refreshes |
| `VS_CELL_SIZE` | 64 | Spatial cell size in blocks |
| `VS_SNAPSHOT_WORKERS` | 0 | Worker threads; 0 = auto |
| `VS_MOB_THREADS` | auto | Threads for the vanilla mob AI tick; auto = all hardware threads up to 4, otherwise hardware threads minus 2, at most 16 |
| `VS_OUTBOUND_QUEUE_BYTES` | 8 MiB | Slow-client memory cap |
| `VS_PIN_CORES` | false | Pin visibility workers |
| `VS_STATS_INTERVAL` | 5 | Seconds between metric lines; 0 disables |

## Terminal metrics

The server prints one compact line every `VS_STATS_INTERVAL` seconds (default
5):

```text
players=200 ready=200 conn=201/1024 | cpu=1.12cores rss=205MiB | net in=1.1MiB/s out=35.0MiB/s | workers=15 snaps=30/s moved=600/s bulk=6000/s entries=1194000/s spawn=0.0/s despawn=0.0/s visdrop=0.0/s | queues=12KiB peak=48KiB drops=0 overflow=0 | chunks=2312
```

* `conn` is active TCP connections / `VS_MAX_CLIENTS`.
* `players` are admitted players; `ready` are fully joined clients.
* `cpu` and `rss` are the server process only.
* `snaps` is the visibility tick rate; `moved` changed positions encoded per
  second; `bulk` batched frames sent; `entries` delivered position entries.
* `workers` is the visibility worker count and `visdrop` is the number of tick
  snapshots dropped because workers were behind.
* `queues` is currently buffered outbound bytes across online players.
* `overflow` counts online connections whose queue hit the slow-peer cap.

Use `VS_STATS_INTERVAL=0` to disable it. Per-connection lifecycle and chunk
streaming messages are logged at `DEBUG`; the default `INFO` level keeps the
terminal readable with hundreds of players. Use
`RUST_LOG=vs_server=debug` when you need those details.

## Load harness

`LOADTEST.sh` drives a server with synthetic clients. It can start a
throwaway flat-world server or attach to one that is already running:

```bash
./RUN.sh                     # terminal 1: your normal server on :42420
./LOADTEST.sh attach 300 60  # terminal 2: put 300 bots on that server
```

With no running server it starts a throwaway flat-world server on port 42420
and prints the address to connect to. If port 42420 is already in use, it
attaches automatically instead of starting a second server.

```bash
./LOADTEST.sh              # own server: 300 bots until Ctrl-C
./LOADTEST.sh 1000 120     # own server: 1000 bots, 120 s
./LOADTEST.sh 300 60 20    # own server: 300 bots, 60 s, 20-block spread
```

Bots run until Ctrl-C by default (`duration=0`). A finite duration sends a
final `done:` line and disconnects all bots; that is the only normal reason for
a whole batch to despawn. Partial despawns are expected when:

- another `vs-load` run is still active and the older run ends first,
- a player moves more than `VS_TRACKING_RANGE` blocks away (128 by default),
- more players are inside range than `VS_VISIBLE_PLAYERS` (256 by default).

The attach workflow is the one to use when validating with the official
client: start the server the client uses, attach the bots, then connect. It
uses a temporary world directory and port 42420 by default, so it does not
touch the live `world/` unless `VS_WORLD_DIR` is set. See the script header for
all environment overrides (`VS_VISIBLE_PLAYERS`, `VS_SNAPSHOT_WORKERS`,
`VS_PIN`, `VS_COUNT_ENTITIES`, `VS_LOAD_Y`, ...).

`vs-load` can also be run directly:

```bash
cargo run --release --bin vs-load -- \
  --host 127.0.0.1 --port 42420 \
  --clients 300 --spread 20 --duration 30 --count-entities
```

It performs the offline login/join handshake, downloads the world, sends
movement at 15 Hz and drains all server traffic. Each bot decodes the server's
`ServerMapChunk` heightmaps and walks randomly on the actual surface: its
Y follows the terrain at its current column instead of a fixed height. The
terrain heightmap is preferred over the rain heightmap (which includes tree
canopies and roofs), and a server spawn Y far above the terrain is ignored so
bots do not hover over the world spawn.
`--spread` places bots in a disc around the server spawn, and `--wander` sets
each bot's random-walk radius. A spread below ~64 blocks puts every bot inside
every other bot's tracking range, which exercises the visibility cap.

Bots send the forward control bit and their motion vector with each position, so
remote clients play the walk animation and interpolate movement instead of
snapping between position updates. Bots also break and place random surface
blocks. `--edit-rate` controls edits
per bot per second (default `0.1`, `0` disables them), `--edit-radius` bounds
the horizontal distance, and `--place-block-id` seeds a hotbar block for
placement when a bot has an empty inventory (`11045` is rock-granite in the
1.22.7 asset frame). `--y` is only a fallback until the first map chunk arrives.
The per-second line reports received map chunks, edits sent and block updates
received.

`--count-entities` decodes bulk position packets and reports delivered entity
updates per second. `--test-packets` sends one of every client control packet
(server query, mode request, move key, block-entity packet, tool mode, block
damage, inventory open, entity packet and runtime setting) after joining to
exercise the server handlers.

### Large tests

Large tests have two constraints that are easy to miss:

- The **server** must allow the client count: set `max_clients` in
  `serverconfig.json` or `VS_MAX_CLIENTS=3100` before starting it. Attach mode
  cannot change a running server's limit.
- Every client uses one file descriptor on both sides. Use
  `ulimit -n 65536` or `LimitNOFILE=65536` if your hard limit is low. The
  metrics line shows `fds=open/soft`.

The load generator caps concurrent joins at `--join-concurrency`
(`VS_JOIN_CONCURRENCY`, default 64) and skips large join-time asset/chunk
frames instead of buffering them. This keeps a 3,000-client run around 120 MB
of load-client RSS instead of running out of memory. Increase the concurrency
only if the server and network have headroom.

Bot movement speed is independent of `spread` (`--speed`, default 4 blocks/s).
Previously a 500-block spread made bots orbit at ~75 blocks/s and caused
enormous visibility spawn/despawn churn.

Measured on the 20-vCPU host with 3,000 bots, spread 500,
`visible_players=256`:

```text
server: cpu ~15.6 cores, rss ~390 MiB, fds 3011, net out ~185 MiB/s
load:   rss ~119 MiB, 3000 joined, 0 errors
```

At this density `visdrop` was around 90-100/s with 18 workers because the
3,000-observer fan-out saturates the workers; the normal 1,000/256 target has
much more headroom. Tune `VS_SNAPSHOT_WORKERS`, `VS_SNAPSHOT_HZ` or the visible
cap for that stress case.

### Measured on the development VM (4 vCPU, flat world)

These numbers are for architecture validation only; the harness and server
share the same four cores.

| Scenario | Delivered updates/s | Errors | Server RSS |
| --- | ---: | ---: | ---: |
| 20 bots, spread 40 | ~5,700 | 0 | ~190 MB |
| 100 bots, spread 60 | ~150,000 | 0 | ~196 MB |
| 300 bots, spread 20, cap 256 | ~1,175,000 | 0 | ~202 MB |

The 300-bot run delivered the expected `300 x 256 x 15 = 1,152,000`
updates/s, so the cap and sharding behave correctly. One tick snapshot was
dropped while the single visibility worker (auto-selected on 4 cores) was
saturated; clients recover through the next change or heartbeat.

During the 300-bot run the server process itself used **~1.0 CPU cores** while
sending ~1.17M entity updates/s (~35 MB/s of decompressed payload) and receiving
300 x 15 Hz position packets. The server and the synthetic clients shared the
same four vCPUs, so this is a per-core cost measurement, not a capacity claim.

On a 20-vCPU host with 1,000 bots all visible to each other
(`VS_VISIBLE_PLAYERS=1000`), the auto configuration selected 15 visibility
workers and delivered **15.2M position entries/s** with **0 dropped visibility
ticks** in steady state. The server used ~12 CPU cores and ~284 MiB/s outbound;
`visdrop=0.0/s` in the metrics line. A high visible-player cap is network- and
memory-bandwidth-heavy and should use most of the machine, not five cores.

At a constant 15 Hz input rate the 1,000/256 target is roughly
`1000 x 256 x 15 = 3.84M` updates/s, which extrapolates to a few cores on this
class of CPU. Run the harness on separate machines before drawing production
conclusions.

A UDP-input run with the same 1,000 bots (`vs-load --udp`) bound all 1,000
endpoints and processed **~14,640 UDP packets/s** while the visibility workers
delivered 13.1M entries/s at ~420 MiB/s. The server used ~9.7 CPU cores in
steady state; the UDP receive path itself is a small fraction of that. That
measurement predates the current server-to-client UDP position path.

A current release-build smoke test with 100 UDP bots on the flat world sent
**~150,000 UDP position packets/s** (player singles plus eight-entry entity
bulk datagrams), used **~2.2 CPU cores**, and reported no snapshot drops or
queue overflows. The 1,000-player / 256-visible target still needs a full
rerun on separate machines.

Combat/item smoke test (50 UDP bots, melee enabled): 473 hits, 26 deaths,
144 ground item entities, 163 pickups, 0 client errors. The item/projectile
tasks run at 10 Hz and are independent of the 30 Hz player snapshot workers.

## File descriptor limits

Every TCP client uses one file descriptor. A 1,000-client test plus the client,
listener, log files and temporary world files needs roughly 1,100-1,300
descriptors, so the common soft limit of 1024 fails with:

```text
Error: Too many open files (os error 24)
```

The server raises its soft `RLIMIT_NOFILE` to the hard limit at startup and
logs:

```text
raised file descriptor soft limit: 1024 -> 524288 (hard 524288)
```

`RUN.sh` and `LOADTEST.sh` also raise the shell limit before launching, so the
server and all synthetic clients inherit it. The metrics line shows the live
count as `fds=1234/524288`.

If the hard limit is also 1024, raise it outside the process:

```bash
ulimit -n 65536          # current shell
```

For a service, set `LimitNOFILE=65536` (systemd) or a limits.conf entry. The
accept loop no longer exits when it hits the limit; it logs a warning once per
second and keeps the existing connections alive.

## Known limits / next steps

* The official 1.22.7 client has not yet been tested with dynamic
  spawn/despawn or 256 visible players. This is the main compatibility risk.
* PlayerData is sent when a player first becomes visible and stays cached on
  the client; it is deleted only when that player actually disconnects. A
  global roster is replayed on join and role, game-mode, move-speed, spawn and
  privilege changes are broadcast to every ready client, so the player list is
  not limited to nearby players.
* Block edits are routed only to clients subscribed to the affected chunk.
* Join bursts still stream the full streamed area: 5x5 columns x 8 vertical
  layers = 200 chunks per client at flat radius 2, and 9x9 columns x 8 = 648
  at official-save radius 4 (fewer where the save has no chunk).
  Official chunks are read from SQLite through a four-connection read pool,
  block ids are translated to this server's ids, and the remapped layers are
  cached. A join queue (`MaxClientsInQueue`) and optional per-client outbound
  bandwidth budget (`client_bandwidth_bytes_per_sec`) are now implemented;
  large-scale tuning still needs to be measured.
* Server-to-client positions now use UDP (single player packets and
  eight-entry bulk datagrams) with per-client TCP fallback. The 1k-player /
  256-visible numbers in this file need to be rerun against this transport.
* Captured/replay chunks are still opaque block-layer bytes, so collision is
  only complete in flat-world and official-save modes.
* Ground items and projectiles are simulated at 10 Hz and are not persisted
  across restarts yet.
* Zone actors for non-player entities, mobs, and cross-zone handoff are not
  implemented yet. Official-save entities are not restored either.
* Official-save map chunks/regions are loaded on demand and cached per region;
  the first visit to a new area pays the SQLite decode cost on the connection
  task.
* Per-node memory binding and zone-to-node placement remain future work.
