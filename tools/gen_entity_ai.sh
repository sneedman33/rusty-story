#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
cargo run -q -p vs-assets --bin vsxtool -- entities --json --limit 2000 > /tmp/vs-compiled-entities.jsonl
node tools/gen_entity_ai.js /tmp/vs-compiled-entities.jsonl extracted-client/assets/survival/entities data/entity-ai.json
