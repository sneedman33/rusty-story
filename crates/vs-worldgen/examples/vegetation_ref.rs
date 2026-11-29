use std::collections::HashMap;
use std::rc::Rc;
use vs_worldgen::blocklayers::{BlockRegistry, ChunkColumn, Map2D};
use vs_worldgen::climate::{
    get_fertility_from_unscaled_temp, get_rain_fall, get_scaled_adjusted_temperature_float,
    worldgen_climate_at, ClimateCondition,
};
use vs_worldgen::forestfloor::ForestFloorSystem;
use vs_worldgen::noise::LcgRandom;
use vs_worldgen::patches::{BlockPatchConfig, PatchWorld, TreeType};
use vs_worldgen::tree_properties::TreeSupplier;
use vs_worldgen::treegen::TreeWorld;
use vs_worldgen::vegetation::{generate_patches, generate_shrubs, generate_trees};

struct Reg {
    code_by_id: HashMap<i32, String>,
    id_by_code: HashMap<String, i32>,
    material: HashMap<i32, i32>,
    fertility: HashMap<i32, i32>,
    rain_perm: HashMap<i32, bool>,
    side_solid: HashMap<i32, [bool; 6]>,
    replaceable: HashMap<i32, i32>,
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
        self.fertility.get(&id).copied().unwrap_or(0)
    }
    fn is_liquid(&self, id: i32) -> bool {
        self.fluid_code(id).is_some()
    }
    fn rain_permeable(&self, id: i32) -> bool {
        self.rain_perm.get(&id).copied().unwrap_or(false)
    }
    fn fluid_code(&self, id: i32) -> Option<&str> {
        match self.code_by_id.get(&id).map(String::as_str) {
            Some(c) if c.starts_with("water-") => Some("water"),
            Some(c) if c.starts_with("saltwater-") => Some("saltwater"),
            _ => None,
        }
    }
    fn blocks_matching(&self, p: &str) -> Vec<i32> {
        let mut v: Vec<i32> = self
            .code_by_id
            .iter()
            .filter(|(_, c)| wildcard(p, c))
            .map(|(id, _)| *id)
            .collect();
        v.sort();
        v
    }
    fn side_solid_up(&self, id: i32) -> bool {
        self.side_solid.get(&id).map(|s| s[4]).unwrap_or(false)
    }
    fn can_attach_up(&self, id: i32) -> bool {
        self.side_solid.get(&id).map(|s| s[4]).unwrap_or(false)
    }
    fn replaceable(&self, id: i32) -> i32 {
        if id == 0 {
            9999
        } else {
            self.replaceable.get(&id).copied().unwrap_or(0)
        }
    }
}
fn wildcard(p: &str, t: &str) -> bool {
    if p == "*" {
        return true;
    }
    let (mut pi, mut ti) = (0, 0);
    let (pb, tb) = (p.as_bytes(), t.as_bytes());
    let mut star = None;
    let mut mp = 0;
    while ti < tb.len() {
        if pi < pb.len() && (pb[pi] == b'?' || pb[pi] == tb[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pb.len() && pb[pi] == b'*' {
            star = Some(pi);
            mp = ti;
            pi += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mp += 1;
            ti = mp;
        } else {
            return false;
        }
    }
    while pi < pb.len() && pb[pi] == b'*' {
        pi += 1;
    }
    pi == pb.len()
}

struct Dump {
    rain: Vec<u16>,
    terrain: Vec<u16>,
    solid: Vec<i32>,
    maps: Vec<Option<MapOwned>>,
}
struct MapOwned {
    size: usize,
    pad: usize,
    data: Vec<i32>,
}
fn read_dump(path: &str) -> Dump {
    let b = std::fs::read(path).unwrap();
    let mut o = 8;
    let mut u32 = |o: &mut usize| {
        let v = u32::from_le_bytes(b[*o..*o + 4].try_into().unwrap());
        *o += 4;
        v as usize
    };
    let _x = u32(&mut o);
    let _z = u32(&mut o);
    let nc = u32(&mut o);
    let _s = u32(&mut o);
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
    let n = u32(&mut o);
    assert_eq!(n, nc);
    let mut solid = Vec::with_capacity(n * 32768);
    for _ in 0..n {
        for _ in 0..32768 {
            solid.push(i32::from_le_bytes(b[o..o + 4].try_into().unwrap()));
            o += 4;
        }
        o += 32768 * 4;
    }
    let mut maps = Vec::new();
    for _ in 0..9 {
        let present = u32(&mut o);
        if present == 0 {
            maps.push(None);
            continue;
        }
        let size = u32(&mut o);
        let pad = u32(&mut o);
        let _pad2 = u32(&mut o);
        let ln = u32(&mut o);
        let data: Vec<i32> = (0..ln)
            .map(|_| {
                let v = i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
                o += 4;
                v
            })
            .collect();
        maps.push(Some(MapOwned { size, pad, data }));
    }
    Dump {
        rain,
        terrain,
        solid,
        maps,
    }
}

fn read_patch_maps(path: &str) -> HashMap<String, MapOwned> {
    let b = std::fs::read(path).unwrap();
    let mut o = 0;
    let mut u32 = |o: &mut usize| {
        let v = u32::from_le_bytes(b[*o..*o + 4].try_into().unwrap());
        *o += 4;
        v as usize
    };
    let count = u32(&mut o);
    let mut out = HashMap::new();
    for _ in 0..count {
        let len = u32(&mut o);
        let code = String::from_utf8(b[o..o + len].to_vec()).unwrap();
        o += len;
        let size = u32(&mut o);
        let pad = u32(&mut o);
        let _pad2 = u32(&mut o);
        let n = u32(&mut o);
        let data: Vec<i32> = (0..n)
            .map(|_| {
                let v = i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
                o += 4;
                v
            })
            .collect();
        out.insert(code, MapOwned { size, pad, data });
    }
    out
}

const CHUNK: usize = 262144;

struct ValWorld {
    columns: HashMap<(i32, i32), ChunkColumn>,
    reg: Rc<Reg>,
    climate_map: MapOwned,
    forest_map: MapOwned,
    shrub_map: MapOwned,
    placed: usize,
    patch_maps: HashMap<String, MapOwned>,
}

impl ValWorld {
    fn climate(&self, x: i32, y: i32, z: i32) -> ClimateCondition {
        let cm = Map2D::new(
            &self.climate_map.data,
            self.climate_map.size,
            self.climate_map.pad,
            16,
        );
        let fm = Map2D::new(
            &self.forest_map.data,
            self.forest_map.size,
            self.forest_map.pad,
            16,
        );
        let sm = Map2D::new(
            &self.shrub_map.data,
            self.shrub_map.size,
            self.shrub_map.pad,
            32,
        );
        worldgen_climate_at((x, y, z), 512, 256, 110, cm, fm, sm)
    }
    fn rebuild_heights(&mut self, center_rain: Option<&[u16]>, center_terrain: Option<&[u16]>) {
        for ((cx, cz), col) in self.columns.iter_mut() {
            for z in 0..32 {
                for x in 0..32 {
                    let idx = (z * 32 + x) as usize;
                    let mut rain = 0u16;
                    let mut terrain = 0u16;
                    let mut rs = false;
                    let mut ts = false;
                    for y in (0..256).rev() {
                        let id = col.get_block(x, y, z);
                        if id != 0 && !rs && !self.reg.rain_perm.get(&id).copied().unwrap_or(false)
                        {
                            rain = y as u16;
                            rs = true;
                        }
                        if id != 0 && !ts {
                            let mat = self.reg.material.get(&id).copied().unwrap_or(0);
                            let code = self.reg.code(id).unwrap_or("");
                            let is_terrain = matches!(mat, 1 | 2 | 3 | 6 | 7 | 9 | 10 | 12 | 15)
                                && !code.starts_with("log-")
                                && !code.starts_with("leaves");
                            if is_terrain {
                                terrain = y as u16;
                                ts = true;
                            }
                        }
                        if rs && ts {
                            break;
                        }
                    }
                    col.rain_height[idx] = rain;
                    col.terrain_height[idx] = terrain;
                }
            }
            if *cx == 16001 && *cz == 16001 {
                if let Some(r) = center_rain {
                    col.rain_height.copy_from_slice(r);
                }
                if let Some(t) = center_terrain {
                    col.terrain_height.copy_from_slice(t);
                }
            }
        }
    }
}

impl PatchWorld for ValWorld {
    fn map_size_y(&self) -> i32 {
        256
    }
    fn get_block(&self, x: i32, y: i32, z: i32) -> i32 {
        if y < 0 || y >= 256 {
            return 0;
        }
        self.columns
            .get(&(x.div_euclid(32), z.div_euclid(32)))
            .map(|c| c.get_block(x.rem_euclid(32), y, z.rem_euclid(32)))
            .unwrap_or(0)
    }
    fn get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        if y < 0 || y >= 256 {
            return 0;
        }
        self.columns
            .get(&(x.div_euclid(32), z.div_euclid(32)))
            .map(|c| c.get_fluid(x.rem_euclid(32), y, z.rem_euclid(32)))
            .unwrap_or(0)
    }
    fn set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if y < 0 || y >= 256 {
            return;
        }
        let lx = x.rem_euclid(32);
        let lz = z.rem_euclid(32);
        let old = self.get_block(x, y, z);
        let old_perm = old != 0 && self.reg.rain_perm.get(&old).copied().unwrap_or(false);
        let new_perm = id != 0 && self.reg.rain_perm.get(&id).copied().unwrap_or(false);
        let Some(c) = self.columns.get_mut(&(x.div_euclid(32), z.div_euclid(32))) else {
            return;
        };
        c.set_block(lx, y, lz, id);
        c.set_fluid(lx, y, lz, 0);
        let idx = (lz * 32 + lx) as usize;
        if !old_perm && new_perm && c.rain_height[idx] as i32 == y && y > 0 {
            let mut yy = y - 1;
            while yy > 0 {
                let b = c.get_block(lx, yy, lz);
                if !(b != 0 && self.reg.rain_perm.get(&b).copied().unwrap_or(false)) {
                    break;
                }
                yy -= 1;
            }
            c.rain_height[idx] = yy as u16;
        }
        if !new_perm {
            c.rain_height[idx] = c.rain_height[idx].max(y as u16);
        }
    }
    fn is_valid_pos(&self, x: i32, y: i32, z: i32) -> bool {
        x >= 0 && y >= 0 && z >= 0 && x < 1024000 && y < 256 && z < 1024000
    }
    fn has_chunk(&self, cx: i32, cz: i32) -> bool {
        self.columns.contains_key(&(cx, cz))
    }
    fn rain_height(&self, x: i32, z: i32) -> i32 {
        self.columns
            .get(&(x.div_euclid(32), z.div_euclid(32)))
            .map(|c| c.rain_height[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] as i32)
            .unwrap_or(0)
    }
    fn terrain_height(&self, x: i32, z: i32) -> i32 {
        self.columns
            .get(&(x.div_euclid(32), z.div_euclid(32)))
            .map(|c| c.terrain_height[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] as i32)
            .unwrap_or(0)
    }
    fn block_code(&self, id: i32) -> Option<&str> {
        self.reg.code(id)
    }
    fn block_id(&self, code: &str) -> Option<i32> {
        self.reg.id(code)
    }
    fn blocks_matching(&self, pattern: &str) -> Vec<i32> {
        self.reg.blocks_matching(pattern)
    }
    fn replaceable(&self, id: i32) -> i32 {
        self.reg.replaceable(id)
    }
    fn fertility(&self, id: i32) -> i32 {
        self.reg.fertility(id)
    }
    fn side_solid_up(&self, id: i32) -> bool {
        self.reg.side_solid_up(id)
    }
    fn fluid_code(&self, id: i32) -> Option<&str> {
        self.reg.fluid_code(id)
    }
    fn block_material(&self, id: i32) -> i32 {
        self.reg.material(id)
    }
    fn climate_condition(&self, x: i32, y: i32, z: i32) -> ClimateCondition {
        self.climate(x, y, z)
    }
    fn patch_density(&self, map_code: &str, x: i32, z: i32) -> i32 {
        let Some(map) = self.patch_maps.get(map_code) else {
            return 0;
        };
        let lx = x.rem_euclid(512);
        let lz = z.rem_euclid(512);
        let noise = 16.0f32;
        let px = (lx as f32 / 512.0 * noise).clamp(0.0, noise - 1.0);
        let pz = (lz as f32 / 512.0 * noise).clamp(0.0, noise - 1.0);
        let m = Map2D::new(&map.data, map.size, map.pad, 16);
        m.get_unpadded_color_lerped(px, pz)
    }
    fn world_seed(&self) -> i64 {
        1747390210
    }
}

impl TreeWorld for ValWorld {
    fn tree_get_block(&self, x: i32, y: i32, z: i32) -> i32 {
        self.get_block(x, y, z)
    }
    fn tree_set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        self.set_block(x, y, z, id);
    }
    fn tree_map_size(&self) -> (i32, i32, i32) {
        (1024000, 256, 1024000)
    }
    fn tree_get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        if y < 0 || y >= 256 {
            return 0;
        }
        self.columns
            .get(&(x.div_euclid(32), z.div_euclid(32)))
            .map(|c| c.get_fluid(x.rem_euclid(32), y, z.rem_euclid(32)))
            .unwrap_or(0)
    }
    fn tree_rain_height(&self, x: i32, z: i32) -> i32 {
        self.rain_height(x, z)
    }
    fn tree_is_side_solid(&self, x: i32, y: i32, z: i32, face: i32) -> bool {
        let id = self.get_block(x, y, z);
        self.reg
            .side_solid
            .get(&id)
            .map(|s| s[(face as usize).min(5)])
            .unwrap_or(false)
    }
}

fn main() {
    let mut reg = Reg {
        code_by_id: HashMap::new(),
        id_by_code: HashMap::new(),
        material: HashMap::new(),
        fertility: HashMap::new(),
        rain_perm: HashMap::new(),
        side_solid: HashMap::new(),
        replaceable: HashMap::new(),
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
        reg.fertility.insert(id, p[3].parse().unwrap());
        reg.rain_perm.insert(id, p[4] == "1");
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
        reg.replaceable.insert(id, p[6].parse().unwrap());
    }
    let features = read_dump("/tmp/opencode/vswgen_single/chunk_16001_16001_features.bin");
    let before: Vec<u16> = std::fs::read("/tmp/opencode/vstrees/t00001_before.bin")
        .unwrap()
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let mut columns = HashMap::new();
    for cdz in -1i32..=1 {
        for cdx in -1i32..=1 {
            let cx = 16001 + cdx;
            let cz = 16001 + cdz;
            let ci = ((cdz + 1) * 3 + (cdx + 1)) as usize;
            let d = if cx == 16001 && cz == 16001 {
                read_dump("/tmp/opencode/vswgen_single/chunk_16001_16001_features.bin")
            } else {
                read_dump(&format!(
                    "/tmp/opencode/vswgen3/chunk_{cx}_{cz}_features.bin"
                ))
            };
            let mut col = ChunkColumn::new(256);
            for y in 0..256 {
                for z in 0..32 {
                    for x in 0..32 {
                        let id = if cdx == 0 && cdz == 0 {
                            features.solid[(y * 1024 + z * 32 + x) as usize]
                        } else {
                            before[ci * CHUNK + (y * 1024 + z * 32 + x) as usize] as i32
                        };
                        col.set_block(x, y, z, id);
                    }
                }
            }
            if cx == 16000 && cz == 16001 {
                eprintln!(
                    "load neighbor features terrain[1003]={} rain[1003]={}",
                    d.terrain[1003], d.rain[1003]
                );
            }
            col.rain_height.copy_from_slice(&d.rain);
            col.terrain_height.copy_from_slice(&d.terrain);
            columns.insert((cx, cz), col);
        }
    }
    let climate = features.maps[0].as_ref().unwrap();
    let forest = features.maps[5].as_ref().unwrap();
    let shrub = features.maps[6].as_ref().unwrap();
    let reg = Rc::new(reg);
    let reg_ref: &Reg = &reg;
    let mut world = ValWorld {
        columns,
        reg: reg.clone(),
        climate_map: MapOwned {
            size: climate.size,
            pad: climate.pad,
            data: climate.data.clone(),
        },
        forest_map: MapOwned {
            size: forest.size,
            pad: forest.pad,
            data: forest.data.clone(),
        },
        shrub_map: MapOwned {
            size: shrub.size,
            pad: shrub.pad,
            data: shrub.data.clone(),
        },
        placed: 0,
        patch_maps: read_patch_maps("/tmp/opencode/bpm.bin"),
    };
    let seed = 1747390210i64;
    let rock_types = vec![(
        "limestone".to_string(),
        world.reg.id("rock-limestone").unwrap(),
    )];
    let mut init_rnd = LcgRandom::new(seed - 87698);
    let bpc = BlockPatchConfig::vanilla(reg_ref, &rock_types, &mut init_rnd);
    for p in &bpc.under_tree_patches {
        if p.block_codes.iter().any(|c| c.starts_with("loosestick")) {
            eprintln!(
                "loosestick patch blocks={:?} tree={:?} placement={:?}",
                p.blocks, p.tree_type, p.placement
            );
        }
    }
    let forest_blocks = std::array::from_fn(|i| reg_ref.id(&format!("forestfloor-{i}")).unwrap());
    let wood: serde_json::Value =
        serde_json::from_str(include_str!("../data/woodproperties.json")).unwrap();
    let mut tree_types = Vec::new();
    for v in wood["variants"].as_array().unwrap() {
        let code = v["Code"].as_str().unwrap().to_string();
        let tt = match v["treeType"].as_str().unwrap_or("Any") {
            "Decidious" => TreeType::Decidious,
            "Conifer" => TreeType::Conifer,
            "Tropical" => TreeType::Tropical,
            "Acacia" => TreeType::Acacia,
            _ => TreeType::Any,
        };
        tree_types.push((code, tt));
    }
    let ffs = ForestFloorSystem::new(
        &bpc,
        forest_blocks,
        rock_types.clone(),
        512,
        256,
        tree_types,
    );
    eprintln!(
        "terrain at neighbor col = {} rain={}",
        world.terrain_height(512043, 512031),
        world.rain_height(512043, 512031)
    );
    let supplier = TreeSupplier::vanilla(reg_ref, 256);
    let climate_data = world.climate_map.data.clone();
    let forest_data = world.forest_map.data.clone();
    let shrub_data = world.shrub_map.data.clone();
    let climate_map = Map2D::new(
        &climate_data,
        world.climate_map.size,
        world.climate_map.pad,
        16,
    );
    let forest_map = Map2D::new(
        &forest_data,
        world.forest_map.size,
        world.forest_map.pad,
        16,
    );
    let shrub_map = Map2D::new(&shrub_data, world.shrub_map.size, world.shrub_map.pad, 32);
    eprintln!(
        "center rain {} terrain {} nt {}",
        world.rain_height(16001 * 32 + 16, 16001 * 32 + 16),
        world.terrain_height(16001 * 32 + 16, 16001 * 32 + 16),
        bpc.patches_non_tree.len()
    );
    generate_patches(
        seed,
        16001,
        16001,
        false,
        &bpc,
        &mut world,
        0.0,
        climate_map,
        forest_map,
        shrub_map,
        &rock_types,
        None,
    );
    {
        let col = world.columns.get(&(16001, 16001)).unwrap();
        let mut d = 0;
        for y in 0..256 {
            for z in 0..32 {
                for x in 0..32 {
                    if col.get_block(x, y, z) != features.solid[(y * 1024 + z * 32 + x) as usize] {
                        d += 1;
                    }
                }
            }
        }
        eprintln!(
            "center diff vs features AFTER prepatches {d}, sample {} {}",
            world.get_block(16001 * 32 + 17, 148, 16001 * 32 + 20),
            world.get_block(16001 * 32 + 17, 149, 16001 * 32 + 20)
        );
    }
    let mut rnd = LcgRandom::new(seed - 87698);
    generate_shrubs(
        seed,
        16001,
        16001,
        &supplier,
        shrub_map,
        climate_map,
        reg_ref,
        &mut rnd,
        &mut world,
        16001 * 32,
        16001 * 32,
        0.0,
        None,
    );
    eprintln!(
        "pre-tree world block at (512033,146,512038)={} col={} rain={}",
        world.get_block(16001 * 32 + 1, 146, 16001 * 32 + 6),
        world
            .columns
            .get(&(16001, 16001))
            .unwrap()
            .get_block(1, 146, 6),
        world.rain_height(16001 * 32 + 1, 16001 * 32 + 6)
    );
    let center = world.columns.get(&(16001, 16001)).unwrap().clone();
    generate_trees(
        seed,
        16001,
        16001,
        &center,
        forest_map,
        climate_map,
        &supplier,
        reg_ref,
        &mut rnd,
        0.0,
        &mut world,
        16001 * 32,
        16001 * 32,
        Some(&ffs),
        None,
    );
    generate_patches(
        seed,
        16001,
        16001,
        true,
        &bpc,
        &mut world,
        0.0,
        climate_map,
        forest_map,
        shrub_map,
        &rock_types,
        None,
    );
    let official = read_dump("/tmp/opencode/vswgen_single/chunk_16001_16001_vegetation.bin");
    let col = world.columns.get(&(16001, 16001)).unwrap();
    {
        let mut d = 0;
        for y in 0..256 {
            for z in 0..32 {
                for x in 0..32 {
                    if col.get_block(x, y, z) != features.solid[(y * 1024 + z * 32 + x) as usize] {
                        d += 1;
                    }
                }
            }
        }
        eprintln!("center diff vs features FINAL {d}");
    }
    let mut wrong = 0;
    let mut only_ours = 0;
    let mut only_off = 0;
    let mut pairs: HashMap<(String, String), usize> = HashMap::new();
    for y in 0..256 {
        for z in 0..32 {
            for x in 0..32 {
                let ours = col.get_block(x, y, z);
                let off = official.solid[(y * 1024 + z * 32 + x) as usize];
                if ours != off {
                    if off == 0 {
                        only_ours += 1;
                        if world.reg.code(ours).unwrap_or("").starts_with("loosestick") {
                            eprintln!(
                                "extra loosestick {x}/{y}/{z} below={} solid={}",
                                world
                                    .reg
                                    .code(world.get_block(16001 * 32 + x, y - 1, 16001 * 32 + z))
                                    .unwrap_or("?"),
                                world.reg.side_solid_up(world.get_block(
                                    16001 * 32 + x,
                                    y - 1,
                                    16001 * 32 + z
                                ))
                            );
                        }
                    } else if ours == 0 {
                        only_off += 1;
                        if world.reg.code(off).unwrap_or("").starts_with("loosestick") {
                            let bx = 16001 * 32 + x;
                            let bz = 16001 * 32 + z;
                            let below = world.get_block(bx, y - 1, bz);
                            eprintln!(
                                "missing loosestick {x}/{y}/{z} below={} solid={}",
                                world.reg.code(below).unwrap_or("?"),
                                world.reg.side_solid_up(below)
                            );
                        }
                    } else {
                        wrong += 1;
                    }
                    *pairs
                        .entry((
                            world.reg.code(ours).unwrap_or("?").to_string(),
                            world.reg.code(off).unwrap_or("?").to_string(),
                        ))
                        .or_insert(0) += 1;
                }
            }
        }
    }
    println!("vegetation mismatches wrong {wrong} only_ours {only_ours} only_official {only_off}");
    let mut pv: Vec<_> = pairs.into_iter().collect();
    pv.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for ((a, b), n) in pv.into_iter().take(25) {
        println!("  {n} ours={a} off={b}");
    }
}
