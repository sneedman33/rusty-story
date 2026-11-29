# Vintage Story 1.22.7 wire format

This document records the transport and encoding facts verified from the
shipped server and a live capture. It is the reference for the Rust
implementation.

## Transport

| Property | Value |
| --- | --- |
| Protocol | TCP, no TLS |
| Default port | 42420 (`NetConstants.DefaultServerPort`) |
| Socket options | `NoDelay = true`; initial receive buffer 4096 |
| Compressed frames | zstd, level `-3` (`CompressionZSTD.ZSTDCompressionLevel`) |
| Optional companion transport | UDP on the same port, same number |
| Version pairing | game `1.22.7`, network version `1.22.6` |

Source: `reference/decompiled/VintagestoryLib/Vintagestory.Server.Network/ServerNetManager.cs`,
`Vintagestory.Server.Network/TcpNetConnection.cs`,
`Vintagestory.Common/Compression.cs`,
`Vintagestory.Common/NetConstants.cs`.

## Frame header

Every frame starts with a **4-byte big-endian signed 32-bit integer**:

```
 31          30 .. 0
+-----------+----------------------------------+
| compressed|            length                |
+-----------+----------------------------------+
```

* If the high bit is clear, the payload is `length` raw bytes.
* If the high bit is set, the payload is a zstd frame; `length` is the
  compressed size, not the decompressed size.
* A zero length is legal and is skipped.
* The header is written by `NetIncomingMessage.WriteInt`, which is
  big-endian. Do not use little-endian here.

The payload itself is a protobuf message (`Packet_Client` or `Packet_Server`).

## Packet payload

The payload uses the standard protobuf wire format with the field numbers
from the generated schema (`docs/protocol/vintage_story_1.22.7.proto`).

* All packet classes have a static `<Name>FieldID` constant.
* The serializer writes only non-default values. In particular:
  * scalar `0` / `false` / `null` fields are omitted;
  * `Packet_Client.Id` and `Packet_Server.Id` default to `1` and are omitted
    when they are `1`;
  * `bytes` and `string` fields are omitted when `null`;
  * repeated fields are emitted as repeated unpacked tags (one tag per
    element), not packed.
* Unknown fields are skipped by `ProtocolParser.SkipKey`.
* The official client may append trailing zero padding to a packet. Its
  deserializer treats a zero key as end-of-message. A compatible decoder
  should tolerate trailing zero bytes rather than rejecting the packet.

### Negative int32 encoding

The game's `ProtocolParser.WriteUInt32` encodes a negative `int32` as a
**5-byte** varint of its unsigned 32-bit value. Standard protobuf encodes a
negative `int32` as a 10-byte sign-extended varint. This matters for fields
such as `EntityType.SelectionBox* = -1`.

When constructing messages in Rust with exactly the game's bytes, either use
a `uint32` representation and cast to two's complement, or patch the encoded
field. Prost cannot represent the game's 5-byte negative form for an `int32`
field, so Rusty Story:

* uses `ItemId = 0` as the empty inventory-slot marker instead of
  `ItemClass = -1`;
* hand-encodes `PlayerData{ClientId = -99}` deletion frames;
* hand-encodes `EntityPosition` yaw/pitch, which can be negative fixed-point
  values.

Captured game-authored frames are still replayed raw. See `docs/features.md`.

The generated proto is authoritative for field numbers. The outer dispatch
ids are in `docs/protocol/packet-ids.md`.

### Outer envelope

| Direction | Message | Id field | Default id |
| --- | --- | --- | --- |
| client -> server | `Packet_Client` | tag 1, `int32 Id` | 1 = `PlayerIdentification` |
| server -> client | `Packet_Server` | tag 90, `int32 Id` | 1 = `ServerIdentification` |

The `Id` value selects the handler; the payload is carried in the envelope
field with the matching message type. Payload field tags are independent of
dispatch ids and must be read from the schema. For example, the server
dispatches `EntityAttributes` as id 37 while its payload field tag is 38.

`ProtocolParser.PeekPacketId` only validates the first key of a frame. It is
not the dispatch id.

## Packet size limits

`TcpNetConnection.MaxPacketSize` starts at **5000 bytes**. It is raised only
after player identification:

* creative mode: `int.MaxValue`
* all other modes: `1,000,000`

A frame whose declared length exceeds the limit disconnects the client with
`too large packet of N bytes received`. The initial limit is why login-time
packets must stay small.

## Initial packet heuristic

Before a client is admitted, the server peeks at the first byte of the
payload (`dataRcvBuf[4]`). If it is neither `8` nor `18`, the connection is
disconnected with `invalid packet received`.

* `8` is the first key of `Client.Id` (field 1, wire 0).
* `18` is the first key of `Client.Identification` (field 2, wire 2).

So a new client must send either the `Id` field first or the
`Identification` field first. Sending `LoginTokenQuery` alone as the very
first key is not accepted by this check; in practice the client sends
`Id = 33` first.

## Compression rule

`TcpNetConnection.PreparePacketForSending` compresses a packet when:

```
payloadLength > 1460 && compressionAllowed
```

The compressed bytes are written after the 4-byte header. The zstd frame is a
normal zstd frame with no extra prefix. A captured `ServerIdentification`
frame was 1474 bytes compressed and 1664 bytes decompressed.

## Authentication

The login token exchange is:

1. Client sends `Client{Id=33, LoginTokenQuery{}}`.
2. Server generates a GUID, stores it with the pending UDP connection, and
   sends `Server{Id=77, Token{Token=<guid>}}`.
3. Client sends `Client{Id=1, Identification{...}}` containing `Playername`,
   `PlayerUID`, `MpToken`, `ServerPassword`, `ViewDistance`,
   `NetworkVersion` and `ShortGameVersion`.

If `VerifyPlayerAuth` is true, the server validates the `MpToken`,
playername and player UID against `https://auth3.vintagestory.at`. With
`VerifyPlayerAuth=false` (as in the local fixture server) it skips that call.

The network version check is exact: the 1.22.7 server requires
`NetworkVersion == "1.22.6"`. `GameVersion` is `1.22.7`.

## UDP fallback

UDP is optional. After identification the server waits up to 10 seconds
(20 x 500 ms) for a UDP packet from the client. If none arrives, it sends
`Server{Id=78}` (`RequestPositionTCP`) and marks the client as TCP-only.
The client may also send `Client{Id=34}` (`RequestPositionTCP`) to force TCP.

The UDP packet ids are in `Packet_UdpPacketIdEnum` / `UdpPacketId` in the
generated schema. UDP is a later phase; the TCP path is sufficient for the
first joinable server.

## Capture evidence

`fixtures/1.22.7-handshake` contains a real local capture:

| Frame | Direction | bytes | compressed | dispatch id |
| ---: | --- | ---: | --- | ---: |
| 0 | server | 44 | no | 77 TokenAnswer |
| 1 | server | 37 | no | 51 EntityPosition |
| 2 | server | 31 | no | 5 LevelDataChunk |
| 3 | server | 1474 | yes (1664 raw) | 1 ServerIdentification |
| 4 | server | 6 | no | 73 ServerReady |

`fixtures/1.22.7-join` extends this through `LevelFinalize` and includes the
1,584,210-byte compressed `ServerAssets` frame (31,580,500 bytes raw).

Both captures were produced by `tools/probe/capture_handshake.py` against
the official 1.22.7 server with `VerifyPlayerAuth=false`.
