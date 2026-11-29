# Phase 4: basic gameplay

> Historical phase notes. Persistence now lives entirely in the writable
> `world/world.vcdbs`; references below to `world.json`, `entities.json` and
> `snow.bin` describe the original phase implementation and its migration
> sources, not current runtime files.

Phase 4 adds the first shared, persistent gameplay state on top of the
protocol-compatible connection.

## Implemented

### Shared world

* One process-wide world state shared by every connection.
* Block edits are stored as `(x, y, z) -> block id` overrides, including air
  (`0`) so broken generated terrain stays broken.
* Edits are replayed after flat chunks are streamed and after captured world
  replay, so reconnecting or moving away and back does not restore the old
  block.

### Block interaction

* Client packet id `3` (`BlockPlaceOrBreak`) is handled.
* Breaking writes block id `0` and broadcasts `Server{Id=7, SetBlock}`.
* Placing uses the block in the player's active hotbar slot.
* The client's predicted block is reverted with a `SetBlock` when the active
  slot is empty or does not contain a block.

### Creative inventory and every block

The official client sends only a hotbar slot number in `SelectedHotbarSlot`
(id `13`), not the item stack. The server therefore maintains its own view of
the creative inventory and hotbar:

* On startup it builds the same creative tabs as
  `InventoryPlayerCreative.UpdateFromWorld`: blocks sorted by
  `BlockMaterial`, then items sorted by `Tool`, including
  `CreativeInventoryTabs` and `CreativeInventoryStacks`.
* `ActivateInventorySlot` (id `7`), `MoveItemstack` (id `8`),
  `FlipItemstacks` (id `9`), `CreateItemstack` (id `10`) and
  `SelectedHotbarSlot` (id `13`) update the server-side hotbar/mouse slots.
* This makes every block in the creative menu placeable, not just a default
  terrain block. The server verifies the resulting block id against the
  `ServerAssets` registry.
* Creative tab slots are built in the same order as the official client
  (`BlockMaterial`, then `Tool`; an omitted tool field means Knife). Resolved
  creative variants keep their stack attributes and size, so clicking a
  chiseled block or a colored/variant item adds that exact item.
* Held-item changes are rebroadcast to other players.
* Chat command `/block <block-code-or-id>` puts any block id from the asset
  registry into the first free inventory slot (hotbar preferred), including
  blocks that are not exposed in the creative menu. `/help` lists it.
* All block ids are validated against the `ServerAssets` registry before they
  are placed or persisted.

Block placement still uses the block's default variant/orientation. Variant
selection performed by block behaviors on the official server (stairs, logs,
etc.) is not implemented yet.

### Players

* Each connection gets its own entity id (`11, 12, ...`).
* `PlayerData`, the player `Entity`, and spawn/position packets all use that id.
* On `ClientPlaying` (id `29`) the player is added to the world, spawned for
  existing players, and existing players are spawned for the new player.
  Minimal `PlayerData` (id `41`) is exchanged so the client's player list,
  chat and held-item lookup work.
* TCP position packets (`Client{Id=35, UdpPacket.EntityPosition}`) update the
  player position and are rebroadcast as `Server{Id=80, EntityPosition}` with a
  monotonically increasing tick.
* Held-item changes are rebroadcast as `Server{Id=53, SelectedHotbarSlot}`.
* Disconnects send a player-data deletion (`ClientId = -99`) and
  `Server{Id=36, EntityDespawn}` with reason `Disconnect`.
* Chat is broadcast to every player, including join/leave notices.

### Client packet coverage

Every client dispatch id in the 1.22.7 schema now has an explicit handler or a
validated no-op:

* `ServerQuery` returns name, MOTD, online/max players, game mode, password
  flag and version.
* `RequestModeChange` applies view distance, immersive first-person and
  render-meta settings; game mode, move speed, free move, no-clip and picking
  range require the matching privileges.
* `MoveKeyChange` tracks forward/back/left/right/jump/sneak/sprint controls.
* `BlockEntityPacket` is range-checked and routed to the door path (other block
  entity types are not simulated yet).
* `SetToolMode` stores the mode on the active tool stack and syncs the hotbar;
  the prospecting pick, scythe, hammer and clay tools use this attribute.
* `BlockDamage` is range-checked and broadcast to nearby observers so mining
  progress is visible to other players.
* `InvOpenClose` re-syncs the selected player inventory when it is opened.
* `EntityPacket` is validated and dispatched to the known player/item/arrow
  entity classes; other entity types are ignored.
* `RuntimeSetting` stores immersive first-person mode and the
  "only collect when sneaking" item-collection preference.

The global player roster is sent when a player joins, updated for role, game
mode, move speed, spawn and privilege changes, and removed when the player
disconnects. It is independent of the nearby-player visibility set.

### World time

* The server advances a shared calendar and broadcasts
  `Server{Id=83, CalendarUpdate}` once per second.
* Default speed is 30 in-game seconds per real second, matching the captured
  official `CalendarSpeedMul = 0.5`.
* `--time-scale` changes the speed.

### World simulation

* Random block ticks run once per second in the 3x3x3 chunk neighbourhood of
  every ready player. Player-placed crops, saplings, fluid blocks and falling
  blocks in those chunks are processed every pass; other positions are sampled
  sparsely (4 samples per chunk per second).
* Crop growth decodes the block's protobuf `CropProps` (`GrowthStages`,
  `TotalGrowthDays`/`TotalGrowthMonths`) and advances one stage when the
  elapsed game time exceeds the per-stage duration. Farmland becomes moist from
  nearby water or rain and dries slowly. Hoeing soil and planting seed items
  are handled by the right-click block interaction path.
* Saplings use `sproutDays` and grow a deterministic trunk plus canopy using
  the save's own `log-grown-*` and `leavesbranchy-grown-*` blocks. Leaves away
  from any log decay on random ticks.
* Snow layers accumulate on cold, exposed solid surfaces when the weather
  intensity/rainfall product is high, and snow/ice melt above freezing. Fire
  burns out, spreads to combustible neighbours, is extinguished by water and
  can be ignited by lava or adjacent fire. `transientProps` convert lit
  torches/oil lamps into their burned-out variants after their configured
  in-game lifetime.
* Fluids use the vanilla source/flowing block families (`water`, `saltwater`,
  `rapidwater`, `boilingwater`, `lava`). Sources have level 7; flow uses the
  directional or waterfall variant at one lower level, recedes when unsupported,
  and water/lava collisions produce the configured obsidian/basalt replacement.
  Falling sand/gravel/soil/snow settles on solid terrain or fluids/plants.
* Block placement chooses the matching variant for logs (axis from clicked
  face) and stairs/beams/shelves (horizontal facing from player yaw). Doors and
  trapdoors keep their block-entity orientation. Mining tier is checked against
  the held item's `miningTier`.
* Decor break mode removes all decor on the selected chunk face, drops items,
  sends `SetDecors` to nearby clients and persists the changed chunk decor list
  in `world.json` under `decor_edits`.

### Land claims and player simulation

* Land claims persist in `world.json` (`claims`). `/land new`, `start`, `end`,
  `add`, `save`, `cancel`, `list`, `info`, `load`, `free`, `grant`, `revoke`,
  `protection`, `allowuse`, `allowtraverse`, `grow` and `shrink` mirror the
  vanilla workflow closely enough for normal use. The vanilla
  `WorldConfiguration.allowLandClaiming` key maps to `land_claims`.
* Claim protection applies to block breaking/placing, decor breaking, loose
  block pickups, farming interactions, beds and container/station use. Claim
  payloads are sent through the vanilla `LandClaims` packet using protobuf
  `LandClaim` data.
* Perishable stacks spoil in player inventories, station/container inventories
  and ground items. Ovens bake items through the vanilla `bakingProperties`
  stages (`levelFrom`/`levelTo`/`resultCode`); dough becomes partbaked bread
  and then its next stage when reinserted.
* Armor `protectionModifiers` reduce physical player damage and armor loses
  durability. Melee hits wear the held weapon. Players take fall and drowning
  damage; bed heads set the respawn point and `/sleep` advances to morning.
  Manual querns grind items using their `grindingProperties.groundStack`.

### Mechanical power and casting

* Mechanical blocks in the loaded chunks around players are grouped by their
  vanilla connector faces (`BlockAxle`/`BlockTransmission`/`BlockToggle` axes,
  waterwheel/windmill output faces, spur/angled gear orientations, large-gear
  5.5 ratio and consumer/brake faces). Network state is retained per component
  and updated every 100 ms, matching `MechanicalNetwork.updateNetwork`'s
  five-server-tick cadence. The speed, total available torque, torque,
  resistance, drag, wrong-direction and decay equations are those from the
  decompiled `MechanicalNetwork` class.
* Waterwheel target speed is `min(0.3, flowRate)`, torque factor is `flowRate`
  and acceleration is `0.05`. `flowRate` is calculated with the vanilla
  eight-point `CheckWater` sampling geometry, rapidwater `flowSpeed > 1.5`
  test, push vectors and `abs(moment * 750)`. Windmill target speed is
  `min(0.6, windSpeed)`, torque is `sailLength / 4 * powerMul * (turbulence ?
  0.5 : 1)`, resistance is `0.003` and acceleration is `0.05`; sail length and
  turbulence are persisted on the windmill station. Wind pattern strength
  ranges and durations come from `assets/game/config/windpatterns/*.json`.
* Pulverizers require the axle toggle, two pounders and two pounder caps. The
  server runs the vanilla 200 ms tick: `accum += dt * abs(network.Speed * 3) *
  GearedRatio`, crush above 5, reset to 0, and use `CrushingProperties` with
  the vanilla `NatFloat` quantity distribution. Hardness is limited by the cap
  metal tier from `worldproperties/block/metal.json`.
* Helve hammers need a hammer head, a valid adjacent toggle and an unobstructed
  path to an anvil three blocks in front. The 25 ms vanilla accumulation
  (`speed * 0.62 * dt * 8`, threshold `PI/2`) performs anvil hits and finishes
  the selected smithing recipe.
* Fired crucibles placed in a firepit input slot use the vanilla
  `BlockSmeltingContainer` melting point (maximum ingredient melting point) and
  duration (sum of `meltingDuration * stackSize / smeltedRatio`). The firepit
  tracks `inputStackTemp` and `oreCookingTime` at the vanilla 100 ms cadence;
  output temperature is the lowest ingredient temperature. Alloy matching uses
  the vanilla integer ratio test and aggregated smelted quantities.
* Tool/ingot molds accept the vanilla 2 units per eligible held-item step after
  the initial 2/3 s delay, write `cooldownSpeed = 300` and only return a full
  casting below the vanilla `0.3 * meltingPoint` hardening threshold. Tool
  drops and ingot contents are returned with their metal temperature.

### Ground items and projectiles

* Ground-item collection follows `EntityBehaviorCollectEntities`: 23 items per
  second, a 1.5-block horizontal/vertical range around the player selection-box
  centre, and the vanilla one-second `ByPlayerUid` delay. Block drops have no
  player-drop delay.
* Items with the `Throwable` collectible behavior (stones, etc.) start their
  vanilla wind-up on right click and, after the behavior's `windupTimeSec`,
  consume one item and spawn the configured projectile with the behavior's
  damage and `projectileSpeed`. Slings consume a stone from the hotbar/backpack
  after the 0.75 s draw and spawn `thrownstone-<rock>`.
* Projectile motion uses the vanilla 60 Hz speed units (`0.5` blocks/tick for
  thrown stones, `0.5 * 60 = 30` blocks/s) and the vanilla gravity constant
  `0.37 * 60 = 22.2` blocks/s². Thrown items and spears drop their projectile
  stack at the impact position and can be picked up again.

### Persistence

The world directory (default `world/`) contains `world.json`:

```json
{
  "version": 1,
  "total_seconds": 3139204,
  "total_seconds_start": 3139200,
  "blocks": [{"x": 512000, "y": 101, "z": 512000, "id": 11045}],
  "doors": [{"x": 512000, "y": 100, "z": 512000, "rot": 0, "opened": false, "width": 1, "height": 2, "invert_handles": false}]
}
```

* `doors` stores the facing/open state of newer block-entity doors.
* `positions` stores each player's last position, so reconnecting players
  resume where they logged out. For official saves this is seeded from the
  save's `EntityPlayerSerialized` position on first import.
* Loaded at startup.
* Autosaved every `--save-interval` seconds when dirty.
* Saved on Ctrl-C and SIGTERM.

Live entities are stored separately in `world/entities.json` so their
high-frequency state does not bloat every player save:

```json
{
  "mobs": [{"code": "pig-eurasian-adult-male", "position": {"x": 1.5, "y": 100, "z": 0.5, "yaw": 0, "pitch": 0}, "motion": [0, 0, 0], "health": 15, "alive": true, "age_seconds": 30, "dead_seconds": 0, "harvested": false}],
  "items": [{"stack": {"item_class": 1, "item_id": 1752, "stack_size": 2, "attributes": null}, "position": {"x": 1.5, "y": 100.5, "z": 0.5, "yaw": 0, "pitch": 0}, "motion": [0, 0, 0], "age_seconds": 5, "pickup_delay": 0}],
  "projectiles": [],
  "knapping_surfaces": [{"x": 4, "y": 100, "z": 2, "base_material": {"item_class": 1, "item_id": 1752, "stack_size": 1, "attributes": null}, "voxels": [255, 255, 255, 255, 0, 0], "selected_recipe": 12}],
  "positions": {"player-uid": {"x": 1.5, "y": 100, "z": 0.5, "yaw": 0, "pitch": 0}}
}
```

* Mobs preserve type, position, health, alive/corpse state, age, corpse
  age and harvested state. AI intent/emotion/target reset on restart.
* Ground items preserve their item stack, position, velocity, pickup delay
  and age. A restored item that already reached its ten-minute lifetime is
  dropped instead of being recreated.
* Projectiles preserve type, stack, flight position/velocity, damage and
  impact-drop state. Owner ids are reset because client ids are reassigned.
* Knapping surfaces preserve their 16x16 voxel grid, base material and
  selected recipe; their world block is restored as a world edit.
* Crafting stations preserve their inventories and processing state: anvil
  work items/voxels/rotation/recipe, firepit and oven fuel/temperature/cooking
  timers, and barrel contents/sealing timers. The block entity trees are
  streamed to clients when the station chunk is subscribed. Firepit/oven/
  barrel/chest GUIs send slot clicks and drags as tunneled block-entity
  packets 7/8/9 (Activate/Move/Flip); those are decoded and routed through the
  station inventory handlers so food/fuel can be inserted and taken out.
* Player positions and the full survival state (hunger, temperature, wetness,
  temporal stability and current health) are mirrored here as well.
  `world.json` is still written as a transitional mirror for longer-lived
  player data, while the same state is now also written to vanilla
  `playerdata` rows. This small snapshot is written every interval, so a crash
  loses at most one save interval of travel, hunger or damage. Health is
  restored after the class and nutrition maximum-health calculation on the next
  join.
* Written atomically with the same temp-file/rename pattern and saved every
  `--save-interval` seconds and on shutdown.
* Joining players receive spawn frames for nearby restored mobs, items and
  projectiles.
* The first run with a new `world_dir` and an official `.vcdbs` imports alive
  mobs and ground items from the save's chunk entity lists. The imported
  snapshot is written immediately so the save is only scanned once.

### Survival and inventory

The default game mode is **survival**.

* New players receive a starting kit: copper axe/pickaxe/shovel/knife, oak
  logs, planks, sticks, bread, torches, granite and an equipped backpack
  containing flint, a copper saw and more planks.
* Broken blocks use their `BlockType.Drops` entries and are inserted into the
  hotbar, then into the contents of equipped bags.
* Placing a block consumes one item from the active hotbar stack.
* Tools lose one durability per broken block and disappear at zero.
* The server keeps and persists the hotbar (12 slots), the four backpack
  equipment slots, every equipped bag's contents, character (15), ground (1),
  mouse (1) and crafting grid (9 + output).
* Bag contents live inside the bag item's `backpack.slots` attributes, exactly
  like the official game. Flat backpack slots 4+ in inventory packets address
  the concatenated contents of the equipped bags, so shift-click, drag, flip
  and pickup all work with bags. Moving a bag keeps its contents.
* The crafting grid is matched against the full vanilla `gridrecipes`
  registry decoded from `ServerAssets` (12,995 recipes); both shaped and
  shapeless recipes are supported, including expanded wildcard variants.
* Inventory packet handlers now cover `ActivateInventorySlot`, `MoveItemstack`,
  `FlipItemstacks`, `CreateItemstack` and `SelectedHotbarSlot`.
* `/block <code-or-id>` remains available for giving any block id directly.

Use `--game-mode creative` or `--game-mode guest` to switch.

## New flags

```text
--game-mode survival|creative|guest   (default survival)
--world-dir PATH                      (default world)
--time-scale N                        (default 30)
--save-interval SECONDS               (default 300)
```

## Vanilla server configuration compatibility

`serverconfig.json` accepts both this server's lower-case keys and the official
PascalCase schema. `ServerName`, `ServerDescription`, `ServerUrl`,
`WelcomeMessage`, `Ip`, `Port`, `MaxClients`, `Password`,
`VerifyPlayerAuth`, `CompressPackets`, `WhitelistMode`, `MaxChunkRadius`,
`AllowPvP`, `PassTimeWhenEmpty`, `ChatRateLimitMs`, `StartupCommands`,
`DefaultRoleCode`, `PlayerHealthPoints`, `MapSizeX/Y/Z`, and nested
`WorldConfig` fields (`SaveFileLocation`, `Seed`, `GameMode`, `MapSizeY`, and
the supported `WorldConfiguration` values) are mapped into the Rust config.
Unknown vanilla keys are accepted, reported once at startup, and have
per-feature comments in `docs/missing-features.md`.

## Still missing

The canonical, commented list is [missing-features.md](missing-features.md).
High-level gaps include block/entity simulation beyond players, ground items,
projectiles and mobs; real world generation; land claims/player groups; mods;
full container/crafting-station simulation; and UDP custom animation/tag
channels.

## Entity, combat and UDP additions

* Ground item entities: block drops spawn real `item` entities, fall with
  gravity, merge nearby stacks, can be picked up and are despawned after ten
  minutes. Dying players drop their hotbar, backpack and character gear.
* Health, damage, death and respawn: melee attacks, bow-fired arrows and
  player death/gear drops are server-authoritative. Health is replicated as a
  watched `health` tree; death sends `PlayerDeath`; `SpecialKey.Respawn`
  teleports to spawn and revives.
* Skin/character selection: the survival `charselection` channel is decoded
  (protobuf-net implicit field ordering), the `skinConfig` tree and
  `characterClass` are updated, persisted per player UID and replicated to
  observers. On reconnect the saved `CharacterSelectedState(DidSelect=true)`
  is sent before the client's own `PlayerData` (which triggers the client's
  player-join event), so the class/skin dialog only appears on the first join.
* Remote equipment/inventory changes are pushed to observers as full
  `PlayerData` when the player is visible, not to all 1k clients.
* Entity attributes and tags: spawn/attribute frames are rebuilt from the
  captured `Entity.ToBytes(forClient)` layout; the position packet carries
  body/head rotation, motion, teleport marker and the entity `TagSetFast`.
* Arrow projectiles fly at 34 blocks/s, use segment/sphere hit detection,
  apply damage, and despawn on hit, ground contact or after eight seconds.
* Block drops match the vanilla server: each dropped item is a separate
  `item` entity spawned at the block center with a tiny random velocity and
  no pickup delay. Player-dropped stacks keep a 1 s re-pickup delay.
  Pressing the drop key from any hotbar/backpack/character/mouse slot sends
  the vanilla `MoveItemstack` into the synthetic `ground-<uid>` inventory;
  the server consumes that request and spawns real ground entities in chunks
  of up to four items instead of keeping a hidden player-ground stack.
* Survival HUD state is server-authoritative and mirrored into watched
  attributes every second: `hunger` (saturation plus fruit, vegetable,
  protein, grain and dairy levels), `bodyTemp` (body temperature, heat-source
  strength, update hour), root `wetness` and root `temporalStability` (double).
  Client stats come from the `stats` tree, where each category carries `base`
  and `trait` values exactly like the vanilla weighted-sum blender.
* Current player health is included in the persisted survival state and the
  live snapshot. On reconnect it is clamped to the recalculated class and
  nutrition maximum; dead players respawn at full health.
* Hunger drains with the vanilla 10-second cycle split into 1 Hz steps,
  becomes four times slower while idle, is modified by the class `hungerrate`
  trait and by `hunger_rate` in `serverconfig.json`, pauses nutrition decay
  while food saturation-loss delays are active, regenerates health while
  satiety is above 75%, and deals starvation damage at zero saturation.
* Body temperature uses the official climate map (temperature and rainfall
  bytes from saved MapRegions, optionally adjusted at sea level), seasonal and
  diurnal swings, clothing warmth, wetness cooling, nearby heat sources and an
  enclosed-space approximation. The seasonal curve follows the calendar:
  January is coldest and July warmest (9 C swing with harsh winters, 4 C
  otherwise). Freezing below 33 C for three in-game hours only causes frost
  damage while the air temperature is below 0 C; `freezingEffectStrength` is
  likewise kept at zero above freezing so wet spring weather cannot display a
  false frostbite effect.
* Wetness rises from rain when exposed (reduced by head-slot rain protection)
  and instantly while swimming; it dries near heat sources. Temporal stability
  follows a deterministic 4-octave noise field, is suppressed by a simple
  temporal-storm cycle, drains/recharges the player's own stability and deals
  poison damage below 13%.
* Character classes load from `data/character-classes.json`: commoner, hunter,
  malefactor, clockmaker, blackguard and tailor with their 26 traits. Selecting
  a class replaces the `stats` tree, equips class clothing into the 15-slot
  character inventory by `clothescategory`, and recomputes max health from
  `maxhealthExtraPoints`. Class selection and gear are persisted. Grid
  recipes with `requiresTrait` are hidden unless the crafting player owns that
  class trait, or unless `class_exclusive_recipes` is false.
* Grid crafting follows vanilla semantics: candidates are collected through
  the same fast-search order as the official server, shaped recipes are tested
  before shapeless ones, shaped recipes must fit an empty area of the 3x3
  grid, and shapeless matching merges identical supplied stacks before
  satisfying wildcard/tool ingredients and exact ingredient stacks. Exact
  ingredients compare stack attributes (ignoring
  temperature/toolMode/renderVariant/transitionstate); wildcard and tag
  ingredients honour `allowedVariants`, `skipVariants`, `*:*` and
  `ComplexTagCondition`; tools use `DurabilityChange`/`ToolDurabilityCost`,
  support quenchable durability `buffs`, and break at zero durability;
  consumed ingredients can return `ReturnedStack`s. Outputs apply
  `CopyAttributesFrom`, `MergeAttributesFrom`, `AverageDurability`,
  `condition` for wearables and repair durability from `repairMat`; nuggets
  use the ore `metalUnits`; fishing-pole bait is stored on the output; slab
  placement mode cycles; liquid-container recipes validate and consume
  `requiresContent`/`requiresLitres` from `contents` or `ucontents`; pies are
  sliced, and chiseled blocks merge their `materials`/quantities. Taking the
  output crafts once with the mouse, while shift-click repeats until
  ingredients or inventory space run out. The 12,995 recipe registry is
  parsed with tags, tools and returned stacks intact. Perishable outputs get
  vanilla `CarryOverFreshness` transition-state data; spoilage itself is not
  ticked.
* Clayforming uses the 88-recipe `clayformingrecipes` registry. Shift-right-
  click with clay places the `clayform` block and consumes one clay; the form
  stores a 16x16x16 voxel grid, base clay type and `availableVoxels` in
  `world/world.json`. Clients select recipes through block-entity packet 1001,
  modify voxels through packet 1002 (1x1/2x2/3x3 and duplicate-layer tool
  modes), and cancel through 1003. Recipe matching, layer bounds, copy-layer,
  clay replenishment and completion follow `BlockEntityClayForm`; completed raw
  pieces are delivered to the player or spawned as item entities. Forms are
  persisted across restarts and streamed to players with their chunk.
* Smithing uses the 290-recipe `smithingrecipes` registry. Ingots and work
  items are placed with shift-right-click, the server stores the work item,
  16x6x16 voxel grid, rotation and selected recipe, and handles packets
  1001/1002/1003 for recipe selection, hammer voxel hits/upsets/splits and
  cancel. Heat-gated working uses the shared item temperature attribute.
  Recipe completion returns the output with the work item's temperature; the
  client recipe selector remains available when the client opens it.
* Firepits use the vanilla 100 ms processing model: fuel burn duration and
  temperature, item heating/cooling, direct open-fire smelting and
  cooking-pot `CooksInto` recipes. The block variant switches
  cold/extinct -> lit on ignition and lit -> extinct -> cold after burn-out;
  an empty firepit already at temperature burns fuel at the vanilla quarter
  rate. Firestarters and lit torches igniting through the `CanIgnite` block
  behavior both use the three-second held-use target. The asset frame's ×64
  fixed-point `burnDuration`/`meltingDuration` fields are converted back to
  seconds before fuel and cooking timers use them. Ovens share the
  fuel/temperature state and bake through vanilla
  `bakingProperties` stages. Barrel recipes parse all 376 registry
  entries, match solid/liquid ingredients, seal for `SealHours` and apply
  solid or liquid outputs; immediate recipes craft on inventory change.
* Ground-storage piles use the item `GroundStorable` stacking capacity and
  transfer/bulk quantities. A full firewood pile plus dry grass creates
  `firepit-construct1`, and firepit-constructable items advance the four
  construction stages to the cold firepit with the vanilla four-firewood fuel
  stack. Piles are sent as `GroundStorage` block entities and persisted with
  the other stations.
* Item temperature is stored in the stack `temperature` tree with a timestamp
  and cooling speed, and is shared by firepits, anvils and quenched outputs.
  Fired crucibles smelt alloy and single-metal loads; tool and ingot molds
  accept poured units and produce their configured output.
* Tree felling ports `ItemAxe.FindTree`: natural logs are traversed by
  `treeFellingGroupCode` and descending spread index, the leaf group touching
  the most logs is included, and every found block is removed in the vanilla
  stack-pop order. Log drops keep full quantity while branchy/leaf drops use
  the vanilla 0.8/0.7 and 1.0/0.85 multipliers; the axe takes one durability
  per log and stops felling further logs after it breaks.
* Reeds/cattails (`BlockReeds`) use the vanilla harvest rule: breaking a
  normal plant with a knife, sickle or scythe drops its tops and replaces it
  with the harvested root block; other tools destroy the root. Breaking the
  harvested block drops its root. The harvested variant's `transientProps`
  conversion is registered and expands `{cover}`/`{state}`/`{habitat}`
  placeholders when it regrows. Air/water above a submerged reed root is
  remapped to the reed block so the tall selection box works.
* Food right-click use is tracked from `StartHeldItemUse` to
  `StopHeldItemUse`; after 0.95 s one item is consumed and its saturation,
  food category, loss delay, health, intoxication and psychedelic values are
  applied. `eatenStack` container returns are not simulated yet.
* Approximations: weather visuals stay client-side (a deterministic 6-hour
  rain cycle drives wetness), shelter is a vertical cover scan, heat sources
  are recognised from block class/code rather than the full `IHeatSource`
  interface, and `extraTraits` are not granted by any current command.
* Commands: `/survival`, `/class [code]`, `/weather` (now reports the
  deterministic rain intensity and storm strength), `/hunger`,
  `/temperature`, and `/player <name> stats` includes the survival state.

* Living entities: `data/entity-ai.json` is generated from the vanilla
  entity JSON. It contains 519 living variants (animals, drifters, locusts,
  shivers, bells, bowtorn, erel, eidolon, traders and villagers), with resolved
  health, drops, spawn conditions, emotion states and `taskai` task lists.
  `mobs.rs` implements server-authoritative movement, gravity/collision,
  day/night natural spawning, task selection (flee, melee, seek, wander,
  idle, look, eat, get-out-of-water, fish, butterfly and ranged approximations),
  player/mob damage, death, corpse retention, knife harvesting of meat/hides/fat
  and despawn. Dead animals remain for five minutes; right-clicking one with a
  knife delivers its rolled drops to the inventory (or drops them at the
  carcass when the inventory is full) and removes the body. Use `/spawnmob`,
  `/moblist` and `/clearmobs`. Current limits: no A* pathfinding (one-block step/jump assist),
  no taming/ownership/breeding, no mob ranged projectiles (throw tasks are
  close-range approximations) and no mob animation tree. Live mobs and
  retained corpses are persisted in `world/entities.json` (AI intent/emotion
  resets on restart). On the first run against an official `.vcdbs`, living
  animals and dropped items are imported from the save's chunk entity lists;
  dead/corpse entities and non-AI variants are skipped.
* Loose sticks, stones, flints, ores and boulders use the survival
  `RightClickPickup` behavior: right-click gives their drops, removes the
  block, and drops the stack on the ground if the inventory is full. The
  picked stack is diverted out of an empty active hand slot so consecutive
  pickups of different item types keep working.
* Spears use the survival `ItemSpear` throw flow: holding right-click for at
  least 0.35 s consumes one spear, spawns the matching projectile entity with
  its thrown damage, and drops the spear item where the projectile hits a
  block or player. Hand-interaction packets update the server's active hotbar
  slot, and the hotbar is re-synced after a release if the client predicted a
  throw.
* Knapping: flint places a `knappingsurface` directly on the clicked face;
  knappable stones place a loose stone block first and can convert a matching
  loose stone block into a surface. The server parses the vanilla
  `knappingrecipes` registry, tracks the 16x16 voxel grid, validates the
  selected recipe, applies connected-voxel removal and gives the resolved
  output when the pattern matches.
* UDP movement and positions: login-token handshake, endpoint binding,
  keepalive, player positions as `UdpPacket{Id=5}`, non-player entities as
  `UdpPacket{Id=4, BulkPositions}` in vanilla eight-entry datagrams, and
  `Server{Id=79}` TCP fallback. Once a client has finished joining, silence on
  the UDP channel for the configurable `udp_timeout_secs` (default 600 s; set
  `VS_UDP_TIMEOUT` or `udp_timeout_secs` in `serverconfig.json`) makes the
  server send `RequestPositionTCP` (78) and switch that client to TCP for both
  directions. Position traffic refreshes the idle timer just like the client's
  `Id=7` keepalive. This also keeps server-side item pickup in sync for clients
  with blocked UDP.
* Flat-world AABB collision with step-wise axis sweeps, spawn-height
  correction and server-side position correction. Every block uses the
  collision boxes shipped in `ServerAssets`, so slabs, stairs, fences, chests,
  trapdoors, doors and other sub-block shapes have their real collision
  surfaces. Ground-item physics and arrow impacts use the same collision boxes.
* Legacy two-block doors are placed, broken and toggled as a pair.
  Newer block-entity doors (`door-sleek-*`, `door-*-gate`, width/height from
  their block attributes) also place their `multiblock-monolithic-*` filler
  cells, and the server tracks and persists each door's facing and open state
  in `world.json` (`doors`). Right-clicking either the base block or a filler
  cell toggles the door; breaking any part removes the whole door. Collision
  boxes are rotated with the door facing and open state, so the upper cells are
  solid while closed and the doorway is passable while open. Face/open state is
  also sent as a block-entity update, so it survives reconnects and is visible
  to other players. Startup repairs saved doors that only had one half or were
  missing their filler cells.

## Writable vanilla save

The server now creates a writable vanilla copy at `world/world.vcdbs` from the
source `.vcdbs` on first use. The source file is opened read-only and is never
modified; the copy is made with SQLite `VACUUM INTO`.

Every save updates the vanilla tables directly:

* `gamedata` — total game seconds, start seconds, map size, seed, default
  spawn, last entity id and last-saved version. Unknown fields (including the
  save's `BlockIDs`/`ItemIDs` mod-data tables) are preserved.
* `chunk` — every chunk with live block/decor edits, tracked block entities or
  live mobs/items is re-encoded. The solid block layer and the fluid layer are
  rebuilt separately, so water/lava edits stay in the save's liquid layer.
  Block ids and every nested item/block stack in block entities are translated
  back to the save's own id table. Implemented signs, firepits/stoves, ovens,
  barrels, containers, pulverizers, helve hammers, molds, ground storage,
  knapping surfaces and clay forms are written as vanilla block-entity blobs;
  removed tracked block entities are deleted from their chunk. Live mobs are
  written as their vanilla entity class (normally `EntityAgent`,
  `EntityDrifter`, etc.), ground items as `EntityItem`, and projectiles as
  `EntityProjectile`/`EntityThrownItem`; stale saved entries of those classes
  are replaced.
* `playerdata` — inventories (including save-id remapping and the nine-slot
  crafting grid), character/voice/skin, live survival values, health, game
  mode, move speed, selected hotbar slot, player name, spawn position
  (unlimited uses) and the final `EntityPlayerSerialized` position/pose that
  vanilla actually reads on load.
* `gamedata` land claims are written back, so claims survive a round trip.
* `mapchunk`/`mapregion` — copied unchanged from the source save for now.

The writer keeps a per-player fingerprint and only re-encodes offline players
whose inventory, survival, position, character or settings changed. The first
save in a process also scans the source chunk entity lists once to remove stale
managed entities; subsequent saves only rewrite chunks touched by live
entities, block/decor edits or tracked block entities.

The existing `world.json` and `entities.json` files are still written as a
transitional mirror. Once the vanilla save has been confirmed, these JSON files
can be retired; `world/world.vcdbs` already contains the durable world, chunk,
block-entity, entity, claim and player state.

Known remaining vanilla-save gaps:

* mob AI intent/emotion/target/attacker state is not serialized; it resets on
  restart;
* map heightmaps/colors and block light are not recomputed after block edits;
* chiseled/microblocks and specialized block entities outside the tracked list
  are preserved only if they were already in the source chunk;
* roles are still stored in the Rust settings/JSON path (vanilla stores roles
  in server configuration, not in the world save);
* chunks that did not exist in the source `.vcdbs` cannot be updated (their
  edits have no source row to re-encode);
* the first save in a process performs a one-time scan of all chunk entity
  lists; later autosaves are incremental.

## Official save loading

The server can load an official Vintage Story `.vcdbs` save directly
(`--save-file PATH`, `VS_SAVE_FILE`, or `"save_file"` in
`serverconfig.json`). It also auto-detects `world/world.vcdbs`, a single `.vcdbs` file in the world
directory, `Saves/` or the working directory.

* The save is opened read-only. When no `-wal` sidecar exists it uses SQLite
  `immutable=1`, so the server does not create `-wal`/`-shm` files next to the
  save. If a WAL does exist (live or uncheckpointed save), a normal read-only
  connection is used so the WAL contents are visible.
* `gamedata` is decoded for map size, seed, world name, play style, game time
  and the saved world configuration.
* `chunk` rows are decoded lazily. The block and liquid layers are decoded into
  32x32x32 id arrays for collision and interaction, translated through the
  save's `BlockIDs` table, and re-encoded in the game's compressed-layer
  format. Light layers are sent unchanged.
* Active block edits from `world/world.json` are replayed on top of official
  chunks, so Rust-server changes survive a restart without modifying the save.
* `mapchunk` and `mapregion` rows are decoded into the client world-map
  packets. The five official maps (landform, forest, climate, geologic
  province and ocean) are sent; generated structures are not.
* Save files can use a different runtime block/item id order than this
  server's `ServerAssets` frame. The save's `BlockIDs`/`ItemIDs` mod-data
  tables are read at startup and all chunk layers, decor ids, block-entity
  item stacks and imported inventories are translated to the ids this server
  sends to clients. This is what prevents the world from rendering as the
  wrong blocks.
* Firepit, barrel, oven, anvil, pulverizer, helve hammer, mold and container
  block entities are adopted on first interaction or when a nearby mechanical
  network is ticked: their inventory and processing fields are copied into the
  live station snapshot, while the official save stays read-only.
* Saved decor positions and block entities (class name, position and
  TreeAttribute payload) are forwarded in the chunk packet. Rust-tracked
  doors, signs, stations, knapping surfaces and clay forms replace their saved
  state when touched; other block entities remain client-owned.
* `playerdata` rows import inventories, bed spawns, last logout position,
  character skin/class/voice, hunger, body temperature, wetness, temporal
  stability, current health, game modes and move speed multipliers for UIDs
  that do not exist in `world/world.json`. Existing Rust player state always
  wins. Returning players join at their official logout position, matching the
  official server's `GetJoinPosition` behavior.
* Flat/replay/captured modes still work; an official save disables them at
  startup. `chunk_radius` (default 4 chunks) controls the streamed area.
* Living animals and dropped item entities are imported from the official
  save's chunk entity lists on the first run and then persisted in
  `world/entities.json`. Dead/corpse entities, thrown items, armor stands and
  mechanical chunk entities are not imported; their block entities are adopted
  by the live mechanical/station systems. Saved chunk-light queues are not
  loaded. Specialized block entities outside the implemented station/sign/
  knapping/clayform/door set remain client-owned.
* Only dimension 0 (the overworld) is loaded. Saves whose players are in
  another dimension will have their dimension-adjusted Y clamped by the
  overworld spawn/lift logic.
* Only vanilla 1.22.7 assets are supported. Blocks, items and entity/block
  entity classes added by mods are not resolvable; unknown block ids fall back
  to a full-cube collision shape and modded block entities are forwarded only
  if their tree attributes parse.

The official save format is version-gated: chunk rows must use the version 2
compressed-layer format shipped with 1.22.7. Pre-v2 chunk rows are skipped with
a warning instead of being misread.

## Server commands

Chat lines starting with `/` and lines typed in the server terminal are routed
through the command framework. The terminal is a full-privilege console.
Implemented command families include help/info/stats, list and self inspection,
give/clear/drop/inventory, setblock, time and chunk control, gamemode, teleport
and spawn management, health/damage, kick/ban/whitelist, op/deop/role/player,
mute, entity inspection, executeas, save and stop.

Roles are persisted in `world/world.json`; new players are `survival` unless
listed in `admins` in `serverconfig.json` or promoted with `/op`. Bans,
whitelist entries, mutes, per-player spawns, game modes and move speeds are
also persisted. See [server-commands.md](server-commands.md) for the full
reference and the systems that are still stubs (weather, land claims, groups,
NPCs, macros, mod database, waypoints, UPnP).

## Verification

Unit tests cover world save/load, chunk filtering, hotbar classification and
the calendar packet ids. A two-client probe run verifies:

* each client sees the other player's `EntitySpawn` and `EntitySpawnPosition`
* block placement/breaking is broadcast as `SetBlock`
* chat is broadcast
* a block edit survives a server restart and is replayed on the next join

The official-save loader was also exercised against a real 1.22.7 `.vcdbs`
(9,256 chunks, 1,157 map chunks, 28 map regions, one player). Block layers,
liquid/light layers, decors, block entities, map chunks/regions, inventories,
character skins and the last logout position all decoded. A three-bot join
streamed 72 real chunks and the real map packets with no decode errors.
