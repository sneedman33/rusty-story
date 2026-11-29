use std::collections::HashMap;
use std::rc::Rc;
use vs_worldgen::blocklayers::{BlockLayerConfigJson, BlockRegistry, LakeBedLayer, Map2D};
use vs_worldgen::climate::{generate_climate_map, ClimateConfig};
use vs_worldgen::noise::LcgRandom;
use vs_worldgen::ponds::{PondSystem, PondWorld};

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
    rain: Vec<u16>,
    terrain: Vec<u16>,
    top_rock: Vec<i32>,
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
    let rain: Vec<u16> = (0..1024)
        .map(|_| {
            let v = u16::from_le_bytes(b[o..o + 2].try_into().unwrap());
            o += 2;
            v
        })
        .collect();
    let terrain: Vec<u16> = (0..1024)
        .map(|_| {
            let v = u16::from_le_bytes(b[o..o + 2].try_into().unwrap());
            o += 2;
            v
        })
        .collect();
    let top_rock: Vec<i32> = (0..1024)
        .map(|_| {
            let v = i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
            o += 4;
            v
        })
        .collect();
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
        rain,
        terrain,
        top_rock,
    }
}

struct Grid {
    chunks: HashMap<(i32, i32), Dump>,
    reg: Rc<Reg>,
    climate: Vec<i32>,
    water: i32,
    ice: i32,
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

impl PondWorld for Grid {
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
    fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if let Some(c) = self.chunk_mut(x, z) {
            c.solid[Self::idx(x, y, z)] = id;
        }
    }
    fn set_fluid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if let Some(c) = self.chunk_mut(x, z) {
            c.fluid[Self::idx(x, y, z)] = id;
        }
    }
    fn rain_height(&self, x: i32, z: i32) -> i32 {
        self.chunk(x, z)
            .map(|c| c.rain[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] as i32)
            .unwrap_or(0)
    }
    fn set_rain_height(&mut self, x: i32, z: i32, y: i32) {
        if let Some(c) = self.chunk_mut(x, z) {
            c.rain[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] = y as u16;
        }
    }
    fn worldgen_terrain_height(&self, x: i32, z: i32) -> i32 {
        self.chunk(x, z)
            .map(|c| c.terrain[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] as i32)
            .unwrap_or(0)
    }
    fn top_rock_id(&self, x: i32, z: i32) -> i32 {
        self.chunk(x, z)
            .map(|c| c.top_rock[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize])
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
    fn water_block_id(&self) -> i32 {
        self.water
    }
    fn lake_ice_block_id(&self) -> i32 {
        self.ice
    }
    fn block_material(&self, id: i32) -> i32 {
        self.reg.material(id)
    }
    fn block_is_liquid(&self, id: i32) -> bool {
        matches!(
            self.reg.code_by_id.get(&id).map(String::as_str),
            Some(c) if c.starts_with("water-")
                || c.starts_with("saltwater-")
                || c.starts_with("boilingwater")
                || c.starts_with("lava-")
        )
    }
    fn liquid_barrier(&self, id: i32, face: usize, _x: i32, _y: i32, _z: i32) -> f32 {
        if id == 0 {
            return 0.0;
        }
        if self
            .reg
            .side_solid
            .get(&id)
            .map(|s| s[face.min(5)])
            .unwrap_or(false)
        {
            1.0
        } else {
            0.0
        }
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
    let ice = *reg.id_by_code.get("lakeice").unwrap();
    let mut chunks = HashMap::new();
    for dz in -2..=2 {
        for dx in -2..=2 {
            let x = cx + dx;
            let z = cz + dz;
            chunks.insert(
                (x, z),
                read_dump(&format!("{dir}/chunk_{x}_{z}_preponds.bin")),
            );
        }
    }
    let cfg = ClimateConfig::realistic(1747390210, 1024000, 100000, "temperate");
    let climate = generate_climate_map(&cfg, 1000, 1000);
    let blcfg: BlockLayerConfigJson =
        serde_json::from_str(include_str!("../data/blocklayers.json")).unwrap();
    let lakebed = LakeBedLayer::from_json(&blcfg.lakebedlayer, &reg);
    let reg = Rc::new(reg);
    let mut world = Grid {
        chunks,
        reg: reg.clone(),
        climate,
        water,
        ice,
    };
    // Replay every pond pass in the order the official server ran them.
    let order_text = std::fs::read_to_string(format!("{dir}/stage_order.log")).unwrap_or_default();
    let mut order: Vec<(i32, i32)> = Vec::new();
    for line in order_text.lines() {
        let mut parts = line.split('\t');
        if parts.next() != Some("preponds") {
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
    let mut ponds = PondSystem::new(1747390210);
    for (x, z) in &order {
        ponds.process_chunk(&mut world, reg.as_ref(), &lakebed, *x, *z);
    }
    let mut total_solid = 0;
    let mut total_fluid = 0;
    let mut total_rain = 0;
    let mut total_terrain = 0;
    for (x, z) in &order {
        if (x - cx).abs() > 1 || (z - cz).abs() > 1 {
            continue;
        }
        let official = read_dump(&format!("{dir}/chunk_{x}_{z}_postponds.bin"));
        let dump = world.chunks.get(&(*x, *z)).unwrap();
        let mut solid_diff = 0;
        let mut fluid_diff = 0;
        let mut rain_diff = 0;
        let mut terrain_diff = 0;
        for i in 0..1024 * 256usize {
            if dump.solid[i] != official.solid[i] {
                if solid_diff < 6 {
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
                if fluid_diff < 6 {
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
        for i in 0..1024usize {
            if dump.rain[i] != official.rain[i] {
                if rain_diff < 6 {
                    println!(
                        "{x}/{z} rain {}/{} ours={} official={}",
                        i % 32,
                        i / 32,
                        dump.rain[i],
                        official.rain[i]
                    );
                }
                rain_diff += 1;
            }
            if dump.terrain[i] != official.terrain[i] {
                if terrain_diff < 6 {
                    println!(
                        "{x}/{z} terrain {}/{} ours={} official={}",
                        i % 32,
                        i / 32,
                        dump.terrain[i],
                        official.terrain[i]
                    );
                }
                terrain_diff += 1;
            }
        }
        println!("ponds {x}/{z} solid_diff={solid_diff} fluid_diff={fluid_diff} rain_diff={rain_diff} terrain_diff={terrain_diff}");
        total_solid += solid_diff;
        total_fluid += fluid_diff;
        total_rain += rain_diff;
        total_terrain += terrain_diff;
    }
    println!(
        "ponds total solid_diff={total_solid} fluid_diff={total_fluid} rain_diff={total_rain} terrain_diff={total_terrain} chunks={}",
        order.len()
    );
}
