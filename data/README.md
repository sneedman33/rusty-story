# Derived data

These files are derived from the official Vintage Story 1.22.7 server/client
artifacts. The large binary frames below are local development artifacts and
are gitignored. A few JSON catalogs are checked in so a clean source checkout
builds and tests without requiring the game installation; they remain
third-party-derived interoperability data (see the Legal section in the
top-level README).

| File | Source | How to regenerate |
| --- | --- | --- |
| `serverassets.frame` | `fixtures/1.22.7-playing` frame 19 | `cargo run -p vs-assets --bin vsxtool -- extract --capture fixtures/1.22.7-playing --out data/serverassets.frame` |
| `minimal-assets.frame` | subset of `serverassets.frame` | `PYTHONPATH=/tmp/pyproto python3 tools/assets/build_minimal_assets.py` |
| `worldconfig.bin` | `ServerIdentification` / `WorldMetaData` | extracted from the capture; see `tools/probe` |

`serverassets.frame` is a complete wire frame (4-byte header + zstd payload)
for the `ServerAssets` packet: 14,091 blocks, 4,469 items, 820 entity types,
7 recipe registries and 2 tag registries.

The minimal frame is a 14 KB flat-world bootstrap containing `air`,
`rock-granite`, `soil-medium-normal`, `stone-granite`, the `player`/`item`
entity types and both tag registries.

## Checked-in runtime data

| File | Source | How to regenerate |
| --- | --- | --- |
| `entity-ai.json` | official entity definitions + compiled entity data | `tools/gen_entity_ai.sh` |
| `character-classes.json` | `survival/config/characterclasses.json` and `traits.json` | `tools/gen_character_classes.sh` |
| `weather-assets.json` | official weather asset configuration | copied from the extracted client assets |
| `tradelists/*.json` | official trader/villager buy/sell lists | copied from `extracted-client/assets/survival/config/tradelists` |
| `../crates/vs-worldgen/data/*.json` | official worldgen block layers, strata, deposits and tree data | extracted from the official worldgen assets |

`weather-assets.json` is embedded at compile time by `vs-server`, so it is part
of the build inputs rather than a cache.

Inspect either frame with:

```bash
cargo run -p vs-assets --bin vsxtool -- info
cargo run -p vs-assets --bin vsxtool -- blocks --limit 20
cargo run -p vs-assets --bin vsxtool -- block --id 0
```
