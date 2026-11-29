use std::collections::HashMap;
use std::fs;

use vs_worldgen::blocklayers::{
    BlockLayerConfigJson, BlockLayerGenerator, BlockRegistry, ChunkColumn, LayerMaps, Map2D,
};

struct Reg {
    code_by_id: HashMap<i32, String>,
    id_by_code: HashMap<String, i32>,
    material: HashMap<i32, i32>,
    fertility: HashMap<i32, i32>,
}

impl BlockRegistry for Reg {
    fn id(&self, code: &str) -> Option<i32> {
        self.id_by_code.get(code).copied()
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

struct Dump {
    solid: Vec<i32>,
    fluid: Vec<i32>,
    rain: Vec<u16>,
    terrain: Vec<u16>,
    top_rock: Vec<i32>,
    maps: Vec<Option<(usize, usize, usize, Vec<i32>)>>,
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

fn read_dump(path: &str) -> Dump {
    let b = fs::read(path).unwrap();
    let mut o = 8;
    let _x = read_u32(&b, &mut o);
    let _z = read_u32(&b, &mut o);
    let nchunks = read_u32(&b, &mut o) as usize;
    let _smooth = read_u32(&b, &mut o);
    o += 8 * 1024 * 2;
    let rain: Vec<u16> = (0..1024).map(|_| read_u16(&b, &mut o)).collect();
    let terrain: Vec<u16> = (0..1024).map(|_| read_u16(&b, &mut o)).collect();
    let top_rock: Vec<i32> = (0..1024).map(|_| read_i32(&b, &mut o)).collect();
    let nc = read_u32(&b, &mut o) as usize;
    assert_eq!(nc, nchunks);
    let mut solid = Vec::with_capacity(nc * 32768);
    let mut fluid = Vec::with_capacity(nc * 32768);
    for _ in 0..nc {
        for _ in 0..32768 {
            solid.push(read_i32(&b, &mut o));
        }
        for _ in 0..32768 {
            fluid.push(read_i32(&b, &mut o));
        }
    }
    let mut maps = Vec::new();
    for _ in 0..9 {
        let present = read_u32(&b, &mut o);
        if present == 0 {
            maps.push(None);
            continue;
        }
        let size = read_u32(&b, &mut o) as usize;
        let pad = read_u32(&b, &mut o) as usize;
        let pad2 = read_u32(&b, &mut o) as usize;
        let len = read_u32(&b, &mut o) as usize;
        let data = (0..len).map(|_| read_i32(&b, &mut o)).collect();
        maps.push(Some((size, pad, pad2, data)));
    }
    Dump {
        solid,
        fluid,
        rain,
        terrain,
        top_rock,
        maps,
    }
}

fn registry() -> Reg {
    let text = fs::read_to_string("/tmp/opencode/vswgen/blockids.tsv").unwrap();
    let mut reg = Reg {
        code_by_id: HashMap::new(),
        id_by_code: HashMap::new(),
        material: HashMap::new(),
        fertility: HashMap::new(),
    };
    for line in text.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 6 {
            continue;
        }
        let id: i32 = cols[0].parse().unwrap();
        let code = cols[1].to_string();
        reg.code_by_id.insert(id, code.clone());
        reg.id_by_code.insert(code, id);
        reg.material.insert(id, cols[2].parse().unwrap());
        reg.fertility.insert(id, cols[3].parse().unwrap());
    }
    reg
}

fn main() {
    let reg = registry();
    let config: BlockLayerConfigJson =
        serde_json::from_str(include_str!("../data/blocklayers.json")).unwrap();
    let pre = read_dump("/tmp/opencode/vswgen/chunk_16000_16000_prelayers.bin");
    let post = read_dump("/tmp/opencode/vswgen/chunk_16000_16000_postlayers.bin");
    let mut column = ChunkColumn::new(256);
    column.solid = pre.solid.clone();
    column.fluid = pre.fluid.clone();
    column.rain_height = pre.rain.clone();
    column.terrain_height = pre.terrain.clone();
    let map = |i: usize| {
        let m = pre.maps[i].as_ref().unwrap();
        Map2D::new(&m.3, m.0, m.1, m.0 - m.1 - m.2)
    };
    let maps = LayerMaps {
        climate: map(0),
        forest: map(5),
        beach: map(7),
        biome: map(8),
    };
    let gen = BlockLayerGenerator::new(&config, 1_747_390_210, &reg);
    gen.apply(16000, 16000, &maps, &mut column, &reg);

    let mut solid_mismatch = 0;
    let mut fluid_mismatch = 0;
    let mut first = Vec::new();
    for y in 0..256 {
        for z in 0..32 {
            for x in 0..32 {
                let i = (y * 1024 + z * 32 + x) as usize;
                if column.solid[i] != post.solid[i] {
                    solid_mismatch += 1;
                    if first.len() < 20 {
                        first.push((x, y, z, column.solid[i], post.solid[i]));
                    }
                }
                if column.fluid[i] != post.fluid[i] {
                    fluid_mismatch += 1;
                }
            }
        }
    }
    let rain_mismatch = column
        .rain_height
        .iter()
        .zip(post.rain.iter())
        .filter(|(a, b)| a != b)
        .count();
    let terrain_mismatch = column
        .terrain_height
        .iter()
        .zip(post.terrain.iter())
        .filter(|(a, b)| a != b)
        .count();
    let top_mismatch = column
        .top_rock
        .iter()
        .zip(post.top_rock.iter())
        .filter(|(a, b)| a != b)
        .count();
    println!("solid {solid_mismatch} fluid {fluid_mismatch} rain {rain_mismatch} terrain {terrain_mismatch} top {top_mismatch}");
    for (x, y, z, a, b) in first {
        println!(
            "  {x}/{y}/{z} ours={a} {:?} official={b} {:?}",
            reg.code(a),
            reg.code(b)
        );
    }
}
