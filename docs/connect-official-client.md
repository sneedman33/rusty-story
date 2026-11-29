# Connecting the official Vintage Story 1.22.7 client

This is the current end-to-end recipe. It works with the generated flat world,
the captured replay and an official `.vcdbs` save.

## 1. Build

```bash
cargo build --release
```

## 2. Make sure the full asset frame exists

The server defaults to `data/serverassets.frame` (the complete official
`ServerAssets` frame). If it is missing:

```bash
cargo run -p vs-assets --bin vsxtool -- extract \
  --capture fixtures/1.22.7-playing \
  --out data/serverassets.frame
```

Do **not** use `--assets-frame data/minimal-assets.frame` for a real client
unless you only want the flat-world bootstrap; the full frame is safer.

## 3. Start the server

```bash
./RUN.sh flat                         # generated flat test world
./RUN.sh replay                       # captured replay world
./RUN.sh official /saves/MyWorld.vcdbs  # official save
./RUN.sh                              # auto: your .vcdbs if present, else replay
```

The script builds if needed and writes `server.log`. For packet-level logs:

```bash
RUST_LOG=debug ./RUN.sh official /saves/MyWorld.vcdbs
```

Flags:

* `--assets-frame` defaults to `data/serverassets.frame`
* `--verify-player-auth=false` is the default (offline/local)
* `--game-mode` defaults to `survival` with a starting kit; use
  `--game-mode creative` for unlimited building or `--game-mode guest` for
  view-only players
* `--save-file` loads an official `.vcdbs`; the server copies it to
  `world/world.vcdbs` and writes terrain, map data, player rows and server
  state back into that writable copy
* `--chunk-radius` (default 4) controls the official-save streamed area;
  `--flat-radius` does the same for the flat world
* `--world-dir` defaults to `world`; block edits, positions and time are saved
  to its `world.vcdbs`. Use a separate directory for an official-world clean
  import, for example `VS_WORLD_DIR=world-official ./RUN.sh official`
* `--time-scale` defaults to 30 in-game seconds per real second
* `--save-interval` defaults to 300 seconds, matching vanilla
* UDP movement and positions are enabled by default on the same port as TCP;
  the server performs the token handshake, accepts client positions, and sends
  player and entity positions over UDP. Set `VS_UDP=0` to force
  `RequestPositionTCP` and TCP-only movement
* For a remote client, forward both TCP and UDP 42420

## 4. Connect

In the client, add a multiplayer server:

```
127.0.0.1:42420
```

or the host address if remote.

The client sends `LoginTokenQuery`, `PlayerIdentification`, `RequestJoin`,
`ClientLoaded` and `ClientPlaying`. The server should log messages ending
with `client N is now playing`.

## 5. Expected server log

Run with `RUST_LOG=info` to see:

```text
client 1 requested a login token
client 1 identified as YourName (your-uid)
client 1 requested join as YourName
sending fixture ServerAssets frame ...
sending ... new generated flat MapRegions ...
sending ... new generated flat MapChunks ...
sending ... new generated flat chunks ...
client 1 loaded the world
client 1 is now playing
client 1 joined the world (1 online)
```

Then periodic `sent dispatch id 2` pings and `sent dispatch id 83` calendar
updates continue.

## 6. Isolate a disconnect: replay vs flat world

First try the captured official world:

```bash
RUST_LOG=debug ./target/release/vs-server \
  --bind 0.0.0.0 --port 42420 \
  --fixture-dir fixtures/1.22.7-playing \
  --replay-world 2>&1 | tee /tmp/vs-server-replay.log
```

If the client connects with `--replay-world`, the handshake/assets/identity
path is good and the issue is in the generated flat chunks or MapChunks.
Then try:

```bash
RUST_LOG=debug ./target/release/vs-server \
  --bind 0.0.0.0 --port 42420 \
  --fixture-dir fixtures/1.22.7-playing \
  --flat-world --flat-radius 1 2>&1 | tee /tmp/vs-server-flat.log
```

The stage at which the client disconnects matters:

* before the character screen: handshake, assets, identification or player
  entity/PlayerData
* at/after the character screen: chunk or MapChunk/MapRegion data
* immediately on connect: version, password, whitelist or asset frame

## 7. "network error: invalid client packet"

The official client can append trailing zero padding to small packets. Its
own deserializer treats a zero tag as end-of-message; prost does not. The
server now retries decoding after trimming increasing amounts of trailing
zero padding.

The observed first client packet is:

```text
08 21 00 00 00 00 00 00 00 00 00 00 00 00 00 00
```

`08 21` is `Client.Id = 33`; the rest is padding. This now decodes as a login
token query and the server replies with a token.

If a different packet still fails, the server logs:

```text
client 1 sent invalid client packet: ...; len=NNN first_bytes=...
```

Malformed packets are ignored by default. Use `--strict-packets` to restore
disconnect-on-bad-packet behavior.

## 8. Client crashes in `WeatherSystemClient.get_BlendedWeatherData`

Symptom: the client reaches the running-game screen, then crashes with:

```text
System.NullReferenceException
   at Vintagestory.GameContent.WeatherSystemClient.get_BlendedWeatherData()
   at Vintagestory.GameContent.WeatherSimulationLightning.ClientTick(...)
```

`WeatherDataAtPlayer` is only assigned by `WeatherSystemClient.LevelFinalizeInit`.
That handler needs the weather pattern assets (`GeneralConfig`,
`WeatherConfigs`) which arrive on network channel 5. Without them,
`InitDummySim()` throws inside `LevelFinalize`, the exception is logged as
`Mod exception during event LevelFinalize`, and the first weather tick then
crashes.

The server now replays the captured startup channel frames (`Server{Id=55}`)
and ambient frame (`Server{Id=65}`) between `Calendar` and `PlayerData`,
byte-for-byte from the official capture. Expected server log:

```text
replaying 14 captured startup channel frames
```

If you previously started the client against an older server build, fully
restart the client before retrying.

## 9. If the client disconnects

Capture traffic with Wireshark and the `vs-protocol` dissector, or run the
server with `RUST_LOG=debug`. Compare the first failing frame with
`fixtures/1.22.7-playing`.

Common development checks:

* Is `data/serverassets.frame` the full frame, not an empty/partial one?
* Is `fixtures/1.22.7-playing/worldconfig.bin` present?
* Did the client connect to the right port with TCP 42420 open?
* Is the client game version 1.22.7 and network version 1.22.6?

## What is intentionally missing

* Real terrain generation (the world is a flat block column)
* Hunger, food consumption and saturation
* Full tool durability costs/repair, mining tiers and block-specific behavior
* Collision in captured/replay chunks; only the flat world has complete
  collision data
* Mob/animal AI and general entity simulation beyond players, ground items and
  arrows
* Real climate/landform MapRegion data
* Full asset JSON generation (the asset frame is still captured)

Implemented basics: survival starting kit, block drops, placement
consumption, persistent inventories, grid crafting, block breaking/placing,
player spawn/position/held-item sync, broadcast chat, and a ticking calendar.
See [phase4.md](phase4.md).

The server patches the captured player entity data for the connecting
client’s name/UID and rebuilds `PlayerData` with the player’s persistent
inventory contents.
