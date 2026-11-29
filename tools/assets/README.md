# Asset tools

## Build a minimal flat-world asset frame

`build_minimal_assets.py` copies selected raw entries from the official
`ServerAssets` frame into a small standalone frame. It preserves the game's
exact wire encoding for the copied messages.

Prerequisite: a Python protobuf module for the schema.

```bash
protoc --proto_path=docs/protocol --python_out=/tmp/pyproto \
  docs/protocol/vintage_story_1.22.7.proto

PYTHONPATH=/tmp/pyproto python3 tools/assets/build_minimal_assets.py \
  --frame data/serverassets.frame \
  --out data/minimal-assets.frame
```

The current minimal frame contains:

* blocks: `air`, `rock-granite`, `soil-medium-normal`
* items: `air`, `stone-granite`
* entities: `player`, `item`
* both tag registries

Use it with:

```bash
./target/release/vs-server \
  --fixture-dir fixtures/1.22.7-playing \
  --assets-frame data/minimal-assets.frame \
  --flat-world
```

This is a development bridge for the flat-world prototype, not the final
vanilla JSON asset pipeline.
