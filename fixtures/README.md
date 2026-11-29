# Fixtures

All fixtures use the same layout:

* `manifest.json` — target, frame offsets/lengths, hashes and field summaries.
* `frames.bin` — concatenated raw wire payloads. Compressed frames are stored
  compressed; use the manifest offset and length, then zstd-decompress.

| Fixture | Covers |
| --- | --- |
| `1.22.7-handshake/` | `LoginTokenQuery` through `ServerReady` |
| `1.22.7-join/` | full `RequestJoin` and world load through `LevelFinalize`, including `ServerAssets` |
| `1.22.7-playing/` | join plus `ClientLoaded`/`ClientPlaying`, chat, roles, land claims, map regions and chunks |

Validate with:

```bash
python3 tools/probe/validate_capture.py --capture fixtures/1.22.7-join
```
