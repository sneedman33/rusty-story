# TODO

## Vanilla parity pass: weather, physics, operations and wgen (2026-12-02)

- `WeatherPatternState` now follows protobuf-net's case-insensitive member
  order (`ActiveUntilTotalHours`, `BeginUseExecuted`, `Index`, then `now*`).
  Field 4 is `nowbaseOpaqueness`; the previous layout shifted every later
  field, which made the client read lightning, fog and precipitation from the
  wrong values and produced constant lightning. Encoder/decoder and the
  golden byte test were updated together.
- Ground items use the vanilla `EntityBehaviorPassivePhysics` model:
  `GravityPerSecond = 0.37`, air drag `0.983^(dt*33)`, water drag/buoyancy,
  `dtFactor = 60*dt`, ground friction `1 - 0.3*DragMultiplier` and a fixed
  30 Hz accumulator. The old `GRAVITY = 18` per-call integration made drops
  fall and slide at the wrong speed. The horizontal-slide test now uses a
  vanilla-scale toss velocity.
- `/macro` is a full `ServerSystemMacros` port: wip macro per caller,
  `addcmd/setcmd/desc/priv/discard/save/delete/list/show/showwip`,
  `{paramN}` substitution, builtin-name collision checks and
  `servermacros.json` (PascalCase, next to `serverconfig.json`).
- `/allowlan` toggles the runtime admission of non-loopback peers and reports
  the vanilla enabled/disabled strings.
- `/chunk forceload <x1> <z1> <x2> <z2>` generates and pins every column in
  the inclusive rectangle, with `~` coordinates and the console world-centre
  fallback.
- Master-server advertisement: `AdvertiseServer`, `MasterserverUrl` and
  `VhIdentifier` are mapped; registration uses the vanilla JSON bodies,
  heartbeats every 120 s, re-registers on `invalid`/`timeout`, waits for UPnP
  when enabled and unregisters on shutdown.
- `/wgen` now implements `decopass`, `autogen`, `gt`, `pos`, `del`, `delr`,
  `delrange`, `pregen`, `regen`, `regenk`, `regenc` and `regenrange`.
  Deletion removes `chunk`/`mapchunk`/`mapregion` rows, drops every runtime
  override for the column, invalidates the official reader caches and the
  worldgen worker's encoded/base/final/saved-region caches, then regenerates
  through the native worker. `AutoGenerateChunks` gates on-demand generation
  and `DoDecorationPass`/`GenerateVegetation` gate the vegetation pass.
- Class changes follow `CharacterSystem`: live reselection is rejected unless
  the player is in creative mode or an admin granted `allowcharselonce`, and
  joins grant the vanilla one-free/`allowClassChangeAfterMonths` allowance.
  First-join and last-selection timestamps persist in the world state.
- Bed sleeping: right-clicking a bed head at night sets the sleep flag and
  respawn point. `ModSleeping`'s all-non-spectator-sleeping check adds a 17000x
  calendar boost in the clock loop and wakes everyone at dawn; damage clears
  the flag. The bed mount/lying animation and client sleep overlay remain
  client-side.
- Chunk-row skipping: `SkipEveryChunkRow`/`SkipEveryChunkRowWidth` emit empty
  sunlight-only chunks for matching chunk-X rows, matching the vanilla
  `PopulateChunk` branch, and hide the skipped terrain from collision, snow
  and random ticks.
- Block simulation cadence: `BlockTickInterval` (default 300 ms),
  `BlockTickChunkRange` (default 5), `RandomBlockTicksPerChunk` (default 16,
  scaled by `SpeedOfTime / 60`) and `MaxMainThreadBlockTicks` now drive the
  random-tick loop instead of a fixed 1 s / 4-sample approximation.
- Anti-abuse burst monitor: `AntiAbuse` (Off/Basic), buffer size, trigger
  count/duration and ban days are mapped from `serverconfig.json`. Breaks are
  recorded per player, checked every second, and a burst inside the window
  adds a timed ban and disconnects the player (gamemode/controlserver exempt).
- `/wgen pos structures`: reports every generated structure whose bounding
  box contains the caller, matching the vanilla message.
- `/wgen structures list [index]`: metadata comes from the lazily initialized
  worldgen worker (`StructureGen`), matching the vanilla two-line listing and
  per-structure schematic-file listing. Structure spawning and `testvillage`
  still need an adapter that pastes schematics into live chunks.
- Custom roles: `serverconfig.json` `Roles` entries are imported into a
  process-wide registry (code, name, privilege level, privileges, default game
  mode, auto-grant, claim limits, colour). Imported codes resolve through
  `privileges_for_role`, appear in `/role list`, and `DefaultRoleCode` resolves
  to the imported code instead of being remapped to a built-in.
- Spawn-cap scaling: `SpawnCapPlayerScaling` from `serverconfig.json` feeds
  both the entity spawner and the mob-manager exact-cap check (default 0.5).
- Eidolon durability and attacks: nearby-survival-player damage scaling,
  thrown-boulder immunity, zero knockback and per-hurt-player drop
  duplication follow `EntityEidolon`. `eidolonmeleeattack` is a 6-block
  cleave with half knockback; `eidolonslam` spawns locusts below half health,
  throws a boulder volley (zero-velocity falling projectiles), damages
  grounded creatures within 9 blocks and drops boulders on nearby players.
  The dormant "inactive" start state still needs the boss behaviour; screen
  shake has no packet yet.
- Erel flight: `EntityErel` now runs the vanilla AI with all seven flight
  tasks ported (`flywander`, `flyleave`, `flycircle`, `flycircleifentity`,
  `flycircletarget`, `flyswoopattack`, `flydiveattack`,
  `firefeathersattack`). Flying agents no longer apply gravity, so
  `Controls.WalkVector` drives `PModuleInAir` like vanilla. Tower boss mode,
  `annoyed`/flyleave activation and dimension switching remain. Erel damage
  now scales with nearby survival players and protects its last health point,
  and its 1024-block simulation range/always-active flag match
  `EntityErel`.
- Block audit logging: `LogBlockBreakPlace` writes vanilla-shaped
  `d.M.yyyy HH:mm:ss [Build] player placed/removed ... at x/y/z` lines to
  `Logs/server-build.log` for player breaks (including felled trees) and
  placements, with `LogFileSplitAfterLine` rotation to
  `server-build-N.log`. Chisel voxel edits are not written yet.
- Save repair/analyze mode: an opt-in startup scan validates every
  `chunk`/`mapchunk`/`mapregion` row with the loader's own decoders.
  `RepairMode`/`RegenerateCorruptChunks` delete corrupt rows so worldgen
  rebuilds them, `AnalyzeMode` only logs, and a corrupt row without either
  aborts startup with the vanilla message. `CorruptionProtection` enables
  SQLite cell-size checks on the save connections.
- Resource guards from `ServerSystemMonitor`: startup disk-space check,
  60 s RSS warning at 90% and soft-stop above `DieAboveMemoryUsageMb`, and
  soft-stop above `DieAboveErrorCount` using a tracing error-count layer.
- Added a GitHub Actions workflow that builds and tests the workspace.
- All workspace tests pass. Remaining known gaps are unchanged: vanilla
  `/npc` needs `EntityAnimalBot` assets that are not in this server's entity
  catalog, debug-only `/wgen` bitmap/structure tools are not implemented, and
  the runtime-partial systems (dynamic relighting, scripted boss phases,
  save repair, 1k-player validation) are untouched.


## Parity closeout: repair, audit log, roles and structure listing (2026-12-04)

- Vanilla save repair: `RepairMode`, `AnalyzeMode`, `RegenerateCorruptChunks`
  and `CorruptionProtection` are mapped. The opt-in startup scan uses the
  loader's decoders for `chunk`, `mapchunk` and `mapregion`; repair deletes
  corrupt rows for worldgen, analyze only logs, and SQLite `cell_size_check`
  is enabled on the save connections.
- Block audit log: `LogBlockBreakPlace` writes vanilla-shaped `[Build]` lines
  to `Logs/server-build.log` for player breaks (including felled trees) and
  placements; `LogFileSplitAfterLine` rotates to `server-build-N.log`.
- Custom roles: `serverconfig.json` `Roles` are imported into a process-wide
  registry and drive privilege checks, `/role` listing and `DefaultRoleCode`.
- `/wgen structures list [index]` is served from the lazily initialized
  worldgen worker and matches the vanilla listing shape. Structure spawning
  still needs a live schematic-paste adapter.
- `SpawnCapPlayerScaling` drives both spawner caps; `EntityEidolon` ignores
  thrown boulders, scales damage by nearby survival players, suppresses
  knockback and duplicates drops per hurt player.
- Remaining large gaps: `/npc` `EntityAnimalBot` command engine, eidolon/erel
  scripted phases, `/wgen` debug bitmaps/testvillage/spawn, dynamic
  relighting, AntiAbuse burst bans, zone actors and 1,000-player validation.

## Worldgen memory: lazy init + idle unload (2026-11-29)

- `WorldGenHandle::start` no longer constructs the native worldgen worker at
  server startup. The pass state (structure/village/story schematics, tiled
  dungeon config and region maps) is built on the first chunk/map request that
  actually needs generation. Servers that stay inside an already-saved
  official region therefore keep the plain save-reader footprint.
- After `VS_WORLDGEN_IDLE_SECS` seconds without a request (default `300`,
  `0` disables) the worker drops its schematic caches and calls
  `malloc_trim(0)`. Generated chunks and map regions are persisted before the
  request returns, so unloading cannot lose already-generated terrain.
- The glibc allocator is capped at two arenas at startup and trimmed after
  idle unload, preventing per-thread retained heap segments from inflating RSS
  after generation/save bursts.
- Measured on the live `world/world.vcdbs`: idle `rss` dropped from
  **2.75–4.1 GiB** to **414 MiB**; a forced initialization + 3 s idle unload
  returned the debug process to **~375 MiB**. The lazy worker re-initializes
  transparently on the next missing-chunk request.
  `vs-server`: **547/547 tests pass, 3 ignored diagnostics**;
  `vs-worldgen`: **38/38**; `vs-treeattr`: **7/7**.

## Inventory interaction 1:1 (2026-11-29)

- Fixed both reported stack-loss bugs:
  - Shift-clicking when every destination is full now restores the complete
    source stack. Character/equipment slots are never shift-click targets
    (`InventoryCharacter.GetBestSuitedSlot` returns none), so non-wearables
    can no longer be stranded in an armor slot.
  - Pressing a hotbar number over a hovered inventory slot now swaps the two
    exact slots (`TryFlipItems`/`TryFlipWith`) even across inventories. The
    previous code moved the hovered stack to the first free destination and
    discarded the hotbar's previous stack.
- Ported `EnumItemStorageFlags` slot rules: survival slots (189), backpack
  equipment (2, max stack 1), bag contents use the bag's `backpack.storageFlags`,
  character slots require the matching `clothesCategory`, and the offhand/skill
  slots require `Offhand`/`Skill`. Empty held bags gain `General|Backpack`
  exactly like `CollectibleObject.GetStorageFlags`; filled bags only fit bag
  equipment. Chests reject filled backpacks but accept empty ones.
- Shift-click now follows `PlayerInventoryManager.TryTransferAway`:
  best-suited-slot weights, mergeable stacks before empty slots, existing
  hotbar/backpack merge priority, backpack equipment priority for bags, the
  offhand as a 0.4 last resort, and opened containers (weighted above player
  inventories) before the hotbar/backpack. Leftovers are returned to the
  source on every path.
- Player slot activation now mirrors `ItemSlot.ActivateSlot` for left, right,
  middle and wheel clicks: whole/half take, single-item placement, cursor
  merging, exact flips, wheel direction (`Wheel = 13`), and no survival middle
  click. `SelectedHotbarSlot` only changes the active slot and never writes the
  client's copy of the item stack back into the inventory.
- Per-player loot containers no longer write unclaimed/loot leftovers onto the
  mouse cursor (which duplicated items and overwrote the held stack); unclaimed
  quota stays available. `CreateItemstack` is creative-only, matching vanilla.
- Open container positions are tracked per client for shift transfers and
  cleared on disconnect. Disconnecting while holding a cursor stack now runs
  the vanilla `secureMouseSlotContents` path: transfer to the player inventory,
  then drop the remainder.
- Added regressions for full-destination shift clicks, cross-inventory hotbar
  flips (including bag contents), storage flags, right/left/wheel activation,
  open-chest shift transfer, chest backpack rules and per-player mouse safety.
  `vs-server`: **547/547 tests pass, 3 ignored diagnostics**;
  `vs-worldgen`: **38/38**; `vs-treeattr`: **7/7**.

## Temporal stability rate fix (2026-11-29)

- `advance_stability` used `velocity += (target - velocity) * blend`, making
  the change velocity approach the local-stability target and draining full
  stability in as little as ~40 seconds in an unstable area (~4 minutes on a
  typical low-noise mountain surface).
- Vanilla uses `velocity = (target - velocity) * deltaTime` on every entity
  tick, so the velocity stays near `deltaTime * target` and the drain is
  ~`target / 800` per second (about 13 minutes from full at target -1).
  The server now replays 30 vanilla sub-ticks per one-second survival tick
  and scales them by the actual elapsed time.
- Added `temporal_stability_drains_at_the_vanilla_rate` and corrected the old
  test that encoded the fast rate.
- Resend the authoritative `temporalStability` watched attribute every
  survival tick (even when unchanged) so the client's local simulation cannot
  leave the HUD disagreeing with the server. Rift lists are also resent when a
  player crosses a 32-block chunk boundary, matching vanilla's
  `OnServerTick100ms`, so the client's `stabilityOffset` tracks the server.
- Added a sample test comparing `local_stability` with the shipped 1.22.7
  `SimplexNoise`/formula values.
  `vs-server`: **532/532 tests pass, 3 ignored diagnostics**;
  `vs-worldgen`: **38/38**; `vs-treeattr`: **7/7**.

## Prospecting pick 1:1 (2026-11-28)

- Added `prospecting.rs`: density readings from the saved ore maps and the
  ported disc/child deposit `GetPropickReading`/`GetYMinMax`/`GetAbsAvgQuantity`
  math, the exact three-sample spread rule, node search over the configured
  `propickNodeSearchRadius`, ore/stone drop suppression and the vanilla chat
  output with handbook page links and ‰ values.
- Registers the `oremap` custom channel (id 26) for `ProspectingMetaData`
  (join) and `DeleteReadingPacket` (map delete) and serves the `ores` map layer
  through the existing `worldmap` channel on view changes.
- Persists readings in the native `oreMapMarkers-<uid>` StoreData key as a
  ProtoBuf.NET `List<PropickReading>`; the one-reading and list encodings plus
  the metadata/delete packets are asserted byte-for-byte against the shipped
  1.22.7 assembly. Added `propickNodeSearchRadius` config mapping.
- Fixed the client crash from prospecting chat: Cito reads `ChatLine.Groupid`
  with `ReadUInt32`, so negative info/damage-log groups must be encoded as
  5-byte uint32 varints. The protocol field is now `uint32` (verified by
  decoding the exact bytes with the shipped `Packet_ChatLineSerializer`).
- Fixed generated-chunk block-entity ids: worldgen trees are in ServerAssets
  ids but `generated_chunk_save_bytes` wrote them unchanged, so later loads
  remapped them again (e.g. a polished-rock microblock became a frostable
  crop, tripping the client microblock tesselator). Generated trees are now
  converted to save ids; existing generated chunks were repaired in place
  (backup at `world/world.vcdbs.bak-before-entity-repair`).
  `vs-server`: **530/530 tests pass, 3 ignored diagnostics**;
  `vs-worldgen`: **38/38**; `vs-treeattr`: **7/7**.

## Waypoints 1:1 (2026-11-28)

- Writes the vanilla `playerMapMarkers_v2` StoreData entry with the exact
  ProtoBuf.NET root-list layout (verified byte-for-byte against the real
  assembly) and migrates the legacy `playerMapMarkers` JSON on load.
- Implements `/waypoint deathwp|add|addp|addat|addati|modify|remove|list`
  with the vanilla color parser (hex plus the full .NET known-color table),
  map-relative/absolute/relative coordinates, player selectors, own-waypoint
  indices and group-shared visibility. `/tpwp` teleports by title prefix.
- Serves the `worldmap` custom channel (id 28) `MapLayerUpdate` message for
  the `waypoints` layer on join, map open, view changes, command changes and
  death. The nested `MapLayerData` field order matches ProtoBuf.NET
  (`Data`=1, `ForMapLayer`=2).
- Automatic death markers use the vanilla grey `gravestone` pin titled
  "You died here", remove the previous death marker and persist the
  per-player `deathWaypointing` moddata entry in `playerdata` field 15.
- Added `allowMap`/`allowDeathwaypointing` world-config mapping.
  `vs-server`: **494/494 tests pass, 3 ignored diagnostics**;
  `vs-worldgen`: **38/38**; `vs-treeattr`: **7/7**.

## Crafting and survival 1:1 audit (2026-11-27)

- Armor now uses the vanilla `ModSystemWearableStats.handleDamaged` path: one
  random armor slot per physical hit, per-tier flat/relative protection losses,
  `highDamageTierResistant`, `armorDurabilityLoss`, shield-before-armor order,
  and melee/projectile damage tiers. Clothing warmth uses the vanilla
  `condition * 2 * maxWarmth` formula and loses `hours/1296` condition while
  moving; looted clothing gets its initial condition roll on equip.
- Wearable `statModifiers` are blended into class stats (`walkspeed`,
  `hungerrate`, `healingeffectivness`, ranged accuracy/speed, `canEat`),
  published in the watched `stats` tree, and refreshed after equipment and
  inventory changes. Right-clicking a wearable flips it into its
  `clothesCategory` slot; shift bypasses the equip.
- Health regeneration is the exact saturation-proportional
  `ApplyRegenAndHunger` formula (75 saturation per HP). Hunger now uses the
  vanilla sprint surcharge, three-second idle quarter rate, cold `resistcold`
  modifier, six-second starvation ticks and calendar-speed scaling;
  intoxication/psychedelic detox at 0.005/s. Body temperature gained wind
  chill, rain-map exposure, the sprint counter, exact frostbite cadence and
  vanilla `freezingEffectStrength`; creative/spectator reset to 37 C.
- `HealingItem` now applies health over `ticks`/`effectdurationsec` with the
  vanilla `damageovertime-activeeffects`/`futureHealth` attributes, revives
  dead players with the vanilla entity packet, and scales application time by
  `healingeffectivness`. Plain-food health uses
  `eatHealthEffectDurationSec`/`eatHealthEffectTicks`; meals stay instant.
- Bow shots use bow damage + arrow damage, arrow break chance, bow durability
  and the bow/arrow damage tier. Sling shots wear the sling; thrown spears
  remain consumed/recoverable projectiles with their damage tier.
- Clayforming completion now creates the vanilla ground-storage pile layout
  (single-center/quadrant/half/stacking), places single block outputs, and
  only falls back to inventory/drops for other outputs.
- Quenchable iron/steel tool heads now track the vanilla metalworking state,
  quench/temper timestamps and iterations, apply `powervalue`/`durationbonus`
  attack, mining-speed and max-durability buffs, and shatter from the 20 ms
  liquid quench roll. Buffs now affect melee attack power, mining speed,
  durability and tool wear.
- Added `deathPunishment` (`drop`/`keep`) world-config mapping and regression
  tests for regeneration, detox, delayed food health, wearable equip, armor
  rolls, bow damage and quench/temper state. `vs-server`: **487/487 tests
  pass, 3 ignored diagnostics**; `vs-worldgen`: **38/38**;
  `vs-treeattr`: **7/7**.

## Official-save persistence and tool-gated drops (2026-11-26)

- Grass now follows vanilla `BlockDrop.Tool`: bare hands leave tallgrass
  intact, a knife or scythe produces drygrass, and a knife turns the block
  into `tallgrass-eaten-*` through `BlockBehaviorCuttableTallGrass`. The
  asset encoder's `99` sentinel means "no tool requirement"; protobuf's
  omitted `0` means `EnumTool.Knife`.
- `world.json`, `entities.json` and `snow.bin` are no longer written. Terrain,
  entities, block entities and player rows remain in their vanilla `.vcdbs`
  tables. Weather is written to each mapregion's `weatherState` moddata,
  snow/rain to the native mapchunk fields, and rifts/riftweather/storms to
  `SaveGame.StoreData`. Server-only runtime snapshots use
  `vsWorldState`/`vsEntityState` StoreData; the old `vsserver` table is read
  once and dropped. Doors, trapdoors and axle covers are also written as
  vanilla block entities; stations, farmland, pumpkin vines and trapdoors are
  adopted back from native chunk block entities when their chunks stream.
  Non-official development worlds use `vsstate.db`.
- The old JSON file writers are gone, including the test-only standalone
  entity writer. Legacy `world.json`/`entities.json`/`snow.bin` readers remain
  only for one-time migration. Runtime snapshots are CBOR (`VSS2` prefix),
  with automatic decoding of previous JSON-in-snapshot values.
- Thrown stones and sling stones are destroyed on impact instead of spawning a
  stone item; spears and other recoverable projectiles still drop.
- Charcoal pits now use the vanilla three-second firestarter window (server
  deadline 2.8s) instead of the four-second pit-kiln deadline, so the client
  release packet arrives after ignition. Lit state is sent immediately and
  regression tests cover the block-entity update, sealing, hole reset,
  conversion and layered drops.
- Verified bidirectional compatibility with the real 1.22.7 server
  (`~/.dotnet/dotnet extracted/VintagestoryServer.dll`): vanilla loads the Rust
  save, saves it, Rust reloads that save, and vanilla loads the second save
  again. The round trip exposed a short vanilla snow-snapshot map; decoding now
  zero-fills any missing 2x2x2 entries instead of panicking.
- Added native/runtime round-trip tests; `vs-server`: **479/479 tests pass, 3
  ignored diagnostics**; `vs-worldgen`: **38/38**; `vs-treeattr`: **7/7**.

## Vanilla creature AI, physics and spawning (2026-11-25)

- Non-boss creatures (446 entity types) now run ports of the 1.22.7
  `AiTaskManager`, 30 AI task types, `AStar`/`WaypointsTraverser`,
  `EntityBehaviorControlledPhysics` with its physics modules, emotion states,
  repulse agents, float-up-when-stuck and timed despawn, at the vanilla
  33.3 ms frame rate (`crates/vs-server/src/ai/`, `mobs/vanilla.rs`).
- `ServerSystemEntitySpawner` replaces the custom natural spawner.
- Fixed a self-deadlock in `BlockLightMap::block_light_at` (read guard held
  through the `else` branch that takes the write lock).
- Ported `GameCalendar.GetDayLightStrength`; burning hearths and hot molds
  now affect A* traversal costs.
- Async path searches run on an `ai-pathfinding` thread, the spawner on an
  `entity-spawner` thread, and light-map region builds are prefetched in the
  background; a per-tick block memo speeds up A*. Release build on a 401-mob
  save: ~7 ms per 33 ms frame.
- Sunlight from saved chunk light layers, the saved worldgen terrain
  heightmap for spawning, and shape-driven one-shot animation timing.
- Open: relighting after block edits, villager/trader and boss AI on the
  same engine.

## Full mechanical network state (2026-11-24)

- Mechanical networks are now persistent objects with sequential IDs. Node
  speed, angle, available torque and resistance carry across block additions,
  removals, component splits/merges, clutch toggles and chunk unloading.
- Discovery ports vanilla `MechPowerPath`/`GetMechPowerExits` behaviour for
  spur gears, angled gears and large gears, including 5.5 gearing, side-gear
  loops and directed components that need more than one network per physical
  component.
- The manager runs the vanilla 20 ms clock: angle each tick, `updateNetwork`
  every fifth tick, network broadcast every fortieth tick, overheat/smoke every
  tenth tick.
- Overheat accumulates with the vanilla `(nodeSpeed - 2.5) / 10` formula above
  5.5 and emits the vanilla smoke `SimpleParticleProperties` payload above 4.5.
- Block entities now receive the authoritative `networkid`,
  `turnDirFromFacing` propagation direction and geared ratio `g`, and changed
  nodes are re-sent to nearby clients after topology edits.
- Waterwheel flow caches the vanilla `CheckWater` sample on its one-second
  timer, applies rapidwater push vectors and converts rapid water at the exit
  back to normal water.
- Creative rotor right-click changes the vanilla `p`/`s` power and speed
  settings (Shift = speed, Ctrl = decrease) with persistence and BE sync.
- Consumer classification now includes `BlockMPConsumer` axle arms,
  `BlockQuern` up/down connectors and `BlockGrindingWheel` side connectors.
- Loaded-chunk tracking is incremental per player, so the 20 ms/100 ms
  mechanical loops do not rebuild a 600k-key chunk union for large player
  counts.
- Mechanical placement now picks the vanilla neighbour-derived variant for
  rotors, waterwheels, creative rotors, axles, transmissions, toggles, brakes,
  pulverizers, spur gears, angled gears and clutches instead of the generic
  clicked-face/yaw variant.
- Large gears now build the vanilla 3x3 `mpmultiblockwood` footprint, convert
  orthogonal angled gears to `xx` cage gears, route fake-cell breaks to the
  center, restore peg gears/fake cells on removal, and send `MPMultiblock`
  principal block entities. Gears placed on fake cells use the outward-axle
  cage orientation.
- Windmill sail types now resolve from `sailStack`/`codeByType` (wood `sail`,
  metal `sail-large-oak`), and the vanilla one-second obstruction check drops
  the sail stack and clears all sails.
- Waterwheels now use the vanilla seven-stage `RightClickConstructable`
  construction flow: new placements start at stage 0, consume hotbar materials
  (or skip with creative+Ctrl), store wood/metal wildcards, expose
  `currentStage`/`wildcards` in the block entity, produce no power until the
  launch stage and drop 0.8-ratio construction materials when broken.
- Shelf and display-case food transitions now use per-type vanilla rates:
  Ripen uses the room/climate/sunlight `GetPerishRate` formula (cooling walls,
  skylight proportion, small-room soil weighting), Dry/Melt uses 2 in enclosed
  rooms or 0.5 outside, and Perish stays 1.
- Snow-layer and lake/glacier-ice random melt ticks now use the vanilla
  temperature/rainfall probability formulas; `snowblock` no longer melts from
  random ticks.
- Room heat-retention now applies the vanilla `GetRetention` overrides for
  farmland, glass panes, open/closed doors, airtight trapdoors and chiseled
  microblocks, in addition to the material defaults.
- Fixed ground items sinking when dropped inside a water cell that also holds
  a solid plant/reed block: item buoyancy now reads the fluid layer directly
  (matching `BlockLayersAccess.Fluid`) instead of the most-solid block. Cattail
  tops/roots now float when harvested in water.
- Modern trapdoors now store attached face, rotation and open/closed state,
  send the vanilla `attachedFace`/`rotDeg`/`opened` block entity, toggle on
  right-click, persist in `world.json`, drive collision hitboxes, import
  official-save state and feed room heat retention.
- `vs-server`: **396/396 tests pass, 1 ignored diagnostic**.

- Two-part anvil assembly now accepts borax and matching hot top halves,
  welds after twelve hammer strikes, emits the vanilla part block entity and
  persists/welds into a tiered anvil. Bloomery smelting now handles ore/fuel
  insertion, chimney placement, ignition, ten-hour burn and 900 C blooms.
  Quarter-log placement and schematic log/roof variant rotation now follow
  the vanilla class rules.
- Closest remaining large gaps: per-player loot containers, official-save
  reinforcement moddata import, full weather, and natural-spawn seasonal
  rules.
- Blue cheese now replaces cheddar when raw cheese ripens in a room with an
  exit and sunlight below 2.
- `InventoryPerPlayer` loot containers now use per-player remaining counts,
  reject insertion, render the vanilla tree fields and persist usage. Direct
  crates take one item (Ctrl: full stack) and merge matching slots.
- Official-save chunk `reinforcements` moddata is decoded with the vanilla
  protobuf-net dictionary layout and imported once per chunk.
- Region weather now simulates vanilla weather patterns, wind patterns and
  weather events with the exact `LCGRandom`, sends the weather channel state
  packets to clients, drives windmills, wetness and snow, and supports the
  full `/weather` control surface.
- Coverable axles now store a `wallStack`, render/send the vanilla generic
  block entity, use full-cube collision and room retention, and drop the cover.
- Region weather state now persists in `entities.json` (pattern indices,
  transition blend, wind/event state and LCG seeds) and is restored on boot.
- Player position snapshots now share the vanilla UDP `BulkEntityPosition`
  batch with non-player entities. The client applies bulk entries through the
  same `HandleSinglePacket` path, and this removed one datagram/syscall per
  visible player per tick. At 256 clients this cut server CPU from ~4.3 to
  ~2.6 cores and visibility workers from ~3.5 to ~1.5 cores. A 1000-client
  runs then joined all 1000 clients at 5.9-6.5 cores / 5.4-5.5 GB RSS; UDP
  handshake completion varied from 653 to 899 because the single vs-load
  process saturates on the server's 256-visible-player UDP stream, so the
  1k/256 comparison is still not marked valid. Larger UDP socket buffers were
  added for join bursts.
- Offhand tongs now lose durability when the player collects a hot anvil,
  forge or ground-storage item, matching `ModSystemSubTongsDurability`.
- Held hot items now quench in non-lava liquids on the vanilla 20 ms clock,
  cooling at 200 C/s toward the liquid temperature; ground items cool while
  submerged in the same fluids.
- Calendar climate now follows vanilla `ModTemperature` and the weather
  precipitation noise exactly (latitude, seasons, day/night, yearly/daily
  noises, padded climate-map lerp). Snow melt, crops, body temperature,
  wetness and shelf ripening use it.
- Seasonal snow accumulation is now the vanilla hourly snapshot system:
  per-region 2x2x2 snow deltas, per-chunk 1024-column accumulators, vanilla
  cover variants/depth jitter and a persisted `world/snow.bin`.
- Runtime block edits now maintain the vanilla rain-height map
  (`UpdateRainHeightMap`), persist the overrides and reset/seed the matching
  snow-accumulation columns.
- Players now ignite in lava, extinguish in non-lava liquids or after 12
  seconds, take 0.5 fire damage per second and sync the `onFire` watched
  attribute to the client.
- Player groups and group chat are implemented (`/group`, `/groupinvite`),
  persisted in the `.vcdbs` server state, and sent through the vanilla
  `PlayerGroups`/`PlayerGroup` packets. Land claims now support group access
  grants and group permissions in the save/map packet.
- Writable `.vcdbs` `playerdata` rows are now canonical for all player state;
  the `.vcdbs` server state holds world edits/admin metadata. The live 6k-player save
  shrank from ~43 MB to ~2.7 MB and a restart re-imported all 6,006 players,
  inventories, spawns, characters and survivals from the vanilla save.
- Fixed seed/hoe/fertilizer interactions: `ItemPlantableSeed` uses
  `StartHeldItemUse`, so farming is now handled in the held-item path (and
  persists the crop/seed consumption). Fixed firestarter precedence against
  the item's GroundStorable behavior so an ignitable torch/firepit cannot turn
  into a placed firestarter pile. Exact vanilla temporal-stability noise
  replaces the previous value-noise approximation that drained stability for
  no visible reason, and the drain/regain rates now match the vanilla
  `velocity / 200` / `velocity / 800` per-tick formula.
- Temporal storms now follow the vanilla persisted
  `TemporalStormRunTimeData`: saved moddata is decoded, the two-second
  schedule starts/ends storms and reschedules with the vanilla frequency and
  strength distributions, the runtime blob is written back on save, sent to
  clients on channel 38 and announced with the vanilla chat notices. This
  removes the periodic approximation that could drain stability without any
  visible storm.
- Support beams are implemented through the vanilla `beamplacer` channel:
  begin/complete placement, 4/16 grid snapping, Shift angle snapping, 20-block
  cap, item consumption, chiseled-block tree merge, per-segment breaking and
  drops, `.vcdbs` persistence with block-id remapping, chunk
  streaming and `GetStableMostBeam` cave-in stabilization.
- Cave-in falling blocks now apply `18 * |motionY| * impactDamageMul` crush
  damage to players and mobs in the landing block and replace `Replaceable`
  plants/snow instead of only air.
- Unstable-rock cave-ins are now ported from `BlockBehaviorUnstableRock`:
  neighbour shuffling, vertical/horizontal support search, instability and
  `collapseChance` rolls, nearest-unstable-block flood fill, staged 200 ms
  Y-layer collapse, existing falling-block guard and recursive re-checks.
  `caveIns`/`VS_CAVE_INS` gates the behavior. Support-beam block entities,
  sideways scatter and hop/drop landing paths remain.
- Fall damage now ports `EntityBehaviorHealth.OnFallToGround`: 3.5-block
  threshold, fall-distance/motion-loss formula and fallDamageFactor. Fast
  falls are no longer mistaken for teleports because teleports are detected
  from the position version.
- Fixed an endless-storm bug: active storms only ended inside the
  `nextStormTotalDays <= now` branch, so a storm whose end day had passed
  while the next storm was already scheduled stayed active forever. The
  active-storm end check now runs independently.
- Creative/spectator clients now receive inactive temporal-storm payloads and
  no storm notices/mobs, so an active storm cannot drain or visually affect
  them.
- Fixed game-mode checks that treated survival (1) as creative: creative is
  enum 2. Rifts, support beams, elevators, covers and construction stations
  now use the correct mode. Creative/spectator players are held at 100%
  stability every 250 ms and receive empty rift lists so the client cannot
  render or drain rifts locally.
- Temporal rifts are implemented from the vanilla `riftweather.json`
  patterns: 2 s activity selection/broadcast, 3 s spawn/despawn ticks,
  per-player caps, terrain/block-light/liquid checks, `rifts`/`riftWeather`
  packets, nearby-rift stability drain, persistence and `/dweather [reset]`.
- Cave-in blocks now use the vanilla side-scatter direction shuffle,
  opposite-direction guard and hop retry; shielding now logs absorbed damage
  and handles the vertical attack-angle arc.
- Editable books now save/sign text and title through channel 22, and signed
  books transcribe onto parchment with author/transcriber attributes.
- In-world boat construction is implemented: roller site validation,
  five-roller placement, vanilla stage ingredients/wildcards, hotbar
  consumption, Shift deconstruction, launch boat spawn and stage persistence.
- Elevators now move between registered control heights with the vanilla
  speed ramp and staged `meta-collider` floors, mount two players through
  seatdata, switch stops with the Up/Down levers and persist control block
  bindings through the writable save. `/dev elevator sen|sbn|list` configures
  networks. Gear/latch animations and rope visuals remain.
- Healing items (`HealingItem` bandages/poultices) now run their vanilla
  application time, healing/poison amount, item consumption, applied sound
  and Ctrl-target player/mob healing.
- Shields now send the vanilla `shieldBlockL/R` entity animation and the
  type-resolved light/heavy shield block sound.
- Shields now apply vanilla passive/active protection: 60-degree front arc,
  per-item `protectionChance`, type-resolved absorption, offhand/active-hand
  slots and shield durability. Boat mounts also require the player to be
  within six blocks.
- Native worldgen now invalidates the official reader's cached map region,
  region generation and climate map after writing a new `mapregion` row. A
  miss cached before generation no longer pins a region to the fallback
  climate sampler for the rest of the session; generated-region snow and
  temperature now use the real climate map.
- Boats now support the vanilla seat interaction: right-click seats the player
  in the controllable seat (sailed boat right seat, raft front seat), sends
  `mountedOn` on the player and `seatdata` on the boat, sneak dismounts, a
  second right-click cycles the sail, and the server drives forward/back,
  turning, water drag and collision from the rider's movement keys.
- Temporal storms now spawn their vanilla mob waves: `trySpawnMobs` and
  `trySpawnForPlayer` are ported with the storm group weights, per-group
  population caps, variant/rare rolls, surface placement, rare double-headed
  drifter/deepsplit shiver, daylight-flee immunity and storm-end despawn. A
  new `/tempstorm [now]` admin command starts or reports a storm. Live test:
  a heavy storm spawned 77 mobs around a joined client, including
  `drifter-double-headed` and `shiver-deepsplit`.
- `CanSpawnNearby` now uses the player's real temporal stability instead of a
  constant 1.0.
- Chisel tool modes 4/5/6 are now handled: rotate (which was previously
  unreachable because the mode was clamped to 3), flip across the axis
  orthogonal to the player's facing, and rename through packet 1002 with the
  name persisted in the block entity. Snow-cover `snowcuboids` are preserved
  and transformed with the solid shape so chisel edits no longer erase them.
- Worldgen microblocks now drop unused material entries after
  `meta-blocklayer` cuboids are replaced/removed. The vanilla 1.22.7 client
  builds a `VoxelMaterial` for every entry and can throw
  `MeshData.AddColorMapIndex` while tesselating ruin microblocks
  (upstream #5156/#5172); compacting the array prevents that crash without
  changing the visible shape. The same compaction is applied when reading
  existing saved chunks.
- Join positions are imported from `playerdata` on boot, and a successful
  vanilla writer immediately disables the JSON player fallback so a legacy
  45 MB `world.json` is rewritten without player rows on the next save.
- `/save` and every shutdown path flush the canonical vanilla playerdata
  before writing `world.json`.
- Discard the client-side `GroundStorable` prediction when a firestarter
  ignites a block; the client no longer keeps a ghost firestarter pile on the
  torch.
- `vs-server`: **472/472 tests pass, 3 ignored diagnostics**; `vs-worldgen`:
  **38/38 tests pass**; `vs-treeattr`: **7/7 tests pass**.
- Benchmarks recorded under `benchmark-results/20261125-004026` (256 clients,
  both servers) and `benchmark-results/20261125-004409` (1000-client Rust
  run). The 256-client comparison is marked invalid by the harness because
  only 173/256 Rust clients and 181/256 vanilla clients completed UDP; both
  servers did join all 256. The 1000-client run reached 679 joined clients at
  9 cores / 4.7 GB RSS before the 90 s window ended, so 1k/256 is not yet a
  passing production target. The default pristine-save copy needs the 31
  missing spawn columns generated before bots can join; use
  `--save world/world.vcdbs` for current normalized runs.

## Server-side mining formula (2026-11-23)

- Break completion now tracks the first `BlockDamage` packet per player and
  block and compares elapsed time against the vanilla
  `Block.Resistance / mining speed` formula.
- Mining speed uses the active tool's `miningmaterial`/`miningmaterialspeed`
  table and block material; tools without a matching material use the vanilla
  fallback speed of 1.
- A 0.25 s round-trip tolerance and 5 s stale-start cutoff avoid rejecting
  valid official-client breaks; clearly-too-fast completions are rejected and
  the block is resent.
- Added a regression: copper pickaxe on granite is 2.0 s, bare hand 5.12 s.
- `vs-server`: **380/380 tests pass, 1 ignored diagnostic**.

## Block reinforcement and locks (2026-11-23)

- Added persistent reinforcement state per block: strength, owner, lock flag,
  padlock item code and group fields.
- Reinforced blocks absorb one strength per break attempt and stay in place;
  the `denybreakreinforced` privilege skips consumption but still prevents the
  break.
- Plumb-and-square right-click consumes the first reinforcement-strength
  material in the inventory and sets the block's reinforcement strength;
  left-click removes it and returns the stored padlock item.
- Padlocks can lock owned reinforced blocks; locked containers/tool racks/
  display cases/shelves reject use by non-owners and their GUI slot packets.
- Placing a block clears reinforcement at the target position.
- Reinforcement is persisted in `world.json`; official-save chunk
  `reinforcements` moddata is not imported yet.
- `vs-server`: **379/379 tests pass, 1 ignored diagnostic**.

## Propagated block-light map (2026-11-23)

- Added `light.rs`, a server-side 0..31 block-light map with vanilla
  six-neighbour propagation (`level - 1 - absorption`), `LightHsv` emitters,
  solid/fluid absorption, and a 3x3x3 chunk region build around each query.
- The map caches per-chunk brightness, consumes `World` edit dirty chunks and
  invalidates the affected neighbourhood. Mob spawn/despawn and AI light-level
  conditions now use the propagated value when available, with the old local
  emitter scan as a flat/replay fallback.
- Added a pure falloff regression: a torch (`LightHsv` value 14) produces
  13/2/1/0 at distances 1/12/13/14.
- `vs-server`: **378/378 tests pass, 1 ignored diagnostic**.

## Mechanical network animation packets (2026-11-23)

- Mechanical nodes now keep stable network IDs, geared ratios and facing
  directions across a tick.
- `vsmechnetwork` channel 23 now sends `MechNetworkPacket` every 800 ms with
  angle, speed, direction, network torque/resistance and available torque, and
  `NetworkRemovedPacket` when a network disappears.
- Mechanical block entities are streamed with `networkid`, `turnDirFromFacing`
  and `g` keys, including station-backed brakes/windmills/pulverizers.
- Client `MechClientRequestPacket` messages are handled and return the
  requested network's block entities.
- `vs-server`: **377/377 tests pass, 1 ignored diagnostic**.

## Container type-specific inventories (2026-11-23)

- Chest slot counts now come from the placed stack's `type` attribute and the
  block's `quantitySlots` map (`normal-generic` 16, `golden`/`owl` 4,
  `collapsed1..4` 8 with `retrieveOnly`).
- Crate types now use their per-type `properties` (`wood-aged` 16,
  `wood-oak/maple/...` 20, `wood-ebony/purpleheart` 25) and use the in-world
  direct container path instead of a GUI.
- Container block entities emit `type` and `forBlockCode` so the client selects
  the correct shape and slot dialog; retrieve-only containers reject insertion.
- `vs-server`: **374/374 tests pass, 1 ignored diagnostic**.

## Mechanical clutch/transmission engagement (2026-11-23)

- Added `Clutch` and `Transmission` station kinds with `engaged` persistence
  and block-entity trees.
- A transmission now only bridges its two axis ends while a correctly-facing
  adjacent clutch is engaged; disengaged transmissions are removed from the
  mechanical node graph, splitting the network like vanilla
  `BEBehaviorMPTransmission.GetMechPowerExits`.
- Clutch interaction toggles its state, recomputes the adjacent transmission,
  and broadcasts both block entities.
- `vs-server`: **373/373 tests pass, 1 ignored diagnostic**.

## Chiseled/microblock runtime (2026-11-23)

- Added `microblock.rs` with the vanilla packed-cuboid format, greedy X/Y/Z
  cuboid rebuild, material table, volume/majority material helpers, voxel
  add/remove, model rotation and block-entity tree round-trip.
- Chiseled shapes are adopted lazily from official/generated block entities,
  stored per position, persisted in `world.json` only when modified, and
  written back through `tracked_block_entities`.
- Player, mob, item and projectile collision now uses the microblock's cuboid
  AABBs instead of the static full cube.
- Chiseled block placement adopts the held item's full attribute tree;
  breaking drops a chiseled item with the same shape tree.
- Block-entity packet 1010 applies server-authoritative voxel add/remove using
  the chisel `toolMode` size and validates `availMaterialQuantities`; the
  updated shape is broadcast to nearby clients.
- `vs-server`: **372/372 tests pass, 1 ignored diagnostic**.

## Block interactions and immersed-item fire (2026-11-23)

- Added dedicated tool-rack and display-case block entities. Tool racks now use
  the vanilla four-slot hit formula, accept tools/`rackable` items, put one,
  take whole stacks, drop their contents at the rack position and persist the
  nested `inventory` tree. Display cases use `SelectionBoxIndex`, accept
  `displaycaseable` items, enforce `displaycase.minHeight` against the block
  height, store one item per slot, compute the player-facing quarter-turn
  rotation, persist `haveCenterPlacement`/`rotation0..3`, and drop contents at
  the block center.
- Replaced the shelf first-empty scan with vanilla's selected
  Quadrants/Halves/SingleCenter group rules, including `shelvable: "True"`,
  BlockPie `pieSize` layouts, targeted crock sealing and one-item take.
- Fixed tool-rack/shelf/display-case block drops to spawn at the vanilla
  positions instead of teleporting stacks into the breaker's inventory.
- Ground items in lava now ignite and take 0.5 fire damage per second, dying
  after more than 4 damage; water extinguishes burning items and the 12-second
  non-lava fire timeout is applied.
- `vs-server`: **367/367 tests pass, 1 ignored diagnostic**.

## Mob jumping and vertical movement (2026-11-22)

- Mob vertical speed was reset to zero at the start of every 10 Hz
  simulation step. A jump therefore lasted exactly one step (0.52 blocks) and
  could never clear a full block, and falling did not accelerate. Mobs appeared
  to never jump or change Y level.
- Vertical velocity now persists in `MobRuntime`. Jumps use a shared
  `JUMP_VELOCITY` constant, gravity accumulates across steps while airborne,
  and landing or hitting a ceiling clears the velocity.
- Added a regression that raises a one-block plateau above the flat test world
  and requires a wolf to climb onto it. The pre-fix build peaked at
  `max_y=100.532`; the fixed build reaches and remains at `y>=100.95`.
- `vs-server`: **363/363 tests pass, 1 ignored diagnostic**.

## Mob facing and vanilla path movement (2026-11-22)

- Mob yaw used the camera/view convention (`atan2(-dx, -dz)`), which is
  opposite to Vintage Story's entity convention (`atan2(dx, dz)`, yaw 0 =
  south/+Z). Fleeing animals therefore walked away while visually facing the
  player, and every moving mob appeared to stare at the player.
- `yaw_to` now uses vanilla entity orientation. Movement derives its walk
  vector from the actual yaw (`sin(yaw)`, `cos(yaw)`) instead of the target
  vector, matching `WaypointsTraverser.OnGameTick`.
- Path following now samples the per-variant
  `pathfinder.minTurnAnglePerSec`/`maxTurnAnglePerSec` once per entity like
  `PathTraverserBase.BeginGo`, applies the vanilla
  `0.87266463 * movingSpeed` turn scaling, the `1/max(1, |yawDist|*3)` turn
  slowdown and the waypoint approach easing. Look, ranged and melee in-range
  turning use their respective vanilla task rates.
- Generated `data/entity-ai.json` now carries each entity's pathfinder turn
  settings (chicken 720-1440, bears 350-650, drifters 250-450, ...).
- `idle` and `lookaround` now default to vanilla's 2-4 second durations
  instead of 30 seconds; `lookaround` performs `AiTaskLookAround`'s one-shot
  ±22.5° body turn and broadcasts the yaw change.
- Regression tests cover vanilla cardinal yaw orientation, movement aligned
  with the final facing, and the look-around turn/duration.
- Live-verified with the synthetic client: a chicken spawned 2.5 blocks south
  of a stationary player fled to `512004.9/511983.3` with yaw `164.8°`,
  matching its actual movement direction (-Z with +X drift) instead of facing
  the player.
- `vs-server`: **362/362 tests pass, 1 ignored diagnostic**.

## Hot crafting-grid items (2026-11-22)

- Ported `InventoryCraftingGrid.OnItemSlotModified` +
  `InventoryBase.DropSlotIfHot` for the crafting grid. Any grid input above
  250°C is dropped when inserted (even with heat-resistant tongs in the
  offhand, matching vanilla's `Inventory.className == "craftinggrid"` rule):
  the player gets the `requiretongs` / "Too hot to craft!" error, 0.25 fire
  damage, the full stack is thrown out, the recipe no longer matches and the
  craft fails. Creative mode and `allowHotCrafting` items are exempt.
- Enforcement runs after every grid-changing packet path (activate, move,
  flip, create-itemstack, output click), on inventory sync and on join.
- Regressions cover the cold-head baseline crafting a pickaxe, hot-head drop
  with tongs in the offhand (no pickaxe, grid stick remains), and the
  inventory-sync path applying damage and spawning the dropped stack.
- `vs-server`: **359/359 tests pass, 1 ignored diagnostic**.

## Vanilla teleport coordinate semantics and out-of-world guard (2026-11-22)

- `/tp`, `/tppos` and `/setblock` treated unprefixed coordinates as absolute.
  Vintage Story's `PopFlexiblePos` treats them as offsets from the map middle,
  `~x` as relative to the caller and `=x` as absolute. `/tp 499 113 -316` now
  resolves to `512499/113/511684` as it does in vanilla, instead of
  teleporting outside the world to `499/113/-316`.
- `/tp <source> <x> <y> <z>` is now parsed like vanilla (the first argument is
  a player name, the next three are the position).
- Teleport and `/setblock` coordinates outside `0..map_size` are rejected with
  an explanatory error rather than starting worldgen for negative regions.
- `Map2D::get_unpadded_int` / `get_unpadded_color_lerped` clamp out-of-world
  samples instead of wrapping negative coordinates through `usize`; this
  removes the `blocklayers.rs` index-out-of-bounds panic when negative region
  chunks are requested.
- Repaired `EliMaidStan`'s saved join position from the invalid
  `499/-93.4/-316` to `512499/113/511684` (the vanilla map-relative result).
- `vs-server`: **357/357 tests pass, 1 ignored diagnostic**;
  `vs-worldgen`: **35/35**.

## Negative-coordinate map packet fix (2026-11-22)

- Travelling into a negative map region crashed the official client with
  `Got larger VarInt than 32 bit unsigned` while decoding
  `Packet_MapRegion`. `prost` encodes negative `int32` as a 10-byte
  sign-extended varint; Vintage Story's `ProtocolParser.WriteUInt32` writes the
  low 32 bits in at most five bytes and its `ReadUInt32` rejects anything
  larger.
- Added vanilla-compatible encoders for the packets carrying signed
  coordinates: `MapRegion` (including `IntMap.Data`), `ServerMapChunk`,
  `ServerChunk`/`ServerChunks`, `UnloadMapRegion`, `UnloadServerChunk`,
  `BlockEntities`, `BlockEntityMessage`, `BlockDamage`, `ServerSound`,
  `SetBlock`, `SetDecors` and `RemoveBlockLight`. This covers negative
  region/chunk coordinates, light/decors arrays and block-entity positions.
- Added regressions for negative region/chunk coordinates, negative
  `IntMap.Data`, negative block-entity positions, and negative unload arrays.
- `vs-server`: **356/356 tests pass, 1 ignored diagnostic**.

## Forge ignition fix (2026-11-22)

- A forge can now be lit by holding a lit torch or firestarter and Shift-right
  clicking it, as `BlockForge : IIgnitable` does. The server starts the
  ignition hold and calls `TryIgnite` after 1.2s (vanilla `OnTryIgniteBlock`
  returns `IgniteNow` at 1.5s, with client latency headroom). Previously the
  client could show a locally ignited forge because the block is `IIgnitable`,
  but the server never set `forge_burning`; the next station broadcast (for
  example when placing an ingot) reset the client to unlit and the work item
  never heated.
- `/station <x> <y> <z> ignite` now also ignites a fuelled forge, for
  diagnostics.
- Added regressions for fuelled/unfuelled forge ignition, ignition staying on
  after placing an ingot, and the forge heating the placed work item while it
  continues consuming charcoal.
- Live-verified with the official 1.22.7 client: Shift-hold a lit torch on a
  forge with charcoal -> `burning=true`; Shift-place a copper ingot ->
  `burning=true`, tooltip `Contents: 1x Copper ingot`, temperature rising
  `220 C -> 557 C` over 20 seconds, fuel still 15.5 hours.
- `vs-server`: **353/353 tests pass, 1 ignored diagnostic**.

## Smithing 1:1 follow-up (2026-11-22)

- The anvil now ports `BlockEntityAnvil` end to end:
  - `FaceWhenRotatedBy` upset directions use the actual Y-rotation matrix and
    cardinal tie order, so tool modes 1-4 each push the voxel in their own
    direction. Previously every upset mode used the "up" direction.
  - `getClosestBfs` walks N, E, S, W and seeds the queue with the source
    without marking it visited, matching the vanilla voxel-movement order.
    The top-layer (Y=5) upset fallback and `moveVoxelDownwards` are exact.
  - `TryPut` enforces the anvil tier (`metal tier - 1`, optional
    `requiresAnvilTier`), `workableTemperature`/half-melting `CanWork`, same
    metal, no blister steel additions and no ingots on an iron bloom.
  - Placing an existing work item restores its voxels, `selectedRecipeId` and
    `rotation`; a new ingot creates the 42-voxel shape with the ingot's current
    temperature. Blister steel gets the random metal/slag upper layer and
    iron blooms get the randomized bloom shape.
  - `returnOnCancelStack` is tracked: cancelling/ditching without a selected
    recipe returns the stack taken by the last `TryPut` (the base ingot), not
    the work item. Cancelling packet 1003 with `selectedRecipeId == -1` does
    nothing, as in vanilla.
  - Packet 1001 validates the clicked recipe against the work item's matching
    list; invalid selections ditch the work item to the player. Packet 1002
    uses the active stack's `toolMode`, checks `CanWorkCurrent`, ignores
    unknown modes, damages the tool only for non-empty voxels and runs
    `CheckIfFinished` after each blow.
  - Taking a worked item serializes its voxels, recipe id and rotation. With
    no recipe the base material keeps the work item's temperature. Finished
    output and inventory-full fallbacks spawn on the anvil block.
  - Breaking an anvil drops the work item with `voxels` and `selectedRecipeId`
    (vanilla intentionally drops rotation).
- Helve hammers now follow `IAnvilWorkable.GetHelveWorkableMode`: iron blooms
  are fully workable, only plate/blister-steel work items use the
  sufficient-voxels mode and every other work item is not workable. Each hit
  moves one voxel, resets rotation, checks workability and applies output
  temperature.
- `/station` now reports anvil tier, selected recipe, rotation, metal/slag
  voxel counts and the work item temperature.
- Live-verified with the official 1.22.7 client: place hot ingot, recipe selector
  selects Copper tongs (server recipe 55), tooltip shows output and 834°C,
  taking returns an ingot when no recipe is selected, and hammer attacks send
  packet 1002 and rearrange the server-held voxels.
- `vs-server`: **351/351 tests pass, 1 ignored diagnostic**.

## Ground stacking and station shift-click follow-up (2026-11-22)

- `Stacking` and `Messy12` ground piles now add the held item on a Shift-click
  when the pile already contains the same item, up to `stackingCapacity`
  (32 firewood, 64 copper ingots in the vanilla assets). They were being
  treated as single-item quadrant slots, so the second Shift-click took the
  first item back and only one could ever be placed. A regression test places
  four firewood and four ingots on the same pile.
- A rejected station move now re-sends the station inventory and the player's
  hotbar/backpack/mouse. Previously the client had already removed the item
  locally when, for example, a crucible was shifted onto a cooking slot that
  only accepts small ingredients, making the crucible appear to disappear.
  The same resync is applied to rejected station activate/flip actions.

## Forge/firepit/mold/anvil follow-up (2026-11-22)

- `BlockEntityForge` inherits `BlockEntityContainer`, whose `InWorldContainer`
  stores the inventory under the `"inventory"` tree key. The server had been
  writing `qslots`/`slots` at the root, so the client's work and fuel slots
  were empty: the work-item temperature was missing from the tooltip and the
  renderer lost its fuel. The inventory is now nested correctly.
- Firepit auto-ignition now only clears the stale `can_ignite_fuel` flag when
  the firepit was **not already burning** on that tick. Previously a stack
  whose last piece ran out cleared the flag before the next piece could be
  consumed, so a long-running firepit randomly went out. Live-verified: a
  firepit stayed lit through six charcoal pieces and smelted 100 copper bits
  into a 500-unit smelted crucible.
- `try_mold_pour` no longer marks the mold station dirty on every step. The
  station tick broadcasts dirty stations at 10 Hz, which restarted the client's
  held-use pour animation and reset the fill display. The final fill is still
  broadcast once on Stop.
- Mold pours run on the **server clock** like vanilla
  `ServerSystemInventory.OnUsingTick`: a 20 ms server tick applies one
  `OnHeldInteractStep` per tick, and every step after the 2/3 s warm-up moves
  2 units (the `(int)(30 * seconds) % 3 == 1` check only gates particles).
  When the mold is full or the crucible empties the server ends the pour,
  broadcasts the mold and syncs the crucible, which stops the client's local
  pour. Stop/Cancel packets only catch up to a larger client `UsingCount`.
  Live A/B against the official 1.22.7 server with the vs-client-mcp probe:
  both fill a 100-unit mold in ~2.5-3 s on a ~1.5 FPS llvmpipe client, keep
  the pour pose steady, and move exactly 100 units. Earlier attempts pouring
  only on `%3` steps (server lagged, meter snapped back, held click restarted
  the pour) or at the client's frame-rate step count (slow pours on low-FPS
  clients) were wrong.
- `/heldtemp <celsius>` (controlserver) sets the held item's temperature for
  live pour tests without a firepit.
- Mold pour target position is refreshed from each Step/Stop packet. Previously
  the server kept the mold selected at Start while the client could pour into
  the mold under its current crosshair, making the displayed meter jump
  between nearby molds.
- The anvil no longer pre-selects the first matching recipe when several
  recipes match. It leaves the selection to the client recipe selector
  (`GuiDialogBlockEntityRecipeSelector` sends packet 1001), so the recipe chosen
  in the menu is the one the server works. `anvil_on_hit` now uses the vanilla
  `moveVoxelDownwards`/`getClosestBfs` movement, allowing a layer-2 voxel to
  move to an open neighbour on layer 1 instead of staying stuck.
- A second hot ingot can be added to the same anvil work item; the regression
  test places two ingots with heat-resistant tongs in the offhand and checks
  that the voxel count doubles from 42 to 84. Without tongs the leftover hot
  ingot is dropped by `DropSlotIfHot`, which is vanilla behavior.
- `vs-server`: **346/346 tests pass, 1 ignored diagnostic**.

## Multi-slot ground storage, anvil rotation and offhand sync (2026-11-22)

- `Quadrants`, `Halves`, `WallHalves` and `SingleCenter` ground piles now use
  one inventory slot per item instead of merging everything into slot 0. The
  clicked quadrant/half chooses the slot, per-item attributes (crucible
  contents, temperatures) are preserved, an occupied slot is taken regardless
  of Shift, and the pile block is removed once all slots are empty. The
  near-centre first placement now switches a Quadrants pile to `SingleCenter`
  like `BlockEntityGroundStorage`.
- Live-verified: four fired crucibles populating one `groundstorage` block
  render in four quadrants; taking one leaves the other three in place.
- Anvil hammer rotation now passes Shift through to
  `BlockEntityAnvil.RotateWorkItem`: plain right-click rotates clockwise,
  Shift-right-click counter-clockwise. Previously the server always rotated
  clockwise and overwrote the client's counter-clockwise prediction.
- `SelectedHotbarSlot` now carries `OffhandStack`. The client assigns that
  field to `EntityPlayer.LeftHandItemSlot`; leaving it null cleared the rendered
  left-hand item on every hotbar change even though the inventory still held
  the tongs.
- `vs-server`: **341/341 tests pass, 1 ignored diagnostic**.

## Live casting verification (2026-11-22)

- Fixed a cold firepit auto-igniting when fuel was inserted. A stale
  `canIgniteFuel` flag survived the `extinct -> cold` transition, so the
  server consumed charcoal and lit the firepit without a firestarter. The flag
  is now cleared after the vanilla two-hour smouldering window and whenever the
  block is already cold; `maxTemperature` is no longer reset on fuel exhaustion.
- Live-verified with the official 1.22.7 client: a fired crucible with 40
  copper bits smelted to a `crucible-*-smelted` with 200 units, a 92/100 hammer
  mold filled to 100/100, and separate hammer and prospecting-pick molds
  returned `hammerhead-copper` and `prospectingpickhead-copper` instead of an
  ingot.
- Live-verified tongs: with no heat-resistant offhand the hot work item was
  dropped and the player lost health; with wooden tongs in the offhand the hot
  item stayed in hand. The client offhand slot can lag a few seconds before it
  renders the tongs again; the server state is correct. A hot item dropped at
  the player's feet is re-collected after the vanilla one-second delay if the
  player keeps standing on it, so the drop can repeat damage until they move.
- Live-verified the stone `Forge`: work item and charcoal insertion, torch
  ignition, 750 C work-item heating and taking the hot ingot.
- Added admin diagnostics: `/station <x> <y> <z>` inspects/edits station
  inventories and firepit state, and `/playerinv <player> <kind> <slot> [code]`
  inspects or sets one player slot without the GUI.
- `vs-server`: **337/337 tests pass, 1 ignored diagnostic**.

## Casting, molds, tongs and forge status (2026-11-21)

- Mold pours now use the client's `EntityControls.UsingCount` (50 Hz) on
  Step/Stop packets, with wall-clock fallback. This keeps a full mold at 100
  instead of stopping at 98 when the Start packet arrived late.
- Tool-mold output is derived from the placed block code (`toolmold-*` versus
  `ingotmold-*`) instead of a possibly stale station entity class, so a
  pickaxe/hammer mold returns its tool head rather than an ingot. Output
  generation is logged for live diagnosis.
- Plain right-clicking a firepit with a fired or smelted crucible inserts it
  into the input slot, matching `BlockFirepit.OnBlockInteractStart`; previously
  the client removed it locally while the server kept it in the hand.
- The firepit now mirrors `inputStackTemp` onto the crucible and its
  ingredients, so the GUI ore temperature rises while fuel burns and falls when
  it does not. Before this, only the server-side temperature field changed.
- Hot active-hand stacks now follow vanilla `InventoryBase.DropSlotIfHot`:
  without heat-resistant tongs in the offhand the stack is dropped, the
  `requiretongs` ingame error is shown, and 0.25 fire damage is applied.
  Creative mode and `allowHotCrafting` items are exempt. The offhand slot is
  refreshed with an `InventoryUpdate` packet so left-hand rendering updates.
- Added the `Forge` station (`BlockEntityForge`): two-slot work/fuel inventory,
  root-level container inventory encoding, gradual fuel consumption, 200 ms
  equivalent heating, ignition with firestarter/lit torch, work-item add/take,
  persistence and client block-entity state.
- `vs-server`: **336/336 tests pass, 1 ignored diagnostic**.

## Crucible and mold pour status (2026-11-21)

- Vanilla fired crucibles only accept contents up to 0.125 x 0.25 x 0.125 m
  (`crucible.json: maxContentDimensions`). Copper ingots use the default
  0.5 x 0.5 x 0.5 m collectible size, so bars cannot enter a crucible; copper
  bits are 0.0625 m and fit. The server now enforces the container's
  `storageType`, `maxContentDimensions`, `maxContainerSlotStackSize` and the
  take-only firepit output slot for clicks, moves and flips.
- Mold pours now follow the vanilla wall-clock progression and defer the mold
  block-entity and hotbar flush until Stop/Cancel. Broadcasting the mold and
  hotbar on every step reset the client's held-use animation and produced the
  full/not-full flicker.
- Added regressions for copper-bit crucible smelting, bar rejection by size,
  station move rejection and crucible stack caps.
- Fixed a server freeze when shift-clicking items into a station: the insert
  path held the station data mutex and then called the position-based
  acceptance helper, which re-locked the same non-reentrant mutex. The insert
  now reuses the locked data for its checks.
- `vs-server`: **329/329 tests pass, 1 ignored diagnostic**.

## Ground item collision status (2026-11-20)

- `Collision::block_at` now uses `World::official_block`, which falls back to
  native worldgen columns that have not been written to the vanilla save yet.
  Previously only the `OfficialWorld` cache was consulted, so server-simulated
  entities in freshly generated chunks saw empty terrain and dropped items
  fell through the ground. Player movement was less visible because the
  client is authoritative for its own collision.
- Added regressions for items resting on flat solid ground and on generated
  worldgen terrain.
- Dropped items no longer slide as if on ice. On the landing tick both
  horizontal and vertical motion are zeroed, and the support probe tolerates
  the small gap left by 10 Hz collision resolution. Position packets now also
  carry zero motion at rest; previously the client kept extrapolating the last
  horizontal motion after the server had stopped the item.
- `vs-server`: **311/311 tests pass, 1 ignored diagnostic**.

## Charcoal pit status (2026-11-21)

- Implemented `CharcoalPit` stations with vanilla warmup (0.5h), sealed and
  unsealed states, 18h burn, support/hole scanning and conversion to
  `charcoalpile-N` layers.
- Completing a firepit construct on a firewood ground pile now creates a
  charcoal pit instead of a cold firepit, preserving the vanilla ignition
  and cover-within-30-in-game-minutes requirement.
- Conversion follows vanilla per-column yield: firewood quantity / 4 *
  uniform(0.75, 0.25), rounded and clamped to 0..8 layers per column.
- Breaking a charcoal pile drops one charcoal and replaces it with the
  previous layer.
- Added persisted lit/state/start/finish/owner fields, client block-entity
  fields, official-save adoption, and tests for creation, sealing, hole reset,
  conversion, yields, layered drops and snapshot/restore.
- `vs-server`: **325/325 tests pass, 1 ignored diagnostic**.

## Pit kiln status (2026-11-21)

- Added server-side `PitKiln` stations with 10 inventory slots and persisted
  `currentBuildStage`, `lit`, `burnUntil` and fuel burn time. Lit kilns now
  survive a save/reconnect.
- Dry grass on a fireable ground-storage pile creates the pit kiln and
  consumes the first two grass. Further grass, sticks and fuel stages advance
  the kiln, consume the materials and update the client block entity.
- A firestarter or held lit torch ignites a complete, valid kiln. When the
  burn deadline passes, the raw pottery is converted through its
  `smeltedStack` and the block becomes a `groundstorage` pile.
- Lit kilns now include the `Burning` entity-behavior tree state
  (`isBurning`, fire/fuel positions and durations). Without it the client
  treats the next block-entity refresh as "fire went out", clears its local
  flame and then cannot be re-lit because the server still has `lit=true`.
  This also makes the flame appear after reconnecting.
- Added a regression covering build stages, ignition, burning-state encoding,
  snapshot/restore and firing.
- Fired pits now keep and force the original `GroundStorable` properties on
  the resulting ground pile. Fired tool molds are no longer ground-storable
  collectibles, so without this the client rendered an empty pile and refused
  to send the take interaction while the server also rejected the take. The
  pile tree now carries `forceStorageProps`/`storageProps`.
- Firing is two-phase like vanilla: the burn deadline marks the kiln fired and
  the station loop validates support before converting contents, then replaces
  the block with ground storage (raw contents remain if support was broken).
- Added regressions for fired clay pots, fired tool molds, forced pile props
  and taking pottery back with an empty hand. Live verification: the fired
  helve-hammer mold at `512501/112/511691` is now takeable.
- `vs-server`: **322/322 tests pass, 1 ignored diagnostic**.
- Live verification: the restored stations at `512501/112/511687` and
  `512501/112/511689` encode `PitKiln`, stage 11, `lit=true`,
  `isBurning=true`, correct fire/fuel positions and a positive burn duration;
  the same state is present in the saved chunk block entities.
- Ignition hold thresholds now leave latency headroom for a lit torch
  (client stops at ~3.2s) and a firestarter (client stops at ~4s).
- `vs-server`: **321/321 tests pass, 1 ignored diagnostic**.

## Pickup and ground-storage status (2026-11-21)

- Right-click loose pickups (copper bits, sticks, stones, ores) now go into
  the selected empty hotbar slot instead of being moved to the last empty
  slot. The server also sends the owner a refreshed `SelectedHotbarSlot`
  packet, so the held item and hotbar HUD update immediately.
- `GroundStorable` config now reads block collectibles as well as item
  collectibles. Raw clay pots and molds create a `groundstorage` pile,
  consume one placed item, and no longer remain as client-side ghost blocks
  that disappear on reconnect.
- Added regressions for selected-slot pickups and raw clay ground storage.
- `vs-server`: **320/320 tests pass, 1 ignored diagnostic**.

## Torch placement status (2026-11-21)

- Torch support checks now use vanilla `Block.SideSolid` for the actual
  attachment face instead of the block's `replaceable` flag. Soil and gravel
  are replaceable for plant growth but still have solid faces, so torches
  placed on ordinary ground were previously removed by the support tick.
- Ground/side-attachable blocks derive their `orientation` variant from the
  clicked face. Wall torches now become `north`/`east`/`south`/`west` variants
  instead of being placed as unsupported `up` torches in midair.
- Verified with the official client: a placed extinguished torch remained in
  the world across support ticks. Added ground, supported-wall and
  unsupported-torch regressions.
- Extinct torches can now be lit with a firestarter or held lit torch. The
  block switches to its `lit` variant at the same position, preserving the
  wall/ground orientation; burned-out torches stay non-ignitable and the
  firestarter loses durability on success. The client's held-use Stop arrives
  slightly before its one-second timer on the server, so block ignition uses a
  0.7s server-side threshold.
- `vs-server`: **319/319 tests pass, 1 ignored diagnostic**.

## Structure generation status (2026-11-20)

- Structure schematics now import block entities the way vanilla
  `PlaceEntitiesAndBlockEntities` does. In particular `posx/posy/posz` are
  rewritten to world coordinates before the tree is stored in the chunk.
  Previously schematic trees kept their original authoring coordinates, so the
  client could not attach the block entity to the placed microblock/chisel
  block and rendered it with the unknown/question-mark texture.
- Microblock/chisel materials are remapped from schematic-local block ids to
  the server asset ids (`OnLoadCollectibleMappings`). All 75,590 microblock
  entities in the official 1.22.7 schematics now resolve to registered blocks.
- Rotated structures now rotate microblock `cuboids`, remap materials through
  `GetRotatedBlockCode`, update the stored `rotation`, adjust `meshAngle` for
  the common rotatable block entities, and drop `sideAlmostSolid`, matching
  `BlockSchematic.TransformWhilePacked`.
- Block codes rotate direction variants (`north`/`east`/... and short compass
  variants) and fall back to the unrotated code when the rotated variant does
  not exist, like vanilla.
- `meta-blocklayer` materials are replaced with the generated block layer at
  the placement position; microblock/chisel blocks are treated as
  `CustomBlockLayerHandler` blocks like vanilla.
- Legacy schematic block codes are remapped from `game/config/remaps.json`.
  Item stacks inside block entities (loot vessels, containers, randomizers)
  are remapped through the schematic item table at placement time.
- Block randomizers are resolved to the selected block from their chances and
  inventory instead of leaving the fire-pink `randomizer-normal` block.
- `vs-server`: **308/308 tests pass, 1 ignored diagnostic**;
  `vs-worldgen`: **34/34 lib tests pass**; `vs-treeattr`: **6/6 tests pass**.
- Note: chunks generated before this fix keep their old misplaced block
  entity data. Fresh chunks and newly visited areas use the corrected
  placement. Regenerating affected legacy chunks is required to repair them
  in place.

## Corpse looting status (2026-11-20)

- Fixed packet 17 entity interaction mapping. Vanilla treats every non-zero
  `MouseButton` as `EnumInteractMode.Interact`; the official client sends
  right-click as button 1. The server previously handled only button 2, so
  right-click interactions (including harvested-corpse inventories) never
  reached the server.
- `EntityBehaviorHarvestable.OnInteract` registers the carcass inventory on
  the server. Right-clicking a harvested corpse now opens it server-side and
  sends its contents, so the official client's dialog inventory id is
  registered before the click packet arrives.
- Corpse inventory clicks are accepted on both entity packets and the plain
  inventory packet ids (7/8/9), with the same open-inventory and interaction
  range checks as vanilla.
- Carcasses are `PutLocked` like vanilla: they are take-only. Left/right click,
  wheel and move packets cannot insert player stacks into a corpse; only
  corpse-to-player moves and corpse-internal rearranging are allowed.
- Taking loot now refreshes the cached `harvestableInv` watched-attribute tree,
  so a later spawn/attribute packet cannot resurrect items already taken.
- Entity inventory packets are now routed by the decoded wrapper field first,
  then by the bare `ActivateInventorySlot`/`MoveItemstack`/`FlipItemstacks`
  body. The official client sends both forms; the bare form was previously
  decoded as an empty `Packet_Client`, so normal left-clicks did nothing.
- `TargetSlot` is a protobuf scalar and is omitted when it is zero. The server
  now defaults an omitted target slot to slot 0 instead of -1, so clicking the
  first carcass slot works. This was the remaining reason meat could not be
  looted even after the packet-shape fix.
- An already harvested corpse no longer starts a second skinning hold.
- Added regressions for right-click opening, entity-packet looting, bare padded
  carcass clicks and the take-only carcass invariant.
- `vs-server`: **316/316 tests pass**; `vs-worldgen`: **34/34 lib tests pass**.

## Mob movement status (2026-11-20)

- Fixed the PathTraverser speed conversion. Entity JSON `movespeed` is a raw
  per-physics-frame value; the generated catalog stores it multiplied by 20.
  Vanilla's 60 Hz ground physics with 0.7 drag yields roughly `raw * 140`
  blocks/second, so the server now applies the remaining factor of 7 to the
  active AI task speed. Previously a wandering chicken moved at about
  0.15 blocks/s and a chasing wolf at a small fraction of vanilla speed.
- Movement now uses the active task's speed instead of the fastest task in the
  entity definition, so walking, fleeing and chasing use their configured
  speeds rather than all using the maximum.
- Regression test now requires the chicken to cover more than 5 blocks in 12
  seconds; the pre-fix value was 1.85 blocks.
- `vs-server`: **311/311 tests pass**; `vs-worldgen`: **33/33 lib tests pass**.

## Worldgen sunlight status (2026-11-19)

- Generated light palettes now always reserve index 0 for zero. A section
  whose light was uniformly 22 previously used a one-entry palette `[22]`;
  the official client's `ChunkDataLayer.DecompressSeparate` selects
  `GetFromBits0` for that palette and renders the entire 32³ section black.
  The encoder now writes `[0, 22]` (and `[0, value]` generally), with values
  in vanilla's descending first-seen order.
- Existing generated chunks in the writable save are repaired when loaded:
  `OfficialWorld` detects one-entry non-zero light palettes and rewrites the
  section as `[0, value]` with all palette indices set to 1, so previously
  generated dark sections render correctly without regenerating the world.
- `vs-server`: **311/311 tests pass**; `vs-worldgen`: **33/33 lib tests pass**.

## Client camera and UDP status (2026-11-17)

Committed as `6d82c26` — **Fix server-side camera lock and official UDP positions**.

- The official client pads UDP datagrams with trailing zero bytes. Prost
  rejected those datagrams, so movement and look updates never reached the
  server; trim the padding before decoding.
- Rotation is client-authoritative even when the requested X/Y/Z position is
  unchanged. `Collision::resolve_box` now always carries `desired.yaw` and
  `desired.pitch` into the accepted position.
- The client keeps `EntityBehaviorInterpolatePosition` registered on the local
  player until it receives one authoritative self-position. Send that first
  pose after the first client update so the behavior unregisters instead of
  lerping the camera back to the spawn rotation every frame.
- Verified with the official client: server `/self position` now matches the
  client's yaw/pitch (e.g. yaw 337.1°, pitch 179.9°), UDP input is non-zero,
  and the camera angle persists while standing still.
- `vs-server`: **309/309 tests pass**; `vs-worldgen`: **33/33 lib tests pass**.

## Food and cooking status (2026-11-17)

- Added `crates/vs-server/src/food.rs` with meal contents, nutrition in meals,
  pie nutrition multipliers, `eatenStack`, health/intoxication/psychedelic
  effects and liquid nutrition.
- Cooking pots now heat their four cooking slots, use the lowest slot
  temperature, apply `GetMeltingDuration`/`GetMeltingPoint`, produce cooked
  or dirtied pot variants, and carry meal recipe/servings/contents on the pot.
- Ovens now bake with per-slot vanilla `BakingProperties` stages, `LargeItem`
  handling, result freshness carry-over, pie content/top-crust/bake-level
  preservation and correct block-entity bake fields.
- Pies: crust placement on `pieFormingSurface`, raw filling/crust rules,
  top-crust cycling, slicing, held-slice eating, oven stage transitions and
  shelf storage.
- Crocks: meal contents/servings/recipe persistence, serving into/from bowls,
  direct fat/wax sealing (inventory merge, shelf and placed block), sealed
  spoilage modifiers and block-entity `sealed` state.
- Cheese/dairy: barrel curdled milk and cottage cheese with vanilla litre and
  quantity multipliers, linen `curdbundle` creation, stick/squeeze/open/salt
  flow, raw-cheese pickup, shelf ripening to cheddar, cheese block placement
  and slicing, waxed-cheese conversion.
- Shelves: eight-slot food/pie/crock/cheese storage and perish/ripen ticking.
- Spoilage now advances every transition type (Perish, Ripen, Cure, ...),
  recursively ticks nested meal/liquid contents, honours container modifiers,
  `timeFrozen`, hot-food pause and frozen pie contents.
- Held-food completion now uses vanilla's `tryEatStop` threshold
  (`secondsUsed >= 0.95`). The previous 1.45s threshold rejected the client's
  normal one-second `StopHeldItemUse` packet, so ordinary food such as fat
  could not be eaten. Verified with the official client: fat went from 5 to 1
  and saturation rose from 600 to 1337.
- Remaining approximations are documented in `docs/missing-features.md`:
  automatic oven ignition, shelf quadrant selection and Ripen rate, blue-cheese
  room/light selection, and hot-meal body-temperature transfer.
- `vs-server`: **315/315 tests pass** (latest run).

## Worldgen status (2026-11-17)

Committed as `70e6ee7` — **Close 1.22.7 worldgen block placement gaps**.

### Closed

- **Deposits**
  - Ported `disc-alluvialdeposit` (gravel/sand sheets).
  - Added `withBlockCallback` saltpeter coating placement with correct face variants.
  - Corrected deposit climate checks to use the source column's rain height.
  - Added `BlockSoilDeposit` below-layer `soil-low-none` placement for peat/clay.
- **Block patches**
  - `BlockReeds` (coopers reed, papyrus, tule, brown sedge)
  - `BlockWaterPlant`, `BlockSeaweed`, `BlockCrowfoot`, `BlockWaterLily`
  - `BlockSeashell` underwater and beach placement
  - `BlockStalagSection`
  - `BlockRequireSolidGround` for flotsam
- **Structures / replay**
  - `BlockSchematic.Place` skips `meta-underground`/`meta-aboveground` and
    clears `meta-filler`/`meta-pathway`.
  - Saved-structure replay is restricted to authoritative official regions;
    restarting a server-written region no longer duplicates structures.
  - Non-requested dependency columns skip decoration, matching vanilla
    `regenrange`.
  - Overlap checks use vanilla's pre-adjustment target position, removing the
    extra smoky-quartz vug.

### Mob parity (2026-11-17)

- Full official per-variant behavior configuration is generated from the
  compiled/source entity assets (`enabledByType`, `behaviorConfigs`, variant
  inheritance and case-insensitive task fields included).
- Implemented life behaviors: grow, multiply/multiplybase, milkable,
  pettable, ropetieable, ownable, rideable, breathe, deaddecay, despawn,
  harvestable and rightclickpickup.
- Implemented AI tasks for animals and hostiles: flee/seek/melee/ranged,
  follow owner/lead holder, stay close, keep range, seek food and eat crops or
  loose items, seek block and lay, get out of water/fish out of water,
  butterfly/fish/fly tasks, idle day frames and herd alarm.
- Added generation-gated ropes/riding, petting, medallion ownership, milk
  interaction, egg laying, loose-item consumption and growth/birth spawning.
- Added saddle/bridle/attachment wearables, saddle-breaking taming, command
  sit/follow, mouth inventories and `useinventory`, antler growth/shedding,
  hen-box incubation/hatching, visible cloth ropes and villager/trader
  activity schedules plus dialogue triggers.
- Added collision line-of-sight targeting, entity repulsion, fire/lava
  damage, herd alarm and full runtime spawn fields (climate, forest, Y range,
  light type, caps, grace period, groups and companions).
- Added remembered behavior state to `entities.json` and vanilla entity blobs,
  including intent/target/emotion/active task and schematic `importOffset`.

### Entity save coverage

- Every entity read from an official save is retained.
- Live mobs/items/projectiles/boats/elevators remain simulated.
- Dead corpses, armor stands, butterflies, mechanical entities, falling blocks,
  unknown classes and stack-less thrown items are preserved as opaque
  byte-for-byte blobs in both `entities.json` and the vanilla `.vcdbs` chunk
  entity lists.
- Existing `entities.json` snapshots upgrade automatically once; the source
  blobs are never re-imported twice.

### Validated

- `16124/16124`: **0 block/fluid differences** against the vanilla oracle.
- Fresh 9x9 area `16144..16152`: **49/49 structures exact**, no extra vugs.
- `16125/16127` ruin structural blocks match; only two stair orientations and
  vegetation/patch residuals differ.
- `vs-worldgen`: **33/33 tests pass**.
- `vs-server`: **307/307 tests pass**.
- Live server running on port `42420` with the live save, halo 1, no
  meta-block warnings.

### Remaining worldgen gaps

- Fresh-region **block-patch vegetation** cannot match another vanilla process:
  `BlockPatchMaps` are seeded from per-process-randomized .NET string hashes.
  Saved regions reuse their stored maps exactly; brand-new regions cannot.
- Story-grass fixture replay is still blocked on the exact
  `GenBlockLayers.rnd` state.
- Hot-spring decoration choices use process-seeded `api.World.Rand`.
- A few small terrain/rivulet residuals remain in fresh regions.
- Two `16125/16127` ruin stair orientations differ (`south` vs `east`).
- Existing neighbour chunks are currently regenerated for dependency context
  instead of being loaded from the save; this can affect exact parity at the
  boundary of already-generated areas.
- Opaque entities are persisted but not simulated (dead decay, butterfly
  flight, mechanical movement and armor-stand interaction remain static).

### Next

- Re-run a normalized Rust-vs-vanilla benchmark after the worldgen fixes.
- Use `--load-tcp` for large client counts; invalidate UDP runs below 90%
  UDP clients.
- Verify saved-region replay on the live save.
- Confirm lighting at `1223 130 3274` with the official client.
- Confirm watering-can moisture and animal crop eating manually.
- Verify animal interactions (milk, rope, saddle/bridle, riding, command
  sit), hen-box incubation, villager schedules, crop eating and mob combat
  with the official client.

## Real-client bugs observed 2026-11-30 (after 66667dc)

- **Character class did not save** in earlier builds. The uncommitted fix logs
  every custom packet and falls back to scanning the payload for a known class
  code. The 21:53 run reached the "selected a character before ClientPlaying"
  path, so re-test on a fresh login before closing this.
- **Throwing stones / projectiles appear broken** with the real client. Server
  synthetic projectile tests pass, so this is likely spawn/position packet
  parity or client-side throw gating, not the flight simulation.
- **Constant lightning strikes.** The weather state encoder uses the wrong
  protobuf field order for `WeatherPatternState`: vanilla sorts the `now*`
  members case-insensitively, which puts `nowbaseOpaqueness` at field 4 and
  shifts every later field by one. Our encoder writes `base_prec_intensity` at
  field 4 and `base_opaqueness` at field 20, so the client reads lightning,
  fog and precipitation values from the wrong fields. Fix `encode_pattern_state`
  (and its decode counterpart/tests) before debugging lightning separately.
- **Dropped items fall very slowly.** `EntityManager::step` runs at 10 Hz with
  `GRAVITY = 18.0`; compare against vanilla `EntityBehaviorPassivePhysics`
  (`GravityPerSecond / 60 * dtFactor`) and verify the position payload motion
  units (`motion * 16384`) so the client interpolates the correct speed.
