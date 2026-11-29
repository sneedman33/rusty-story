# Wgen probe

Minimal official-server mod used to validate world generation against the
Rust port in `crates/vs-worldgen`.

Build:

```sh
dotnet build -c Release
```

Copy `bin/Release/net10.0/WgenSurfaceProbe.dll` and `modinfo.json` into
`<dataPath>/Mods/WgenSurfaceProbe/`, then start the official server with:

```sh
WGEN_PROBE_DIR=/tmp/opencode/surface \
dotnet VintagestoryServer.dll \
  --dataPath /tmp/opencode/vsofficial \
  --addModPath /tmp/opencode/vsmod/mods --port 42680
```

Most modes run at `RunGame` after the spawn area has been generated.

## Surface structure placement

```sh
WGEN_SURFACE_TEST=1 \
WGEN_NO_STRUCTURES=1 WGEN_NO_VEGETATION=1 \
WGEN_SURFACE_X=512100 WGEN_SURFACE_Z=512100 WGEN_SURFACE_INDEX=3
```

Dumps the target chunk before and after calling
`WorldGenStructure.TryGenerate` directly and writes:

- `blockids.tsv`
- `pre.tsv`
- `post.tsv`
- `result.txt`

`pre.tsv`/`post.tsv` are chunk-local `x y z solidId fluidId` rows. The Rust
harness consumes them with `VS_SURFACE_TEST=1` in
`crates/vs-worldgen/examples/generator_ref.rs`.

The reference save must be regenerated with `GenerateStructures` and
`GenerateVegetation` disabled so the pre-state contains terrain, ponds and
snow but no structures or vegetation. The probe sets those statics from the
environment variables above before worldgen starts.

## Final chunk dump

```sh
WGEN_DUMP_ONLY=1 WGEN_PROBE_DIR=/tmp/opencode/final \
WGEN_DUMP_CHUNK_X=16003 WGEN_DUMP_CHUNK_Z=16003 WGEN_DUMP_RADIUS=0
```

Writes `final.tsv` (or `final_<x>_<z>.tsv` for a radius) in the same
`x y z solidId fluidId` format. Compare with
`VS_FINAL_TSV=/tmp/opencode/final/final.tsv`.

## Vegetation order

```sh
WGEN_ORDER_LOG=1 WGEN_PROBE_DIR=/tmp/opencode/order
```

Appends `prevegetation\t<x>,<z>` for each chunk entering the Vegetation
pass. `generator_ref` reads `stage_order.log` and applies vegetation in that
order, which is required for cross-chunk patch and tree writes.

## Hot-spring locations

```sh
WGEN_DUMP_HOTSPRINGS=1 WGEN_DUMP_CHUNK_X=16003 WGEN_DUMP_CHUNK_Z=16003 WGEN_DUMP_RADIUS=6
```

Writes `hotsprings.txt` with one `chunkX chunkZ x y z horRadius` row per
cave-recorded spring from `MapChunk` moddata `hotspringlocations`.

## Asset enumeration order

```sh
WGEN_DUMP_ASSETS=1
```

Writes `asset_order.txt` for the schematic directories that drive
`rand.NextInt(schematicDatas.Length)`. This confirms that the Rust loader's
`read_dir` order matches `api.Assets.GetManyInCategory`.

## Structure RNG replay

```sh
WGEN_DUMP_STRUC_ORDER=1 \
WGEN_DUMP_CHUNK_X=16005 WGEN_DUMP_CHUNK_Z=16000 \
WGEN_HEIGHTMAP_FILE=/tmp/opencode/hm7.txt
```

Replays `strucRand`, the Fisher-Yates shuffle and the chance loop for one
chunk and writes `struc_order.txt` (`order`, `rawdraw` and `draw` rows). Pass
a saved `WorldGenTerrainHeightMap` as 1024 text lines because
`World.BlockAccessor.GetMapChunk` returns null for chunks unloaded after spawn
generation.

## Load and dump arbitrary chunks

```sh
WGEN_LOAD_DUMP=15768,15963,3 WGEN_NO_STRUCTURES=1 WGEN_NO_VEGETATION=1
```

Registers a chunk-load callback and writes `final_<x>_<z>.tsv` after the
chunks are loaded. `WGEN_EXIT_AFTER_DUMP=1` exits immediately after writing
(useful when the save does not need to be flushed).

Use `WGEN_NO_STORY=1` to disable story locations/forces for a raw baseline.
`WGEN_PRE_STORY_DIR` + `WGEN_PRE_STORY_CHUNKS=x,z,radius` writes
`pre_<x>_<z>.tsv` at the Vegetation pass before story schematics are placed,
which lets the Rust harness replay only the story placement on top of the
official pre-state.

`WGEN_CLIMATE_DEBUG=x,z` dumps the climate wobble layer at one map coordinate.
`WGEN_TERRAIN_DEBUG=cx,cz,x,z` dumps landform octaves, bounds and per-column
thresholds for a loaded chunk.

## Notes

- `WGEN_NO_STRUCTURES=1` sets `TerraGenConfig.GenerateStructures = false`.
- `WGEN_NO_VEGETATION=1` sets `TerraGenConfig.GenerateVegetation = false`.
- `WGEN_NO_STORY=1` sets the world config `loreContent` to false before
  `GenStoryStructures.InitWorldGen`.
- The save's spawn chunk is generated first; other chunks can be unloaded by
  `RunGame`, so chunk probes that need neighbours should either read saved
  mapchunk data or force generation through a spawn point inside the target.
