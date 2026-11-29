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

The default is a private copy of `gloomy adventure world.vcdbs`, so both
servers open identical terrain and spawn at `512000/512000`. The original save
and the normal `serverconfig.json` are not modified.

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
