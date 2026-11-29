# Phase 2: asset registry

Phase 2 has started. The server no longer needs the fixture manifest to
locate and serve `ServerAssets`; it can load a standalone asset frame and
inspect the parsed registry.

## Completed

* `crates/vs-assets/`:
  * parses a complete `ServerAssets` wire frame
  * decompresses zstd
  * builds block-id, block-code, item-id, item-code and entity-code maps
  * exposes recipe and tag registries
  * treats omitted zero ids as `0` (`air` arrives without an explicit id)
* `vsxtool` CLI:
  * `info`
  * `extract`
  * `blocks`
  * `items`
  * `block --id/--code`
  * `item --id/--code`
  * `tags`
* `data/serverassets.frame`: standalone frame extracted from the official
  capture (14,091 blocks, 4,469 items, 820 entities, 7 recipe registries,
  2 tag registries)
* `vs-server` loads `data/serverassets.frame` by default via
  `--assets-frame`, builds an `AssetRegistry`, and serves the frame exactly
  as captured.

Example:

```bash
cargo run -p vs-assets --bin vsxtool -- extract \\
  --capture fixtures/1.22.7-playing --out data/serverassets.frame

cargo run -p vs-assets --bin vsxtool -- info
cargo run -p vs-assets --bin vsxtool -- block --id 0
cargo run -p vs-assets --bin vsxtool -- block --code soil-medium-none
```

## Minimal generated asset frame

`tools/assets/build_minimal_assets.py` builds a 14 KB `ServerAssets` frame by
copying selected raw entries from the official frame:

* blocks: `air`, `rock-granite`, `soil-medium-normal`
* items: `air`, `stone-granite`
* entities: `player`, `item`
* both tag registries

```bash
protoc --proto_path=docs/protocol --python_out=/tmp/pyproto \
  docs/protocol/vintage_story_1.22.7.proto
PYTHONPATH=/tmp/pyproto python3 tools/assets/build_minimal_assets.py \
  --frame data/serverassets.frame --out data/minimal-assets.frame

./target/release/vs-server \
  --fixture-dir fixtures/1.22.7-playing \
  --assets-frame data/minimal-assets.frame \
  --flat-world
```

This is enough for the flat-world prototype's block ids and player entity
type. It is not yet a complete vanilla asset set.

## Still captured, not generated

`ServerAssets` is still served from the extracted official frame. The next
step is to build the same message from the vanilla JSON tree:

1. scan `assets/game`, `assets/creative`, `assets/survival`
2. resolve variants and JSON patches in the official order
3. assign stable block and item ids
4. build `BlockType`, `ItemType`, `EntityType`, `Recipes` and `TagRegistry`
5. serialize with the game's negative-`int32` encoding

The registry already gives us the target counts and id/code mappings to
validate against the official capture while that loader is built.

## Why the frame is replayed raw

The game encodes negative `int32` as a 5-byte varint; standard protobuf uses
a 10-byte sign-extended varint. Re-encoding the captured asset message with
`prost` changes bytes and can break the client. The asset frame is therefore
stored and served raw. The eventual JSON serializer must implement the game's
int32 encoding explicitly. See `docs/protocol/wire-format.md`.

## Verify

```bash
cargo test -p vs-assets
cargo run -p vs-assets --bin vsxtool -- info
```
