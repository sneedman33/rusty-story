#!/usr/bin/env bash
# Benchmark the Rust server and/or the vanilla 1.22.7 dedicated server.
#
# Usage:
#   ./BENCHMARK.sh                         # both, 60s idle sample, no bots
#   ./BENCHMARK.sh --clients 200 --duration 120
#   ./BENCHMARK.sh --services both --clients 200 --load both
#   ./BENCHMARK.sh --services rust --clients 1000 --duration 180
#   ./BENCHMARK.sh --world fresh --seed 1747390210 --ready-timeout 900
#   ./BENCHMARK.sh --load-cmd './my-load --host {host} --port {port}'
#   ./BENCHMARK.sh --chunkgen --chunkgen-duration 30
#
# Results:
#   benchmark-results/<timestamp>/raw.csv
#   benchmark-results/<timestamp>/raw-events.csv
#   benchmark-results/<timestamp>/raw.txt
#
# Notes:
# - Both servers use a private copy of the save passed with `--save`
#   (default `world.vcdbs`), so they start from the same terrain and spawn.
# - `--clients` uses the synthetic vs-load client against both servers over
#   the official UDP transport. Runs with less than 90% UDP clients are marked
#   invalid and exit non-zero. Pass `--load-tcp` for the TCP fallback. The
#   vanilla benchmark config sets VerifyPlayerAuth=false on a throwaway local
#   server only so synthetic clients can connect; the normal server
#   configuration is untouched. Use `--load auto` to skip bots for vanilla, or
#   `--load-cmd` with an authenticated client driver.
set -euo pipefail
cd "$(dirname "$0")"
exec python3 tools/benchmark_servers.py "$@"
