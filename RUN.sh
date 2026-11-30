#!/usr/bin/env bash
# Launch the Rust Vintage Story 1.22.7 server.
#
# Usage:
#   ./RUN.sh                 # official world: existing save, else a new generated world
#   ./RUN.sh official        # same as above
#   ./RUN.sh official 12345  # new generated world with seed 12345
#   ./RUN.sh fresh           # force a new generated world (alias: new, scratch)
#   ./RUN.sh fresh 12345     # new generated world with seed 12345
#   ./RUN.sh fresh random    # new generated world with a server-chosen random seed
#   ./RUN.sh official random # same, ignoring any existing save
#   ./RUN.sh official /saves/MyWorld.vcdbs  # explicit official save
#   ./RUN.sh flat            # generated flat test world
#   ./RUN.sh flat 3          # generated flat world, radius 3
#   ./RUN.sh replay          # replay the captured fixture world
#
# The seed can also be supplied with VS_SEED. It only applies when a new world
# is generated; an existing .vcdbs keeps its own seed.
#
# Environment overrides:
#   VS_BIND=0.0.0.0 VS_PORT=42420 VS_FLAT_RADIUS=2 VS_CHUNK_RADIUS=4 RUST_LOG=debug ./RUN.sh
#   VS_WORLD_DIR=world-seed-12345 VS_SEED=12345 ./RUN.sh fresh
#   VS_NEW_WORLD=true ./RUN.sh        # ignore any existing save
#   VS_LOG=server.log VS_NO_TUI=true ./RUN.sh   # plain output, no footer console
#   VS_STATS_INTERVAL=1 ./RUN.sh      # full metric log lines every second

set -euo pipefail

cd "$(dirname "$0")"

# One descriptor per client plus the asset/world files. The usual soft limit
# of 1024 is too small for a 1k-connection load test.
ulimit -n "$(ulimit -Hn)" 2>/dev/null || true

MODE="${1:-official}"
POSITIONAL="${2:-}"
FLAT_RADIUS="${VS_FLAT_RADIUS:-2}"
BIND="${VS_BIND:-}"
PORT="${VS_PORT:-}"
FIXTURE_DIR="${VS_FIXTURE_DIR:-fixtures/1.22.7-playing}"
BIN="target/release/vs-server"
LOG="${VS_LOG:-server.log}"
WORLD_DIR="${VS_WORLD_DIR:-world}"
GAME_MODE="${VS_GAME_MODE:-survival}"
CONFIG="${VS_CONFIG:-serverconfig.json}"
SEED="${VS_SEED:-}"
SAVE_FILE="${VS_SAVE_FILE:-}"
NEW_WORLD="${VS_NEW_WORLD:-0}"
RANDOM_SEED="${VS_RANDOM_SEED:-0}"

case "${NEW_WORLD,,}" in
  1|true|yes|on|y) NEW_WORLD=1 ;;
  *) NEW_WORLD=0 ;;
esac
case "${RANDOM_SEED,,}" in
  1|true|yes|on|y) RANDOM_SEED=1 ;;
  *) RANDOM_SEED=0 ;;
esac

case "$MODE" in
  auto) MODE=official ;;
  new|scratch|generate|worldgen) MODE=fresh ;;
esac

# Refuse to start a second server on the same TCP port. Running two servers
# against the same world directory can move/overwrite the world and makes
# class/chunk saves appear to vanish.
EFFECTIVE_PORT="${PORT:-}"
if [[ -z "$EFFECTIVE_PORT" && -f "$CONFIG" ]] && command -v python3 >/dev/null 2>&1; then
  EFFECTIVE_PORT="$(
    python3 -c 'import json,sys
try:
    data=json.load(open(sys.argv[1]))
except Exception:
    data={}
port=data.get("Port", data.get("port", ""))
print(port if isinstance(port, int) or (isinstance(port, str) and port.isdigit()) else "")' "$CONFIG" 2>/dev/null || true
  )"
fi
if [[ -n "$EFFECTIVE_PORT" ]] && command -v ss >/dev/null 2>&1; then
  if ss -H -ltn "sport = :$EFFECTIVE_PORT" 2>/dev/null | grep -q .; then
    echo "A server is already listening on TCP port $EFFECTIVE_PORT." >&2
    echo "Stop the existing server before starting another one; otherwise it can overwrite" >&2
    echo "the same world directory and make saved classes/chunks appear to disappear." >&2
    exit 1
  fi
fi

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

# The server owns the log file so the terminal stays a real TTY for the
# interactive footer console. Do not pipe stdout through `tee`.
if [[ -n "$LOG" ]]; then
  ARGS+=(--log-file "$LOG")
fi

# Only override bind/port when the environment explicitly requests it;
# otherwise serverconfig.json (or the built-in defaults) supplies them.
if [[ -n "$BIND" ]]; then
  ARGS+=(--bind "$BIND")
fi
if [[ -n "$PORT" ]]; then
  ARGS+=(--port "$PORT")
fi

# Resolve the world source. Official mode uses an existing .vcdbs when it can
# find one and otherwise generates a new world; `fresh` always generates one.
case "$MODE" in
  official)
    if [[ -n "$POSITIONAL" ]]; then
      if [[ "${POSITIONAL,,}" == "random" ]]; then
        RANDOM_SEED=1
        NEW_WORLD=1
      elif [[ "$POSITIONAL" =~ ^-?[0-9]+$ ]]; then
        SEED="$POSITIONAL"
        NEW_WORLD=1
      elif [[ -e "$POSITIONAL" || "$POSITIONAL" == *.vcdbs ]]; then
        SAVE_FILE="$POSITIONAL"
      else
        echo "Expected a .vcdbs save, a numeric seed, or 'random', got: $POSITIONAL" >&2
        exit 2
      fi
    fi
    if [[ "$NEW_WORLD" == 1 ]]; then
      SAVE_FILE=""
    elif [[ -n "$SAVE_FILE" ]]; then
      :
    elif [[ -f "$WORLD_DIR/world.vcdbs" ]]; then
      SAVE_FILE="$WORLD_DIR/world.vcdbs"
    elif [[ -f "$WORLD_DIR/world.seed" ]]; then
      # A generated world in the configured world directory takes precedence
      # over a save that happens to sit in the working directory.
      NEW_WORLD=1
    else
      CANDIDATES=()
      while IFS= read -r -d '' file; do
        CANDIDATES+=("$file")
      done < <(find Saves . -maxdepth 1 -type f -name '*.vcdbs' -print0 2>/dev/null)
      if [[ ${#CANDIDATES[@]} -eq 1 ]]; then
        SAVE_FILE="${CANDIDATES[0]}"
      fi
    fi
    if [[ -z "$SAVE_FILE" && "$NEW_WORLD" != 1 ]]; then
      NEW_WORLD=1
    fi
    ;;
  fresh)
    if [[ -n "$POSITIONAL" ]]; then
      if [[ "${POSITIONAL,,}" == "random" ]]; then
        RANDOM_SEED=1
        SEED=""
      elif [[ "$POSITIONAL" =~ ^-?[0-9]+$ ]]; then
        SEED="$POSITIONAL"
      else
        echo "Expected a numeric seed or 'random' for fresh mode, got: $POSITIONAL" >&2
        exit 2
      fi
    fi
    if [[ -n "$SAVE_FILE" ]]; then
      echo "fresh mode ignores VS_SAVE_FILE=$SAVE_FILE" >&2
      SAVE_FILE=""
    fi
    NEW_WORLD=1
    ;;
  flat)
    if [[ -n "$POSITIONAL" ]]; then
      FLAT_RADIUS="$POSITIONAL"
    fi
    # A flat test world must not hand chunk generation to native worldgen.
    NEW_WORLD=0
    export VS_WORLDGEN=false
    ;;
  replay)
    # The capture already contains terrain; do not start native worldgen.
    NEW_WORLD=0
    export VS_WORLDGEN=false
    ;;
  *)
    echo "Usage: $0 [official|fresh|flat|replay] [seed|save-file|radius]" >&2
    exit 2
    ;;
esac

if [[ "$RANDOM_SEED" == 1 && "$NEW_WORLD" != 1 ]]; then
  echo "Random seed ignored because an existing save is being loaded." >&2
  RANDOM_SEED=0
fi

if [[ "$NEW_WORLD" == 1 ]]; then
  # Native worldgen reads the extracted 1.22.7 asset tree. Resolve the same
  # precedence the server uses: environment, server config, then default.
  WORLDGEN_ASSETS="${VS_WORLDGEN_ASSETS:-}"
  if [[ -z "$WORLDGEN_ASSETS" && -f "$CONFIG" ]] && command -v python3 >/dev/null 2>&1; then
    WORLDGEN_ASSETS="$(
      python3 -c 'import json,sys
try:
    data = json.load(open(sys.argv[1]))
except Exception:
    data = {}
value = data.get("worldgen_assets")
print(value if isinstance(value, str) and value else "")' "$CONFIG" 2>/dev/null || true
    )"
  fi
  WORLDGEN_ASSETS="${WORLDGEN_ASSETS:-extracted/assets}"
  if [[ ! -d "$WORLDGEN_ASSETS" ]]; then
    echo "Cannot generate a new world: native worldgen assets are missing." >&2
    echo "  expected: $WORLDGEN_ASSETS" >&2
    echo "Unpack the Vintage Story 1.22.7 server assets there, set worldgen_assets" >&2
    echo "in $CONFIG, or use VS_WORLDGEN_ASSETS=/path/to/assets." >&2
    echo "Other modes: ./RUN.sh flat, ./RUN.sh replay, or ./RUN.sh official <save.vcdbs>" >&2
    exit 1
  fi
  if [[ "$RANDOM_SEED" == 1 ]]; then
    SEED=""
    if [[ -z "${VS_WORLD_DIR:-}" ]]; then
      # A random regeneration should not inherit edits or player data from the
      # previous world. Keep the old directory as a timestamped backup.
      if [[ -e "$WORLD_DIR" ]]; then
        BACKUP="${WORLD_DIR}.old.$(date +%Y%m%d-%H%M%S)"
        mv "$WORLD_DIR" "$BACKUP"
        echo "Moved previous world to $BACKUP" >&2
      fi
    fi
  fi
  ARGS+=(--new-world --worldgen)
  if [[ "$RANDOM_SEED" == 1 ]]; then
    ARGS+=(--random-seed)
  elif [[ -n "$SEED" ]]; then
    ARGS+=(--seed "$SEED")
  fi
elif [[ -n "$SEED" && "$MODE" == official ]]; then
  echo "Ignoring VS_SEED=$SEED because an existing save is being loaded." >&2
  echo "Use ./RUN.sh fresh $SEED (or VS_WORLD_DIR=... ./RUN.sh fresh $SEED) for a new world." >&2
fi

case "$MODE" in
  replay)
    ARGS+=(--replay-world)
    ;;
  flat)
    ARGS+=(--flat-world --flat-radius "$FLAT_RADIUS")
    ;;
  official|fresh)
    if [[ "$NEW_WORLD" != 1 ]]; then
      ARGS+=(--save-file "$SAVE_FILE")
    fi
    ;;
esac

if [[ "${VS_STRICT_PACKETS:-0}" == "1" ]]; then
  ARGS+=(--strict-packets)
fi

if [[ -n "${RUST_LOG:-}" ]]; then
  export RUST_LOG
fi

MODE_LABEL="$MODE"
if [[ "$NEW_WORLD" == 1 && "$MODE" == official ]]; then
  MODE_LABEL="official (new world)"
fi

echo "Starting Vintage Story server"
if [[ "$NEW_WORLD" == 1 ]]; then
  echo "  mode:        $MODE_LABEL"
  if [[ "$RANDOM_SEED" == 1 ]]; then
    echo "  seed:        random (generated by server; saved in $WORLD_DIR/world.seed)"
  elif [[ -n "$SEED" ]]; then
    echo "  seed:        $SEED"
  elif [[ -f "$WORLD_DIR/world.seed" ]]; then
    echo "  seed:        $(cat "$WORLD_DIR/world.seed") (saved in $WORLD_DIR/world.seed)"
  else
    echo "  seed:        <serverconfig>"
  fi
elif [[ -n "$SAVE_FILE" ]]; then
  echo "  mode:        $MODE ($SAVE_FILE)"
else
  echo "  mode:        $MODE"
fi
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

exec "$BIN" "${ARGS[@]}"
