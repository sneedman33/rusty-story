#!/usr/bin/env bash
# Launch the Rust Vintage Story 1.22.7 server.
#
# Usage:
#   ./RUN.sh              # auto: your .vcdbs if present, otherwise the replay capture
#   ./RUN.sh flat         # generated flat world
#   ./RUN.sh flat 3       # generated flat world, radius 3
#   ./RUN.sh official     # official .vcdbs save (auto-detect world/, Saves/, or cwd)
#   ./RUN.sh official /saves/MyWorld.vcdbs  # explicit official save
#
# Environment overrides:
#   VS_BIND=0.0.0.0 VS_PORT=42420 VS_FLAT_RADIUS=2 VS_CHUNK_RADIUS=4 RUST_LOG=debug ./RUN.sh flat

set -euo pipefail

cd "$(dirname "$0")"

# One descriptor per client plus the asset/world files. The usual soft limit
# of 1024 is too small for a 1k-connection load test.
ulimit -n "$(ulimit -Hn)" 2>/dev/null || true

MODE="${1:-auto}"
FLAT_RADIUS="${2:-${VS_FLAT_RADIUS:-2}}"
BIND="${VS_BIND:-}"
PORT="${VS_PORT:-}"
FIXTURE_DIR="${VS_FIXTURE_DIR:-fixtures/1.22.7-playing}"
BIN="target/release/vs-server"
LOG="${VS_LOG:-server.log}"
WORLD_DIR="${VS_WORLD_DIR:-world}"
GAME_MODE="${VS_GAME_MODE:-survival}"
CONFIG="${VS_CONFIG:-serverconfig.json}"

if [[ "${VS_NO_BUILD:-0}" != 1 ]]; then
  # Cargo is fast when the binary is current; always building avoids running
  # an old binary after source changes.
  echo "Building release binary..."
  cargo build --release --bin vs-server
fi

if [[ ! -f "$FIXTURE_DIR/manifest.json" || ! -f "$FIXTURE_DIR/frames.bin" ]]; then
  echo "Missing capture fixture: $FIXTURE_DIR" >&2
  exit 1
fi

# The world config is needed for ServerIdentification/WorldMetaData.
if [[ ! -f "$FIXTURE_DIR/worldconfig.bin" && -f fixtures/1.22.7-join/worldconfig.bin ]]; then
  cp fixtures/1.22.7-join/worldconfig.bin "$FIXTURE_DIR/worldconfig.bin"
fi
if [[ ! -f "$FIXTURE_DIR/worldconfig.bin" ]]; then
  echo "Missing $FIXTURE_DIR/worldconfig.bin" >&2
  exit 1
fi

# The full official asset frame is the safest choice for a real client.
if [[ ! -f data/serverassets.frame ]]; then
  echo "Extracting full ServerAssets frame..."
  cargo run -q -p vs-assets --bin vsxtool -- extract \
    --capture "$FIXTURE_DIR" --out data/serverassets.frame
fi

ARGS=(
  --fixture-dir "$FIXTURE_DIR"
)

# Make the default config location explicit. The binary already defaults to
# serverconfig.json, but passing it here also covers launches through wrappers
# that change the working directory.
if [[ -f "$CONFIG" ]]; then
  ARGS+=(--config "$CONFIG")
else
  echo "No config file at $CONFIG; using built-in defaults" >&2
fi

# Only override bind/port when the environment explicitly requests it;
# otherwise serverconfig.json (or the built-in defaults) supplies them.
if [[ -n "$BIND" ]]; then
  ARGS+=(--bind "$BIND")
fi
if [[ -n "$PORT" ]]; then
  ARGS+=(--port "$PORT")
fi

# With no explicit mode, prefer the user's official save when exactly one is
# present. This keeps `./RUN.sh` from silently replaying the capture after a
# world has been copied next to the server.
if [[ "$MODE" == "auto" ]]; then
  CANDIDATES=()
  if [[ -n "${VS_SAVE_FILE:-}" ]]; then
    MODE=official
  elif [[ -f world/world.vcdbs ]]; then
    MODE=official
    VS_SAVE_FILE="world/world.vcdbs"
  else
    while IFS= read -r -d '' file; do
      CANDIDATES+=("$file")
    done < <(find Saves . -maxdepth 1 -type f -name '*.vcdbs' -print0 2>/dev/null)
    if [[ ${#CANDIDATES[@]} -eq 1 ]]; then
      MODE=official
      VS_SAVE_FILE="${CANDIDATES[0]}"
    else
      MODE=replay
    fi
  fi
fi

case "$MODE" in
  replay)
    ARGS+=(--replay-world)
    ;;
  flat)
    ARGS+=(--flat-world --flat-radius "$FLAT_RADIUS")
    ;;
  official)
    SAVE_FILE="${2:-${VS_SAVE_FILE:-}}"
    if [[ -n "$SAVE_FILE" ]]; then
      ARGS+=(--save-file "$SAVE_FILE")
    fi
    ;;
  *)
    echo "Usage: $0 [auto|replay|flat|official] [flat-radius|save-file]" >&2
    exit 2
    ;;
esac

if [[ "${VS_STRICT_PACKETS:-0}" == "1" ]]; then
  ARGS+=(--strict-packets)
fi

if [[ -n "${RUST_LOG:-}" ]]; then
  export RUST_LOG
fi

echo "Starting Vintage Story server"
echo "  mode:        $MODE${VS_SAVE_FILE:+ ($VS_SAVE_FILE)}"
echo "  listening:   ${BIND:-<serverconfig>}:${PORT:-<serverconfig>}"
echo "  fixture:     $FIXTURE_DIR"
echo "  config:      $CONFIG"
echo "  assets:      data/serverassets.frame"
echo "  game mode:   $GAME_MODE"
echo "  world:       $WORLD_DIR"
echo "  log:         $LOG"
echo "  fds:         $(ulimit -n)"
echo "  console:     interactive stdin (vs> prompt)"
echo "  load test:   ./LOADTEST.sh attach 300 60"
echo

# Keep the console output and a persistent log.
exec > >(tee -a "$LOG") 2>&1
exec "$BIN" "${ARGS[@]}"
