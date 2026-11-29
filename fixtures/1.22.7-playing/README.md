# 1.22.7 playing capture

Extends the join capture through `ClientLoaded`, `ClientPlaying`, welcome
chat, roles and land claims, then records the server's chunk/map streaming.

Captured from the official Vintage Story 1.22.7 dedicated server on
2026-11-07 with `VerifyPlayerAuth=false` and whitelist disabled.

## Files

* `manifest.json` — target, frame offsets/lengths, hashes and field summaries.
* `frames.bin` — concatenated raw wire payloads.
* Derived payload files used during early development:
  `worldconfig.bin`, `worldmetadata.pb`, `networkchannels.pb`,
  `entities.pb`, `calendar.pb`, `roles.pb`, `landclaims.pb`, `chatline.pb`.

## Frames

| # | Direction | Bytes | Compressed | Dispatch id | Payload |
| ---: | --- | ---: | --- | ---: | --- |
| 0 | server | 44 | no | 77 | `TokenAnswer` |
| 1 | server | 37 | no | 51 | `EntityPosition` |
| 2 | server | 31 | no | 5 | `LevelDataChunk` 99% |
| 3 | server | 1,474 | yes | 1 | `ServerIdentification` |
| 4 | server | 6 | no | 73 | `ServerReady` |
| 5 | client | 8 | no | 11 | `RequestJoin` |
| 6 | server | 655 | no | 56 | `NetworkChannels` |
| 7 | server | 15 | no | 4 | `LevelInitialize` |
| 8 | server | 28 | no | 5 | `LevelDataChunk` 100% |
| 9 | server | 1,409 | yes | 21 | `WorldMetaData` |
| 10 | server | 1,584,210 | yes | 19 | `ServerAssets` |
| 11 | server | 1,461 | yes | 40 | `Entities` |
| 12 | server | 40 | no | 13 | `Calendar` |
| 13 | server | 120 | no | 65 | `Ambient` |
| 14–26 | server | 12–2,655 | mixed | 55 | `CustomPacket` |
| 27 | server | 793 | no | 41 | `PlayerData` |
| 28 | server | 8 | no | 53 | `SelectedHotbarSlot` |
| 29 | server | 5 | no | 6 | `LevelFinalize` |
| 30 | client | 2 | no | 26 | `ClientLoaded` |
| 31 | client | 5 | no | 29 | `ClientPlaying` |
| 32 | server | 6 | no | 49 | `StopMovement` |
| 33 | server | 16 | no | 83 | `CalendarUpdate` |
| 34 | server | 60 | no | 8 | `ChatLine` (welcome) |
| 35–37 | server | 10–12,594 | mixed | 55 | `CustomPacket` |
| 38 | server | 171 | no | 76 | `Roles` |
| 39 | server | 62 | no | 75 | `LandClaims` |
| 40 | server | 42 | no | 13 | `Calendar` |
| 41 | server | 6 | no | 2 | `Ping` |
| 42+ | server | mixed | mixed | 42 / 17 / 10 | Map regions, player pings, chunks |

`ClientLoaded` has no payload field; frame 30 is only `Id = 26`.

## Reproduce

```bash
python3 tools/probe/capture_handshake.py \
  --port 42499 --join --playing --max-frames 60 \
  --out fixtures/1.22.7-playing
```

## Validate

```bash
python3 tools/probe/validate_capture.py --capture fixtures/1.22.7-playing
```
