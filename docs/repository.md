# Repository layout and key facts

Moved here from the top-level README so it can grow with the project.

## Layout

```
crates/vs-proto/       generated protobuf messages
crates/vs-wire/        TCP framing + zstd
crates/vs-assets/      asset registry and vsxtool
crates/vs-server/      the Rusty Story server
docs/protocol/         protocol specification (start here)
docs/features.md       feature list and implementation status
docs/scalability.md    interest management, snapshot workers and load testing
docs/server-config.md  serverconfig.json keys and precedence
docs/server-commands.md chat and terminal command reference
docs/missing-features.md   per-feature missing/compatibility comments
docs/benchmarking.md   Rust vs vanilla performance benchmark
docs/connect-official-client.md  official-client connection recipe
fixtures/              captured packet sessions
tools/schema-gen/      regenerate the schema from VintagestoryLib.dll
tools/probe/           capture/validate handshakes
reference/             decompiled tree + artifact hashes (decompiled/ is local)
extracted/             unpacked server tarball (local, gitignored)
```

## Key facts

| Fact | Value |
| --- | --- |
| Transport | TCP, port 42420, no TLS |
| Frame header | 4-byte big-endian int; high bit = zstd-compressed |
| Compression | zstd level -3, threshold 1460 bytes |
| Initial packet limit | 5000 bytes |
| Post-identification limit | 1,000,000 bytes (creative: unlimited) |
| Envelope | protobuf; `Client.Id` tag 1, `Server.Id` tag 90, default 1 |
| Network version | `1.22.6` |
| Game version | `1.22.7` |
| Assets | one `ServerAssets` packet, not files |

Full detail and source references live in
[protocol/wire-format.md](protocol/wire-format.md) and
[protocol/reference.md](protocol/reference.md).