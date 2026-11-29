# Vintage Story 1.22.7 join flow

This is the server-side connection state machine reconstructed from
`ServerMain`, `ServerNetManager` and the packet serializers, and validated
against a live capture.

## State machine

`EnumClientState` (`VintagestoryAPI/Vintagestory.API.Server/EnumClientState.cs`):

```
Offline -> Connecting -> Admitted -> Connected -> Playing
                     \-> Queued (when the server is full)
```

| State | Set when |
| --- | --- |
| `Connecting` | `ConnectedClient` is created on TCP accept |
| `Admitted` | `FinalizePlayerIdentification` accepts the player |
| `Connected` | client sends `ClientLoaded` (id 26) |
| `Playing` | client sends `ClientPlaying` (id 29) |
| `Queued` | server is full and `MaxClientsInQueue` allows waiting |

## Sequence

The ids below are dispatch ids (`Packet_Client.Id` / `Packet_Server.Id`).
Payload field tags are separate; see `packet-ids.md`.

### 1. TCP connect

The server accepts on port 42420, sets `NoDelay`, and creates a
`ConnectedClient` in `Connecting`. It does not send anything yet.

### 2. Login token request

Client -> server:

```
Client {
  Id = 33                 // LoginTokenQuery
  LoginTokenQuery {}
}
```

Captured frame: `08 21 8A 02 00` (5 bytes, uncompressed).

`HandleQueryClientPacket` checks `LoginTokenQuery` flood limits, creates
`client.LoginToken = Guid.NewGuid().ToString()`, registers it in
`ServerUdpNetwork.connectingClients`, and replies:

```
Server {
  Id = 77                 // TokenAnswer
  Token { Token = "1d03e84d-06db-4329-9908-9da2ee33c55d" }
}
```

Captured frame: 44 bytes, uncompressed.

### 3. Player identification

Client -> server:

```
Client {
  Id = 1                  // PlayerIdentification
  Identification {
    MdProtocolVersion = "1.22.7"   // field 1
    Playername        = "ProbeUser" // field 2
    MpToken           = ""          // field 3, may be empty in offline mode
    ServerPassword    = ""          // field 4, only when configured
    PlayerUID         = "..."       // field 6
    ViewDistance      = 128         // field 7
    RenderMetaBlocks  = 1           // field 8
    NetworkVersion    = "1.22.6"    // field 9
    ShortGameVersion  = "1.22.7"    // field 10
  }
}
```

`HandlePlayerIdentification` performs, in order:

1. Reject a missing identification.
2. Require `NetworkVersion == "1.22.6"`.
3. Check the server password, if one is configured.
4. Check the whitelist unless the connection is local or the whitelist is off.
5. Reject null playername / UID and invalid playernames (regex `^(\w|-){1,16}$`).
6. Check bans.
7. If `VerifyPlayerAuth` is false, finalize immediately. Otherwise call the
   auth server with `MpToken`, playername and UID.
8. Enforce `MaxClients` / `MaxClientsInQueue`; optionally queue the player and
   send `Server{Id=82, QueuePacket{Position}}`.

After admission (`FinalizePlayerIdentification`):

* Load or create the player data.
* Set the initial view distance and game mode.
* Raise the TCP packet-size limit (creative: `int.MaxValue`, otherwise
  `1_000_000`).

The server then sends, in this order:

```
Server { Id = 51, EntityPosition = ... }       // spawn/join position
Server { Id = 5,  LevelDataChunk { PercentComplete=99,
                                   Status="Loading spawn chunk..." } }
Server { Id = 1,  Identification = ... }       // server identification
Server { Id = 73, ServerReady {} }
```

The `EntityPosition` packet uses `CollectibleNet.SerializeDoublePrecise`
(`value * 16384`) for X/Y/Z and `SerializeFloatPrecise` (`value * 1024`) for
Yaw/Pitch/Roll. The captured spawn was X=512000, Y=116, Z=512000,
Yaw≈2.654, Pitch≈3.14.

`ServerIdentification` contains:

* `NetworkVersion = "1.22.6"`, `GameVersion = "1.22.7"`
* `ServerName`, `Seed`, `SavegameIdentifier`, `PlayListCode`
* world sizes (`MapSizeX/Y/Z`, `RegionMapSizeX/Y/Z`)
* `PlayStyle`
* `Mods[]`: game/creative/survival with version and network version
* `WorldConfiguration`: TreeAttribute bytes
* optional mod blacklist/whitelist

It defaults to `Id = 1` and is therefore sent without an `Id` field. In the
capture it was zstd-compressed (1474 bytes on the wire, 1664 bytes raw).

### 4. Request join

Client -> server:

```
Client { Id = 11, RequestJoin { Language = "en" } }
```

`HandleRequestJoin` then sends the world load sequence:

| Server id | Payload | Notes |
| ---: | --- | --- |
| 56 | `NetworkChannels` | mod network channel registry |
| 4 | `LevelInitialize` | chunk sizes and max view distance |
| 5 | `LevelDataChunk` | progress 100, "Generating world..." |
| 21 | `WorldMetaData` | light levels, sun brightness, world config, sea level |
| 19 | `ServerAssets` | blocks, items, entities, recipes, tag registries |
| 34 / 40 | `Entity` / `Entities` | player/entity data (capture used `Entities`) |
| 41 | `PlayerData` | player state/inventory |
| 53 | `SelectedHotbarSlot` | active hotbar + offhand |
| 6 | `LevelFinalize` | world load complete |

It also broadcasts the new player's `PlayerData` to other clients and emits
join broadcasts through `OnPlayerJoin` / `OnPlayerJoinPost`.

A real capture of this phase is in `fixtures/1.22.7-join/`. The observed
order after `RequestJoin` was:

```
56 NetworkChannels
 4 LevelInitialize
 5 LevelDataChunk (100%)
21 WorldMetaData
19 ServerAssets                  (1,584,210 bytes zstd / 31,580,500 raw)
40 Entities
13 Calendar
65 Ambient
55 CustomPacket x many
41 PlayerData
53 SelectedHotbarSlot
 6 LevelFinalize
```

The `ServerAssets` packet dominates the join. See `asset-model.md` for the
registry counts.

The `CustomPacket` frames are not optional. Channel 5 (`weather`) carries the
weather pattern assets (`GeneralConfig`, `WeatherConfigs`); without them the
client's `WeatherSystemClient.LevelFinalizeInit` throws and the first weather
tick crashes with a `NullReferenceException` in `BlendedWeatherData`.

### 5. Client loaded

Client -> server:

```
Client { Id = 26, ClientLoaded {} }
```

`HandleClientLoaded` sets the state to `Connected`, emits the join message,
sends the welcome chat message (`Server{Id=8, ChatLine}`), and sends roles:

```
Server { Id = 76, Roles { Roles[] } }
```

### 6. Playing

Client -> server:

```
Client { Id = 29, ClientPlaying {} }
```

`HandlePlayerReady` sets the state to `Playing` and sends land claims
(`Server{Id=75, LandClaims}`) if applicable. From this point the normal game
ticks, chunk streaming, inventory, entity and chat handlers run.

## Other handshake packets

* `Server{Id=2, Ping}` / `Server{Id=3, PlayerPing}` keepalive.
* `Server{Id=83, CalendarUpdate}` carries the world calendar.
* `Server{Id=55, CustomPacket}` carries mod channel data.
* `Server{Id=78}` requests TCP-only position updates.
* `Client{Id=34}` also requests TCP-only position updates.
* `Server{Id=9, DisconnectPlayer}` terminates the connection with a reason.

## Captures

`fixtures/1.22.7-handshake` records the first five server frames:

1. `TokenAnswer` (77)
2. `EntityPosition` (51)
3. `LevelProgress 99` (5)
4. `ServerIdentification` (1, compressed)
5. `ServerReady` (73)

`fixtures/1.22.7-join` continues with `RequestJoin` and records the complete
world-load sequence through `LevelFinalize`, including the `ServerAssets`
packet. Both fixtures use `manifest.json` + `frames.bin`; validate them with
`tools/probe/validate_capture.py`.

## Source map

| Concern | File |
| --- | --- |
| Accept loop | `Vintagestory.Server.Network/ServerNetManager.cs` |
| Framing / limits | `Vintagestory.Server.Network/TcpNetConnection.cs` |
| Query + identification | `Vintagestory.Server/ServerMain.cs` (`HandleQueryClientPacket`, `HandlePlayerIdentification`, `FinalizePlayerIdentification`) |
| Request join | `Vintagestory.Server/ServerMain.cs` (`HandleRequestJoin`) |
| Client loaded / playing | `Vintagestory.Server/ServerMain.cs` (`HandleClientLoaded`, `HandlePlayerReady`) |
| Response builders | `Vintagestory.Server/ServerPackets.cs` |
| Packet codecs | `Packet_*Serializer.cs` |
| Player data | `Vintagestory.Server/ServerWorldPlayerData.cs` |
| Auth | `Vintagestory.Server/AuthServerComm.cs` |
