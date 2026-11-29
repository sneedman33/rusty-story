#!/usr/bin/env bash
# Start a throwaway server and drive it with the synthetic protocol client,
# or attach bots to an already-running server.
#
# Usage:
#   ./LOADTEST.sh                     # 300 bots, 60 s, own server
#   ./LOADTEST.sh 1000 120            # 1000 bots, 120 s
#   ./LOADTEST.sh 300 60 20           # 300 bots, 60 s, 20-block spread
#   ./LOADTEST.sh attach 300 60       # bots join the running server on :42420
#   VS_ATTACH=1 ./LOADTEST.sh 300 60  # same
#
# Attach mode is how you see bots with the real client: start the server with
# ./RUN.sh (or any vs-server) on port 42420, then run the bots with
# `./LOADTEST.sh attach`, and connect the client to that same server.
#
# Positional arguments after an optional `attach`:
#   1. clients      default 300
#   2. duration(s)  default 0 = run until Ctrl-C
#   3. spread       default 40 (keep below ~60 so everyone is in range)
#
# Environment overrides:
#   VS_PORT=42420              server port
#   VS_BIND=127.0.0.1          bind address
#   VS_ATTACH=1                target an existing server, do not start one
#   VS_VISIBLE_PLAYERS=256     visibility cap (owned-server mode only)
#   VS_TRACKING_RANGE=128      interest range in blocks (owned-server mode)
#   VS_SNAPSHOT_HZ=30          snapshot rate (owned-server mode)
#   VS_SNAPSHOT_WORKERS=0      visibility threads, 0 = auto (owned-server mode)
#   VS_FLAT_RADIUS=0           chunk radius to stream (0 keeps joins cheap)
#   VS_RATE=15                 movement packets/s per bot
#   VS_SPEED=4                 bot walking speed in blocks/s
#   VS_WANDER=24               random-walk radius around each bot's start
#   VS_EDIT_RATE=0.1           random block edits per bot per second (0 off)
#   VS_EDIT_RADIUS=6           max distance from the bot for a block edit
#   VS_PLACE_BLOCK_ID=11045    hotbar block seeded for placement (rock-granite)
#   VS_LOAD_Y=100              fallback feet height until map chunks arrive
#   VS_JOIN_CONCURRENCY=64     bots downloading assets/chunks at once
#   VS_COUNT_ENTITIES=1        decode bulk positions and count updates
#   VS_UDP=1                   use the UDP movement channel in bots
#   VS_ATTACK=1                bots melee the next bot (combat test)
#   VS_PIN=1                   split server and bots across CPU cores
#   VS_PIN_CORES=1             pin visibility worker threads (owned-server mode)
#   VS_WORLD_DIR=...           reuse a world directory instead of a temp one
#   VS_KEEP_WORLD=1            keep the generated temp world
#   VS_REBUILD=1               force a cargo build before starting
#
# Logs and a summary are written to $TMPDIR/vs-loadtest-<timestamp>/.

set -euo pipefail

cd "$(dirname "$0")"

# Both the server and the load generator open one socket per client. Raise the
# soft limit before spawning either process.
ulimit -n "$(ulimit -Hn)" 2>/dev/null || true

ATTACH="${VS_ATTACH:-0}"
if [[ "${1:-}" == "attach" || "${1:-}" == "--attach" ]]; then
  ATTACH=1
  shift
fi

CLIENTS="${1:-${VS_CLIENTS:-300}}"
DURATION="${2:-${VS_DURATION:-0}}"
SPREAD="${3:-${VS_SPREAD:-40}}"
PORT="${VS_PORT:-42420}"
BIND="${VS_BIND:-127.0.0.1}"
RATE="${VS_RATE:-15}"
SPEED="${VS_SPEED:-4}"
WANDER="${VS_WANDER:-24}"
EDIT_RATE="${VS_EDIT_RATE:-0.1}"
EDIT_RADIUS="${VS_EDIT_RADIUS:-6}"
PLACE_BLOCK_ID="${VS_PLACE_BLOCK_ID:-11045}"
LOAD_Y="${VS_LOAD_Y:-100}"
JOIN_CONCURRENCY="${VS_JOIN_CONCURRENCY:-64}"
VISIBLE="${VS_VISIBLE_PLAYERS:-256}"
TRACKING="${VS_TRACKING_RANGE:-128}"
SNAPSHOT_HZ="${VS_SNAPSHOT_HZ:-30}"
SNAPSHOT_WORKERS="${VS_SNAPSHOT_WORKERS:-0}"
FLAT_RADIUS="${VS_FLAT_RADIUS:-0}"
COUNT_ENTITIES="${VS_COUNT_ENTITIES:-1}"
UDP="${VS_UDP:-0}"
ATTACK="${VS_ATTACK:-0}"
PIN_SET="${VS_PIN+x}"
PIN="${VS_PIN:-1}"
PIN_CORES="${VS_PIN_CORES:-1}"
KEEP_WORLD="${VS_KEEP_WORLD:-0}"
REBUILD="${VS_REBUILD:-0}"

# The server is already running in attach mode; do not pin the load generator
# to a subset unless the user explicitly asks, because we cannot know where the
# server threads live.
if [[ "$ATTACH" == 1 && -z "$PIN_SET" ]]; then
  PIN=0
fi

if [[ "$DURATION" == 0 ]]; then
  DURATION_TEXT="until Ctrl-C"
else
  DURATION_TEXT="${DURATION}s"
fi

FIXTURE_DIR="${VS_FIXTURE_DIR:-fixtures/1.22.7-playing}"
ASSETS_FRAME="${VS_ASSETS_FRAME:-data/serverassets.frame}"
BIN_SERVER="target/release/vs-server"
BIN_LOAD="target/release/vs-load"
TMP_ROOT="${TMPDIR:-/tmp/opencode}"
mkdir -p "$TMP_ROOT"
RUN_DIR="$(mktemp -d "$TMP_ROOT/vs-loadtest-XXXXXX")"
SERVER_LOG="$RUN_DIR/server.log"
LOAD_LOG="$RUN_DIR/load.log"
SUMMARY="$RUN_DIR/summary.txt"

SERVER_PID=""
TEMP_WORLD=""
WORLD_DIR=""
LOAD_PID=""
SERVER_PREFIX=()
LOAD_PREFIX=()
CLEANED_UP=0

log() {
  printf '%s\n' "$*"
}

cleanup() {
  if [[ "$CLEANED_UP" == 1 ]]; then
    return
  fi
  CLEANED_UP=1
  trap - EXIT INT TERM

  # Stop the bots first so their leave/despawn traffic reaches the server
  # while it is still running.
  if [[ -n "$LOAD_PID" ]] && kill -0 "$LOAD_PID" 2>/dev/null; then
    kill -INT "$LOAD_PID" 2>/dev/null || true
    wait "$LOAD_PID" 2>/dev/null || true
  fi

  if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    local end_ticks peak_rss
    end_ticks="$(server_cpu_ticks "$SERVER_PID")"
    peak_rss="$(awk '/VmHWM/ {print $2 " " $3}' "/proc/$SERVER_PID/status" 2>/dev/null || true)"
    kill -TERM "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
    if [[ -n "${START_TICKS:-}" && -n "$end_ticks" ]]; then
      local hz cores
      hz="$(getconf CLK_TCK 2>/dev/null || echo 100)"
      cores="$(awk -v d="$((end_ticks - START_TICKS))" -v h="$hz" 'BEGIN { printf "%.2f", d / h }')"
      {
        echo "server_cpu_seconds=$cores"
        echo "server_peak_rss=${peak_rss:-unknown}"
        echo "server_visible_cap=$VISIBLE"
        echo "clients=$CLIENTS"
        echo "duration_s=$DURATION"
        echo "spread=$SPREAD"
        echo "rate_hz=$RATE"
        echo "server_log=$SERVER_LOG"
        echo "load_log=$LOAD_LOG"
      } >"$SUMMARY"
      log ""
      log "Server CPU time used: ${cores}s"
      log "Server peak RSS:     ${peak_rss:-unknown}"
    fi
  elif [[ "$ATTACH" == 1 ]]; then
    log ""
    log "Attach mode: the existing server on $BIND:$PORT was left running."
  fi

  if [[ -n "$TEMP_WORLD" && "$KEEP_WORLD" != 1 ]]; then
    rm -rf "$TEMP_WORLD"
  elif [[ -n "$TEMP_WORLD" ]]; then
    log "Temp world kept: $TEMP_WORLD"
  fi

  log "Run directory: $RUN_DIR"
  if [[ -f "$SUMMARY" ]]; then
    log "Summary: $SUMMARY"
  fi
}

trap cleanup EXIT INT TERM

# ---------------------------------------------------------------------------
# CPU placement
# ---------------------------------------------------------------------------

expand_cpulist() {
  local list="$1" part start end
  local IFS=','
  for part in $list; do
    if [[ "$part" == *-* ]]; then
      start="${part%-*}"
      end="${part#*-}"
      for ((i = start; i <= end; i++)); do
        printf '%s\n' "$i"
      done
    elif [[ -n "$part" ]]; then
      printf '%s\n' "$part"
    fi
  done
}

cpulist_of() {
  local n=$#
  local out="" i
  for ((i = 0; i < n; i++)); do
    [[ -n "$out" ]] && out+=","
    out+="$1"
    shift
  done
  printf '%s' "$out"
}

setup_cpu_split() {
  if [[ "$PIN" != 1 ]]; then
    log "CPU pinning disabled (VS_PIN=0)"
    return
  fi
  if ! command -v taskset >/dev/null 2>&1; then
    log "taskset not found; CPU pinning disabled"
    return
  fi

  local affinity
  affinity="$(taskset -pc $$ 2>/dev/null | sed 's/^.*: //' || true)"
  if [[ -z "$affinity" ]]; then
    log "Could not read CPU affinity; pinning disabled"
    return
  fi

  mapfile -t AFFINITY_CPUS < <(expand_cpulist "$affinity")
  local total="${#AFFINITY_CPUS[@]}"
  if ((total < 6)); then
    log "Only $total CPU(s) available; CPU split disabled"
    return
  fi

  # Give the server most of the machine and reserve a quarter (at least two
  # CPUs) for the synthetic clients. For 14 CPUs this is 10 server / 4 bots.
  local load_count=$((total / 4))
  ((load_count < 2)) && load_count=2
  ((load_count > total - 2)) && load_count=$((total - 2))
  local server_count=$((total - load_count))

  local server_cpus=("${AFFINITY_CPUS[@]:0:server_count}")
  local load_cpus=("${AFFINITY_CPUS[@]:server_count:load_count}")
  SERVER_PREFIX=(taskset -c "$(cpulist_of "${server_cpus[@]}")")
  LOAD_PREFIX=(taskset -c "$(cpulist_of "${load_cpus[@]}")")

  log "CPU split: server=${SERVER_PREFIX[1]}  load=${LOAD_PREFIX[1]}"
}

# ---------------------------------------------------------------------------
# Build and prepare
# ---------------------------------------------------------------------------

BUILD_BINS=(--bin vs-load)
if [[ "$ATTACH" != 1 ]]; then
  BUILD_BINS+=(--bin vs-server)
fi
if [[ "$REBUILD" == 1 || ! -x "$BIN_LOAD" || ( "$ATTACH" != 1 && ! -x "$BIN_SERVER" ) ]]; then
  log "Building release binaries..."
  cargo build --release "${BUILD_BINS[@]}"
else
  # Cargo is cheap when everything is current, and this avoids stale binaries
  # after a source edit.
  cargo build --release "${BUILD_BINS[@]}" >/dev/null
fi

# If something is already listening on the target port, put the bots on that
# server instead of starting a second, unreachable one.
if [[ "$ATTACH" != 1 ]] && (exec 3<>"/dev/tcp/$BIND/$PORT") 2>/dev/null; then
  log "A server is already listening on $BIND:$PORT; attaching bots to it."
  ATTACH=1
fi

if [[ "$ATTACH" == 1 && -z "$PIN_SET" ]]; then
  PIN=0
fi

setup_cpu_split

if pgrep -f 'target/release/vs-load' >/dev/null 2>&1; then
  log "WARNING: another vs-load process is already running."
  log "         Bots from the other run will despawn when that run ends; stop it first for a clean count."
fi

if [[ "$ATTACH" == 1 ]]; then
  if ! (exec 3<>"/dev/tcp/$BIND/$PORT") 2>/dev/null; then
    log "No server is listening on $BIND:$PORT." >&2
    log "Start one with ./RUN.sh (or set VS_PORT/VS_BIND), then rerun attach mode." >&2
    exit 1
  fi

  log ""
  log "Attaching synthetic clients to an existing server"
  log "  clients:        $CLIENTS"
  log "  duration:       $DURATION_TEXT"
  log "  spread:         $SPREAD blocks"
  log "  bot height:     $LOAD_Y (fallback until map chunks arrive)"
  log "  movement rate:  ${RATE} Hz"
  log "  walk speed:     ${SPEED} blocks/s"
  log "  wander radius:  $WANDER blocks"
  log "  block edits:    $EDIT_RATE/s per bot, radius $EDIT_RADIUS"
  log "  join parallel:  $JOIN_CONCURRENCY"
  log "  server:         $BIND:$PORT"
  log "  logs:           $RUN_DIR"
  log "  fds:            $(ulimit -n)"
  log ""
  log "The running server needs max_clients >= $CLIENTS (VS_MAX_CLIENTS)"
  log "and at least $((CLIENTS + 64)) file descriptors."
  log ""
else
  if [[ ! -f "$FIXTURE_DIR/manifest.json" || ! -f "$FIXTURE_DIR/frames.bin" ]]; then
    log "Missing capture fixture: $FIXTURE_DIR" >&2
    exit 1
  fi

  if [[ ! -f "$FIXTURE_DIR/worldconfig.bin" && -f fixtures/1.22.7-join/worldconfig.bin ]]; then
    cp fixtures/1.22.7-join/worldconfig.bin "$FIXTURE_DIR/worldconfig.bin"
  fi

  if [[ ! -f "$ASSETS_FRAME" ]]; then
    log "Extracting full ServerAssets frame..."
    cargo run -q -p vs-assets --bin vsxtool -- extract \
      --capture "$FIXTURE_DIR" --out "$ASSETS_FRAME"
  fi

  if [[ -n "${VS_WORLD_DIR:-}" ]]; then
    WORLD_DIR="$VS_WORLD_DIR"
    mkdir -p "$WORLD_DIR"
    log "Using existing world directory: $WORLD_DIR"
  else
    TEMP_WORLD="$RUN_DIR/world"
    mkdir -p "$TEMP_WORLD"
    WORLD_DIR="$TEMP_WORLD"
  fi
fi

# ---------------------------------------------------------------------------
# Start server (owned-server mode only)
# ---------------------------------------------------------------------------

SERVER_ARGS=(
  --bind "$BIND"
  --port "$PORT"
  --fixture-dir "$FIXTURE_DIR"
  --flat-world
  --flat-radius "$FLAT_RADIUS"
  --max-clients "$((CLIENTS + 32))"
  --visible-players "$VISIBLE"
  --tracking-range "$TRACKING"
  --snapshot-hz "$SNAPSHOT_HZ"
  --snapshot-workers "$SNAPSHOT_WORKERS"
  --world-dir "$WORLD_DIR"
)

SERVER_ENV=(env "RUST_LOG=${RUST_LOG:-vs_server=info}")

if [[ "$PIN_CORES" == 1 ]]; then
  SERVER_ENV+=("VS_PIN_CORES=true")
else
  SERVER_ENV+=("VS_PIN_CORES=false")
fi

if [[ "$ATTACH" != 1 ]]; then
  log ""
  log "Starting a throwaway load-test server"
  log "  clients:        $CLIENTS"
  log "  duration:       $DURATION_TEXT"
  log "  spread:         $SPREAD blocks"
  log "  bot height:     $LOAD_Y (fallback until map chunks arrive)"
  log "  movement rate:  ${RATE} Hz"
  log "  walk speed:     ${SPEED} blocks/s"
  log "  wander radius:  $WANDER blocks"
  log "  block edits:    $EDIT_RATE/s per bot, radius $EDIT_RADIUS"
  log "  visible cap:    $VISIBLE"
  log "  tracking:       $TRACKING blocks"  log "  snapshots:      ${SNAPSHOT_HZ} Hz"
  log "  workers:        $SNAPSHOT_WORKERS (0 = auto)"
  log "  chunk radius:   $FLAT_RADIUS"
  log "  server:         $BIND:$PORT"
  log "  world:          $WORLD_DIR"
  log "  logs:           $RUN_DIR"
  log "  fds:            $(ulimit -n)"
  log ""
  log "Connect the official client to $BIND:$PORT to see the bots."
  log "To add bots to an already-running server instead, use: ./LOADTEST.sh attach"
  log ""

  if ((${#SERVER_PREFIX[@]})); then
    "${SERVER_PREFIX[@]}" "${SERVER_ENV[@]}" "$BIN_SERVER" "${SERVER_ARGS[@]}" \
      >"$SERVER_LOG" 2>&1 &
  else
    "${SERVER_ENV[@]}" "$BIN_SERVER" "${SERVER_ARGS[@]}" >"$SERVER_LOG" 2>&1 &
  fi
  SERVER_PID=$!
fi

server_cpu_ticks() {
  awk '{print $14 + $15}' "/proc/$1/stat" 2>/dev/null || echo 0
}

if [[ "$ATTACH" != 1 ]]; then
  READY=0
  for _ in $(seq 1 900); do
    if ! kill -0 "$SERVER_PID" 2>/dev/null; then
      log "Server exited during startup:" >&2
      tail -40 "$SERVER_LOG" >&2 || true
      exit 1
    fi
    if grep -q "listening on" "$SERVER_LOG"; then
      READY=1
      break
    fi
    sleep 0.1
  done
  if [[ "$READY" != 1 ]]; then
    log "Server did not become ready in 90s:" >&2
    tail -40 "$SERVER_LOG" >&2 || true
    exit 1
  fi

  START_TICKS="$(server_cpu_ticks "$SERVER_PID")"
fi

# ---------------------------------------------------------------------------
# Run load
# ---------------------------------------------------------------------------

LOAD_ARGS=(
  --host "$BIND"
  --port "$PORT"
  --clients "$CLIENTS"
  --spread "$SPREAD"
  --y "$LOAD_Y"
  --rate "$RATE"
  --speed "$SPEED"
  --wander "$WANDER"
  --edit-rate "$EDIT_RATE"
  --edit-radius "$EDIT_RADIUS"
  --place-block-id "$PLACE_BLOCK_ID"
  --join-concurrency "$JOIN_CONCURRENCY"
  --duration "$DURATION"
)
if [[ "$COUNT_ENTITIES" == 1 ]]; then
  LOAD_ARGS+=(--count-entities)
fi
if [[ "$UDP" == 1 ]]; then
  LOAD_ARGS+=(--udp)
fi
if [[ "$ATTACK" == 1 ]]; then
  LOAD_ARGS+=(--attack)
fi

set +e
if ((${#LOAD_PREFIX[@]})); then
  "${LOAD_PREFIX[@]}" "$BIN_LOAD" "${LOAD_ARGS[@]}" > >(tee "$LOAD_LOG") 2>&1 &
else
  "$BIN_LOAD" "${LOAD_ARGS[@]}" > >(tee "$LOAD_LOG") 2>&1 &
fi
LOAD_PID=$!
wait "$LOAD_PID"
LOAD_STATUS=$?
LOAD_PID=""
set -e

if [[ "$LOAD_STATUS" != 0 ]]; then
  log "Load client exited with status $LOAD_STATUS" >&2
fi

if [[ -f "$SUMMARY" ]]; then
  log ""
  cat "$SUMMARY"
fi

exit "$LOAD_STATUS"
