//! Port of `ForestFloorSystem`.

use crate::blocklayers::BlockRegistry;
use crate::climate::ClimateCondition;
use crate::noise::LcgRandom;
use crate::patches::{BlockPatchConfig, PatchPlacement, PatchWorld, TreeType};
use crate::treegen::TreeGenConfig;

pub struct ForestFloorSystem {
    pub forest_blocks: [i32; 8],
    pub under_tree_patches: Vec<crate::patches::BlockPatch>,
    pub on_tree_patches: Vec<crate::patches::BlockPatch>,
    pub chance_multiplier: crate::distributions::NatFloat,
    pub rock_types: Vec<(String, i32)>,
    pub region_size: i32,
    pub map_size_y: i32,
    pub sea_level: i32,
    pub tree_types: Vec<(String, TreeType)>,
}

impl ForestFloorSystem {
    pub fn new(
        bpc: &BlockPatchConfig,
        forest_blocks: [i32; 8],
        rock_types: Vec<(String, i32)>,
        region_size: i32,
        map_size_y: i32,
        tree_types: Vec<(String, TreeType)>,
    ) -> Self {
        Self {
            forest_blocks,
            under_tree_patches: bpc.under_tree_patches.clone(),
            on_tree_patches: bpc.on_tree_patches.clone(),
            chance_multiplier: bpc.chance_multiplier.clone(),
            rock_types,
            region_size,
            map_size_y,
            sea_level: 110,
            tree_types,
        }
    }

    pub fn tree_type_for(&self, config: &TreeGenConfig) -> TreeType {
        let code = &config.tree_blocks.log_block_code;
        let mut parts = code.split('-');
        let _ = parts.next();
        let _ = parts.next();
        let wood = parts.next().unwrap_or("");
        self.tree_types
            .iter()
            .find(|(name, _)| name == wood)
            .map(|(_, tt)| *tt)
            .unwrap_or(TreeType::Any)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create<W: PatchWorld>(
        &self,
        world: &mut W,
        config: &TreeGenConfig,
        pos: (i32, i32, i32),
        rnd: &mut LcgRandom,
        trees_in_chunk_generated: i32,
        places: &[(f32, f32)],
    ) {
        let _ = trees_in_chunk_generated;
        let climate = world.climate_condition(pos.0, pos.1, pos.2);
        let grass_level_offset = if climate.temperature > 24.0 && climate.rainfall > 160.0 {
            2
        } else {
            0
        };
        let forestness =
            climate.forest_density * climate.forest_density * 4.0 * (climate.fertility + 0.25);
        if std::env::var("VS_TREE_TRACE").is_ok() {
            eprintln!(
                "ff pos={},{},{} temp={} rain={} forest={} fert={} forestness={} seed={}",
                pos.0,
                pos.1,
                pos.2,
                climate.temperature,
                climate.rainfall,
                climate.forest_density,
                climate.fertility,
                forestness,
                rnd.current_seed()
            );
        }
        if climate.fertility <= 0.25 || forestness <= 0.4 {
            return;
        }
        let mut outline = [0i16; 1089];
        for (dx, dz) in places {
            let idz = (*dz + 16.0) as i32;
            let idx = (*dx + 16.0) as i32;
            if idz > 1 && idz < 31 && idx > 1 && idx < 31 {
                let canopy_index = idz * 33 + idx;
                outline[(canopy_index - 66 - 2) as usize] += 1;
                outline[(canopy_index - 66 - 1) as usize] += 1;
                outline[(canopy_index - 66) as usize] += 1;
                outline[(canopy_index - 66 + 1) as usize] += 1;
                outline[(canopy_index - 66 + 2) as usize] += 1;
                outline[(canopy_index - 33 - 2) as usize] += 1;
                outline[(canopy_index - 33 - 1) as usize] += 2;
                outline[(canopy_index - 33) as usize] += 2;
                outline[(canopy_index - 33 + 1) as usize] += 2;
                outline[(canopy_index - 33 + 2) as usize] += 1;
                outline[(canopy_index - 2) as usize] += 1;
                outline[(canopy_index - 1) as usize] += 2;
                outline[(canopy_index) as usize] += 3;
                outline[(canopy_index + 1) as usize] += 2;
                outline[(canopy_index + 2) as usize] += 1;
                outline[(canopy_index + 33) as usize] += 1;
            }
        }
        for i in 0..outline.len() {
            outline[i] = (outline[i] as f32 * forestness + 0.3) as i16;
        }
        for _pass in 0..7 {
            let mut no_change = true;
            for x in 0..16 {
                for z in 0..16 {
                    if x == 0 && z == 0 {
                        continue;
                    }
                    let mut z_base = (16 + z) * 33;
                    let mut o = outline[(z_base + 16 + x) as usize].min(162);
                    if o != 0 {
                        let n1 = z_base + 33 + 16 + x;
                        let n2 = z_base + 17 + x;
                        if outline[n1 as usize] < o - 18 {
                            outline[n1 as usize] = o - 18;
                            no_change = false;
                        }
                        if outline[n2 as usize] < o - 18 {
                            outline[n2 as usize] = o - 18;
                            no_change = false;
                        }
                        z_base = (16 - z) * 33;
                        o = outline[(z_base + 16 + x) as usize].min(162);
                        let n1 = z_base - 33 + 16 + x;
                        let n2 = z_base + 17 + x;
                        if outline[n1 as usize] < o - 18 {
                            outline[n1 as usize] = o - 18;
                            no_change = false;
                        }
                        if outline[n2 as usize] < o - 18 {
                            outline[n2 as usize] = o - 18;
                            no_change = false;
                        }
                    }
                }
                for j in 0..16 {
                    if x != 0 || j != 0 {
                        let mut z_base2 = (16 + j) * 33;
                        let o2 = outline[(z_base2 + 16 - x) as usize].min(162);
                        let n3 = z_base2 + 33 + 16 - x;
                        let n4 = z_base2 + 15 - x;
                        if outline[n3 as usize] < o2 - 18 {
                            outline[n3 as usize] = o2 - 18;
                            no_change = false;
                        }
                        if outline[n4 as usize] < o2 - 18 {
                            outline[n4 as usize] = o2 - 18;
                            no_change = false;
                        }
                        z_base2 = (16 - j) * 33;
                        let o2 = outline[(z_base2 + 16 - x) as usize].min(162);
                        let n3 = z_base2 - 33 + 16 - x;
                        let n4 = z_base2 + 15 - x;
                        if outline[n3 as usize] < o2 - 18 {
                            outline[n3 as usize] = o2 - 18;
                            no_change = false;
                        }
                        if outline[n4 as usize] < o2 - 18 {
                            outline[n4 as usize] = o2 - 18;
                            no_change = false;
                        }
                    }
                }
            }
            if no_change {
                break;
            }
        }
        for canopy_index in 0..outline.len() {
            let intensity = outline[canopy_index];
            if intensity != 0 {
                let dz = (canopy_index / 33) as i32 - 16;
                let dx = (canopy_index % 33) as i32 - 16;
                let x = pos.0 + dx;
                let z = pos.2 + dz;
                let y = world.terrain_height(x, z);
                if y - pos.1 < 4 {
                    self.check_and_replace(world, x, y, z, intensity as i32, grass_level_offset);
                }
            }
        }
        let tt = self.tree_type_for(config);
        self.gen_patches(world, pos, forestness, tt, rnd);
    }

    fn check_and_replace<W: PatchWorld>(
        &self,
        world: &mut W,
        x: i32,
        y: i32,
        z: i32,
        intensity: i32,
        grass_level_offset: i32,
    ) {
        let current = world.get_block(x, y, z);
        let code = world.block_code(current).unwrap_or("");
        let is_forest_floor = code.starts_with("forestfloor-");
        // Vanilla tests `IBlockSoil`, which covers `soil-*` and the
        // `BlockSoilDeposit` peat/raw clay blocks.
        let is_soil =
            code.starts_with("soil-") || code.starts_with("peat-") || code.starts_with("rawclay-");
        if !is_forest_floor && !is_soil {
            return;
        }
        let mut intensity = intensity;
        if is_forest_floor {
            let digit = code
                .rsplit('-')
                .next()
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(0);
            let existing_level = 8 - digit;
            intensity += existing_level * 18 - 9;
            intensity = intensity.min((existing_level * 18).max(7 * 18));
        }
        let mut level = grass_level_offset + intensity / 18;
        let forest_id;
        if level >= 7 {
            forest_id = if level <= 8 {
                self.forest_blocks[1]
            } else {
                self.forest_blocks[0]
            };
        } else {
            if level == 0 {
                level = 1;
            }
            forest_id = self.forest_blocks[(8 - level) as usize];
        }
        world.set_block(x, y, z, forest_id);
    }

    fn gen_patches<W: PatchWorld>(
        &self,
        world: &mut W,
        pos: (i32, i32, i32),
        forestness: f32,
        tree_type: TreeType,
        rnd: &mut LcgRandom,
    ) {
        let radius = 5;
        let worldheight = self.map_size_y;
        for (i, patch) in self.under_tree_patches.iter().enumerate() {
            if patch.tree_type != TreeType::Any && patch.tree_type != tree_type {
                continue;
            }
            let mut chance = 0.003
                * forestness
                * patch.chance
                * self.chance_multiplier.clone().next_float(1.0, rnd);
            let mut dbg_bodies = 0;
            if patch
                .block_codes
                .iter()
                .any(|c| c == "mushroom-bitterbolete-normal")
                && std::env::var("VS_RNG_TRACE").is_ok()
            {
                eprintln!(
                    "P32 chance={chance} patchChance={} forestness={forestness}",
                    patch.chance
                );
            }
            let dbg_tree5 = pos.0 == 512049
                && pos.1 == 149
                && pos.2 == 512036
                && std::env::var("VS_TREE_TRACE").is_ok();
            if dbg_tree5 {
                eprintln!(
                    "under patch i={i} code={} typ={:?} skip={} seed={}",
                    patch.block_codes.first().cloned().unwrap_or_default(),
                    patch.tree_type,
                    patch.tree_type != TreeType::Any && patch.tree_type != tree_type,
                    rnd.current_seed()
                );
            }
            if dbg_tree5 && i >= 30 && i <= 34 {
                eprintln!(
                    "PATCH {i} {}",
                    patch.block_codes.first().cloned().unwrap_or_default()
                );
            }
            let dbg_loose = patch
                .block_codes
                .iter()
                .any(|c| c.starts_with("loosestick"));
            if dbg_loose && std::env::var("VS_TREE_TRACE").is_ok() {
                let mut probe = rnd.clone();
                probe.next_float();
                probe.next_int(10);
                probe.next_int(10);
                eprintln!(
                    "loose chance={chance} rnd={} after3={} mapseed={} tree={},{},{}",
                    rnd.current_seed(),
                    probe.current_seed(),
                    rnd.map_gen_seed(),
                    pos.0,
                    pos.1,
                    pos.2
                );
            }
            loop {
                let prev = chance;
                chance -= 1.0;
                let body = rnd.next_float();
                if !(prev > body) {
                    break;
                }
                if dbg_loose && std::env::var("VS_TREE_TRACE").is_ok() {
                    eprintln!("loose body chance={chance}");
                }
                let dx = rnd.next_int(2 * radius) - radius;
                let dz = rnd.next_int(2 * radius) - radius;
                let x = pos.0 + dx;
                let z = pos.2 + dz;
                let y = world.terrain_height(x, z);
                if y <= 0 || y >= worldheight - 8 {
                    continue;
                }
                let climate = world.climate_condition(x, y, z);
                let suitable =
                    patch.is_suitable_under_tree(&climate, worldheight, y, self.sea_level);
                if patch
                    .block_codes
                    .iter()
                    .any(|c| c == "mushroom-golddropmilkcap-normal")
                    && std::env::var("VS_RNG_TRACE").is_ok()
                {
                    eprintln!(
                        "P31 target {x}/{y}/{z} temp={} rain={} forest={} fert={} suitable={suitable} map={:?} density={}",
                        climate.temperature, climate.rainfall, climate.forest_density, climate.fertility,
                        patch.map_code,
                        patch.map_code.as_deref().map(|m| world.patch_density(m, x, z)).unwrap_or(-1)
                    );
                }
                if !suitable {
                    continue;
                }
                if let Some(map_code) = &patch.map_code {
                    let region_x = pos.0.div_euclid(self.region_size);
                    let region_z = pos.2.div_euclid(self.region_size);
                    let _ = (region_x, region_z);
                    if rnd.next_int(255) > world.patch_density(map_code, x, z) {
                        continue;
                    }
                }
                let mut first_block_id = 0;
                let mut found = true;
                if !patch.blocks_by_rock_type.is_empty() {
                    found = false;
                    for dy in 1..5 {
                        if y - dy <= 0 {
                            break;
                        }
                        let below = world.get_block(x, y - dy, z);
                        let code = world.block_code(below).unwrap_or("");
                        let last = code.rsplit('-').next().unwrap_or("");
                        if let Some((_, rid)) = self.rock_types.iter().find(|(r, _)| r == last) {
                            first_block_id = *rid;
                            found = true;
                            break;
                        }
                    }
                }
                if found {
                    if dbg_loose && std::env::var("VS_TREE_TRACE").is_ok() {
                        eprintln!(
                            "loose gen origin {x}/{y}/{z} seed={} tree={},{},{}",
                            rnd.current_seed(),
                            pos.0,
                            pos.1,
                            pos.2
                        );
                    }
                    patch.generate(world, rnd, x, y, z, first_block_id, None);
                    if dbg_loose && std::env::var("VS_TREE_TRACE").is_ok() {
                        eprintln!("loose gen exit seed={}", rnd.current_seed());
                    }
                }
            }
            if dbg_tree5 {
                eprintln!(
                    "under patch i={i} bodies={dbg_bodies} seed_after={}",
                    rnd.current_seed()
                );
            }
        }
        for patch in &self.on_tree_patches {
            if patch.tree_type != TreeType::Any && patch.tree_type != tree_type {
                continue;
            }
            let mut chance = 3.0
                * forestness
                * patch.chance
                * self.chance_multiplier.clone().next_float(1.0, rnd);
            loop {
                let prev = chance;
                chance -= 1.0;
                let body = rnd.next_float();
                if !(prev > body) {
                    break;
                }
                let dx = 1 - rnd.next_int(2) * 2;
                let dy = rnd.next_int(5);
                let dz = 1 - rnd.next_int(2) * 2;
                let x = pos.0 + dx;
                let y = pos.1 + dy;
                let z = pos.2 + dz;
                if world.get_block(x, y, z) != 0 {
                    continue;
                }
                let directions = [(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0)];
                let mut facing = None;
                for f in directions {
                    let n = world.get_block(x + f.0, y + f.1, z + f.2);
                    let ncode = world.block_code(n).unwrap_or("");
                    if ncode.starts_with("log-") && !ncode.starts_with("log-resin-") {
                        facing = Some(f);
                        break;
                    }
                }
                let Some(facing) = facing else {
                    break;
                };
                let climate = world.climate_condition(x, y, z);
                if patch.is_suitable_under_tree(&climate, worldheight, y, self.sea_level) {
                    if let Some(map_code) = &patch.map_code {
                        if rnd.next_int(255) > world.patch_density(map_code, x, z) {
                            continue;
                        }
                    }
                    let blocks = patch.blocks_for_rock(0);
                    if !blocks.is_empty() {
                        let index = rnd.next_int(blocks.len() as i32) as usize;
                        let id = blocks[index];
                        crate::patches::try_place_worldgen_with_face(
                            world, id, x, y, z, rnd, facing,
                        );
                    }
                }
            }
        }
    }
}

/// Place a block that may require an attachment face (on-tree patches).
pub fn tree_type_from_wood_code(code: &str) -> Option<&'static str> {
    let mut parts = code.split('-');
    let _ = parts.next();
    let _ = parts.next();
    match parts.next() {
        Some("pine") | Some("fir") | Some("larch") | Some("redwood") | Some("baldcypress") => {
            Some("Conifer")
        }
        Some("birch") | Some("oak") | Some("maple") => Some("Decidious"),
        Some("acacia") => Some("Acacia"),
        Some("kapok") => Some("Tropical"),
        _ => None,
    }
}
