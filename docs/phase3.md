# Phase 3: experimental flat-world chunks

The server can now generate flat-world chunks instead of replaying captured
ones. This is still experimental and has not been verified with the GUI
client in this workspace.

## Flags

```bash
./target/release/vs-server \
  --fixture-dir fixtures/1.22.7-playing \
  --flat-world \
  --ground-y 100 \
  --flat-radius 2
```

* `--flat-world` generates a 3x3 (or radius-specified) chunk column around
  the spawn chunk, then streams new chunks when the client crosses a chunk
  boundary.
* `--ground-y` sets the global ground height (default 100).
* `--flat-radius` sets the chunk radius (default 2).
* The ground block is looked up from the asset registry as
  `rock-granite`, falling back to `soil-medium-normal`, then block id 1.

## Chunk format

Each chunk is 32x32x32 blocks. The block layer uses the game's
`ChunkDataLayer.Compress` format:

```
int32 -paletteBytes      // negative => uncompressed palette
int32 palette[0]         // air
int32 palette[1]         // ground block id
zstd(bit-packed indices) // 1024 ints = 4096 bytes for 1 bit/block
```

Index order is `x + z*32 + y*1024`.

Light data uses the separate light format:

```
Light    = zstd(bit-packed sunlight values)
LightSat = zstd(int32 palette [0, 22])
```

Empty chunks get full sunlight (`0xFF` bits, palette `[0, 22]`), matching
the official capture's empty chunks. Partial chunks (the surface chunk) get
light only for air blocks. Solid underground chunks send no light, matching
the official y=0..2 chunks.

## MapChunks

For every generated chunk column the server also sends a `MapChunk` (id 17):

* `Ymax = ground_y`
* `RainHeightMap` and `TerrainHeightMap` are 32×32 little-endian `ushort`
  arrays filled with `ground_y` (2048 bytes each)
* no structures or moddata

A radius-1 run sends 9 MapChunks before the 72 block chunks.

## MapRegions

When a fixture is loaded, the server replays the captured official
`MapRegion` (id 42) frames for the spawn regions. Without a fixture it
generates placeholder `MapRegion` messages containing zero-filled `IntMap`
entries with the official dimensions:

| Map | Size | Padding |
| --- | ---: | ---: |
| Landform | 40 | 4 |
| Forest | 17 | 0 |
| Climate | 20 | 2 |
| Geologic province | 14 | 3 |
| Ocean | 26 | 5 |

The placeholder maps are structurally valid but contain no real
climate/landform data. The captured frames are preferred because they are
known-good client input.

## Validation performed

A Rust-server capture with `--flat-world --flat-radius 1` produced 72 chunks
in 3 `Chunks` packets. A Python decoder decoded the block layers:

| Chunk Y | Blocks | Result |
| ---: | --- | --- |
| 0 | solid | 32,768 solid |
| 1 | solid | 32,768 solid |
| 2 | solid | 32,768 solid |
| 3 | partial | 4,096 solid (4 layers) |
| 4–7 | empty | 0 solid, full-sunlight light |

A second capture with MapChunks contained 9 `MapChunk` frames and 72 block
chunks. It also passes `tools/probe/validate_capture.py` with zero unknown
field numbers.

## TCP movement and chunk streaming

The server sends `RequestPositionTCP` (78) after `ClientPlaying`. Since UDP
is not implemented, this makes the client send position updates over TCP as
`Client{Id=35, UdpPacket{Id=2, EntityPosition}}`. The server reads the
fixed-point X/Z, computes the chunk coordinate, and sends a fresh
`MapChunk`/`Chunks` set when the chunk changes.

The probe can exercise this:

```bash
python3 tools/probe/capture_handshake.py --port 42420 --join --playing \
  --move-x 512032 --move-z 512000 --out /tmp/rust-move
```

The capture shows the initial spawn chunks, the client position packet, then
a second chunk set for the new chunk column.

Chat is also handled: `Client{Id=4, ChatLine}` is echoed back as a
`Server{Id=8, ChatLine}` with `<playername> message`.

The captured player entity and PlayerData are patched for the connecting
client's name/UID. Entity TreeAttribute strings are rewritten directly;
PlayerData is patched at the wire level so the captured inventory keeps the
game's 5-byte negative-int32 ItemClass values.

A dedicated writer task owns the TCP write half and drains an outbound
channel. A 10-second ping task enqueues `Server{Id=2, Ping}` without
cancelling the read loop. The final test capture contains the ping after
the movement, unload and chat frames. Already-sent MapChunks and block
chunks are de-duplicated: moving one chunk east sends 3 new MapChunks and 24
new block chunks rather than the full 9 + 72. Chunks and MapRegions outside
the new square are removed with `UnloadServerChunk` (11) and
`UnloadMapRegion` (74).

## Still missing

* Real climate/forest/landform/geologic data for generated (non-captured)
  regions; captured regions use official data.
* Client `PingReply` handling is currently a no-op; server pings are sent but
  not yet used for timeout detection.
* Distance culling is a simple square radius; no frustum/occlusion culling.
* Correct light propagation at the surface; current light is a simple
  air/full-sunlight approximation.
* Non-ground terrain layers, water, ores, decors, block entities and
  entities.
* Chunk persistence and block edits.
* GUI-client rendering verification. The server-side format and schema are
  validated, but the final visual check needs the real client.

## Next

1. Fill MapRegions with real climate/forest/landform values.
2. Implement chunk streaming around the player instead of a fixed square.
3. Replace the flat block column with a small terrain generator.
4. Verify with the real client and capture any rejected chunk.
