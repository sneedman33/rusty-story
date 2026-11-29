# Vintage Story 1.22.7 asset model

The server does not stream the `assets/` tree to the client. It builds one
`Packet_ServerAssets` message describing every registered block, item, entity,
recipe registry and tag registry. The client reconstructs its registries from
that message.

Source: `ServerMain.BuildServerAssetsPacket` and
`ServerMain.SendServerAssets` in
`reference/decompiled/VintagestoryLib/Vintagestory.Server/ServerMain.cs`.

## Envelope

```
Server {
  Id = 19                       // dispatch id ServerAssets
  Assets {
    repeated BlockType    Blocks        = 1;
    repeated ItemType     Items         = 2;
    repeated EntityType   Entities      = 3;
    repeated Recipes      Recipes       = 4;
    repeated TagRegistry  TagRegistries = 5;
  }
}
```

`Packet_ServerAssets` array bookkeeping fields (`*Count`, `*Length`) are not
on the wire.

## BlockType

`BlockTypeNet.GetBlockTypePacket(block, ...)` fills the message. Important
fields for a compatible server:

| Field | Meaning |
| --- | --- |
| `BlockId` | numeric block id; must match chunk data and all later packets |
| `Code` | asset code, e.g. `game:soil-normal` |
| `Blockclass` / `EntityClass` | CLR/code class names used by the client |
| `DrawType`, `RenderPass`, `MatterState` | rendering/state enums |
| `VertexFlags`, `LightHsv`, `LightAbsorption` | lighting |
| `Textures`/`CompositeTextures` | texture code -> composite texture |
| `InventoryTextureCodes` / `InventoryCompositeTextures` | inventory icon |
| `Shape` / `ShapeInventory` | composite shape |
| `CollisionBoxes`, `SelectionBoxes`, `ParticleCollisionBoxes` | cubes |
| `Sounds`, `HeldSounds` | block sound sets |
| `Tags` | collectible tag handles |
| `Drops` | block drop table |
| `Attributes` | JSON string for mod attributes |
| `Moddata` | opaque mod data |
| `SideOpaqueFlags`, `SideSolidFlags`, `SideAo` | face flags |

The full list is in the generated schema (`message BlockType`). Many fields
are optional and can be omitted when the client has a safe default; the
minimal viable set must include `BlockId`, `Code`, `Blockclass`, `DrawType`,
`RenderPass`, `MatterState`, `Textures`/`CompositeTextures`, and collision and
selection boxes.

## ItemType

`ItemTypeNet.GetItemTypePacket(item, ...)` fills the message. Important fields:

| Field | Meaning |
| --- | --- |
| `ItemId` | numeric item id used by inventory and entity packets |
| `Code` | asset code |
| `ItemClass` | `Block` or `Item` |
| `MaxStackSize`, `Durability`, `StorageFlags` | stack/durability rules |
| `Textures` / `CompositeTextures` | inventory/held textures |
| `CreativeInventoryTabs` | creative menu tabs |
| `Behaviors` | collectible behaviors (code + JSON attributes) |
| `HeldSounds` | held/equipped sounds |
| `GuiTransform`, `FpHandTransform`, `TpHandTransform`, `TpOffHandTransform`, `GroundTransform` | model transforms |
| `MatterState`, `LightHsv`, `NutritionProps`, `TransitionableProps`, etc. | gameplay metadata |

## EntityType

`EntityTypeNet.EntityPropertiesToPacket(properties, ...)` fills the message.
Important fields:

| Field | Meaning |
| --- | --- |
| `Code` | entity code |
| `Class` | entity class |
| `Tags` | fast tag bit set |
| `Drops` | entity drop table |
| `Shape` | composite shape |
| `TextureCodes` / `CompositeTextures` | client textures |
| `AnimationMetaData` | animation byte blob |
| `SoundKeys` / `Sounds` | sound sets |
| `CollisionBoxLength/Height`, `SelectionBox...` | boxes |
| `EyeHeight`, `SwimmingEyeHeight`, `Weight` | physics |
| `Attributes` | JSON string |
| `ClientSideBehaviors` | code + JSON attributes |

## Recipes

`RecipesToPacket` emits one `Recipes` message per recipe registry:

```
Recipes {
  Code     = registry code          // e.g. "grid"
  Quantity = number of recipes
  Data     = opaque registry bytes  // serialized by the recipe registry
}
```

`Data` is not JSON in general. For `RecipeRegistryGeneric<GridRecipe>` it is
the output of `GridRecipe.ToBytes`; other registries use their own
`ToBytes`. Rusty Story must reproduce the same registry bytes if it wants
crafting to work. For the first joinable milestone, sending an empty recipe
list is safer than sending malformed data.

## Tag registries

`BuildServerAssetsPacket` always emits two registries:

```
TagRegistry { RegistryName = "entities",     TagNames = ... }
TagRegistry { RegistryName = "collectibles", TagNames = ... }
```

Names are sorted by their numeric tag handle. The handles are the values used
in `BlockType.Tags`, `ItemType.Tags`, and `EntityType.Tags`. A client that
receives an incomplete registry will reject or mis-handle tags, so the Rust
server should either reproduce the official tag table or use empty tag sets
consistently.

## Asset pipeline for Rusty Story

1. Load the vanilla asset tree from `assets/game`, `assets/creative`,
   `assets/survival` (and later mods) in the same order as the official
   server.
2. Resolve variants and patches into concrete block/item/entity definitions.
3. Assign IDs deterministically. Block and item ids are global and appear in
   chunk data and inventory packets, so the assignment must be stable for a
   save file.
4. Build `BlockType`, `ItemType`, `EntityType`, `Recipes`, and `TagRegistry`
   messages.
5. Serialize one `ServerAssets` envelope.

The official server logs the counts during startup, which is a useful
sanity check. A vanilla 1.22.7 server in this workspace produced:

| Registry | Count |
| --- | ---: |
| Blocks | 14,091 |
| Items | 4,469 |
| Entity types | 820 |
| Recipe registries | 7 |
| Tag registries | 2 x 37 tags |

Recipe registries in the capture:

| Code | Quantity | Data bytes |
| --- | ---: | ---: |
| `gridrecipes` | 12,995 | 6,075,881 |
| `cookingrecipes` | 28 | 21,488 |
| `alloyrecipes` | 9 | 1,140 |
| `smithingrecipes` | 290 | 53,950 |
| `knappingrecipes` | 37 | 7,675 |
| `clayformingrecipes` | 88 | 73,214 |
| `barrelrecipes` | 376 | 90,557 |

The complete `ServerAssets` envelope in the capture was **1,584,210 bytes**
on the wire (zstd) and **31,580,500 bytes** decompressed. The 1,000,000-byte
limit applies to incoming client packets, not to server sends.

Block ids are dense from 0 (`air`) upward; item ids likewise start at 0
(`air`). Both must be assigned in the same order as the official server for
chunk and inventory compatibility.

## Capture next

The current fixture stops at `ServerReady`. The next capture must send
`RequestJoin` and stop after `LevelFinalize`, recording the `ServerAssets`
frame. That frame is large and should be stored as a separate compressed
fixture, not inline in the handshake JSON.
