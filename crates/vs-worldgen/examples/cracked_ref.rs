use std::collections::HashMap;
use std::fs;
use vs_worldgen::blocklayers::{
    BlockLayerConfigJson, BlockLayerGenerator, BlockRegistry, LayerMaps, Map2D,
};
use vs_worldgen::caves::{CaveBlockIds, CaveGenerator};
use vs_worldgen::climate::{generate_climate_map, ClimateConfig};
use vs_worldgen::deposits::{DepositGenerator, DepositsFile};
use vs_worldgen::geology::{generate_geo_province_map, Provinces};
use vs_worldgen::landforms::generate_landform_map;
use vs_worldgen::ocean::generate_ocean_map;
use vs_worldgen::rockstrata::{RockStrataFile, RockStrataGenerator};
use vs_worldgen::terrain::{
    fill_chunk_blocks, generate_chunk_heights, TerrainBlockIds, TerrainMaps,
};
use vs_worldgen::upheaval::generate_upheaval_map;
use vs_worldgen::{generate_beach_map, generate_biome_map, generate_forest_map};

struct Reg {
    code_by_id: HashMap<i32, String>,
    id_by_code: HashMap<String, i32>,
    material: HashMap<i32, i32>,
    fertility: HashMap<i32, i32>,
    liquid: HashMap<i32, bool>,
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
    fn is_liquid(&self, id: i32) -> bool {
        self.liquid.get(&id).copied().unwrap_or(false)
    }
    fn blocks_matching(&self, pattern: &str) -> Vec<i32> {
        let mut out: Vec<i32> = self
            .code_by_id
            .iter()
            .filter(|(_, code)| wildcard_match(pattern, code))
            .map(|(id, _)| *id)
            .collect();
        out.sort();
        out
    }
    fn side_solid_up(&self, id: i32) -> bool {
        matches!(self.code_by_id.get(&id).map(String::as_str), Some(code) if !code.contains("tallgrass") && !code.contains("flower"))
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let mut p = 0usize;
    let mut t = 0usize;
    let pb = pattern.as_bytes();
    let tb = text.as_bytes();
    let mut star = None;
    let mut match_pos = 0usize;
    while t < tb.len() {
        if p < pb.len() && (pb[p] == b'?' || pb[p] == tb[t]) {
            p += 1;
            t += 1;
        } else if p < pb.len() && pb[p] == b'*' {
            star = Some(p);
            match_pos = t;
            p += 1;
        } else if let Some(sp) = star {
            p = sp + 1;
            match_pos += 1;
            t = match_pos;
        } else {
            return false;
        }
    }
    while p < pb.len() && pb[p] == b'*' {
        p += 1;
    }
    p == pb.len()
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
fn registry() -> Reg {
    let text = fs::read_to_string("/tmp/opencode/vswgen/blockids.tsv").unwrap();
    let mut r = Reg {
        code_by_id: HashMap::new(),
        id_by_code: HashMap::new(),
        material: HashMap::new(),
        fertility: HashMap::new(),
        liquid: HashMap::new(),
    };
    for line in text.lines() {
        let c: Vec<&str> = line.split('\t').collect();
        if c.len() < 4 {
            continue;
        }
        let id: i32 = c[0].parse().unwrap();
        let code = c[1].to_string();
        r.code_by_id.insert(id, code.clone());
        r.id_by_code.insert(code.clone(), id);
        r.material.insert(id, c[2].parse().unwrap());
        r.fertility.insert(id, c[3].parse().unwrap());
        r.liquid
            .insert(id, code.contains("water") || code.contains("lava"));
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
    let provinces = Provinces::vanilla(256);
    let geo = generate_geo_province_map(seed, 1000, 1000);
    gen.apply(
        16000,
        16000,
        &provinces,
        Map2D::new(&geo, 14, 3, 8),
        &sm,
        &mut col,
        &reg,
    );
    let mut caves = CaveGenerator::new(
        seed,
        256,
        110,
        cfg.clone(),
        CaveBlockIds {
            basalt: bi("rock-basalt"),
            lava: bi("lava-still-7"),
        },
    );
    caves.apply(16000, 16000, &mut col, &reg, &[]);
    let forest = generate_forest_map(seed, 1000, 1000, &maps.climate);
    let biome = generate_biome_map(seed, 1000, 1000, &maps.climate);
    let beach = generate_beach_map(seed, 1000, 1000);
    let blcfg: BlockLayerConfigJson =
        serde_json::from_str(include_str!("../data/blocklayers.json")).unwrap();
    let bl = BlockLayerGenerator::new(&blcfg, seed, &reg);
    let lm = LayerMaps {
        climate: Map2D::new(&maps.climate, 20, 2, 16),
        forest: Map2D::new(&forest, 17, 0, 16),
        beach: Map2D::new(&beach, 33, 0, 32),
        biome: Map2D::new(&biome, 17, 0, 16),
    };
    bl.apply(16000, 16000, &lm, &mut col, &reg);
    let mut deposits: DepositsFile =
        serde_json::from_str(include_str!("../data/deposits.json")).unwrap();
    deposits.variants.retain(|v| v.code == "crackedrock");
    let mut depgen = DepositGenerator::new(&deposits, seed, 256, &reg, cfg.clone());
    depgen.apply(
        16000,
        16000,
        &mut col,
        &reg,
        (1000, 1000),
        &std::collections::HashMap::new(),
    );
    let pre = read_dump("/tmp/opencode/vswgen/chunk_16000_16000_features.bin");
    let mut occ = 0;
    let mut fluid = 0;
    let mut ids = 0;
    let mut first = Vec::new();
    for y in 0..256 {
        for z in 0..32 {
            for x in 0..32 {
                let i = (y * 1024 + z * 32 + x) as usize;
                if (col.solid[i] != 0) != (pre.solid[i] != 0) {
                    occ += 1;
                    if first.len() < 12 {
                        first.push((x, y, z, col.solid[i], pre.solid[i]));
                    }
                }
                if col.fluid[i] != pre.fluid[i] {
                    fluid += 1;
                    if first.len() < 12 {
                        first.push((x, y, z, col.fluid[i], pre.fluid[i]));
                    }
                }
                if col.solid[i] != pre.solid[i] {
                    ids += 1;
                }
            }
        }
    }
    let rain = col
        .rain_height
        .iter()
        .zip(pre.rain.iter())
        .filter(|(a, b)| a != b)
        .count();
    let terrain = col
        .terrain_height
        .iter()
        .zip(pre.terrain.iter())
        .filter(|(a, b)| a != b)
        .count();
    let mut ours_c = 0;
    let mut off_c = 0;
    let mut both = 0;
    let mut only_ours = 0;
    let mut only_off = 0;
    for y in 0..256 {
        for z in 0..32 {
            for x in 0..32 {
                let i = (y * 1024 + z * 32 + x) as usize;
                let oc = reg
                    .code(col.solid[i])
                    .map(|c| c.contains("crackedrock"))
                    .unwrap_or(false);
                let fc = reg
                    .code(pre.solid[i])
                    .map(|c| c.contains("crackedrock"))
                    .unwrap_or(false);
                if oc {
                    ours_c += 1;
                }
                if fc {
                    off_c += 1;
                }
                if oc && fc {
                    both += 1;
                }
                if oc && !fc {
                    only_ours += 1;
                }
                if !oc && fc {
                    only_off += 1;
                }
            }
        }
    }
    println!("cracked ours {ours_c} official {off_c} both {both} only_ours {only_ours} only_official {only_off}");
    let mut olist = Vec::new();
    let mut flist = Vec::new();
    for y in 0..256 {
        for z in 0..32 {
            for x in 0..32 {
                let i = (y * 1024 + z * 32 + x) as usize;
                if reg
                    .code(col.solid[i])
                    .map(|c| c.contains("crackedrock"))
                    .unwrap_or(false)
                    && olist.len() < 10
                {
                    olist.push((x, y, z, col.solid[i]));
                }
                if reg
                    .code(pre.solid[i])
                    .map(|c| c.contains("crackedrock"))
                    .unwrap_or(false)
                    && flist.len() < 10
                {
                    flist.push((x, y, z, pre.solid[i]));
                }
            }
        }
    }
    println!("ours list {olist:?}");
    println!("off list {flist:?}");
    println!("occ {occ} fluid {fluid} ids {ids} rain {rain} terrain {terrain}");
    let mut ours_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for y in 0..256 {
        for z in 0..32 {
            for x in 0..32 {
                let i = (y * 1024 + z * 32 + x) as usize;
                if let Some(c) = reg.code(col.solid[i]) {
                    if c.contains("crackedrock") || c.contains("ore-") {
                        *ours_counts.entry(c.to_string()).or_insert(0) += 1;
                    }
                }
            }
        }
    }
    let mut cv: Vec<_> = ours_counts.into_iter().collect();
    cv.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for (c, n) in cv.into_iter().take(25) {
        println!("  ours {n} {c}");
    }
    let mut yh: std::collections::HashMap<i32, usize> = std::collections::HashMap::new();
    for y in 0..256 {
        for z in 0..32 {
            for x in 0..32 {
                let i = (y * 1024 + z * 32 + x) as usize;
                if let Some(c) = reg.code(col.solid[i]) {
                    if c.contains("crackedrock") {
                        *yh.entry(y).or_insert(0) += 1;
                    }
                }
            }
        }
    }
    let mut yv: Vec<_> = yh.into_iter().collect();
    yv.sort();
    println!("  yhist {yv:?}");
    let mut hist: std::collections::HashMap<(i32, i32), usize> = std::collections::HashMap::new();
    for y in 0..256 {
        for z in 0..32 {
            for x in 0..32 {
                let i = (y * 1024 + z * 32 + x) as usize;
                if col.solid[i] != pre.solid[i] {
                    *hist.entry((col.solid[i], pre.solid[i])).or_insert(0) += 1;
                }
            }
        }
    }
    let mut hv: Vec<_> = hist.into_iter().collect();
    hv.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for ((a, b), n) in hv.into_iter().take(20) {
        println!(
            "  {n} ours={a} {:?} official={b} {:?}",
            reg.code(a),
            reg.code(b)
        );
    }
    for (x, y, z, a, b) in first {
        println!(
            "  {x}/{y}/{z} ours={a} {:?} official={b} {:?}",
            reg.code(a),
            reg.code(b)
        );
    }
}
