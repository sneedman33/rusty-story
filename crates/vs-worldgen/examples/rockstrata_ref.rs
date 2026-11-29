use std::collections::HashMap;
use std::fs;
use vs_worldgen::blocklayers::{BlockRegistry, Map2D};
use vs_worldgen::climate::{generate_climate_map, ClimateConfig};
use vs_worldgen::geology::{generate_geo_province_map, Provinces};
use vs_worldgen::landforms::generate_landform_map;
use vs_worldgen::ocean::generate_ocean_map;
use vs_worldgen::rockstrata::{RockStrataFile, RockStrataGenerator};
use vs_worldgen::terrain::{
    fill_chunk_blocks, generate_chunk_heights, TerrainBlockIds, TerrainMaps,
};
use vs_worldgen::upheaval::generate_upheaval_map;

struct Reg {
    code_by_id: HashMap<i32, String>,
    id_by_code: HashMap<String, i32>,
    material: HashMap<i32, i32>,
    fertility: HashMap<i32, i32>,
}
impl BlockRegistry for Reg {
    fn id(&self, c: &str) -> Option<i32> {
        self.id_by_code.get(c).copied()
    }
    fn code(&self, id: i32) -> Option<&str> {
        self.code_by_id.get(&id).map(String::as_str)
    }
    fn material(&self, id: i32) -> i32 {
        self.material.get(&id).copied().unwrap_or(0)
    }
    fn fertility(&self, id: i32) -> i32 {
        self.fertility.get(&id).copied().unwrap_or(0)
    }
}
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
    rock: Vec<Option<(usize, usize, usize, Vec<i32>)>>,
}
fn read_dump(path: &str) -> Dump {
    let b = fs::read(path).unwrap();
    let mut o = 8;
    let _ = read_u32(&b, &mut o);
    let _ = read_u32(&b, &mut o);
    let nc = read_u32(&b, &mut o) as usize;
    let _ = read_u32(&b, &mut o);
    o += 8 * 1024 * 2 + 1024 * 2 + 1024 * 2 + 1024 * 4;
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
    let mut maps = Vec::new();
    for _ in 0..9 {
        let p = read_u32(&b, &mut o);
        if p == 0 {
            maps.push(None);
            continue;
        }
        let size = read_u32(&b, &mut o) as usize;
        let pad = read_u32(&b, &mut o) as usize;
        let pad2 = read_u32(&b, &mut o) as usize;
        let len = read_u32(&b, &mut o) as usize;
        let data: Vec<i32> = (0..len).map(|_| read_i32(&b, &mut o)).collect();
        maps.push(Some((size, pad, pad2, data)));
    }
    let nr = read_u32(&b, &mut o) as usize;
    let mut rock = Vec::new();
    for _ in 0..nr {
        let p = read_u32(&b, &mut o);
        if p == 0 {
            rock.push(None);
            continue;
        }
        let size = read_u32(&b, &mut o) as usize;
        let pad = read_u32(&b, &mut o) as usize;
        let pad2 = read_u32(&b, &mut o) as usize;
        let len = read_u32(&b, &mut o) as usize;
        let data: Vec<i32> = (0..len).map(|_| read_i32(&b, &mut o)).collect();
        rock.push(Some((size, pad, pad2, data)));
    }
    Dump { solid, fluid, rock }
}
fn registry() -> Reg {
    let text = fs::read_to_string("/tmp/opencode/vswgen/blockids.tsv").unwrap();
    let mut r = Reg {
        code_by_id: HashMap::new(),
        id_by_code: HashMap::new(),
        material: HashMap::new(),
        fertility: HashMap::new(),
    };
    for line in text.lines() {
        let c: Vec<&str> = line.split('\t').collect();
        if c.len() < 4 {
            continue;
        }
        let id: i32 = c[0].parse().unwrap();
        let code = c[1].to_string();
        r.code_by_id.insert(id, code.clone());
        r.id_by_code.insert(code, id);
        r.material.insert(id, c[2].parse().unwrap());
        r.fertility.insert(id, c[3].parse().unwrap());
    }
    r
}
fn main() {
    let reg = registry();
    let seed = 1747390210;
    let cfg = ClimateConfig::realistic(seed, 1024000, 100000, "temperate");
    let maps = TerrainMaps {
        climate: generate_climate_map(&cfg, 1000, 1000),
        landform: generate_landform_map(seed, 256, 1.0, 1000, 1000),
        ocean: generate_ocean_map(seed, 1024000, 1024000, 0.975, 5.0, 1000, 1000),
        upheaval: generate_upheaval_map(seed, 0.3, 1000, 1000),
    };
    let h = generate_chunk_heights(seed, 256, &maps, 16000, 16000);
    let bi = |s: &str| *reg.id_by_code.get(s).unwrap();
    let mut col = fill_chunk_blocks(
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
    let file: RockStrataFile =
        serde_json::from_str(include_str!("../data/rockstrata.json")).unwrap();
    let gen = RockStrataGenerator::new(&file, seed, 256, bi("rock-granite"), &reg);
    let sm = gen.generate_maps(1000, 1000);
    let pre = read_dump("/tmp/opencode/vswgen/chunk_16000_16000_precaves.bin");
    for i in 0..sm.maps.len().min(pre.rock.len()) {
        let off = pre.rock[i].as_ref().unwrap();
        let n = sm.maps[i]
            .iter()
            .zip(off.3.iter())
            .filter(|(a, b)| a != b)
            .count();
        println!(
            "strata map {i} mismatch {n} first {:?}",
            sm.maps[i]
                .iter()
                .zip(off.3.iter())
                .filter(|(a, b)| a != b)
                .take(5)
                .collect::<Vec<_>>()
        );
    }
    let provinces = Provinces::vanilla(256);
    let geo = generate_geo_province_map(seed, 1000, 1000);
    let geo_map = Map2D::new(&geo, 14, 3, 8);
    gen.apply(16000, 16000, &provinces, geo_map, &sm, &mut col, &reg);
    let mut ids_diff = 0;
    let mut occ = 0;
    let mut first = Vec::new();
    for y in 0..256 {
        for z in 0..32 {
            for x in 0..32 {
                let i = (y * 1024 + z * 32 + x) as usize;
                if (col.solid[i] != 0) != (pre.solid[i] != 0) {
                    occ += 1;
                }
                if col.solid[i] != pre.solid[i] {
                    ids_diff += 1;
                    if first.len() < 12 {
                        first.push((x, y, z, col.solid[i], pre.solid[i]));
                    }
                }
            }
        }
    }
    println!("ids_diff {ids_diff} occ {occ}");
    for (x, y, z, a, b) in first {
        println!(
            "  {x}/{y}/{z} ours={a} {:?} official={b} {:?}",
            reg.code(a),
            reg.code(b)
        );
    }
}
