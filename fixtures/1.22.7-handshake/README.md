# 1.22.7 handshake capture

Captured from the official Vintage Story 1.22.7 dedicated server on
2026-11-07 with `VerifyPlayerAuth=false` and whitelist disabled.

## Files

* `manifest.json` — target, frame offsets/lengths, hashes and field summaries.
* `frames.bin` — concatenated raw wire payloads (zstd-compressed frames are
  stored compressed at the recorded offset).

## Reproduce

```bash
# Start the official server (from the extracted directory)
DOTNET_ROOT=/path/to/dotnet dotnet VintagestoryServer.dll \
  --dataPath /tmp/vsdata --port 42499 \
  --withconfig='{"VerifyPlayerAuth":false,"WhitelistMode":"Off","AdvertiseServer":false}'

# In another shell
python3 tools/probe/capture_handshake.py \
  --port 42499 --out fixtures/1.22.7-handshake
```

## Frames

| # | Direction | Bytes | Compressed | Raw | Dispatch id | Payload |
| ---: | --- | ---: | --- | ---: | ---: | --- |
| 0 | server | 44 | no | 44 | 77 | `TokenAnswer` |
| 1 | server | 37 | no | 37 | 51 | `EntityPosition` |
| 2 | server | 31 | no | 31 | 5 | `LevelDataChunk` 99% |
| 3 | server | 1474 | yes | 1664 | 1 | `ServerIdentification` |
| 4 | server | 6 | no | 6 | 73 | `ServerReady` |

The client-side `LoginTokenQuery` and `PlayerIdentification` frames are not
stored, but `capture_handshake.py` documents their exact bytes:

```
LoginTokenQuery:
  00 00 00 05  08 21 8A 02 00

PlayerIdentification (example identity, 60-byte payload):
  00 00 00 3C  08 01 12 38
                0A 06 31 2E 32 32 2E 37       MdProtocolVersion "1.22.7"
                12 09 50 72 6F 62 65 55 73 65 72  Playername "ProbeUser"
                32 0E 70 72 6F 62 65 2D 75 69 64 2D 30 30 30 31  PlayerUID
                38 80 01                      ViewDistance 128
                40 01                         RenderMetaBlocks 1
                4A 06 31 2E 32 32 2E 36       NetworkVersion "1.22.6"
                52 06 31 2E 32 32 2E 37       ShortGameVersion "1.22.7"
```

The server did not require the `Id` field on identification; it defaults to
1. The probe sends it explicitly for clarity.

## Notes

* Frame 3 is zstd-compressed; the manifest stores `decompressed_length` and
  `decompressed_sha256`.
* `ServerIdentification` omits `Id` because it equals the default 1.
* `EntityPosition` coordinates are fixed-point: X/Y/Z * 16384, yaw/pitch *
  1024.
