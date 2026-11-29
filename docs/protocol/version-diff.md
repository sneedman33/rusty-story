# 1.22.7 schema differences from the public 1.21 schema

The public `vintage_story.proto` used by the `bluelightning32/vs-protocol`
dissector is a useful starting point, but it is not authoritative for 1.22.7.
The generated schema in this repository was extracted from
`VintagestoryLib.dll` and must be used instead.

## Id spaces

1.22.7 adds UDP and connection-queue support. New dispatch ids:

| Space | Id | Name |
| --- | ---: | --- |
| Client | 33 | `LoginTokenQuery` |
| Client | 34 | `RequestPositionTCP` |
| Client | 35 | `UdpPacket` |
| Server | 77 | `TokenAnswer` |
| Server | 78 | `RequestPositionTCP` |
| Server | 79 | `UdpPacket` |
| Server | 80 | `EntitySpawnPosition` |
| Server | 81 | `DidReceiveUdp` |
| Server | 82 | `Queue` |
| Server | 83 | `CalendarUpdate` |

The public 1.21 schema has `LoginTokenQuery` but not the TCP/UDP/queue ids.

## New outer envelope fields

| Direction | Field tag | Field |
| --- | ---: | --- |
| Client | 34 | `UdpPacket` |
| Server | 78 | `UdpPacket` |
| Server | 79 | `QueuePacket` |
| Server | 83 | `Calendarupdate` |

## New or changed messages

* `LoginTokenQuery`, `LoginTokenAnswer`
* `UdpPacket`, `UdpPacketId`
* `QueuePacket`
* `ServerCalendarUpdate`
* `TagRegistry` (`RegistryName`, `TagNames[]`)
* `ServerAssets.TagRegistries` (field 5)
* `ServerIdentification.ServerModIdBlackList` (field 26),
  `ServerModIdWhiteList` (field 27)
* `Roles`, `Role`
* `LandClaims`, `LandClaim`
* `EntitySpawnPosition`, `DidReceiveUdp`
* `SetDecors`, `SetBlocksMinimal`, `RemoveBlockLight`

## Type changes to watch

The old schema types several fields as strings or enums that are actually
`int32` on the wire in 1.22.7. Always prefer the generated schema. Examples:

* `Client.Id`/`Server.Id` are `int32` with default `1`.
* `byte[]` fields such as `WorldConfiguration`, `ServerChunk.Blocks` and
  `CustomPacket.Data` are length-delimited `bytes`, not repeated integers.
* Many enum-looking fields are `int32`; the `Packet_*Enum` classes are static
  constant classes, not CLR enums.

## Version strings

| Item | Value |
| --- | --- |
| Game version | `1.22.7` |
| Network version | `1.22.6` |

The server rejects any other `NetworkVersion` during identification.
