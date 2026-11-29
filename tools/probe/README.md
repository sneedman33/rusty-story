# Protocol probes

## Capture a handshake

```bash
python3 -m venv .venv
. .venv/bin/activate
pip install zstandard protobuf

.venv/bin/python tools/probe/capture_handshake.py \
  --port 42420 --out fixtures/1.22.7-handshake
```

The probe sends `LoginTokenQuery` and `PlayerIdentification` and stops at
`ServerReady`. Output is `manifest.json` (metadata, offsets, hashes) plus
`frames.bin` (raw wire payloads).

To capture the complete world load through `LevelFinalize`:

```bash
.venv/bin/python tools/probe/capture_handshake.py \
  --port 42420 --join --out fixtures/1.22.7-join

# Join, play, then send a TCP position packet one chunk east.
.venv/bin/python tools/probe/capture_handshake.py \
  --port 42420 --join --playing --move-x 512032 --move-z 512000 \
  --out /tmp/rust-move
```

## Validate a capture against the schema

```bash
.venv/bin/python tools/probe/validate_capture.py \
  --capture fixtures/1.22.7-handshake
```

`--playing-timeout` is an overall capture window, not a per-frame idle
timeout, so periodic server pings do not keep the probe open indefinitely.

The validator loads the checked-in descriptor set
`docs/protocol/vintage_story_1.22.7.desc`, parses the frames with the
generated protobuf classes, and walks the raw wire fields against the
descriptor. It fails if any field number is unknown.

## Rebuild the descriptor set

```bash
protoc --proto_path=docs/protocol \
  --descriptor_set_out=docs/protocol/vintage_story_1.22.7.desc \
  docs/protocol/vintage_story_1.22.7.proto
```
