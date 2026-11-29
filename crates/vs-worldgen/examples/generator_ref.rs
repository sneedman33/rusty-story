use std::collections::HashMap;
use vs_worldgen::blocklayers::{BlockLayerConfigJson, BlockRegistry, LakeBedLayer, Map2D};
use vs_worldgen::climate::{bi_lerp_rgb_color, ClimateConfig};
use vs_worldgen::deposits::DepositsFile;
use vs_worldgen::generator::{
    ColumnGenerator, ColumnWorld, GeneratedColumn, GeneratorBlockIds, GeneratorConfig, PatchMap,
};
use vs_worldgen::landforms::Landforms;
use vs_worldgen::noise::{DotNetRandom, LcgRandom};
use vs_worldgen::ponds::PondSystem;
use vs_worldgen::rivulets::RivuletSystem;
use vs_worldgen::rockstrata::RockStrataFile;
use vs_worldgen::snow::apply_snow_layer;
use vs_worldgen::storygen::{
    build_story_forces, generate_story_locations, WorldGenStoryStructuresConfigJson,
};
use vs_worldgen::storyplace::StoryGen;
use vs_worldgen::structuregen::StructureGen;
use vs_worldgen::structures::WorldGenStructuresConfigJson;
use vs_worldgen::villages::{VillageGen, WorldGenVillagesConfigJson};

struct Reg {
    code_by_id: HashMap<i32, String>,
    id_by_code: HashMap<String, i32>,
    material: HashMap<i32, i32>,
    fertility: HashMap<i32, i32>,
    rain_perm: HashMap<i32, bool>,
    side_solid: HashMap<i32, [bool; 6]>,
    side_solid_up: HashMap<i32, bool>,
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
    fn rain_permeable(&self, id: i32) -> bool {
        self.rain_perm.get(&id).copied().unwrap_or(false)
    }
    fn side_solid_up(&self, id: i32) -> bool {
        self.side_solid_up.get(&id).copied().unwrap_or(false)
    }
    fn side_solid(&self, id: i32, face: usize) -> bool {
        self.side_solid
            .get(&id)
            .map(|s| s[face.min(5)])
            .unwrap_or(false)
    }
    fn is_liquid(&self, id: i32) -> bool {
        matches!(
            self.code_by_id.get(&id).map(String::as_str),
            Some(c) if c.starts_with("water-")
                || c.starts_with("saltwater-")
                || c.starts_with("boilingwater")
                || c.starts_with("lava-")
        )
    }
    fn fluid_code(&self, id: i32) -> Option<&str> {
        match self.code_by_id.get(&id).map(String::as_str) {
            Some(c) if c.starts_with("water-") => Some("water"),
            Some(c) if c.starts_with("saltwater-") => Some("saltwater"),
            Some(c) if c.starts_with("boilingwater") => Some("boilingwater"),
            Some(c) if c.starts_with("lava-") => Some("lava"),
            _ => None,
        }
    }
    fn replaceable(&self, id: i32) -> i32 {
        if id == 0 {
            9999
        } else {
            self.replaceable.get(&id).copied().unwrap_or(0)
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

fn read_patch_maps(path: &str) -> HashMap<String, PatchMap> {
    let b = std::fs::read(path).unwrap();
    let mut o = 0;
    let u32v = |o: &mut usize| {
        let v = u32::from_le_bytes(b[*o..*o + 4].try_into().unwrap());
        *o += 4;
        v as usize
    };
    let count = u32v(&mut o);
    let mut out = HashMap::new();
    for _ in 0..count {
        let len = u32v(&mut o);
        let code = String::from_utf8(b[o..o + len].to_vec()).unwrap();
        o += len;
        let size = u32v(&mut o);
        let pad = u32v(&mut o);
        let _pad2 = u32v(&mut o);
        let n = u32v(&mut o);
        let data: Vec<i32> = (0..n)
            .map(|_| {
                let v = i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
                o += 4;
                v
            })
            .collect();
        out.insert(code, PatchMap { size, pad, data });
    }
    out
}

struct Dump {
    solid: Vec<i32>,
    fluid: Vec<i32>,
    rain: Vec<u16>,
    terrain: Vec<u16>,
}

fn read_dump(path: &str) -> Dump {
    let Ok(b) = std::fs::read(path) else {
        return Dump {
            solid: Vec::new(),
            fluid: Vec::new(),
            rain: Vec::new(),
            terrain: Vec::new(),
        };
    };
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

fn compare(name: &str, column: &vs_worldgen::blocklayers::ChunkColumn, official: &Dump, reg: &Reg) {
    if official.solid.is_empty() {
        println!("{name} skipped (no official dump)");
        return;
    }
    let mut solid = 0;
    let mut fluid = 0;
    let mut rain = 0;
    let mut terrain = 0;
    for y in 0..256 {
        for z in 0..32 {
            for x in 0..32 {
                let i = (y * 1024 + z * 32 + x) as usize;
                let ours = column.get_block(x, y, z);
                if ours != official.solid[i] {
                    if solid < 8 {
                        println!(
                            "{name} solid {x}/{y}/{z} ours={:?} official={:?}",
                            reg.code(ours),
                            reg.code(official.solid[i])
                        );
                    }
                    solid += 1;
                }
                let ours = column.get_fluid(x, y, z);
                if ours != official.fluid[i] {
                    if fluid < 8 {
                        println!(
                            "{name} fluid {x}/{y}/{z} ours={:?} official={:?}",
                            reg.code(ours),
                            reg.code(official.fluid[i])
                        );
                    }
                    fluid += 1;
                }
            }
        }
    }
    for i in 0..1024 {
        if column.rain_height[i] != official.rain[i] {
            if rain < 8 {
                println!(
                    "{name} rain {}/{} ours={} official={}",
                    i % 32,
                    i / 32,
                    column.rain_height[i],
                    official.rain[i]
                );
            }
            rain += 1;
        }
        if column.terrain_height[i] != official.terrain[i] {
            if terrain < 8 {
                println!(
                    "{name} terrain {}/{} ours={} official={}",
                    i % 32,
                    i / 32,
                    column.terrain_height[i],
                    official.terrain[i]
                );
            }
            terrain += 1;
        }
    }
    println!("{name} solid={solid} fluid={fluid} rain={rain} terrain={terrain}");
}

fn compare_tsv(name: &str, column: &vs_worldgen::blocklayers::ChunkColumn, path: &str, reg: &Reg) {
    let mut official: HashMap<(i32, i32, i32), (i32, i32)> = HashMap::new();
    for line in std::fs::read_to_string(path).unwrap_or_default().lines() {
        let p: Vec<i32> = line
            .split_whitespace()
            .filter_map(|v| v.parse().ok())
            .collect();
        if p.len() >= 5 {
            official.insert((p[0], p[1], p[2]), (p[3], p[4]));
        }
    }
    let mut solid = 0;
    let mut fluid = 0;
    let mut examples = 0;
    for y in 0..column.map_size_y {
        for z in 0..32 {
            for x in 0..32 {
                let (os, of) = official.get(&(x, y, z)).copied().unwrap_or((0, 0));
                let us = column.get_block(x, y, z);
                let uf = column.get_fluid(x, y, z);
                if us != os {
                    if examples < 12 {
                        println!(
                            "{name} solid {x}/{y}/{z} ours={:?} official={:?}",
                            reg.code(us),
                            reg.code(os)
                        );
                        examples += 1;
                    }
                    solid += 1;
                }
                if uf != of {
                    if examples < 12 {
                        println!(
                            "{name} fluid {x}/{y}/{z} ours={:?} official={:?}",
                            reg.code(uf),
                            reg.code(of)
                        );
                        examples += 1;
                    }
                    fluid += 1;
                }
            }
        }
    }
    println!("{name} solid={solid} fluid={fluid}");
}

fn main() {
    let mut reg = Reg {
        code_by_id: HashMap::new(),
        id_by_code: HashMap::new(),
        material: HashMap::new(),
        fertility: HashMap::new(),
        rain_perm: HashMap::new(),
        side_solid: HashMap::new(),
        side_solid_up: HashMap::new(),
        replaceable: HashMap::new(),
    };
    let blockids_path = std::env::var("VS_BLOCKIDS")
        .unwrap_or_else(|_| "/tmp/opencode/vswgen3/blockids.tsv".to_string());
    for line in std::fs::read_to_string(&blockids_path).unwrap().lines() {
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
        let sides = if p.len() >= 13 {
            [
                p[7] == "1",
                p[8] == "1",
                p[9] == "1",
                p[10] == "1",
                p[11] == "1",
                p[12] == "1",
            ]
        } else {
            [p[5] == "1"; 6]
        };
        reg.side_solid.insert(id, sides);
        reg.side_solid_up.insert(id, p[5] == "1");
        reg.replaceable.insert(id, p[6].parse().unwrap());
    }
    let bi = |s: &str| *reg.id_by_code.get(s).unwrap();
    let seed = 1747390210i64;
    let config = GeneratorConfig {
        seed,
        map_size_x: 1024000,
        map_size_y: 256,
        map_size_z: 1024000,
        sea_level: 110,
        climate: ClimateConfig::realistic(seed, 1024000, 100000, "temperate"),
        landform_scale: 1.0,
        landcover: 0.975,
        oceanscale: 5.0,
        upheavel_commonness: 0.3,
        region_x: 1000,
        region_z: 1000,
        block_ids: GeneratorBlockIds {
            mantle: bi("mantle"),
            rock: bi("rock-granite"),
            water: bi("water-still-7"),
            salt_water: bi("saltwater-still-7"),
            lake_ice: bi("lakeice"),
            basalt: bi("rock-basalt"),
            lava: bi("lava-still-7"),
            sludgy_gravel: bi("sludgygravel"),
            boiling_water: bi("boilingwater-still-7"),
        },
    };
    let blcfg: BlockLayerConfigJson =
        serde_json::from_str(include_str!("../data/blocklayers.json")).unwrap();
    let rock: RockStrataFile =
        serde_json::from_str(include_str!("../data/rockstrata.json")).unwrap();
    let deposits: DepositsFile =
        serde_json::from_str(include_str!("../data/deposits.json")).unwrap();
    let config_for_story = config.clone();
    let mut gen = ColumnGenerator::new(config, &reg, &blcfg, &rock, &deposits);
    if let Ok(spec) = std::env::var("VS_DUMP_CLIMATE_REGIONS") {
        for part in spec.split(';') {
            let (rx, rz) = part.split_once(',').unwrap();
            let rx: i32 = rx.parse().unwrap();
            let rz: i32 = rz.parse().unwrap();
            let maps = vs_worldgen::generator::RegionMaps::generate_for(&config_for_story, rx, rz);
            for (name, values) in [
                ("landform", &maps.landform),
                ("climate", &maps.climate),
                ("ocean", &maps.ocean),
                ("upheaval", &maps.upheaval),
                ("geo", &maps.geo),
            ] {
                std::fs::write(
                    format!("/tmp/opencode/ours_{name}_{rx}_{rz}.txt"),
                    values
                        .iter()
                        .map(|value| value.to_string())
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
                .unwrap();
            }
            std::fs::write(
                format!("/tmp/opencode/ours_landform_{rx}_{rz}.txt"),
                maps.landform
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .unwrap();
            std::fs::write(
                format!("/tmp/opencode/ours_climate_{rx}_{rz}.txt"),
                maps.climate
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .unwrap();
        }
        return;
    }
    if std::env::var_os("VS_DUMP_PATCH_ORDER").is_some() {
        for (index, patch) in gen.patch_config().patches_non_tree.iter().enumerate() {
            println!(
                "nontree {index}\t{:?}\t{}\t{:?}\t{:?}",
                patch.placement,
                patch.chance,
                patch.map_code,
                patch.block_codes.first()
            );
        }
        return;
    }
    let cx: i32 = std::env::var("GEN_CX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(16003);
    let cz: i32 = std::env::var("GEN_CZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(16003);
    let probe_dir =
        std::env::var("VS_PROBE_DIR").unwrap_or_else(|_| "/tmp/opencode/vswgen4".to_string());
    let assets_root = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets"));
    let story_code = std::env::var("VS_STORY_TEST").ok();
    let mut story_regions: HashMap<(i32, i32), vs_worldgen::generator::RegionMaps> = HashMap::new();
    let mut story_locations: Vec<vs_worldgen::story::StoryLocation> = Vec::new();
    let mut story: Option<StoryGen> = None;
    if let Some(code) = &story_code {
        let text =
            std::fs::read_to_string(assets_root.join("survival/worldgen/storystructures.json"))
                .unwrap();
        let story_config: WorldGenStoryStructuresConfigJson = json5::from_str(&text).unwrap();
        let locations =
            generate_story_locations(&story_config, assets_root, seed, 1024000, 1024000, 110);
        gen.set_story_locations(locations.clone());
        story_locations = locations.clone();
        let landforms = Landforms::vanilla(256);
        let (mut landform_forces, mut climate_forces) =
            build_story_forces(&story_config, &locations, &landforms);
        if std::env::var_os("VS_STORY_NO_FORCES").is_some() {
            landform_forces.clear();
            climate_forces.clear();
        }
        let mut regions = std::collections::HashSet::new();
        for location in &locations {
            let radius = location
                .generation_radius
                .unwrap_or(location.landform_radius)
                .max(location.landform_radius)
                + 300
                + 512;
            let min_x = (location.center.0 - radius).div_euclid(512);
            let max_x = (location.center.0 + radius).div_euclid(512);
            let min_z = (location.center.2 - radius).div_euclid(512);
            let max_z = (location.center.2 + radius).div_euclid(512);
            for rx in min_x..=max_x {
                for rz in min_z..=max_z {
                    regions.insert((rx, rz));
                }
            }
        }
        for (rx, rz) in regions {
            let maps = vs_worldgen::generator::RegionMaps::generate_with_forces(
                &config_for_story,
                &landform_forces,
                &climate_forces,
            );
            // `generate_with_forces` uses the config's primary region; rebuild
            // for the requested region.
            let maps = if (rx, rz) == (config_for_story.region_x, config_for_story.region_z) {
                maps
            } else {
                let mut region_config = config_for_story.clone();
                region_config.region_x = rx;
                region_config.region_z = rz;
                vs_worldgen::generator::RegionMaps::generate_with_forces(
                    &region_config,
                    &landform_forces,
                    &climate_forces,
                )
            };
            if std::env::var("VS_STORY_DUMP_MAPS").ok().as_deref()
                == Some(format!("{rx},{rz}").as_str())
            {
                let mut counts: HashMap<i32, usize> = HashMap::new();
                for value in &maps.landform {
                    *counts.entry(*value).or_insert(0) += 1;
                }
                let mut counts: Vec<_> = counts.into_iter().collect();
                counts.sort();
                println!("storymap {rx},{rz} landform {counts:?}");
                println!(
                    "storymap {rx},{rz} climate {:?}",
                    &maps.climate[..8.min(maps.climate.len())]
                );
                if let Ok(path) = std::env::var("VS_STORY_CLIMATE_OUT") {
                    std::fs::write(
                        path,
                        maps.climate
                            .iter()
                            .map(|value| value.to_string())
                            .collect::<Vec<_>>()
                            .join("\n"),
                    )
                    .unwrap();
                }
            }
            gen.set_region_maps(rx, rz, maps.clone());
            story_regions.insert((rx, rz), maps);
        }
        let mut story_gen = StoryGen::new(
            &story_config,
            &locations,
            assets_root,
            &reg,
            gen.rock_types(),
            seed,
            &blcfg,
        );
        if let Ok(height) = std::env::var("VS_STORY_WORLDGEN_HEIGHT") {
            story_gen.set_worldgen_height(code, height.parse().unwrap());
        }
        if let Ok(rock_code) = std::env::var("VS_STORY_ROCK_CODE") {
            if let Some(id) = reg.id(&rock_code) {
                story_gen.set_rock_block(code, id);
            }
        }
        if std::env::var_os("VS_STORY_SKIP_GRASS").is_some() {
            story_gen.disable_grass();
        }
        story = Some(story_gen);
    }
    let initial_regions = if story.is_some() {
        story_regions.clone()
    } else {
        HashMap::from([((1000, 1000), gen.region_maps().clone())])
    };
    let mut world =
        ColumnWorld::new(&reg, 256, 110).with_maps(1024000, 1024000, seed, initial_regions);
    if std::env::var_os("VS_SURFACE_TEST").is_none() {
        let patch_maps_path = std::env::var("VS_PATCH_MAPS")
            .unwrap_or_else(|_| "/tmp/opencode/bpm_ref.bin".to_string());
        world.patch_maps = read_patch_maps(&patch_maps_path);
    }
    let order_of = |stage: &str| -> Vec<(i32, i32)> {
        std::fs::read_to_string(format!("{probe_dir}/stage_order.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('\t');
                if parts.next()? != stage {
                    return None;
                }
                let (x, z) = parts.next()?.split_once(',')?;
                let x: i32 = x.parse().ok()?;
                let z: i32 = z.parse().ok()?;
                if (x - cx).abs() <= 3 && (z - cz).abs() <= 3 {
                    Some((x, z))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .fold(Vec::new(), |mut out, (x, z)| {
                if !out.contains(&(x, z)) {
                    out.push((x, z));
                }
                out
            })
            .into_iter()
            .rev()
            .collect()
    };
    let full_order = |stage: &str| {
        let mut out = order_of(stage);
        if out.is_empty() {
            for dz in -3..=3 {
                for dx in -3..=3 {
                    out.push((cx + dx, cz + dz));
                }
            }
        }
        out
    };
    for dz in -3..=3 {
        for dx in -3..=3 {
            let x = cx + dx;
            let z = cz + dz;
            let col = gen.generate_base(x, z);
            if dx == 0 && dz == 0 {
                let path = format!("{probe_dir}/chunk_{x}_{z}_postlayers.bin");
                if std::path::Path::new(&path).exists() {
                    let official = read_dump(&path);
                    compare("base", &col.column, &official, &reg);
                }
                println!(
                    "spot base 28/32/0={:?}",
                    reg.code(col.column.get_block(28, 32, 0))
                );
            }
            if let Ok(spec) = std::env::var("VS_DUMP_HEIGHTMAP") {
                if spec == format!("{x},{z}") {
                    let out = col
                        .column
                        .terrain_height
                        .iter()
                        .map(|v| v.to_string())
                        .collect::<Vec<_>>()
                        .join("\n");
                    std::fs::write(format!("/tmp/opencode/ours_hm_{x}_{z}.txt"), out).unwrap();
                }
            }
            if std::env::var_os("VS_DUMP_HOTSPRINGS").is_some() {
                for spring in &col.hot_springs {
                    println!(
                        "hotspring {x} {z} {} {} {} {}",
                        spring.x, spring.y, spring.z, spring.hor_radius
                    );
                }
            }
            world.insert(x, z, col);
        }
    }
    if std::env::var_os("VS_SKIP_POSTPROCESS").is_none() {
        let mut cleaner = vs_worldgen::postprocess::FloatingBlockCleaner::new();
        for (x, z) in full_order("posthotsprings") {
            gen.apply_postprocess(&mut world, &mut cleaner, x, z);
        }
    }
    if std::env::var_os("VS_SURFACE_TEST").is_none() {
        let col = world.column(cx, cz).unwrap();
        let official = read_dump(&format!("{probe_dir}/chunk_{cx}_{cz}_postprocess.bin"));
        compare("postprocess", col, &official, &reg);
    }
    if std::env::var_os("VS_SKIP_HOTSPRINGS").is_none() {
        for (x, z) in full_order("posthotsprings") {
            gen.apply_hot_springs(&mut world, x, z);
        }
    }
    if std::env::var_os("VS_SKIP_DEPOSITS").is_none() {
        for (x, z) in full_order("postdeposits") {
            gen.apply_deposits(&mut world, x, z);
        }
    }
    if std::env::var_os("VS_SURFACE_TEST").is_none() {
        let col = world.column(cx, cz).unwrap();
        let official = read_dump(&format!("{probe_dir}/chunk_{cx}_{cz}_postdeposits.bin"));
        compare("deposits", col, &official, &reg);
    }
    if let Ok(spec) = std::env::var("VS_DUMP_PRE_STRUCTURE") {
        if let Some((sx, sz)) = spec.split_once(',') {
            if let (Ok(sx), Ok(sz)) = (sx.parse::<i32>(), sz.parse::<i32>()) {
                if let Some(col) = world.column(sx, sz) {
                    let mut out = String::new();
                    for y in 0..col.map_size_y {
                        for zz in 0..32 {
                            for xx in 0..32 {
                                let s = col.get_block(xx, y, zz);
                                let f = col.get_fluid(xx, y, zz);
                                if s != 0 || f != 0 {
                                    out.push_str(&format!("{xx} {y} {zz} {s} {f}\n"));
                                }
                            }
                        }
                    }
                    std::fs::write(format!("/tmp/opencode/prestruct_{sx}_{sz}.tsv"), out).unwrap();
                }
            }
        }
    }
    if std::env::var_os("VS_STOP_AFTER_DEPOSITS").is_some() {
        return;
    }
    if let Ok(tsv) = std::env::var("VS_BASE_TSV") {
        let lakebed = LakeBedLayer::from_json(&blcfg.lakebedlayer, &reg);
        let mut ponds = PondSystem::new(seed);
        if std::env::var_os("VS_SKIP_PONDS").is_none() {
            for (x, z) in full_order("preponds") {
                gen.apply_ponds(&mut world, &mut ponds, &lakebed, x, z);
            }
        }
        let col = world.column(cx, cz).unwrap();
        compare_tsv("base", col, &tsv, &reg);
        if let Ok(path) = std::env::var("VS_BASE_HEIGHT_OUT") {
            std::fs::write(
                path,
                col.terrain_height
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .unwrap();
        }
        if let Ok(path) = std::env::var("VS_BASE_OUT") {
            let mut out = String::new();
            for y in 0..col.map_size_y {
                for z in 0..32 {
                    for x in 0..32 {
                        let solid = col.get_block(x, y, z);
                        let fluid = col.get_fluid(x, y, z);
                        if solid != 0 || fluid != 0 {
                            out.push_str(&format!("{x} {y} {z} {solid} {fluid}\n"));
                        }
                    }
                }
            }
            std::fs::write(path, out).unwrap();
        }
        return;
    }
    if let Some(mut story) = story {
        for code in story.codes() {
            if let Some(location) = story.location(code) {
                println!(
                    "storyloc {code} center={:?} location={:?} size={:?}",
                    location.center,
                    location.location,
                    story.schematic_size(code)
                );
            }
        }
        if let Ok(from_dir) = std::env::var("VS_STORY_FROM_TSV") {
            for dz in -3..=3 {
                for dx in -3..=3 {
                    let (x, z) = (cx + dx, cz + dz);
                    let pre_path = format!("{from_dir}/pre_{x}_{z}.tsv");
                    let path = if std::path::Path::new(&pre_path).exists() {
                        pre_path
                    } else {
                        format!("{from_dir}/final_{x}_{z}.tsv")
                    };
                    let Some(entry) = world.columns.get_mut(&(x, z)) else {
                        continue;
                    };
                    let mut column = vs_worldgen::blocklayers::ChunkColumn::new(256);
                    for line in std::fs::read_to_string(&path).unwrap_or_default().lines() {
                        let p: Vec<i32> = line
                            .split_whitespace()
                            .filter_map(|v| v.parse().ok())
                            .collect();
                        if p.len() < 5 {
                            continue;
                        }
                        let (lx, y, lz, solid, fluid) = (p[0], p[1], p[2], p[3], p[4]);
                        if solid != 0 {
                            column.set_block(lx, y, lz, solid);
                        }
                        if fluid != 0 {
                            column.set_fluid(lx, y, lz, fluid);
                        }
                    }
                    for lx in 0..32 {
                        for lz in 0..32 {
                            let index = (lz * 32 + lx) as usize;
                            let mut terrain = 0u16;
                            let mut rain = 0u16;
                            for y in (0..256).rev() {
                                let id = column.get_block(lx, y, lz);
                                if id != 0 && reg.side_solid_up(id) {
                                    terrain = y as u16;
                                    break;
                                }
                            }
                            for y in (0..256).rev() {
                                let id = column.get_block(lx, y, lz);
                                if id != 0 && !reg.rain_permeable(id) {
                                    rain = y as u16;
                                    break;
                                }
                            }
                            column.terrain_height[index] = terrain;
                            column.rain_height[index] = rain;
                        }
                    }
                    entry.column = column;
                    if std::env::var_os("VS_STORY_LOAD_DEBUG").is_some() {
                        let mut diffs = 0;
                        for line in std::fs::read_to_string(&path).unwrap_or_default().lines() {
                            let p: Vec<i32> = line
                                .split_whitespace()
                                .filter_map(|v| v.parse().ok())
                                .collect();
                            if p.len() < 5 {
                                continue;
                            }
                            let col = &world.columns[&(x, z)].column;
                            if col.get_block(p[0], p[1], p[2]) != p[3]
                                || col.get_fluid(p[0], p[1], p[2]) != p[4]
                            {
                                diffs += 1;
                            }
                        }
                        println!("loaddebug {x},{z} diffs={diffs}");
                    }
                }
            }
        }
        if std::env::var_os("VS_STORY_FROM_TSV").is_none() {
            let lakebed = LakeBedLayer::from_json(&blcfg.lakebedlayer, &reg);
            let mut ponds = PondSystem::new(seed);
            for (x, z) in full_order("preponds") {
                gen.apply_ponds(&mut world, &mut ponds, &lakebed, x, z);
            }
        }
        for (x, z) in full_order("posthotsprings") {
            story.place_chunk(&mut world, x, z);
        }
        let story_dir =
            std::env::var("VS_STORY_DIR").unwrap_or_else(|_| "/tmp/opencode/storydump".to_string());
        let code = story_code.as_deref().unwrap_or("");
        for dz in -3..=3 {
            for dx in -3..=3 {
                let (x, z) = (cx + dx, cz + dz);
                let path = format!("{story_dir}/final_{x}_{z}.tsv");
                if std::path::Path::new(&path).exists() {
                    let col = world.column(x, z).unwrap();
                    compare_tsv(&format!("story {code} {dx},{dz}"), col, &path, &reg);
                }
            }
        }
        return;
    }
    if std::env::var_os("VS_SURFACE_TEST").is_some() {
        let lakebed = LakeBedLayer::from_json(&blcfg.lakebedlayer, &reg);
        let mut ponds = PondSystem::new(seed);
        for (x, z) in full_order("preponds") {
            gen.apply_ponds(&mut world, &mut ponds, &lakebed, x, z);
        }
        let surface_dir =
            std::env::var("VS_SURFACE_DIR").unwrap_or_else(|_| "/tmp/opencode/surface".to_string());
        compare_tsv(
            "surface-pre",
            world.column(cx, cz).unwrap(),
            &format!("{surface_dir}/pre.tsv"),
            &reg,
        );
        let text = std::fs::read_to_string(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets/survival/worldgen/structures.json"),
        )
        .unwrap();
        let structure_config: WorldGenStructuresConfigJson = json5::from_str(&text).unwrap();
        let mut structures = StructureGen::new(
            structure_config,
            std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets")),
            &reg,
            gen.rock_types(),
            seed,
            std::env::var("VS_SAVE_SPAWN")
                .ok()
                .and_then(|v| {
                    let (x, z) = v.split_once(',')?;
                    Some((x.parse().ok()?, z.parse().ok()?))
                })
                .unwrap_or((512000, 512000)),
            &blcfg,
        );
        let sx: i32 = std::env::var("VS_SURFACE_X")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(512100);
        let sz: i32 = std::env::var("VS_SURFACE_Z")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(512100);
        let index: usize = std::env::var("VS_SURFACE_INDEX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3);
        let start = (sx, world.terrain_height(sx, sz), sz);
        let climate = world.climate_corners(cx, cz);
        let forest_data = world.region_maps(cx * 32, cz * 32).unwrap().forest.clone();
        let forest_map = Map2D::new(&forest_data, 17, 0, 16);
        let rx = cx.rem_euclid(16);
        let rz = cz.rem_euclid(16);
        let forest = bi_lerp_rgb_color(
            sx.rem_euclid(32) as f32 / 32.0,
            sz.rem_euclid(32) as f32 / 32.0,
            forest_map.get_unpadded_int(rx, rz),
            forest_map.get_unpadded_int(rx + 1, rz),
            forest_map.get_unpadded_int(rx, rz + 1),
            forest_map.get_unpadded_int(rx + 1, rz + 1),
        );
        let mut generated = Vec::new();
        let code = structures.place_structure_at(
            &mut world,
            index,
            start,
            climate,
            forest,
            &mut generated,
        );
        println!(
            "surface place index={index} start={start:?} climate={climate:?} forest={forest} code={code:?}"
        );
        compare_tsv(
            "surface-post",
            world.column(cx, cz).unwrap(),
            &format!("{surface_dir}/post.tsv"),
            &reg,
        );
        if let Ok(be_path) = std::env::var("VS_SURFACE_BLOCK_ENTITIES") {
            let col = world.column(cx, cz).unwrap();
            let mut lines: Vec<String> = col
                .block_entities
                .iter()
                .map(|((x, y, z), data)| {
                    format!(
                        "{} {} {} {}",
                        cx * 32 + *x as i32,
                        y,
                        cz * 32 + *z as i32,
                        data.len()
                    )
                })
                .collect();
            lines.sort();
            std::fs::write(be_path, lines.join("\n")).unwrap();
        }
        if let Ok(decor_path) = std::env::var("VS_SURFACE_DECORS") {
            let col = world.column(cx, cz).unwrap();
            let mut lines: Vec<String> = col
                .decor
                .iter()
                .map(|((x, y, z, face), id)| {
                    format!("{x} {y} {z} {face} {}", reg.code(*id).unwrap_or(""))
                })
                .collect();
            lines.sort();
            std::fs::write(decor_path, lines.join("\n")).unwrap();
        }
        if let Some(index2) = std::env::var("VS_SURFACE2_INDEX")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
        {
            let dir2 = std::env::var("VS_SURFACE2_DIR")
                .unwrap_or_else(|_| "/tmp/opencode/surface3".to_string());
            compare_tsv(
                "surface2-pre",
                world.column(cx, cz).unwrap(),
                &format!("{dir2}/pre.tsv"),
                &reg,
            );
            let sx2: i32 = std::env::var("VS_SURFACE2_X")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(512116);
            let sz2: i32 = std::env::var("VS_SURFACE2_Z")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(512100);
            let start2 = (sx2, world.terrain_height(sx2, sz2), sz2);
            let forest2 = bi_lerp_rgb_color(
                sx2.rem_euclid(32) as f32 / 32.0,
                sz2.rem_euclid(32) as f32 / 32.0,
                forest_map.get_unpadded_int(rx, rz),
                forest_map.get_unpadded_int(rx + 1, rz),
                forest_map.get_unpadded_int(rx, rz + 1),
                forest_map.get_unpadded_int(rx + 1, rz + 1),
            );
            let code2 = structures.place_structure_at(
                &mut world,
                index2,
                start2,
                climate,
                forest2,
                &mut generated,
            );
            println!(
                "surface2 place index={index2} start={start2:?} climate={climate:?} forest={forest2} code={code2:?}"
            );
            compare_tsv(
                "surface2-post",
                world.column(cx, cz).unwrap(),
                &format!("{dir2}/post.tsv"),
                &reg,
            );
        }
        return;
    }
    let text = std::fs::read_to_string(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets/survival/worldgen/structures.json"),
    )
    .unwrap();
    let structure_config: WorldGenStructuresConfigJson = json5::from_str(&text).unwrap();
    let mut structures = StructureGen::new(
        structure_config.clone(),
        std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets")),
        &reg,
        gen.rock_types(),
        seed,
        std::env::var("VS_SAVE_SPAWN")
            .ok()
            .and_then(|v| {
                let (x, z) = v.split_once(',')?;
                Some((x.parse().ok()?, z.parse().ok()?))
            })
            .unwrap_or((512000, 512000)),
        &blcfg,
    );
    println!(
        "structure schematic counts {:?}",
        structures.schematic_counts()
    );
    let village_text = std::fs::read_to_string(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets/survival/worldgen/villages.json"),
    )
    .unwrap();
    let village_config: WorldGenVillagesConfigJson = json5::from_str(&village_text).unwrap();
    let spawn = std::env::var("VS_SAVE_SPAWN")
        .ok()
        .and_then(|v| {
            let (x, z) = v.split_once(',')?;
            Some((x.parse().ok()?, z.parse().ok()?))
        })
        .unwrap_or((512000, 512000));
    let mut villages = VillageGen::new(
        village_config,
        &structure_config,
        std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets")),
        &reg,
        gen.rock_types(),
        seed,
    );
    let mut village_rng = LcgRandom::new(seed + 1090);
    let meta = vs_worldgen::schematic::SchematicMetaBlocks {
        filler: reg.id("meta-filler").unwrap_or(0),
        pathway: reg.id("meta-pathway").unwrap_or(0),
        underground: reg.id("meta-underground").unwrap_or(0),
        aboveground: reg.id("meta-aboveground").unwrap_or(0),
        connector: reg.id("meta-connector").unwrap_or(0),
    };
    let mut generated = Vec::new();
    for (x, z) in full_order("postdeposits") {
        structures.generate_chunk(&mut world, x, z, false, &mut generated);
        villages.generate_chunk(
            &mut world,
            x,
            z,
            false,
            &mut village_rng,
            spawn,
            structures.block_layers(),
            &meta,
            &mut generated,
        );
    }
    println!(
        "structures generated near {cx}/{cz}: {:?}",
        generated
            .iter()
            .filter(|s| {
                s.x2 > cx * 32 && s.x1 < (cx + 1) * 32 && s.z2 > cz * 32 && s.z1 < (cz + 1) * 32
            })
            .map(|s| (s.code.clone(), s.x1, s.y1, s.z1, s.x2, s.y2, s.z2))
            .collect::<Vec<_>>()
    );
    if std::env::var_os("VS_DUMP_STRUCTURES").is_some() {
        for (i, code) in structures.structure_codes().iter().enumerate() {
            println!("config {i} {code}");
        }
        for path in structures.schematic_paths(13) {
            println!("schematic13 {path}");
        }
        for s in &generated {
            println!(
                "struct {} {} {} {} {} {} {}",
                s.code, s.x1, s.y1, s.z1, s.x2, s.y2, s.z2
            );
        }
    }
    {
        let col = world.column(cx, cz).unwrap();
        let official = read_dump(&format!("{probe_dir}/chunk_{cx}_{cz}_preponds.bin"));
        compare("structures", col, &official, &reg);
    }
    let lakebed = LakeBedLayer::from_json(&blcfg.lakebedlayer, &reg);
    let mut ponds = PondSystem::new(seed);
    for (x, z) in full_order("preponds") {
        gen.apply_ponds(&mut world, &mut ponds, &lakebed, x, z);
    }
    if std::env::var_os("VS_SURFACE_TEST").is_none() {
        let col = world.column(cx, cz).unwrap();
        let official = read_dump(&format!("{probe_dir}/chunk_{cx}_{cz}_postponds.bin"));
        compare("ponds", col, &official, &reg);
    }
    for (x, z) in full_order("postponds") {
        structures.generate_chunk(&mut world, x, z, true, &mut generated);
        villages.generate_chunk(
            &mut world,
            x,
            z,
            true,
            &mut village_rng,
            spawn,
            structures.block_layers(),
            &meta,
            &mut generated,
        );
    }
    for dz in -1..=1 {
        for dx in -1..=1 {
            let (x, z) = (cx + dx, cz + dz);
            let path = format!("{probe_dir}/chunk_{x}_{z}_poststructures.bin");
            if std::path::Path::new(&path).exists() {
                let col = world.column(x, z).unwrap();
                let official = read_dump(&path);
                compare(&format!("poststructures {dx},{dz}"), col, &official, &reg);
            }
            let pre = format!("{probe_dir}/chunk_{x}_{z}_prevegetation.bin");
            if std::path::Path::new(&pre).exists() {
                let col = world.column(x, z).unwrap();
                let official = read_dump(&pre);
                compare(&format!("prevegetation {dx},{dz}"), col, &official, &reg);
            }
        }
    }
    if std::env::var_os("VS_STOP_AFTER_STRUCTURES").is_some() {
        return;
    }
    let veg_order: Vec<(i32, i32)> =
        std::fs::read_to_string(format!("{probe_dir}/stage_order.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('\t');
                if parts.next()? != "prevegetation" {
                    return None;
                }
                let (x, z) = parts.next()?.split_once(',')?;
                Some((x.parse().ok()?, z.parse().ok()?))
            })
            .collect();
    let post_veg_path = format!("{probe_dir}/chunk_{cx}_{cz}_postvegetation.bin");
    let old_veg_path = format!("{probe_dir}/chunk_{cx}_{cz}_vegetation.bin");
    let mut veg_compared = false;
    if veg_order.is_empty() {
        let radius: i32 = std::env::var("VS_VEG_RADIUS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3);
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                gen.apply_vegetation(&mut world, cx + dx, cz + dz);
            }
        }
    } else {
        for (x, z) in &veg_order {
            let pre = format!("{probe_dir}/chunk_{x}_{z}_prevegetation.bin");
            if std::path::Path::new(&pre).exists() {
                let col = world.column(*x, *z).unwrap();
                let official = read_dump(&pre);
                compare(&format!("prevegetation {x},{z}"), col, &official, &reg);
            }
            if (x - cx).abs() <= 3 && (z - cz).abs() <= 3 {
                gen.apply_vegetation(&mut world, *x, *z);
            }
            if std::env::var("VS_DUMP_VEG").ok().as_deref() == Some(&format!("{x},{z}")) {
                let col = world.column(*x, *z).unwrap();
                let mut out = String::new();
                for y in 0..col.map_size_y {
                    for zz in 0..32 {
                        for xx in 0..32 {
                            let s = col.get_block(xx, y, zz);
                            let f = col.get_fluid(xx, y, zz);
                            if s != 0 || f != 0 {
                                out.push_str(&format!("{xx} {y} {zz} {s} {f}\n"));
                            }
                        }
                    }
                }
                std::fs::write(format!("/tmp/opencode/ours_veg_{x}_{z}.tsv"), out).unwrap();
            }
            let post = format!("{probe_dir}/chunk_{x}_{z}_postvegetation.bin");
            if std::path::Path::new(&post).exists() {
                let col = world.column(*x, *z).unwrap();
                let official = read_dump(&post);
                compare(&format!("vegetation {x},{z}"), col, &official, &reg);
                if *x == cx && *z == cz {
                    veg_compared = true;
                }
            }
        }
    }
    if !veg_compared && std::path::Path::new(&post_veg_path).exists() {
        let col = world.column(cx, cz).unwrap();
        let official = read_dump(&post_veg_path);
        compare("vegetation", col, &official, &reg);
    }
    let riv_order: Vec<(i32, i32)> =
        std::fs::read_to_string(format!("{probe_dir}/stage_order.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('\t');
                if parts.next()? != "prerivulets" {
                    return None;
                }
                let (x, z) = parts.next()?.split_once(',')?;
                Some((x.parse().ok()?, z.parse().ok()?))
            })
            .collect();
    let mut rivulets = RivuletSystem::new(seed);
    let post_riv_path = format!("{probe_dir}/chunk_{cx}_{cz}_postrivulets.bin");
    let mut riv_compared = false;
    if riv_order.is_empty() {
        gen.apply_rivulets(&mut world, &mut rivulets, cx, cz);
    } else {
        for (x, z) in &riv_order {
            if (x - cx).abs() <= 3 && (z - cz).abs() <= 3 {
                gen.apply_rivulets(&mut world, &mut rivulets, *x, *z);
            }
            if *x == cx && *z == cz && std::path::Path::new(&post_riv_path).exists() {
                let col = world.column(cx, cz).unwrap();
                let official = read_dump(&post_riv_path);
                compare("rivulets", col, &official, &reg);
                riv_compared = true;
            }
        }
    }
    if !riv_compared && std::path::Path::new(&post_riv_path).exists() {
        let col = world.column(cx, cz).unwrap();
        let official = read_dump(&post_riv_path);
        compare("rivulets", col, &official, &reg);
    } else if !std::path::Path::new(&post_veg_path).exists() {
        let col = world.column(cx, cz).unwrap();
        let official = read_dump(&old_veg_path);
        compare("vegetation", col, &official, &reg);
    }
    {
        let mut rnd = DotNetRandom::new(seed as i32);
        let mut col = world.column(cx, cz).unwrap().clone();
        let snow = &blcfg.snowlayer;
        let snow_id = reg.id(&snow.block_code).unwrap();
        let climate = Map2D::new(
            &world.region_maps(cx * 32, cz * 32).unwrap().climate,
            20,
            2,
            16,
        );
        apply_snow_layer(
            &mut col,
            climate,
            cx,
            cz,
            &mut rnd,
            &reg,
            snow_id,
            snow.max_temp,
            snow.transition_size,
        );
        world.columns.get_mut(&(cx, cz)).unwrap().column = col.clone();
        let official = read_dump(&format!("{probe_dir}/chunk_{cx}_{cz}_predone.bin"));
        compare("snow", &col, &official, &reg);
        if let Ok(final_tsv) = std::env::var("VS_FINAL_TSV") {
            compare_tsv("final", &col, &final_tsv, &reg);
        }
        if let Ok(rain_path) = std::env::var("VS_DUMP_RAIN") {
            let out = col
                .rain_height
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(rain_path, out).unwrap();
        }
        if let Ok(out_path) = std::env::var("VS_DUMP_FINAL") {
            let mut out = String::new();
            for y in 0..col.map_size_y {
                for zz in 0..32 {
                    for xx in 0..32 {
                        let s = col.get_block(xx, y, zz);
                        let f = col.get_fluid(xx, y, zz);
                        if s != 0 || f != 0 {
                            out.push_str(&format!("{xx} {y} {zz} {s} {f}\n"));
                        }
                    }
                }
            }
            std::fs::write(out_path, out).unwrap();
        }
    }
    let _ = GeneratedColumn {
        column: world.columns.remove(&(cx, cz)).unwrap().column,
        y_max: 0,
        hot_springs: Vec::new(),
        grass_rnd: LcgRandom::new(0),
    };
}
