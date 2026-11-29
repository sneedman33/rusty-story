# Phase 1: Rust handshake + world-load skeleton

The Rust workspace now implements the complete 1.22.7 TCP handshake and the
world-load packet sequence. It can be exercised end-to-end with the capture
tools.

## What works

* 4-byte big-endian framing with the compression bit.
* zstd compression/decompression at level `-3`.
* Protobuf encoding via generated `vs-proto` messages.
* `LoginTokenQuery` -> `TokenAnswer`.
* `PlayerIdentification` validation:
  * network version `1.22.6`
  * playername syntax
  * optional server password
  * optional local-only whitelist placeholder
  * optional `auth3.vintagestory.at/v2/servervalidate` MpToken check
    (`--verify-player-auth`)
* `ServerReady` sequence:
  * `EntityPosition` (fixed-point spawn)
  * `LevelDataChunk` 99%
  * `ServerIdentification` (game/network version, mods, world config)
  * `ServerReady`
* `RequestJoin` sequence:
  * `NetworkChannels`
  * `LevelInitialize`
  * `LevelDataChunk` 100%
  * `WorldMetaData`
  * `ServerAssets`
  * `Entities`
  * `Calendar`
  * `PlayerData`
  * `SelectedHotbarSlot`
  * `LevelFinalize`
* `ClientLoaded` -> welcome chat + roles.
* `ClientPlaying` -> land claims, optionally a captured static map snapshot.
* Chat lines are echoed back as `<playername> message`.

## Build

```bash
cargo build --release
```

## Run

```bash
./target/release/vs-server \
  --bind 0.0.0.0 \
  --port 42420 \
  --server-name "Rusty Story"
```

To bootstrap the asset/world-load phase from a real capture (development
only):

```bash
./target/release/vs-server \
  --bind 0.0.0.0 \
  --port 42420 \
  --fixture-dir fixtures/1.22.7-playing \
  --replay-world
```

`--fixture-dir` loads:

* `worldconfig.bin` for `ServerIdentification` and `WorldMetaData`
* raw captured `NetworkChannels`, `WorldMetaData`, `ServerAssets`, `Entities`,
  `Calendar`, `Chatline`, `Roles`, and `LandClaims` frames
* with `--replay-world`, the captured `MapRegion` (`42`) and `Chunks` (`10`)
  frames after `ClientPlaying`

Raw replay is used for large/game-authored messages so Rusty Story does
not re-encode the game's negative `int32` values, which use a 5-byte varint
rather than prost's sign-extended 10-byte encoding.

## Test without a client

Capture a handshake from Rusty Story:

```bash
python3 tools/probe/capture_handshake.py \
  --port 42420 --out /tmp/rust-handshake
```

Capture a full join + playing session:

```bash
python3 tools/probe/capture_handshake.py \
  --port 42420 --join --playing --out /tmp/rust-join
```

Validate the capture against the schema:

```bash
python3 tools/probe/validate_capture.py --capture /tmp/rust-join
```

The Phase 1 acceptance run produced:

```
00 server 77 TokenAnswer
01 server 51 EntityPosition
02 server  5 LevelDataChunk
03 server  1 ServerIdentification (zstd)
04 server 73 ServerReady
05 client 11 RequestJoin
06 server 56 NetworkChannels
07 server  4 LevelInitialize
08 server  5 LevelDataChunk
09 server 21 WorldMetaData
10 server 19 ServerAssets
11 server 40 Entities
12 server 13 Calendar
13 server 41 PlayerData
14 server 53 SelectedHotbarSlot
15 server  6 LevelFinalize
16 client 26 ClientLoaded
17 client 29 ClientPlaying
18 server  8 Chatline
19 server 76 Roles
20 server 49 PlayerGroups
21 server 83 CalendarUpdate
22 server 75 LandClaims
23+ server 42/10 MapRegion/Chunks   (with --replay-world)
```

All frames decode with zero unknown field numbers.

## Testing with a real client

1. Build and start the server:

   ```bash
   cargo build --release
   ./target/release/vs-server --bind 0.0.0.0 --port 42420 \
     --fixture-dir fixtures/1.22.7-playing --replay-world
   ```

2. In the Vintage Story client, add a multiplayer server pointing at
   `127.0.0.1:42420` (or the host address).

3. The server defaults to `--verify-player-auth=false`, so the client's
   `MpToken` is accepted without contacting `auth3.vintagestory.at`.

4. Watch the server log. A successful protocol run ends with
   `client N is now playing`.

5. If the client disconnects, capture its traffic with Wireshark plus the
   `vs-protocol` dissector, or compare the server frames with
   `fixtures/1.22.7-playing`.

The static world snapshot is not a generated world. The client may load the
captured spawn area but will not be able to play normally (no chunk
generation, block edits, entity simulation or persistence yet).

## Known limitations

* **Auth server validation** is implemented but has not been exercised
  against a live account in this workspace. Offline mode is the default;
  use `--verify-player-auth` with a real client/account to test it.
* **ServerAssets** is replayed from a capture. The real asset pipeline (JSON
  -> `BlockType`/`ItemType`/`EntityType`) is Phase 2.
* `Entities` is replayed from a capture made with the probe identity
  `ProbeUser`; a real client with a different UID/name may see a stale entity.
  `PlayerData` is constructed for the connecting client. Phase 2 replaces both
  with generated data.
* **World generation/chunks** are experimental. `--replay-world` sends a
  captured static snapshot; `--flat-world` generates a simple flat column.
  Real terrain generation and map chunks/regions are not implemented. See
  `docs/phase3.md`.
* **Gameplay** (movement, inventory, block edits, chat, entities, calendar
  ticks) is not implemented.
* **UDP** is not implemented; TCP is used for everything.
* **Persistence** is not implemented.
* The game's negative `int32` wire encoding must be handled explicitly when
  Rusty Story starts constructing messages with negative values. This is
  why large fixture messages are replayed raw.

## Next

Phase 2: build the vanilla asset pipeline and generate a real
`ServerAssets` packet from `assets/game`, `assets/creative` and
`assets/survival`, then Phase 3: generate and stream chunks for a flat world.
