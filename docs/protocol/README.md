# Vintage Story 1.22.7 protocol reference

This directory is the implementation contract for Rusty Story, a compatible Rust server.

## Documents

| Document | Contents |
| --- | --- |
| [wire-format.md](wire-format.md) | TCP framing, zstd, packet size limits, protobuf encoding, auth |
| [join-flow.md](join-flow.md) | connection state machine and exact login/join sequence |
| [asset-model.md](asset-model.md) | `ServerAssets` structure and how vanilla assets map into it |
| [packet-ids.md](packet-ids.md) | generated client/server dispatch ids and envelope tags |
| [version-diff.md](version-diff.md) | 1.22.7 changes vs the public 1.21 schema |
| [reference.md](reference.md) | decompiled source tree and key classes |
| [vintage_story_1.22.7.proto](vintage_story_1.22.7.proto) | generated protobuf schema |
| [vintage_story_1.22.7.desc](vintage_story_1.22.7.desc) | compiled descriptor set used by the validator |
| [schema-1.22.7.json](schema-1.22.7.json) | machine-readable schema with field metadata |

## Evidence

* `fixtures/1.22.7-handshake` — real local capture of
  `LoginTokenQuery` through `ServerReady`.
* `fixtures/1.22.7-join` — full capture through `LevelFinalize`, including
  the 31.6 MB decompressed `ServerAssets` packet.
* Source assemblies: `extracted/VintagestoryLib.dll` and friends.
* Decompiled reference: `reference/decompiled/` (local, gitignored).

## Regenerate

```bash
.venv/bin/python tools/schema-gen/generate_schema.py \
  --dll extracted/VintagestoryLib.dll \
  --proto docs/protocol/vintage_story_1.22.7.proto \
  --ids docs/protocol/packet-ids.md \
  --json docs/protocol/schema-1.22.7.json \
  --check
```

## Fixed facts

* TCP port 42420; 4-byte **big-endian** length prefix; high bit = zstd.
* Compression threshold 1460 bytes; zstd level `-3`.
* Initial packet size limit 5000 bytes; after identification 1,000,000
  (creative: unlimited).
* `Client.Id` is tag 1; `Server.Id` is tag 90; both default to 1 and are
  omitted when 1.
* Network version `1.22.6`; game version `1.22.7`.
* Game assets are not streamed as files; one `ServerAssets` packet carries
  the registries.
