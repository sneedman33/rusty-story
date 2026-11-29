# Vintage Story 1.22.7 packet ids

Generated from `VintagestoryLib.dll` metadata. Do not edit by hand.

There are two independent numbering spaces:

* `ClientId` / `ServerId` are the dispatch ids carried in the `Id` field
  of the outer envelope (`Client.Id` = tag 1, `Server.Id` = tag 90).
  The game uses this value to select the payload type.
* The `Client` / `Server` envelope field tags are the protobuf tags that
  carry the payload object. A payload tag does not have to equal the
  dispatch id; for example the server dispatches `EntityAttributes` as
  id 37 while the payload field tag is 38. The `Id` field is
  authoritative for dispatch; the payload tag identifies the message.

## `ClientId`

| Value | Name |
| ---: | --- |
| 33 | `LoginTokenQuery` |
| 1 | `PlayerIdentification` |
| 2 | `PingReply` |
| 3 | `BlockPlaceOrBreak` |
| 4 | `ChatLine` |
| 7 | `ActivateInventorySlot` |
| 8 | `MoveItemstack` |
| 9 | `FlipItemstacks` |
| 10 | `CreateItemstack` |
| 11 | `RequestJoin` |
| 12 | `SpecialKey` |
| 13 | `SelectedHotbarSlot` |
| 14 | `Leave` |
| 15 | `ServerQuery` |
| 17 | `EntityInteraction` |
| 20 | `RequestModeChange` |
| 21 | `MoveKeyChange` |
| 22 | `BlockEntityPacket` |
| 31 | `EntityPacket` |
| 23 | `CustomPacket` |
| 25 | `HandInteraction` |
| 26 | `ClientLoaded` |
| 27 | `SetToolMode` |
| 28 | `BlockDamage` |
| 29 | `ClientPlaying` |
| 30 | `InvOpenClose` |
| 32 | `RuntimeSetting` |
| 34 | `RequestPositionTCP` |
| 35 | `UdpPacket` |

## `ServerId`

| Value | Name |
| ---: | --- |
| 77 | `TokenAnswer` |
| 1 | `ServerIdentification` |
| 2 | `Ping` |
| 3 | `PlayerPing` |
| 4 | `LevelInitialize` |
| 5 | `LevelDataChunk` |
| 6 | `LevelFinalize` |
| 7 | `SetBlock` |
| 8 | `ChatLine` |
| 9 | `DisconnectPlayer` |
| 10 | `Chunks` |
| 11 | `UnloadServerChunk` |
| 12 | `Inventory` |
| 13 | `Calendar` |
| 17 | `MapChunk` |
| 18 | `Sound` |
| 19 | `ServerAssets` |
| 21 | `WorldMetaData` |
| 24 | `BlockType` |
| 28 | `QueryAnswer` |
| 29 | `ServerRedirect` |
| 30 | `InventoryContents` |
| 31 | `InventoryUpdate` |
| 32 | `InventoryDoubleUpdate` |
| 33 | `Entity` |
| 34 | `EntitySpawn` |
| 36 | `EntityDespawn` |
| 37 | `EntityAttributes` |
| 38 | `EntityAttributeUpdate` |
| 67 | `EntityPacket` |
| 40 | `Entities` |
| 41 | `PlayerData` |
| 42 | `MapRegion` |
| 44 | `BlockEntityMessage` |
| 45 | `PlayerDeath` |
| 46 | `ModeChange` |
| 47 | `SetBlocks` |
| 48 | `BlockEntities` |
| 49 | `PlayerGroups` |
| 50 | `PlayerGroup` |
| 51 | `SpawnPosition` |
| 52 | `HighlightBlocks` |
| 53 | `SelectedHotbarSlot` |
| 55 | `CustomPacket` |
| 56 | `NetworkChannels` |
| 57 | `GotoGroup` |
| 58 | `ExchangeBlock` |
| 59 | `StopMovement` |
| 60 | `EntityBulkAttributes` |
| 61 | `SpawnParticles` |
| 62 | `EntityBulkDebugAttributes` |
| 63 | `SetBlocksNoRelight` |
| 64 | `BlockDamage` |
| 65 | `Ambient` |
| 66 | `NotifySlot` |
| 68 | `IngameError` |
| 69 | `IngameDiscovery` |
| 70 | `SetBlocksMinimal` |
| 71 | `SetDecors` |
| 72 | `RemoveBlockLight` |
| 73 | `ServerReady` |
| 74 | `UnloadMapRegion` |
| 75 | `LandClaims` |
| 76 | `Roles` |
| 78 | `RequestPositionTCP` |
| 79 | `UdpPacket` |
| 80 | `EntitySpawnPosition` |
| 81 | `DidReceiveUdp` |
| 82 | `Queue` |
| 83 | `CalendarUpdate` |

## `UdpPacketId`

| Value | Name |
| ---: | --- |
| 1 | `Connect` |
| 2 | `Position` |
| 3 | `MountPosition` |
| 4 | `ClientBulkPacket` |
| 5 | `ClientSinglePacket` |
| 6 | `CustomPacket` |
| 7 | `KeepAlive` |

## `Client` envelope fields

| Tag | Field | Wire type |
| ---: | --- | --- |
| 1 | `Id` | `int32` |
| 2 | `Identification` | `ClientIdentification` |
| 3 | `BlockPlaceOrBreak` | `ClientBlockPlaceOrBreak` |
| 4 | `Chatline` | `ChatLine` |
| 5 | `RequestJoin` | `ClientRequestJoin` |
| 6 | `PingReply` | `ClientPingReply` |
| 7 | `SpecialKey_` | `ClientSpecialKey` |
| 8 | `SelectedHotbarSlot` | `SelectedHotbarSlot` |
| 9 | `Leave` | `ClientLeave` |
| 10 | `Query` | `ClientServerQuery` |
| 14 | `MoveItemstack` | `MoveItemstack` |
| 15 | `Flipitemstacks` | `FlipItemstacks` |
| 16 | `EntityInteraction` | `EntityInteraction` |
| 18 | `EntityPosition` | `EntityPosition` |
| 19 | `ActivateInventorySlot` | `ActivateInventorySlot` |
| 20 | `CreateItemstack` | `CreateItemstack` |
| 21 | `RequestModeChange` | `PlayerMode` |
| 22 | `MoveKeyChange` | `MoveKeyChange` |
| 23 | `BlockEntityPacket` | `BlockEntityPacket` |
| 24 | `CustomPacket` | `CustomPacket` |
| 25 | `HandInteraction` | `ClientHandInteraction` |
| 26 | `ToolMode` | `ToolMode` |
| 27 | `BlockDamage` | `BlockDamage` |
| 28 | `ClientPlaying` | `ClientPlaying` |
| 30 | `InvOpenedClosed` | `InvOpenClose` |
| 31 | `EntityPacket` | `EntityPacket` |
| 32 | `RuntimeSetting` | `RuntimeSetting` |
| 33 | `LoginTokenQuery` | `LoginTokenQuery` |
| 34 | `UdpPacket` | `UdpPacket` |

## `Server` envelope fields

| Tag | Field | Wire type |
| ---: | --- | --- |
| 1 | `Identification` | `ServerIdentification` |
| 2 | `LevelInitialize` | `ServerLevelInitialize` |
| 3 | `LevelDataChunk` | `ServerLevelProgress` |
| 4 | `LevelFinalize` | `ServerLevelFinalize` |
| 5 | `SetBlock` | `ServerSetBlock` |
| 7 | `Chatline` | `ChatLine` |
| 8 | `DisconnectPlayer` | `ServerDisconnectPlayer` |
| 9 | `Chunks` | `ServerChunks` |
| 10 | `UnloadChunk` | `UnloadServerChunk` |
| 11 | `Calendar` | `ServerCalendar` |
| 15 | `MapChunk` | `ServerMapChunk` |
| 16 | `Ping` | `ServerPing` |
| 17 | `PlayerPing` | `ServerPlayerPing` |
| 18 | `Sound` | `ServerSound` |
| 19 | `Assets` | `ServerAssets` |
| 21 | `WorldMetaData` | `WorldMetaData` |
| 28 | `QueryAnswer` | `ServerQueryAnswer` |
| 29 | `Redirect` | `ServerRedirect` |
| 30 | `InventoryContents` | `InventoryContents` |
| 31 | `InventoryUpdate` | `InventoryUpdate` |
| 32 | `InventoryDoubleUpdate` | `InventoryDoubleUpdate` |
| 34 | `Entity` | `Entity` |
| 35 | `EntitySpawn` | `EntitySpawn` |
| 36 | `EntityDespawn` | `EntityDespawn` |
| 38 | `EntityAttributes` | `EntityAttributes` |
| 39 | `EntityAttributeUpdate` | `EntityAttributeUpdate` |
| 40 | `Entities` | `Entities` |
| 41 | `PlayerData` | `PlayerData` |
| 42 | `MapRegion` | `MapRegion` |
| 44 | `BlockEntityMessage` | `BlockEntityMessage` |
| 45 | `PlayerDeath` | `PlayerDeath` |
| 46 | `ModeChange` | `PlayerMode` |
| 47 | `SetBlocks` | `ServerSetBlocks` |
| 48 | `BlockEntities` | `BlockEntities` |
| 49 | `PlayerGroups` | `PlayerGroups` |
| 50 | `PlayerGroup` | `PlayerGroup` |
| 51 | `EntityPosition` | `EntityPosition` |
| 52 | `HighlightBlocks` | `HighlightBlocks` |
| 53 | `SelectedHotbarSlot` | `SelectedHotbarSlot` |
| 55 | `CustomPacket` | `CustomPacket` |
| 56 | `NetworkChannels` | `NetworkChannels` |
| 57 | `GotoGroup` | `GotoGroup` |
| 58 | `ExchangeBlock` | `ServerExchangeBlock` |
| 59 | `BulkEntityAttributes` | `BulkEntityAttributes` |
| 60 | `SpawnParticles` | `SpawnParticles` |
| 61 | `BulkEntityDebugAttributes` | `BulkEntityDebugAttributes` |
| 62 | `SetBlocksNoRelight` | `ServerSetBlocks` |
| 64 | `BlockDamage` | `BlockDamage` |
| 65 | `Ambient` | `Ambient` |
| 66 | `NotifySlot` | `NotifySlot` |
| 67 | `EntityPacket` | `EntityPacket` |
| 68 | `IngameError` | `IngameError` |
| 69 | `IngameDiscovery` | `IngameDiscovery` |
| 70 | `SetBlocksMinimal` | `ServerSetBlocks` |
| 71 | `SetDecors` | `ServerSetDecors` |
| 72 | `RemoveBlockLight` | `RemoveBlockLight` |
| 73 | `ServerReady` | `ServerReady` |
| 74 | `UnloadMapRegion` | `UnloadMapRegion` |
| 75 | `LandClaims` | `LandClaims` |
| 76 | `Roles` | `Roles` |
| 77 | `Token` | `LoginTokenAnswer` |
| 78 | `UdpPacket` | `UdpPacket` |
| 79 | `QueuePacket` | `QueuePacket` |
| 83 | `Calendarupdate` | `ServerCalendarUpdate` |
| 90 | `Id` | `int32` |
