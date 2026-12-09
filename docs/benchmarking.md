# Server benchmarking

`BENCHMARK.sh` runs Rusty Story and/or the stock Vintage Story 1.22.7
dedicated server, samples their processes, and writes a machine-readable record
plus a summary.

## Quick start

```bash
# Both servers, copy of the reference save, no synthetic clients
./BENCHMARK.sh --clients 0 --duration 30

# Both servers with 200 synthetic clients for 120 seconds
./BENCHMARK.sh --clients 200 --duration 120

# Only Rusty Story
./BENCHMARK.sh --services rust --clients 1000 --duration 180

# Fresh-world startup/worldgen comparison, same seed
./BENCHMARK.sh --world fresh --seed 1747390210 --ready-timeout 900

# Controlled chunk generation at an ungenerated coordinate
./BENCHMARK.sh --chunkgen --chunkgen-duration 30
```

The default is a private copy of the save passed with `--save` (default
`world.vcdbs`), so both servers open identical terrain and spawn point. Use
`--world fresh` to generate a new world from a fixed seed instead. The original
save and the normal `serverconfig.json` are not modified.

## Output

Each run writes a timestamped directory:

```
benchmark-results/20261115-123456/
  raw.csv          one row per sample interval
  raw-events.csv   ready/worldgen/error lines from the server logs
  raw.txt          human-readable summary
  raw.json         same summary as JSON (with --json)
  runs/
    rust/          copied world, config, server.log, load.log, chunkgen.log
    vanilla/       temporary vanilla data path, logs, chunkgen.log
```

`raw.csv` columns:

| column | meaning |
| --- | --- |
| `timestamp_utc` | sample time |
| `service` | `rust` or `vanilla` |
| `phase` | `startup`, `warmup`, `load`/`idle`, `cooldown`, `shutdown` |
| `elapsed_s` | seconds since the server process started |
| `cpu_cores` | CPU usage normalised to cores (100% of one core = 1.0) |
| `cpu_pct` | the same value in percent |
| `rss_mb` / `rss_peak_mb` | current and peak resident memory |
| `threads` / `fds` | thread and file-descriptor counts |
| `read_mb` / `write_mb` | process I/O counters |

The summary reports startup-to-ready time, wall time, mean/peak CPU, total CPU
seconds, peak RSS, peak threads/fds, joined synthetic clients, and parsed
`worldgen tile ... ready in ...` durations.

## Chunk-generation benchmark

`--chunkgen` adds a dedicated phase after the server is ready:

- one synthetic client is placed at a target coordinate that is outside the
  generated save area
- the bot is held there for `--chunkgen-duration` seconds
- the sample stream is labelled `chunkgen`
- the summary records target coordinate, joined chunks, chunks/second,
  CPU per chunk, CPU/RSS, and any `worldgen tile ... ready in ...` events from
  the server log

The default target is `516096/516096`, which is outside the reference save's
generated area. Use `--chunkgen-x`, `--chunkgen-y` and `--chunkgen-z` for a
different save or target. When `--clients` is non-zero, the normal proximity
load phase runs after the chunkgen phase; with `--clients 0` the run stops after
chunkgen.

`vs-load` gained `--teleport-x/--teleport-y/--teleport-z` for this purpose. It
overrides the server-provided spawn position after login, then requests chunks
at the target.

## Synthetic clients

`--clients N` starts `target/release/vs-load` for both servers. Clients use the
official UDP movement transport by default; pass `--load-tcp` to measure the
legacy TCP position fallback instead. For the throwaway vanilla data directory
the harness sets `VerifyPlayerAuth=false` so the synthetic clients can join a
local benchmark server; it does not change the normal server configuration or
authenticate against the official service. Use `--load auto` to skip bot load
on vanilla, or `--load-cmd` with an authenticated driver if the exact
official-client path is required.

The Rust config now defaults to `worldgen_halo: 1` for speed. Pass `--halo 3`
to the benchmark for strict fixture parity, or `--halo 0` for the fastest
(incomplete edge neighbourhood) run.

`--clients` uses the official UDP transport by default. The summary records
`udp` and `valid`; a run with fewer than 90% of clients on UDP is written but
exits non-zero and is not a valid comparison. Use `--load-tcp` for a TCP
fallback comparison, or `--allow-invalid` to keep the exit status successful.

Normalise the client/server work where possible:

```bash
./BENCHMARK.sh --clients 1000 --duration 120   --visible-players 256 --tracking-range 128   --chunk-radius 4 --view-distance 256
```

`--visible-players`, `--chunk-radius`, and `--tracking-range` override the
Rust config used for the run. `--view-distance` is sent by the synthetic
clients. Vanilla has no exact equivalents for all of these, so the summary
records the values actually used and leaves the vanilla column blank.

Useful load settings:

```bash
./BENCHMARK.sh --clients 256 --spread 40 --duration 120 \
  --rate 15 --join-concurrency 32
```

`vs-load` supports UDP movement, block edits, combat, and inventory traffic;
see `target/release/vs-load --help` and `LOADTEST.sh` for those knobs.

## Measured results (2026-12-08)

Reference run on a laptop machine:

* **Hardware:** Intel Core i5-4210H @ 2.90 GHz — 2 physical cores / 4 threads,
  8 GB RAM (7,816.5 MB reported by the harness); Arch Linux, kernel 7.3.7-arch1-1
* **Seed:** `1747390210`, fresh world on both servers. The harness now forces
  the same `--seed` into the Rust and vanilla configs, so both start from
  identical terrain.
* **Builds:** release `vs-server`/`vs-load` from this tree; vanilla is the
  official Vintage Story 1.22.7 dedicated server (1.22.7 `VintagestoryServer`,
  .NET 10 runtime).
* **Method:** the two services run sequentially, so each gets the whole
  machine; synthetic `vs-load` UDP clients, two scales: 100 clients for 90 s
  and 25 clients for 60 s (10 s warmup each).

```bash
./BENCHMARK.sh --world fresh --seed 1747390210 \
  --vanilla-dir /path/to/vintage-story-server \
  --services both --clients 100 --join-concurrency 6 --duration 90

./BENCHMARK.sh --world fresh --seed 1747390210 \
  --vanilla-dir /path/to/vintage-story-server \
  --services both --clients 25 --join-concurrency 5 --duration 60
```

| metric | rust, 100 clients | vanilla, 100 clients | rust, 25 clients | vanilla, 25 clients |
| --- | --- | --- | --- | --- |
| ready (fresh world) | 0.5 s | 41.3 s | 0.5 s | 44.3 s |
| CPU mean over load phase | 1.64 cores | 0.22 cores\* | 0.57 cores | 0.27 cores\* |
| CPU peak | 2.69 cores | 2.66 cores | 1.00 cores | 2.59 cores |
| total CPU seconds | 149.8 | 78.3 | 35.6 | 75.5 |
| peak RSS | 354.6 MB | 1,266.3 MB | 339.2 MB | 1,301.6 MB |
| peak threads / fds | 15 / 111 | 30 / 201 | 14 / 36 | 29 / 202 |
| clients joined | 100 | 100 | 25 | 25 |
| clients kept on UDP | 100 (valid) | 13 (invalid) | 25 (valid) | 14 (invalid) |

\* Predates two corrections described under Findings: the vanilla join-path
fix (the vanilla rows at that time measured exception churn from the
character-selection crash) and the worldgen-asset fix (the Rust rows measured
placeholder terrain, not native worldgen). The Long run below is the first
fully valid comparison.

A third attempt at 100 clients with the default join concurrency (32) agreed:
Rusty Story ready in 0.7 s, vanilla in 59.0 s — vanilla fresh-world startup
landed between 41 and 59 s across all runs.

### Long run: 100 clients × 5 minutes, plus world generation

The same seed and hardware, extended to a 300 s load phase and followed by a
120 s chunk-generation phase that measures raw world-gen throughput:

```bash
./BENCHMARK.sh --world fresh --seed 1747390210 \
  --vanilla-dir /path/to/vintage-story-server \
  --services both --clients 100 --duration 300 \
  --chunkgen --chunkgen-duration 120
```

| metric | rust | vanilla |
| --- | --- | --- |
| ready (fresh world) | 3.7 s | 60.1 s |
| CPU mean over 300 s load | 3.29 cores | 2.48 cores |
| CPU peak | 3.83 cores | 2.98 cores |
| total CPU seconds | 1,065.4 | 910.2 |
| peak RSS | 1,393.3 MB | 3,902.9 MB |
| peak threads / fds | 125 / 111 | 32 / 291 |
| clients joined / kept on UDP | 100 / 100 (valid) | 100 / 100 (valid) |
| world-gen phase | 2,312 chunks in 120 s (**19.3 chunks/s**) | 680 chunks in 120 s (**5.7 chunks/s**) |
| world-gen CPU | 0.51 cores mean (0.89 peak), 26 ms/chunk | 0.89 cores mean (1.38 peak), 157 ms/chunk |
| world-gen peak RSS | 1,132.3 MB | 1,564.4 MB |

Both servers ran the identical scenario: 100 bots joining a fresh
seed-1747390210 world, then a single bot walking ~6 km to ungenerated terrain
at 516096/516096 and receiving every chunk it requests.

Rusty Story's native worldgen runs on a pool of terrain threads (four on this
host) plus a deposits pass, and spends more total CPU than vanilla during the
load phase; in exchange it keeps ~2.8× less resident memory and streams terrain
~3.4× faster per wall second. Its server log recorded 18 `worldgen tile ...
ready` events during the chunkgen phase (5.4 s mean, 9.4 s max).

World-gen note: the vanilla rate counts full `ServerChunk` packets the bot
receives while walking; rusty story columns are 16×16 m with a 1-chunk halo,
so the two rates are per-packet, not per identical area. The CPU-per-chunk
figures are the fairer comparison: vanilla spends ~6× more CPU per streamed
chunk than Rusty Story.

Note on the world-gen phase: the server rejects client-reported positions
that jump more than 128 blocks from its authoritative copy (vanilla parity),
so `vs-load` now walks the bot to the target in ≤64-block steps instead of
claiming the far-away position at once — earlier runs that teleported
instantly generated 0 chunks on both servers.

### Findings

* **Native worldgen validity:** a run is only comparable if the Rust server
  actually generated terrain. Earlier runs pointed `worldgen_assets` at an
  extracted asset bundle that no longer existed on this machine; the server
  logged `native worldgen disabled` and silently generated placeholder
  terrain, which made its world-gen numbers meaningless. The harness now falls
  back to the vanilla server's `assets/` directory (and warns loudly if no
  assets are found), and the table above is from the first run with native
  worldgen confirmed in `server.log` on both sides.
* **Startup:** Rusty Story reached ready in 3.7 s with native worldgen on a
  fresh seed-1747390210 world (0.5–0.7 s in earlier runs that were generating
  placeholder terrain); the vanilla server needed 41–60 s on the same machine
  and seed.
* **Memory:** under identical load Rusty Story peaked at ~1.4 GB RSS; the
  vanilla server peaked at ~3.9 GB while serving the same 100 players (about
  2.8×). Placeholder-terrain runs peaked at ~365 MB.
* **Load, Rusty Story side:** Rusty Story uses *more* CPU than vanilla during
  the load phase (3.29 vs 2.48 cores mean) because its worldgen runs on a
  multi-thread pool and it pushes more updates per second; the trade-off is
  lower memory and faster terrain streaming. It kept all 100 clients on UDP.
* **World generation:** a single bot walking to ungenerated terrain 4 km out
  pulled 2,312 chunks (≈16×16 m columns with a 1-chunk halo) in 120 s — 19.3
  chunks/s, 26 ms of CPU per chunk, 0.51 cores mean, 1,132 MB resident. The
  same walk on vanilla streamed 680 chunks at 5.7 chunks/s, 0.89 cores mean
  (1.38 peak), 157 ms of CPU per chunk and 1,564 MB resident.
* **Vanilla interop (fixed):** earlier runs had every synthetic client crash
  the vanilla server in its character-selection handler — a
  `NullReferenceException` in `Vintagestory.GameContent.
  CharacterSystem.onCharacterSelection` (`Character.cs:705`). The cause was
  `vs-load`'s character-selection packet omitting the `SkinParts` map: the
  vanilla handler iterates it unconditionally and protobuf-net leaves absent
  dictionary fields null. `vs-load` now sends one skin-part entry; since that
  fix 100/100 synthetic clients join cleanly, stream terrain, and keep their
  UDP sessions, and all vanilla numbers above are real player-serving numbers.
* The harness now records the seed and host hardware (cores, RAM) in its
  startup log, `raw.txt` summary and JSON config block, so future runs are
  self-documenting. Runs quoted above predate that change; their seed/host
  values are the ones listed at the top of this section.
