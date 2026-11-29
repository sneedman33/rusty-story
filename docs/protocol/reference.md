# Decompiled reference

The shipped server assemblies were decompiled with ILSpy 11.2 into
`reference/decompiled/` (gitignored, local only).

## Assemblies

| Assembly | Decompiled directory | Notes |
| --- | --- | --- |
| `VintagestoryLib.dll` | `reference/decompiled/VintagestoryLib` | server engine, protocol, world |
| `VintagestoryAPI.dll` | `reference/decompiled/VintagestoryAPI` | public modding API |
| `VintagestoryServer.dll` | `reference/decompiled/VintagestoryServer` | launcher |
| `VSEssentials.dll` | `reference/decompiled/VSEssentials` | core mod |
| `VSSurvivalMod.dll` | `reference/decompiled/VSSurvivalMod` | survival mod |

## Key files

### Transport and networking

| File | Responsibility |
| --- | --- |
| `VintagestoryLib/Vintagestory.Server.Network/ServerNetManager.cs` | accept loop, TCP socket setup |
| `VintagestoryLib/Vintagestory.Server.Network/TcpNetConnection.cs` | frame header, receive loop, compression, size limits |
| `VintagestoryLib/Vintagestory.Server.Network/UdpNetServer.cs` | UDP socket |
| `VintagestoryLib/Vintagestory.Server.Systems/ServerUdpNetwork.cs` | UDP connection/position handling |
| `VintagestoryLib/ProtocolParser.cs` | protobuf primitives and `PeekPacketId` |
| `VintagestoryLib/CitoMemoryStream.cs` | stream used by serializers |
| `VintagestoryLib/Vintagestory.Common/Compression.cs` | zstd/deflate dispatch |
| `VintagestoryLib/Vintagestory.Common/CompressionZSTD.cs` | zstd level `-3` |
| `VintagestoryLib/Vintagestory.Common/NetConstants.cs` | default port 42420 |

### Join and session

| File | Responsibility |
| --- | --- |
| `VintagestoryLib/Vintagestory.Server/ServerMain.cs` | `HandleQueryClientPacket`, `HandlePlayerIdentification`, `FinalizePlayerIdentification`, `HandleRequestJoin`, `HandleClientLoaded`, `HandlePlayerReady` |
| `VintagestoryLib/Vintagestory.Server.Network/ServerNetManager.cs` | connection creation |
| `VintagestoryLib/Vintagestory.Server/ConnectedClient.cs` | per-connection state |
| `VintagestoryLib/Vintagestory.Server/ServerPackets.cs` | response builders |
| `VintagestoryLib/Vintagestory.Server/ServerWorldPlayerData.cs` | player data packet |
| `VintagestoryLib/Vintagestory.Server/AuthServerComm.cs` | auth server validation |
| `VintagestoryLib/Vintagestory.Server/PlayerDataManager.cs` | whitelist/ban/player records |
| `VintagestoryAPI/Vintagestory.API.Server/EnumClientState.cs` | connection states |

### World, assets, chunks

| File | Responsibility |
| --- | --- |
| `VintagestoryLib/Vintagestory.Server/ServerMain.cs` | `BuildServerAssetsPacket`, `SendServerAssets`, `WorldMetaDataPacket` |
| `VintagestoryLib/Vintagestory.Common/BlockTypeNet.cs` | `Packet_BlockType` mapping |
| `VintagestoryLib/Vintagestory.Common/ItemTypeNet.cs` | `Packet_ItemType` mapping |
| `VintagestoryLib/Vintagestory.Common/EntityTypeNet.cs` | `Packet_EntityType` mapping |
| `VintagestoryLib/Vintagestory.Common/CollectibleNet.cs` | float/double wire encoding |
| `VintagestoryLib/Vintagestory.Server/ServerChunk.cs` | server chunk data |
| `VintagestoryLib/Vintagestory.Server/ServerMapChunk.cs` | map chunk data |
| `VintagestoryLib/Vintagestory.Server/ServerMapRegion.cs` | map region data |
| `VintagestoryLib/Vintagestory.Server/ServerSystemSendChunks.cs` | chunk streaming |
| `VintagestoryLib/Vintagestory.Server/ServerSystemSupplyChunks.cs` | chunk generation/loading |

### Packet classes and serializers

* `Packet_*.cs`: packet data classes with `*FieldID` constants.
* `Packet_*Serializer.cs`: hand-written protobuf wire codec.
* `Packet_ClientIdEnum.cs`, `Packet_ServerIdEnum.cs`: dispatch id constants.
* `Packet_UdpPacketIdEnum.cs`: UDP packet ids.

## Regeneration

The decompiled tree is generated, not edited. To rebuild it:

```bash
python3 -m venv .venv
. .venv/bin/activate
pip install -r tools/schema-gen/requirements.txt

# .NET 10 SDK and ILSpy are required; install locally if not present.
dotnet tool install ilspycmd --tool-path .tools

for a in VintagestoryLib VintagestoryAPI VintagestoryServer; do
  .tools/ilspycmd -p -o reference/decompiled/$a \
    -r extracted -r extracted/Lib -r extracted/Mods -usepdb \
    --ignore-decompilation-errors extracted/$a.dll
done
for a in VSEssentials VSSurvivalMod; do
  .tools/ilspycmd -p -o reference/decompiled/$a \
    -r extracted -r extracted/Lib -r extracted/Mods -usepdb \
    --ignore-decompilation-errors extracted/Mods/$a.dll
done
```

## Limitations

* Decompiled source is a reference, not a buildable project. ILSpy output
  omits comments and some names; PDB names were used where available.
* The protocol spec, not the decompiled source, is the implementation
  contract.
* Decompiled output and game assets are copyrighted and must not be
  redistributed.
