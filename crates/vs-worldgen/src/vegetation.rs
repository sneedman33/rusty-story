//! Port of the tree portion of `GenVegetationAndPatches`.

use std::collections::HashMap;

use crate::blocklayers::{BlockRegistry, ChunkColumn, Map2D};
use crate::climate::bi_lerp_rgb_color;
use crate::climate::get_rain_fall;
use crate::forestfloor::ForestFloorSystem;
use crate::noise::LcgRandom;
use crate::patches::PatchWorld;
use crate::tree_properties::TreeSupplier;
use crate::treegen::{TreeGen, TreeGenParams, TreeWorld};

pub struct SingleChunkTreeWorld<'a> {
    pub column: &'a mut ChunkColumn,
}

impl<'a> TreeWorld for SingleChunkTreeWorld<'a> {
    fn tree_get_block(&self, x: i32, y: i32, z: i32) -> i32 {
        if x < 0 || y < 0 || z < 0 || x >= 32 || z >= 32 || y >= self.column.map_size_y {
            return 0;
        }
        self.column.get_block(x, y, z)
    }

    fn tree_set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if x < 0 || y < 0 || z < 0 || x >= 32 || z >= 32 || y >= self.column.map_size_y {
            return;
        }
        self.column.set_block(x, y, z, id);
        self.column.set_fluid(x, y, z, 0);
    }

    fn tree_map_size(&self) -> (i32, i32, i32) {
        (32, self.column.map_size_y, 32)
    }

    fn tree_rain_height(&self, x: i32, z: i32) -> i32 {
        self.column.rain_height[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] as i32
    }

    fn tree_is_side_solid(&self, x: i32, y: i32, z: i32, _face: i32) -> bool {
        if x < 0 || y < 0 || z < 0 || x >= 32 || z >= 32 {
            return false;
        }
        self.column.get_block(x, y, z) != 0
    }
}

pub struct ColumnWorld {
    pub columns: HashMap<(i32, i32), ChunkColumn>,
    pub map_size_y: i32,
}

impl ColumnWorld {
    pub fn new(map_size_y: i32) -> Self {
        Self {
            columns: HashMap::new(),
            map_size_y,
        }
    }

    pub fn insert(&mut self, chunk_x: i32, chunk_z: i32, column: ChunkColumn) {
        self.columns.insert((chunk_x, chunk_z), column);
    }
}

impl TreeWorld for ColumnWorld {
    fn tree_get_block(&self, x: i32, y: i32, z: i32) -> i32 {
        if y < 0 || y >= self.map_size_y {
            return 0;
        }
        let cx = x.div_euclid(32);
        let cz = z.div_euclid(32);
        let Some(column) = self.columns.get(&(cx, cz)) else {
            return 0;
        };
        column.get_block(x.rem_euclid(32), y, z.rem_euclid(32))
    }

    fn tree_set_block(&mut self, x: i32, y: i32, z: i32, id: i32) {
        if y < 0 || y >= self.map_size_y {
            return;
        }
        let cx = x.div_euclid(32);
        let cz = z.div_euclid(32);
        if let Some(column) = self.columns.get_mut(&(cx, cz)) {
            column.set_block(x.rem_euclid(32), y, z.rem_euclid(32), id);
            column.set_fluid(x.rem_euclid(32), y, z.rem_euclid(32), 0);
        }
    }

    fn tree_map_size(&self) -> (i32, i32, i32) {
        (1_024_000, self.map_size_y, 1_024_000)
    }

    fn tree_get_fluid(&self, x: i32, y: i32, z: i32) -> i32 {
        self.columns
            .get(&(x.div_euclid(32), z.div_euclid(32)))
            .map(|c| c.get_fluid(x.rem_euclid(32), y, z.rem_euclid(32)))
            .unwrap_or(0)
    }

    fn tree_rain_height(&self, x: i32, z: i32) -> i32 {
        self.columns
            .get(&(x.div_euclid(32), z.div_euclid(32)))
            .map(|c| c.rain_height[(z.rem_euclid(32) * 32 + x.rem_euclid(32)) as usize] as i32)
            .unwrap_or(0)
    }

    fn tree_is_side_solid(&self, x: i32, y: i32, z: i32, _face: i32) -> bool {
        self.tree_get_block(x, y, z) != 0
    }
}

#[allow(clippy::too_many_arguments)]
pub fn generate_trees(
    seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    column: &ChunkColumn,
    forest_map: Map2D<'_>,
    climate_map: Map2D<'_>,
    supplier: &TreeSupplier,
    registry: &dyn BlockRegistry,
    rnd: &mut LcgRandom,
    forest_mod: f32,
    world: &mut (impl TreeWorld + PatchWorld),
    base_x: i32,
    base_z: i32,
    forest_floor: Option<&ForestFloorSystem>,
    story_locations: Option<&[crate::story::StoryLocation]>,
) {
    rnd.init_position_seed(chunk_x, chunk_z);
    let region_chunk_size = 16i32;
    let rl_x = chunk_x.rem_euclid(region_chunk_size);
    let rl_z = chunk_z.rem_euclid(region_chunk_size);
    let fac_f = forest_map.inner_size as f32 / region_chunk_size as f32;
    let fac_c = climate_map.inner_size as f32 / region_chunk_size as f32;
    let forest_up_left =
        forest_map.get_unpadded_int((rl_x as f32 * fac_f) as i32, (rl_z as f32 * fac_f) as i32);
    let forest_up_right = forest_map.get_unpadded_int(
        (rl_x as f32 * fac_f + fac_f) as i32,
        (rl_z as f32 * fac_f) as i32,
    );
    let forest_bot_left = forest_map.get_unpadded_int(
        (rl_x as f32 * fac_f) as i32,
        (rl_z as f32 * fac_f + fac_f) as i32,
    );
    let forest_bot_right = forest_map.get_unpadded_int(
        (rl_x as f32 * fac_f + fac_f) as i32,
        (rl_z as f32 * fac_f + fac_f) as i32,
    );
    let climate_up_left =
        climate_map.get_unpadded_int((rl_x as f32 * fac_c) as i32, (rl_z as f32 * fac_c) as i32);
    let climate_up_right = climate_map.get_unpadded_int(
        (rl_x as f32 * fac_c + fac_c) as i32,
        (rl_z as f32 * fac_c) as i32,
    );
    let climate_bot_left = climate_map.get_unpadded_int(
        (rl_x as f32 * fac_c) as i32,
        (rl_z as f32 * fac_c + fac_c) as i32,
    );
    let climate_bot_right = climate_map.get_unpadded_int(
        (rl_x as f32 * fac_c + fac_c) as i32,
        (rl_z as f32 * fac_c + fac_c) as i32,
    );

    let climate = bi_lerp_rgb_color(
        0.5,
        0.5,
        climate_up_left,
        climate_up_right,
        climate_bot_left,
        climate_bot_right,
    );
    let wetrel = get_rain_fall(
        (climate >> 8) & 0xFF,
        world.tree_rain_height(base_x + 16, base_z + 16),
    ) as f32
        / 255.0;
    let temprel = ((climate >> 16) & 0xFF) as f32 / 255.0;
    let dryrel = 1.0 - wetrel;
    let drypenalty = 1.0 - (2.0 * (dryrel - 0.5 + 1.5 * (temprel - 0.6).max(0.0))).clamp(0.0, 0.8);
    let wetboost = 1.0 + 3.0 * (wetrel - 0.75).max(0.0);
    let mut tries_trees =
        (supplier.trees_per_chunk.clone().next_float(1.0, rnd) * drypenalty * wetboost) as i32;
    if std::env::var("VS_TREE_TRACE").is_ok() {
        eprintln!(
            "gen_trees tries={tries_trees} wet={wetrel} y={}",
            world.tree_rain_height(base_x + 16, base_z + 16)
        );
    }
    let mut trees_generated = 0;
    let mut tree_try_random = LcgRandom::new(seed - 87_698);
    while tries_trees > 0 {
        tree_try_random.set_world_seed(seed - 87_698 + tries_trees as i64);
        tree_try_random.init_position_seed(chunk_x, chunk_z);
        tries_trees -= 1;
        let dx = tree_try_random.next_int(32);
        let dz = tree_try_random.next_int(32);
        let x = dx;
        let z = dz;
        if x < 0 || z < 0 || x >= 32 || z >= 32 {
            continue;
        }
        let mut y = world.tree_rain_height(base_x + x, base_z + z);
        if y <= 0 || y >= column.map_size_y - 15 {
            continue;
        }
        let mut underwater = false;
        let mut pos_id = world.tree_get_block(base_x + x, y, base_z + z);
        if pos_id == 0 {
            pos_id = world.tree_get_fluid(base_x + x, y, base_z + z);
        }
        if registry.is_liquid(pos_id) {
            underwater = true;
            y -= 1;
            let mut id2 = world.tree_get_block(base_x + x, y, base_z + z);
            if id2 == 0 {
                id2 = world.tree_get_fluid(base_x + x, y, base_z + z);
            }
            if registry.is_liquid(id2) {
                y -= 1;
            }
        }
        let soil = world.tree_get_block(base_x + x, y, base_z + z);
        if registry.fertility(soil) == 0 {
            if std::env::var("VS_TREE_TRACE").is_ok() && dx < 3 {
                eprintln!("  skip fert dx={dx} dz={dz} y={y} soil={soil}");
            }
            continue;
        }
        let tree_density = bi_lerp(
            forest_up_left as f32,
            forest_up_right as f32,
            forest_bot_left as f32,
            forest_bot_right as f32,
            dx as f32 / 32.0,
            dz as f32 / 32.0,
        );
        let climate = bi_lerp_rgb_color(
            dx as f32 / 32.0,
            dz as f32 / 32.0,
            climate_up_left,
            climate_up_right,
            climate_bot_left,
            climate_bot_right,
        );
        let tree_density = (tree_density + forest_mod * 255.0).clamp(0.0, 255.0);
        let normalized = tree_density / 255.0;
        if tree_try_random.next_float() > (0.0025f32).max(normalized * normalized)
            || forest_mod <= -1.0
        {
            continue;
        }
        let inst = supplier.get_random_tree(
            &mut tree_try_random,
            climate,
            tree_density as i32,
            y,
            underwater,
        );
        let Some(instance) = inst else {
            if std::env::var("VS_TREE_TRACE").is_ok() {
                eprintln!(
                    "  no instance dx={dx} dz={dz} y={y} density={tree_density} climate={climate}"
                );
            }
            continue;
        };
        if std::env::var("VS_TREE_TRACE").is_ok() {
            eprintln!(
                "tree grow pos={}/{}/{} size={} seed={} code={}",
                base_x + x,
                y,
                base_z + z,
                instance.size,
                tree_try_random.current_seed(),
                supplier.generators[instance.generator_index].code
            );
        }
        if story_locations.is_some_and(|locations| {
            crate::story::get_blocking_structure_at(
                locations,
                base_x + x,
                base_z + z,
                crate::storygen::category_hash("trees").unwrap(),
            )
            .is_some()
        }) {
            continue;
        }
        let mut tree_pos = (base_x + x, y, base_z + z);
        let replaceable = registry.replaceable(world.tree_get_block(base_x + x, y, base_z + z));
        if replaceable >= 6000 {
            tree_pos.1 -= 1;
        }
        let config = supplier.generators[instance.generator_index].clone();
        let generator = TreeGen::new(config, registry);
        let params = TreeGenParams {
            size: instance.size,
            skip_forest_floor: false,
            vines_growth_chance: instance.vines_growth_chance,
            moss_growth_chance: instance.moss_growth_chance,
            other_block_chance: 1.0,
            trees_in_chunk_generated: trees_generated,
            hemisphere: 0,
        };
        let skip_ff = params.skip_forest_floor;
        generator.clear_places();
        generator.grow_tree(world, tree_pos, params, &mut tree_try_random);
        if !skip_ff {
            if let Some(ff) = forest_floor {
                let places = generator.take_places();
                ff.create(
                    world,
                    &generator.config,
                    tree_pos,
                    &mut tree_try_random,
                    trees_generated,
                    &places,
                );
            }
        }
        trees_generated += 1;
    }
    if std::env::var("VS_TREE_TRACE").is_ok() {
        eprintln!("gen_trees generated={trees_generated}");
    }
}

#[allow(clippy::too_many_arguments)]
pub fn generate_patches<W: PatchWorld>(
    seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    post_pass: bool,
    cfg: &crate::patches::BlockPatchConfig,
    world: &mut W,
    forest_mod: f32,
    climate_map: Map2D<'_>,
    forest_map: Map2D<'_>,
    shrub_map: Map2D<'_>,
    rock_types: &[(String, i32)],
    story_locations: Option<&[crate::story::StoryLocation]>,
) {
    let region_chunk_size = 16i32;
    let rl_x = chunk_x.rem_euclid(region_chunk_size);
    let rl_z = chunk_z.rem_euclid(region_chunk_size);
    let corner = |map: Map2D<'_>| {
        let fac = map.inner_size as f32 / region_chunk_size as f32;
        (
            map.get_unpadded_int((rl_x as f32 * fac) as i32, (rl_z as f32 * fac) as i32),
            map.get_unpadded_int((rl_x as f32 * fac + fac) as i32, (rl_z as f32 * fac) as i32),
            map.get_unpadded_int((rl_x as f32 * fac) as i32, (rl_z as f32 * fac + fac) as i32),
            map.get_unpadded_int(
                (rl_x as f32 * fac + fac) as i32,
                (rl_z as f32 * fac + fac) as i32,
            ),
        )
    };
    let (forest_ul, forest_ur, forest_bl, forest_br) = corner(forest_map);
    let (shrub_ul, shrub_ur, shrub_bl, shrub_br) = corner(shrub_map);
    let (climate_ul, climate_ur, climate_bl, climate_br) = corner(climate_map);
    let base_x = chunk_x * 32;
    let base_z = chunk_z * 32;
    let mut generated = 0;
    let mut iterations = 0;
    for (i, patch) in cfg.patches_non_tree.iter().enumerate() {
        if patch.post_pass != post_pass {
            continue;
        }
        let mut rnd = LcgRandom::new(seed - 87_698 + i as i64);
        rnd.init_position_seed(chunk_x, chunk_z);
        let mut chance = patch.chance * cfg.chance_multiplier.clone().next_float(1.0, &mut rnd);
        loop {
            let prev = chance;
            chance -= 1.0;
            let body = rnd.next_float();
            if !(prev > body) {
                break;
            }
            iterations += 1;
            let dx = rnd.next_int(32);
            let dz = rnd.next_int(32);
            let x = base_x + dx;
            let z = base_z + dz;
            let y = world.rain_height(x, z);
            if y <= 0 || y >= world.map_size_y() - 15 {
                continue;
            }
            let fluid = world.get_fluid(x, y, z);
            let forest_rel = (bi_lerp(
                forest_ul as f32,
                forest_ur as f32,
                forest_bl as f32,
                forest_br as f32,
                dx as f32 / 32.0,
                dz as f32 / 32.0,
            ) / 255.0
                + forest_mod)
                .clamp(0.0, 1.0);
            let shrub_rel = (bi_lerp(
                shrub_ul as f32,
                shrub_ur as f32,
                shrub_bl as f32,
                shrub_br as f32,
                dx as f32 / 32.0,
                dz as f32 / 32.0,
            ) / 255.0)
                .clamp(0.0, 1.0);
            let climate = bi_lerp_rgb_color(
                dx as f32 / 32.0,
                dz as f32 / 32.0,
                climate_ul,
                climate_ur,
                climate_bl,
                climate_br,
            );
            if !patch.is_suitable_at(
                world.fluid_code(fluid),
                world.map_size_y(),
                climate,
                y,
                forest_rel,
                shrub_rel,
                -1,
                110,
            ) {
                continue;
            }
            if let Some(map_code) = &patch.map_code {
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
                    if let Some((_, rid)) = rock_types.iter().find(|(r, _)| r == last) {
                        first_block_id = *rid;
                        found = true;
                        break;
                    }
                }
            }
            if found {
                generated += 1;
                let intersects = |tx: i32, tz: i32| {
                    story_locations.is_some_and(|locations| {
                        crate::story::get_blocking_structure_at(
                            locations,
                            tx,
                            tz,
                            crate::storygen::category_hash("patches").unwrap(),
                        )
                        .is_some()
                    })
                };
                patch.generate(world, &mut rnd, x, y, z, first_block_id, Some(&intersects));
            }
        }
    }
    if std::env::var("VS_PATCH_TRACE").is_ok() {
        eprintln!(
            "generate_patches post={post_pass} generated={generated} iterations={iterations}"
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub fn generate_shrubs(
    seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    supplier: &TreeSupplier,
    shrub_map: Map2D<'_>,
    climate_map: Map2D<'_>,
    registry: &dyn BlockRegistry,
    rnd: &mut LcgRandom,
    world: &mut (impl TreeWorld + PatchWorld),
    base_x: i32,
    base_z: i32,
    forest_mod: f32,
    story_locations: Option<&[crate::story::StoryLocation]>,
) {
    rnd.init_position_seed(chunk_x, chunk_z);
    let region_chunk_size = 16i32;
    let rl_x = chunk_x.rem_euclid(region_chunk_size);
    let rl_z = chunk_z.rem_euclid(region_chunk_size);
    let corners = |map: Map2D<'_>| {
        let fac = map.inner_size as f32 / region_chunk_size as f32;
        (
            map.get_unpadded_int((rl_x as f32 * fac) as i32, (rl_z as f32 * fac) as i32),
            map.get_unpadded_int((rl_x as f32 * fac + fac) as i32, (rl_z as f32 * fac) as i32),
            map.get_unpadded_int((rl_x as f32 * fac) as i32, (rl_z as f32 * fac + fac) as i32),
            map.get_unpadded_int(
                (rl_x as f32 * fac + fac) as i32,
                (rl_z as f32 * fac + fac) as i32,
            ),
        )
    };
    let (shrub_ul, shrub_ur, shrub_bl, shrub_br) = corners(shrub_map);
    let (climate_ul, climate_ur, climate_bl, climate_br) = corners(climate_map);
    let mut tries = supplier.shrubs_per_chunk.clone().next_float(1.0, rnd) as i32;
    if std::env::var("VS_TREE_TRACE").is_ok() {
        eprintln!("gen_shrubs tries={tries}");
    }
    let mut shrub_try_random = LcgRandom::new(seed - 87_698);
    while tries > 0 {
        shrub_try_random.set_world_seed(seed - 87_698 + tries as i64);
        shrub_try_random.init_position_seed(chunk_x, chunk_z);
        tries -= 1;
        let dx = shrub_try_random.next_int(32);
        let dz = shrub_try_random.next_int(32);
        let x = base_x + dx;
        let z = base_z + dz;
        let y = world.tree_rain_height(x, z);
        if y <= 0 || y >= world.tree_map_size().1 - 15 {
            continue;
        }
        let pos_id = world.tree_get_block(x, y, z);
        if registry.fertility(pos_id) == 0 {
            continue;
        }
        let climate = bi_lerp_rgb_color(
            dx as f32 / 32.0,
            dz as f32 / 32.0,
            climate_ul,
            climate_ur,
            climate_bl,
            climate_br,
        );
        let shrub_chance = (bi_lerp(
            shrub_ul as f32,
            shrub_ur as f32,
            shrub_bl as f32,
            shrub_br as f32,
            dx as f32 / 32.0,
            dz as f32 / 32.0,
        ) + 255.0 * forest_mod)
            .clamp(0.0, 255.0);
        let rel = shrub_chance / 255.0;
        if shrub_try_random.next_float() > rel * rel {
            continue;
        }
        let inst =
            supplier.get_random_shrub(&mut shrub_try_random, climate, shrub_chance as i32, y);
        let Some(instance) = inst else {
            if std::env::var("VS_TREE_TRACE").is_ok() {
                eprintln!(
                    "  shrub no instance dx={dx} dz={dz} y={y} density={shrub_chance} climate={climate}"
                );
            }
            continue;
        };
        if story_locations.is_some_and(|locations| {
            crate::story::get_blocking_structure_at(
                locations,
                x,
                z,
                crate::storygen::category_hash("shrubs").unwrap(),
            )
            .is_some()
        }) {
            continue;
        }
        let mut tree_pos = (x, y, z);
        if registry.replaceable(world.tree_get_block(x, y, z)) >= 6000 {
            tree_pos.1 -= 1;
        }
        let config = supplier.generators[instance.generator_index].clone();
        let generator = TreeGen::new(config, registry);
        if std::env::var("VS_TREE_TRACE").is_ok() {
            eprintln!(
                "shrub grow pos={x}/{y}/{z} size={} seed={} code={}",
                instance.size,
                shrub_try_random.current_seed(),
                supplier.generators[instance.generator_index].code
            );
        }
        let params = TreeGenParams {
            size: instance.size,
            skip_forest_floor: true,
            vines_growth_chance: instance.vines_growth_chance,
            moss_growth_chance: instance.moss_growth_chance,
            other_block_chance: 1.0,
            trees_in_chunk_generated: 0,
            hemisphere: 0,
        };
        generator.grow_tree(world, tree_pos, params, &mut shrub_try_random);
    }
}

fn bi_lerp(a: f32, b: f32, c: f32, d: f32, x: f32, z: f32) -> f32 {
    let top = a + (b - a) * x;
    let bot = c + (d - c) * x;
    top + (bot - top) * z
}
