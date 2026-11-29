use std::collections::HashMap;
use std::fs;
use vs_worldgen::climate::{generate_climate_map, ClimateConfig};
use vs_worldgen::landforms::generate_landform_map;
use vs_worldgen::ocean::generate_ocean_map;
use vs_worldgen::terrain::{
    fill_chunk_blocks, generate_chunk_heights, TerrainBlockIds, TerrainMaps,
};
use vs_worldgen::upheaval::generate_upheaval_map;

fn read_i32(b: &[u8], o: &mut usize) -> i32 {
    let v = i32::from_le_bytes(b[*o..*o + 4].try_into().unwrap());
    *o += 4;
    v
}
fn read_u32(b: &[u8], o: &mut usize) -> u32 {
    let v = u32::from_le_bytes(b[*o..*o + 4].try_into().unwrap());
    *o += 4;
    v
}
fn read_u16(b: &[u8], o: &mut usize) -> u16 {
    let v = u16::from_le_bytes(b[*o..*o + 2].try_into().unwrap());
    *o += 2;
    v
}
struct Dump {
    solid: Vec<i32>,
    fluid: Vec<i32>,
    rain: Vec<u16>,
    terrain: Vec<u16>,
}
fn read_dump(path: &str) -> Dump {
    let b = fs::read(path).unwrap();
    let mut o = 8;
    let _ = read_u32(&b, &mut o);
    let _ = read_u32(&b, &mut o);
    let nc = read_u32(&b, &mut o) as usize;
    let _ = read_u32(&b, &mut o);
    o += 8 * 1024 * 2;
    let rain = (0..1024).map(|_| read_u16(&b, &mut o)).collect();
    let terrain = (0..1024).map(|_| read_u16(&b, &mut o)).collect();
    o += 1024 * 4;
    let n = read_u32(&b, &mut o) as usize;
    assert_eq!(n, nc);
    let mut solid = Vec::with_capacity(n * 32768);
    let mut fluid = Vec::with_capacity(n * 32768);
    for _ in 0..n {
        for _ in 0..32768 {
            solid.push(read_i32(&b, &mut o));
        }
        for _ in 0..32768 {
            fluid.push(read_i32(&b, &mut o));
        }
    }
    Dump {
        solid,
        fluid,
        rain,
        terrain,
    }
}
fn block_ids() -> HashMap<String, i32> {
    let text = fs::read_to_string("/tmp/opencode/vswgen/blockids.tsv").unwrap();
    let mut m = HashMap::new();
    for line in text.lines() {
        let c: Vec<&str> = line.split('\t').collect();
        if c.len() >= 2 {
            m.insert(c[1].to_string(), c[0].parse().unwrap());
        }
    }
    m
}
fn main() {
    let seed = 1747390210;
    let cfg = ClimateConfig::realistic(seed, 1024000, 100000, "temperate");
    let maps = TerrainMaps {
        climate: generate_climate_map(&cfg, 1000, 1000),
        landform: generate_landform_map(seed, 256, 1.0, 1000, 1000),
        ocean: generate_ocean_map(seed, 1024000, 1024000, 0.975, 5.0, 1000, 1000),
        upheaval: generate_upheaval_map(seed, 0.3, 1000, 1000),
    };
    let h = generate_chunk_heights(seed, 256, &maps, 16000, 16000);
    let ids = block_ids();
    let bi = |s: &str| *ids.get(s).unwrap();
    let blocks = fill_chunk_blocks(
        seed,
        256,
        &maps,
        16000,
        16000,
        &h,
        TerrainBlockIds {
            mantle: bi("mantle"),
            rock: bi("rock-granite"),
            water: bi("water-still-7"),
            salt_water: bi("saltwater-still-7"),
            lake_ice: bi("lakeice"),
        },
    );
    let pre = read_dump("/tmp/opencode/vswgen/chunk_16000_16000_precaves.bin");
    let mut occ = 0;
    let mut fluid = 0;
    let mut ids_diff = 0;
    let mut first = Vec::new();
    for y in 0..256 {
        for z in 0..32 {
            for x in 0..32 {
                let i = (y * 1024 + z * 32 + x) as usize;
                let a = blocks.solid[i] != 0;
                let b = pre.solid[i] != 0;
                if a != b {
                    occ += 1;
                    if first.len() < 10 {
                        first.push((x, y, z, blocks.solid[i], pre.solid[i]));
                    }
                }
                if blocks.fluid[i] != pre.fluid[i] {
                    fluid += 1;
                    if first.len() < 10 {
                        first.push((x, y, z, blocks.fluid[i], pre.fluid[i]));
                    }
                }
                if a && b && blocks.solid[i] != pre.solid[i] {
                    ids_diff += 1;
                }
            }
        }
    }
    let rain = blocks
        .rain_height
        .iter()
        .zip(pre.rain.iter())
        .filter(|(a, b)| a != b)
        .count();
    let terrain = blocks
        .terrain_height
        .iter()
        .zip(pre.terrain.iter())
        .filter(|(a, b)| a != b)
        .count();
    println!("occupancy {occ} fluid {fluid} ids_diff {ids_diff} rain {rain} terrain {terrain}");
    for f in first {
        println!("  {f:?}");
    }
}
