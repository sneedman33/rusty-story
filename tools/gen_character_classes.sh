#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
node tools/gen_character_classes.js \
  extracted-client/assets/survival/config/traits.json \
  extracted-client/assets/survival/config/characterclasses.json \
  data/character-classes.json
