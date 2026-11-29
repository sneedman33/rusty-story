# 1.22.7 join capture

Complete handshake plus `RequestJoin` and the full world-load sequence,
captured from the official Vintage Story 1.22.7 dedicated server on
2026-11-07 with `VerifyPlayerAuth=false` and whitelist disabled.

## Files

* `manifest.json` — target, frame offsets/lengths, hashes and field summaries.
* `frames.bin` — concatenated raw wire payloads (zstd-compressed frames are
  stored compressed at the recorded offset).

`frames.bin` is ~1.6 MB because it contains the compressed `ServerAssets`
frame. The decompressed assets packet is ~31.6 MB and is not stored; use
`zstandard` to decompress the frame from the manifest offset.

## Reproduce

```bash
python3 tools/probe/capture_handshake.py \
  --port 42499 --join --out fixtures/1.22.7-join
```

## Frames

| # | Direction | Bytes | Compressed | Raw | Dispatch id | Payload |
| ---: | --- | ---: | --- | ---: | ---: | --- |
| 0 | server | 44 | no | 44 | 77 | `TokenAnswer` |
| 1 | server | 37 | no | 37 | 51 | `EntityPosition` |
| 2 | server | 1474 | yes | 1664 | 1 | `ServerIdentification` |
| 3 | server | 6 | no | 6 | 73 | `ServerReady` |
| 4 | client | 8 | no | 8 | 11 | `RequestJoin` |
| 5 | server | 655 | no | 655 | 56 | `NetworkChannels` |
| 6 | server | 15 | no | 15 | 4 | `LevelInitialize` |
| 7 | server | 28 | no | 28 | 5 | `LevelDataChunk` 100% |
| 8 | server | 1409 | yes | 1533 | 21 | `WorldMetaData` |
| 9 | server | 1,584,210 | yes | 31,580,500 | 19 | `ServerAssets` |
| 10 | server | 1428 | yes | 2234 | 40 | `Entities` |
| 11 | server | 40 | no | 40 | 13 | `Calendar` |
| 12 | server | 120 | no | 120 | 65 | `Ambient` |
| 13–25 | server | 12–2,655 | mixed | 12–23,343 | 55 | `CustomPacket` (mod channels) |
| 26 | server | 793 | no | 793 | 41 | `PlayerData` |
| 27 | server | 8 | no | 8 | 53 | `SelectedHotbarSlot` |
| 28 | server | 5 | no | 5 | 6 | `LevelFinalize` |

The `ServerAssets` payload contains 14,091 blocks, 4,469 items, 820 entity
types, 7 recipe registries and 2 tag registries. See
`docs/protocol/asset-model.md`.

## Validate

```bash
python3 tools/probe/validate_capture.py --capture fixtures/1.22.7-join
```

The validator decompresses the frames and asserts that every protobuf field
number is present in `docs/protocol/vintage_story_1.22.7.desc`.
