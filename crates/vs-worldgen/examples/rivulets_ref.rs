use std::collections::HashMap;
use vs_worldgen::blocklayers::{BlockRegistry, Map2D};
use vs_worldgen::climate::{generate_climate_map, ClimateConfig};
use vs_worldgen::rivulets::{RivuletSystem, RivuletWorld};

struct Reg {
    code_by_id: HashMap<i32, String>,
    id_by_code: HashMap<String, i32>,
    material: HashMap<i32, i32>,
    side_solid: HashMap<i32, [bool; 6]>,
}
impl BlockRegistry for Reg {
    fn id(&self, c: &str) -> Option<i32> {
        self.id_by_code.get(c).copied()
    }
    fn code(&self, id: i32) -> Option<&str> {
        self.code_by_id.get(&id).map(String::as_str)
    }
    fn material(&self, id: i32) -> i32 {
        if id == 0 {
            0
        } else {
            self.material.get(&id).copied().unwrap_or(0)
        }
    }
    fn fertility(&self, id: i32) -> i32 {
        let _ = id;
        0
    }
}

struct Dump {
    solid: Vec<i32>,
    fluid: Vec<i32>,
    terrain: Vec<u16>,
}
fn read_dump(path: &str) -> Dump {
    let b = std::fs::read(path).unwrap();
    let mut o = 8;
    let u32v = |o: &mut usize| {
        let v = u32::from_le_bytes(b[*o..*o + 4].try_into().unwrap());
        *o += 4;
        v as usize
    };
    let _x = u32v(&mut o);
    let _z = u32v(&mut o);
    let nc = u32v(&mut o);
    let _s = u32v(&mut o);
    o += 8 * 1024 * 2;
    o += 1024 * 2;
    let terrain: Vec<u16> = (0..1024)
        .map(|_| {
            let v = u16::from_le_bytes(b[o..o + 2].try_into().unwrap());
            o += 2;
            v
        })
        .collect();
    o += 1024 * 4;
    let n = u32v(&mut o);
    assert_eq!(n, nc);
    let mut solid = Vec::with_capacity(n * 32768);
    let mut fluid = Vec::with_capacity(n * 32768);
    for _ in 0..n {
        for _ in 0..32768 {
            solid.push(i32::from_le_bytes(b[o..o + 4].try_into().unwrap()));
            o += 4;
        }
        for _ in 0..32768 {
            fluid.push(i32::from_le_bytes(b[o..o + 4].try_into().unwrap()));
            o += 4;
        }
    }
    Dump {
        solid,
        fluid,
        terrain,
    }
}

struct Grid {
    chunks: HashMap<(i32, i32), Dump>,
    reg: Reg,
    climate: Vec<i32>,
    water: i32,
    rapid: i32,
    lava: i32,
}
impl Grid {
    fn idx(x: i32, y: i32, z: i32) -> usize {
        (y * 1024 + z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize
    }
    fn chunk(&self, x: i32, z: i32) -> Option<&Dump> {
        self.chunks.get(&(x.div_euclid(32), z.div_euclid(32)))
    }
    fn chunk_mut(&mut self, x: i32, z: i32) -> Option<&mut Dump> {
        self.chunks.get_mut(&(x.div_euclid(32), z.div_euclid(32)))
    }
}

impl RivuletWorld for Grid {
    fn map_size_y(&self) -> i32 {
        256
    }
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.chunks.contains_key(&(chunk_x, chunk_z))
    }
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        if !(0..256).contains(&y) {
            return 0;
        }
        self.chunk(x, z)
            .map(|c| c.solid[Self::idx(x, y, z)])
            .unwrap_or(0)
    }
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        if !(0..256).contains(&y) {
            return 0;
        }
        self.chunk(x, z)
            .map(|c| c.fluid[Self::idx(x, y, z)])
            .unwrap_or(0)
    }
    fn set_solid_air(&mut self, x: i32, y: i32, z: i32) {
        if let Some(c) = self.chunk_mut(x, z) {
            c.solid[Self::idx(x, y, z)] = 0;
        }
    }
    fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if let Some(c) = self.chunk_mut(x, z) {
            c.fluid[Self::idx(x, y, z)] = id;
        }
    }
    fn terrain_height(&self, x: i32, z: i32) -> i32 {
        self.chunk(x, z)
            .map(|c| c.terrain[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] as i32)
            .unwrap_or(0)
    }
    fn climate_corners(&self, chunk_x: i32, chunk_z: i32) -> [i32; 4] {
        let map = Map2D::new(&self.climate, 20, 2, 16);
        let rx = chunk_x.rem_euclid(16);
        let rz = chunk_z.rem_euclid(16);
        [
            map.get_unpadded_int(rx, rz),
            map.get_unpadded_int(rx + 1, rz),
            map.get_unpadded_int(rx, rz + 1),
            map.get_unpadded_int(rx + 1, rz + 1),
        ]
    }
    fn block_material(&self, id: i32) -> i32 {
        self.reg.material(id)
    }
    fn side_solid_all(&self, id: i32) -> bool {
        self.reg
            .side_solid
            .get(&id)
            .map(|s| s.iter().all(|v| *v))
            .unwrap_or(false)
    }
    fn water_block_id(&self) -> i32 {
        self.water
    }
    fn rapid_water_block_id(&self) -> i32 {
        self.rapid
    }
    fn lava_block_id(&self) -> i32 {
        self.lava
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cx: i32 = args.get(1).map(|s| s.parse().unwrap()).unwrap_or(16008);
    let cz: i32 = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(16010);
    let dir = args
        .get(3)
        .cloned()
        .unwrap_or_else(|| "/tmp/opencode/vswgen4".to_string());
    let mut reg = Reg {
        code_by_id: HashMap::new(),
        id_by_code: HashMap::new(),
        material: HashMap::new(),
        side_solid: HashMap::new(),
    };
    for line in std::fs::read_to_string("/tmp/opencode/vswgen3/blockids.tsv")
        .unwrap()
        .lines()
    {
        let p: Vec<&str> = line.split('\t').collect();
        if p.len() < 7 {
            continue;
        }
        let id: i32 = p[0].parse().unwrap();
        let code = p[1].to_string();
        reg.code_by_id.insert(id, code.clone());
        reg.id_by_code.insert(code, id);
        reg.material.insert(id, p[2].parse().unwrap());
        if p.len() >= 13 {
            reg.side_solid.insert(
                id,
                [
                    p[7] == "1",
                    p[8] == "1",
                    p[9] == "1",
                    p[10] == "1",
                    p[11] == "1",
                    p[12] == "1",
                ],
            );
        } else {
            reg.side_solid.insert(id, [p[5] == "1"; 6]);
        }
    }
    let water = *reg.id_by_code.get("water-still-7").unwrap();
    let rapid = *reg.id_by_code.get("rapidwater-still-7").unwrap();
    let lava = *reg.id_by_code.get("lava-still-7").unwrap();
    let mut chunks = HashMap::new();
    for dz in -2..=2 {
        for dx in -2..=2 {
            let x = cx + dx;
            let z = cz + dz;
            chunks.insert(
                (x, z),
                read_dump(&format!("{dir}/chunk_{x}_{z}_prerivulets.bin")),
            );
        }
    }
    let cfg = ClimateConfig::realistic(1747390210, 1024000, 100000, "temperate");
    let climate = generate_climate_map(&cfg, 1000, 1000);
    let mut world = Grid {
        chunks,
        reg,
        climate,
        water,
        rapid,
        lava,
    };
    let order_text = std::fs::read_to_string(format!("{dir}/stage_order.log")).unwrap_or_default();
    let mut order: Vec<(i32, i32)> = Vec::new();
    for line in order_text.lines() {
        let mut parts = line.split('\t');
        if parts.next() != Some("prerivulets") {
            continue;
        }
        let Some(coords) = parts.next() else { continue };
        let Some((x, z)) = coords.split_once(',') else {
            continue;
        };
        let (Ok(x), Ok(z)) = (x.parse::<i32>(), z.parse::<i32>()) else {
            continue;
        };
        if (x - cx).abs() <= 2 && (z - cz).abs() <= 2 {
            order.push((x, z));
        }
    }
    if order.is_empty() {
        order.push((cx, cz));
    }
    let mut system = RivuletSystem::new(1747390210);
    for (x, z) in &order {
        system.process_chunk(&mut world, *x, *z);
    }
    let mut total_solid = 0;
    let mut total_fluid = 0;
    for (x, z) in &order {
        if (x - cx).abs() > 1 || (z - cz).abs() > 1 {
            continue;
        }
        let official = read_dump(&format!("{dir}/chunk_{x}_{z}_postrivulets.bin"));
        let dump = world.chunks.get(&(*x, *z)).unwrap();
        let mut solid_diff = 0;
        let mut fluid_diff = 0;
        for i in 0..1024 * 256usize {
            if dump.solid[i] != official.solid[i] {
                if solid_diff < 8 {
                    println!(
                        "{x}/{z} solid {}/{}/{} ours={:?} official={:?}",
                        i % 32,
                        i / 1024,
                        (i / 32) % 32,
                        world.reg.code(dump.solid[i]),
                        world.reg.code(official.solid[i])
                    );
                }
                solid_diff += 1;
            }
            if dump.fluid[i] != official.fluid[i] {
                if fluid_diff < 8 {
                    println!(
                        "{x}/{z} fluid {}/{}/{} ours={:?} official={:?}",
                        i % 32,
                        i / 1024,
                        (i / 32) % 32,
                        world.reg.code(dump.fluid[i]),
                        world.reg.code(official.fluid[i])
                    );
                }
                fluid_diff += 1;
            }
        }
        println!("rivulets {x}/{z} solid_diff={solid_diff} fluid_diff={fluid_diff}");
        total_solid += solid_diff;
        total_fluid += fluid_diff;
    }
    println!(
        "rivulets total solid_diff={total_solid} fluid_diff={total_fluid} chunks={}",
        order.len()
    );
}
