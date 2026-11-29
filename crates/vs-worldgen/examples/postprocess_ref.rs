use std::collections::HashMap;
use vs_worldgen::postprocess::{FloatingBlockCleaner, PostProcessWorld};

struct Dump {
    solid: Vec<i32>,
    fluid: Vec<i32>,
    rain: Vec<u16>,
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
        rain,
        terrain,
    }
}

struct World {
    solid: Vec<i32>,
    fluid: Vec<i32>,
    rain: Vec<i32>,
    terrain: Vec<i32>,
    y_max: i32,
    rain_perm: HashMap<i32, bool>,
    side_solid_up: HashMap<i32, bool>,
}

impl World {
    fn idx(x: i32, y: i32, z: i32) -> usize {
        ((y * 1024) + z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize
    }
}

impl PostProcessWorld for World {
    fn map_size_y(&self) -> i32 {
        256
    }
    fn get_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        self.solid[Self::idx(x, y, z)]
    }
    fn get_occupied(&self, x: i32, y: i32, z: i32) -> i32 {
        let id = self.get_solid(x, y, z);
        if id != 0 {
            id
        } else {
            self.fluid[Self::idx(x, y, z)]
        }
    }
    fn get_fluid_or_solid(&self, x: i32, y: i32, z: i32) -> i32 {
        let f = self.fluid[Self::idx(x, y, z)];
        if f != 0 {
            f
        } else {
            self.solid[Self::idx(x, y, z)]
        }
    }
    fn set_solid(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.solid[Self::idx(x, y, z)] = id;
    }
    fn rain_permeable(&self, id: i32) -> bool {
        *self.rain_perm.get(&id).unwrap_or(&false)
    }
    fn side_solid_up(&self, id: i32) -> bool {
        *self.side_solid_up.get(&id).unwrap_or(&false)
    }
    fn rain_height(&self, x: i32, z: i32) -> i32 {
        self.rain[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize]
    }
    fn set_rain_height(&mut self, x: i32, z: i32, y: i32) {
        self.rain[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] = y;
    }
    fn worldgen_terrain_height(&self, x: i32, z: i32) -> i32 {
        self.terrain[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize]
    }
    fn set_worldgen_terrain_height(&mut self, x: i32, z: i32, y: i32) {
        self.terrain[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] = y;
    }
    fn chunk_y_max(&self, _cx: i32, _cz: i32) -> i32 {
        self.y_max
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cx: i32 = args.get(1).map(|s| s.parse().unwrap()).unwrap_or(16001);
    let cz: i32 = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(16004);
    let dir = args
        .get(3)
        .cloned()
        .unwrap_or_else(|| "/tmp/opencode/vswgen4".to_string());
    let pre = read_dump(&format!("{dir}/chunk_{cx}_{cz}_postlayers.bin"));
    let pre_caves = read_dump(&format!("{dir}/chunk_{cx}_{cz}_precaves.bin"));
    let official = read_dump(&format!("{dir}/chunk_{cx}_{cz}_postprocess.bin"));
    let mut rain_perm = HashMap::new();
    let mut side_solid_up = HashMap::new();
    for line in std::fs::read_to_string("/tmp/opencode/vswgen3/blockids.tsv")
        .unwrap()
        .lines()
    {
        let p: Vec<&str> = line.split('\t').collect();
        if p.len() < 7 {
            continue;
        }
        let id: i32 = p[0].parse().unwrap();
        rain_perm.insert(id, p[4] == "1");
        side_solid_up.insert(id, p[5] == "1");
    }
    let mut world = World {
        solid: pre.solid,
        fluid: pre.fluid,
        rain: pre.rain.iter().map(|v| *v as i32).collect(),
        terrain: pre.terrain.iter().map(|v| *v as i32).collect(),
        y_max: *pre_caves.rain.iter().max().unwrap() as i32,
        rain_perm,
        side_solid_up,
    };
    let mut cleaner = FloatingBlockCleaner::new();
    cleaner.process_chunk_column(&mut world, cx, cz);
    let mut solid_diff = 0;
    let mut fluid_diff = 0;
    let mut rain_diff = 0;
    let mut terrain_diff = 0;
    for i in 0..1024 * 256usize {
        let y = (i / 1024) as i32;
        if world.solid[i] != official.solid[i] {
            if solid_diff < 12 {
                println!(
                    "solid {}/{}/{} ours={} official={}",
                    i % 32,
                    y,
                    (i / 32) % 32,
                    world.solid[i],
                    official.solid[i]
                );
            }
            solid_diff += 1;
        }
        if world.fluid[i] != official.fluid[i] {
            if fluid_diff < 12 {
                println!(
                    "fluid {}/{}/{} ours={} official={}",
                    i % 32,
                    y,
                    (i / 32) % 32,
                    world.fluid[i],
                    official.fluid[i]
                );
            }
            fluid_diff += 1;
        }
    }
    for i in 0..1024usize {
        if world.rain[i] != official.rain[i] as i32 {
            if rain_diff < 12 {
                println!(
                    "rain {}/{} ours={} official={}",
                    i % 32,
                    i / 32,
                    world.rain[i],
                    official.rain[i]
                );
            }
            rain_diff += 1;
        }
        if world.terrain[i] != official.terrain[i] as i32 {
            if terrain_diff < 12 {
                println!(
                    "terrain {}/{} ours={} official={}",
                    i % 32,
                    i / 32,
                    world.terrain[i],
                    official.terrain[i]
                );
            }
            terrain_diff += 1;
        }
    }
    println!(
        "postprocess {cx}/{cz} yMax={} solid_diff={solid_diff} fluid_diff={fluid_diff} rain_diff={rain_diff} terrain_diff={terrain_diff}",
        world.y_max
    );
}
