use std::collections::HashMap;
use vs_worldgen::blocklayers::BlockRegistry;
use vs_worldgen::noise::LcgRandom;
use vs_worldgen::tree_properties::TreeSupplier;
use vs_worldgen::treegen::{TreeGen, TreeGenParams, TreeWorld};

struct Reg {
    code_by_id: HashMap<i32, String>,
    id_by_code: HashMap<String, i32>,
    material: HashMap<i32, i32>,
    fertility: HashMap<i32, i32>,
    replaceable: HashMap<i32, i32>,
    side_solid: HashMap<i32, bool>,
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
        matches!(self.code_by_id.get(&id).map(String::as_str), Some(c) if c.contains("water") || c.contains("lava"))
    }
    fn blocks_matching(&self, _p: &str) -> Vec<i32> {
        vec![]
    }
    fn side_solid_up(&self, id: i32) -> bool {
        *self.side_solid.get(&id).unwrap_or(&false)
    }
    fn replaceable(&self, id: i32) -> i32 {
        if id == 0 {
            9999
        } else {
            self.replaceable.get(&id).copied().unwrap_or(0)
        }
    }
}

const CHUNK_LEN: usize = 262144;
struct ReplayWorld {
    solid: Vec<u16>,
    base_x: i32,
    base_z: i32,
}
impl ReplayWorld {
    fn chunk_offset(&self, x: i32, z: i32) -> Option<usize> {
        let cdx = x.div_euclid(32) - self.base_x.div_euclid(32);
        let cdz = z.div_euclid(32) - self.base_z.div_euclid(32);
        if !(-1..=1).contains(&cdx) || !(-1..=1).contains(&cdz) {
            return None;
        }
        Some((((cdz + 1) * 3 + (cdx + 1)) as usize) * CHUNK_LEN)
    }
}
impl TreeWorld for ReplayWorld {
    fn tree_get_block(&self, x: i32, y: i32, z: i32) -> i32 {
        if y < 0 || y >= 256 {
            return 0;
        }
        let Some(off) = self.chunk_offset(x, z) else {
            return 0;
        };
        self.solid[off + (y * 1024 + z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] as i32
    }
    fn tree_set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if y < 0 || y >= 256 {
            return;
        }
        if let Some(off) = self.chunk_offset(x, z) {
            self.solid[off + (y * 1024 + z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] =
                id as u16;
        }
    }
    fn tree_map_size(&self) -> (i32, i32, i32) {
        (1024000, 256, 1024000)
    }
    fn tree_rain_height(&self, _x: i32, _z: i32) -> i32 {
        0
    }
    fn tree_is_side_solid(&self, x: i32, y: i32, z: i32, _face: i32) -> bool {
        self.tree_get_block(x, y, z) != 0
    }
}

fn load_u16(path: &str) -> Vec<u16> {
    let b = std::fs::read(path).unwrap();
    b.chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect()
}

fn main() {
    let mut reg = Reg {
        code_by_id: HashMap::new(),
        id_by_code: HashMap::new(),
        material: HashMap::new(),
        fertility: HashMap::new(),
        replaceable: HashMap::new(),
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
        reg.fertility.insert(id, p[3].parse().unwrap());
        reg.replaceable.insert(id, p[6].parse().unwrap());
        reg.side_solid.insert(id, p[5] == "1");
    }
    let supplier = TreeSupplier::vanilla(&reg, 256);
    eprintln!(
        "reglen {} reg id leaves-grown-birch = {:?} id8655={:?}",
        reg.id_by_code.len(),
        reg.id("leaves-grown-birch"),
        reg.id_by_code.iter().find(|(_, v)| **v == 8655)
    );
    if let Some(i) = supplier.generator_for_code("dwarfbirch") {
        eprintln!(
            "dwarf ids: log={} leaves={} levels={:?}",
            supplier.generators[i].tree_blocks.log_block_id,
            supplier.generators[i].tree_blocks.leaves_block_id,
            supplier.generators[i].tree_blocks.leaves_by_level
        );
    }
    let logs = std::fs::read_to_string("/tmp/opencode/vstrees/trees.log").unwrap();
    let mut base_x = 16001 * 32;
    let mut base_z = 16001 * 32;
    let mut total_match = 0usize;
    let mut total_off = 0usize;
    let mut total_ours = 0usize;
    for line in logs.lines() {
        let p: Vec<&str> = line.split('\t').collect();
        if p.len() < 13 {
            continue;
        }
        let id: i32 = p[0].parse().unwrap();
        if let Some(f) = std::env::args().nth(1) {
            if id != f.parse::<i32>().unwrap_or(-1) {
                continue;
            }
        }
        let px: i32 = p[1].parse().unwrap();
        let py: i32 = p[2].parse().unwrap();
        let pz: i32 = p[3].parse().unwrap();
        base_x = (px / 32) * 32;
        base_z = (pz / 32) * 32;
        if px / 32 != 16001 || pz / 32 != 16001 {
            continue;
        }
        let size: f32 = p[4].parse().unwrap();
        let vines: f32 = p[5].parse().unwrap();
        let moss: f32 = p[6].parse().unwrap();
        let other: f32 = p[7].parse().unwrap();
        let hemi: i32 = p[8].parse().unwrap();
        let tic: i32 = p[9].parse().unwrap();
        let skip: bool = p[10] == "1";
        let seed: i64 = p[11].parse().unwrap();
        let map_seed: i64 = p[12].parse().unwrap();
        let code = p[13].trim().trim_start_matches("game:");
        let fp: Vec<f64> = p[14]
            .trim()
            .split('|')
            .map(|x| x.parse().unwrap())
            .collect();
        let end_seeds: HashMap<i32, i64> =
            std::fs::read_to_string("/tmp/opencode/vstrees/trees_end.log")
                .unwrap()
                .lines()
                .filter_map(|l| {
                    let q: Vec<&str> = l.split('\t').collect();
                    if q.len() >= 2 {
                        Some((q[0].parse().ok()?, q[1].parse().ok()?))
                    } else {
                        None
                    }
                })
                .collect();
        let ff_seeds: HashMap<(i32, i32, i32), i64> =
            std::fs::read_to_string("/tmp/opencode/vstrees/forestfloor_seeds.log")
                .unwrap()
                .lines()
                .filter_map(|l| {
                    let q: Vec<&str> = l.split('\t').collect();
                    if q.len() >= 4 {
                        Some((
                            (q[0].parse().ok()?, q[1].parse().ok()?, q[2].parse().ok()?),
                            q[3].parse().ok()?,
                        ))
                    } else {
                        None
                    }
                })
                .collect();
        let target_seed = if skip {
            end_seeds.get(&id).copied()
        } else {
            ff_seeds.get(&(px, py, pz)).copied()
        };
        let before = load_u16(&format!("/tmp/opencode/vstrees/t{id:05}_before.bin"));
        let after = load_u16(&format!("/tmp/opencode/vstrees/t{id:05}_after.bin"));
        let mut official: HashMap<(i32, i32, i32), i32> = HashMap::new();
        for y in 0..256 {
            for z in 0..32 {
                for x in 0..32 {
                    let k = 4 * CHUNK_LEN + (y * 1024 + z * 32 + x) as usize;
                    if before[k] != after[k] {
                        let c = reg.code(after[k] as i32).unwrap_or("");
                        if c.starts_with("log-") || c.starts_with("leaves") {
                            official.insert((x, y, z), after[k] as i32);
                        }
                    }
                }
            }
        }
        let candidates: Vec<usize> = supplier
            .generators
            .iter()
            .enumerate()
            .filter(|(_, g)| {
                g.tree_blocks.log_block_code == code
                    && (g.size_multiplier as f64 - fp[0]).abs() < 1e-6
                    && (g.size_var.avg as f64 - fp[1]).abs() < 1e-6
                    && (g.size_var.var as f64 - fp[2]).abs() < 1e-6
                    && g.trunks.len() == fp[3] as usize
                    && g.branches.len() == fp[4] as usize
                    && (g.trunks[0].branch.widthloss as f64 - fp[5]).abs() < 1e-6
                    && (g.branches[0].widthloss as f64 - fp[6]).abs() < 1e-6
                    && (g.trunks[0].branch.branch_quantity.avg as f64 - fp[7]).abs() < 1e-6
            })
            .map(|(i, _)| i)
            .collect();
        let mut best: Option<(usize, usize, usize, usize, bool)> = None; // cand, wrong, only_ours, only_off, seed_ok
        for cand in candidates {
            let mut world = ReplayWorld {
                solid: before.clone(),
                base_x,
                base_z,
            };
            let mut rand = LcgRandom::new(1747390210i64 - 87698);
            rand.set_map_gen_seed(map_seed);
            rand.set_current_seed(seed);
            let cfg = supplier.generators[cand].clone();
            if std::env::var("VS_TREE_TRACE").is_ok() {
                eprintln!(
                    "RUN cand={} code={} start_seed={}",
                    cand,
                    cfg.code,
                    rand.current_seed()
                );
            }
            let gen = TreeGen::new(cfg, &reg);
            let params = TreeGenParams {
                size,
                skip_forest_floor: skip,
                vines_growth_chance: vines,
                moss_growth_chance: moss,
                other_block_chance: other,
                trees_in_chunk_generated: tic,
                hemisphere: hemi,
            };
            gen.grow_tree(&mut world, (px, py, pz), params, &mut rand);
            let mut ours: HashMap<(i32, i32, i32), i32> = HashMap::new();
            for y in 0..256 {
                for z in 0..32 {
                    for x in 0..32 {
                        let k = 4 * CHUNK_LEN + (y * 1024 + z * 32 + x) as usize;
                        if before[k] != world.solid[k] {
                            ours.insert((x, y, z), world.solid[k] as i32);
                        }
                    }
                }
            }
            let seed_ok = target_seed
                .map(|t| t == rand.current_seed())
                .unwrap_or(false);
            let mut wrong = 0;
            let mut only_ours = 0;
            let mut only_off = 0;
            for (k, v) in &ours {
                match official.get(k) {
                    Some(o) if o == v => {}
                    Some(_) => wrong += 1,
                    None => only_ours += 1,
                }
            }
            for k in official.keys() {
                if !ours.contains_key(k) {
                    only_off += 1;
                }
            }
            let score = wrong + only_ours + only_off;
            let better = best
                .map(|b| (seed_ok, score) > (b.4, b.1 + b.2 + b.3))
                .unwrap_or(true);
            if better {
                best = Some((cand, wrong, only_ours, only_off, seed_ok));
            }
        }
        if let Some((cand, wrong, only_ours, only_off, seed_ok)) = best {
            total_match += official.len();
            total_off += official.len();
            total_ours += only_ours;
            println!("tree {id} code {code} size {size} cand {} pos {px}/{py}/{pz}: seed_ok {seed_ok} wrong {wrong} only_ours {only_ours} only_official {only_off} official_total {}", supplier.generators[cand].code, official.len());
        } else {
            println!("tree {id} code {code}: no candidate");
        }
        let _ = (base_x, base_z);
    }
    println!("totals official {total_off} only_ours {total_ours}");
}
