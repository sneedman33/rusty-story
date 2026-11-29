//! Port of vanilla `TreeGen` plus the tree asset configuration.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use serde_json::Value;

use crate::blocklayers::BlockRegistry;
use crate::distributions::{EvolvingNatFloat, NatFloat};
use crate::noise::{fast_cos, fast_sin, LcgRandom};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeGenConfigJson {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub y_offset: i32,
    #[serde(default)]
    pub size_multiplier: f32,
    #[serde(default)]
    pub size_var: NatFloat,
    #[serde(default)]
    pub height_multiplier: f32,
    #[serde(default)]
    pub trunks: Vec<TreeGenTrunkJson>,
    #[serde(default)]
    pub branches: Vec<TreeGenBranchJson>,
    #[serde(default)]
    pub tree_blocks: TreeGenBlocksJson,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inheritance {
    #[serde(default)]
    pub from: i32,
    #[serde(default)]
    pub skip: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeGenBranchJson {
    #[serde(default)]
    pub inherit: Option<Inheritance>,
    #[serde(default = "default_one_f32")]
    pub width_multiplier: f32,
    #[serde(default = "default_width_loss", alias = "widthLoss")]
    pub widthloss: f32,
    #[serde(default, alias = "randomWidthloss", alias = "randomWidthLoss")]
    pub random_width_loss: Option<NatFloat>,
    #[serde(default = "default_one_f32")]
    pub widthloss_curve: f32,
    #[serde(default = "default_die_at")]
    pub die_at: NatFloat,
    #[serde(default)]
    pub gravity_drag: f32,
    #[serde(default)]
    pub angle_vert: NatFloat,
    #[serde(default = "default_angle_hori")]
    pub angle_hori: NatFloat,
    #[serde(default = "default_one_f32")]
    pub branch_width_loss_mul: f32,
    #[serde(default = "default_identical")]
    pub angle_vert_evolve: EvolvingNatFloat,
    #[serde(default = "default_identical")]
    pub angle_hori_evolve: EvolvingNatFloat,
    #[serde(default)]
    pub no_logs: bool,
    #[serde(default = "default_branch_start")]
    pub branch_start: NatFloat,
    #[serde(default = "default_branch_spacing")]
    pub branch_spacing: NatFloat,
    #[serde(default = "default_pi_natfloat")]
    pub branch_vertical_angle: NatFloat,
    #[serde(default = "default_pi_natfloat")]
    pub branch_horizontal_angle: NatFloat,
    #[serde(default = "default_zero_natfloat")]
    pub branch_width_multiplier: NatFloat,
    #[serde(default = "default_no_value_set")]
    pub branch_width_multiplier_evolve: EvolvingNatFloat,
    #[serde(default = "default_one_natfloat")]
    pub branch_quantity: NatFloat,
    #[serde(default = "default_no_value_set")]
    pub branch_quantity_evolve: EvolvingNatFloat,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeGenTrunkJson {
    #[serde(flatten)]
    pub branch: TreeGenBranchJson,
    #[serde(default = "default_half")]
    pub dx: f32,
    #[serde(default = "default_half")]
    pub dz: f32,
    #[serde(default = "default_one_f32")]
    pub probability: f32,
    #[serde(default)]
    pub segment: i32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeGenBlocksJson {
    #[serde(default)]
    pub log_block_code: String,
    #[serde(default)]
    pub other_log_block_code: Option<String>,
    #[serde(default = "default_other_log_chance")]
    pub other_log_chance: f64,
    #[serde(default)]
    pub leaves_block_code: String,
    #[serde(default)]
    pub leaves_branchy_block_code: String,
    #[serde(default)]
    pub vines_block_code: Option<String>,
    #[serde(default)]
    pub moss_decor_code: Option<String>,
    #[serde(default)]
    pub vines_end_block_code: Option<String>,
    #[serde(default)]
    pub trunk_segment_base: Option<String>,
    #[serde(default)]
    pub trunk_segment_variants: Option<Vec<String>>,
    #[serde(default)]
    pub leaves_levels: i32,
}

fn default_one_f32() -> f32 {
    1.0
}
fn default_width_loss() -> f32 {
    0.05
}
fn default_die_at() -> NatFloat {
    NatFloat::uniform(0.0002, 0.0)
}
fn default_angle_hori() -> NatFloat {
    NatFloat::uniform(0.0, std::f32::consts::PI)
}
fn default_identical() -> EvolvingNatFloat {
    EvolvingNatFloat::identical(0.0)
}
fn default_branch_start() -> NatFloat {
    NatFloat::uniform(0.7, 0.0)
}
fn default_branch_spacing() -> NatFloat {
    NatFloat::uniform(0.3, 0.0)
}
fn default_pi_natfloat() -> NatFloat {
    NatFloat::uniform(0.0, std::f32::consts::PI)
}
fn default_zero_natfloat() -> NatFloat {
    NatFloat::uniform(0.0, 0.0)
}
fn default_one_natfloat() -> NatFloat {
    NatFloat::uniform(1.0, 0.0)
}
fn default_no_value_set() -> EvolvingNatFloat {
    EvolvingNatFloat::no_value_set()
}
fn default_other_log_chance() -> f64 {
    0.01
}
fn default_half() -> f32 {
    0.5
}

#[derive(Debug, Clone)]
pub struct TreeGenBranch {
    pub width_multiplier: f32,
    pub widthloss: f32,
    pub random_width_loss: Option<NatFloat>,
    pub widthloss_curve: f32,
    pub die_at: NatFloat,
    pub gravity_drag: f32,
    pub angle_vert: NatFloat,
    pub angle_hori: NatFloat,
    pub branch_width_loss_mul: f32,
    pub angle_vert_evolve: EvolvingNatFloat,
    pub angle_hori_evolve: EvolvingNatFloat,
    pub no_logs: bool,
    pub branch_start: NatFloat,
    pub branch_spacing: NatFloat,
    pub branch_vertical_angle: NatFloat,
    pub branch_horizontal_angle: NatFloat,
    pub branch_width_multiplier: NatFloat,
    pub branch_width_multiplier_evolve: EvolvingNatFloat,
    pub branch_quantity: NatFloat,
    pub branch_quantity_evolve: EvolvingNatFloat,
}

impl TreeGenBranch {
    fn width_loss(&self, rand: &mut LcgRandom) -> f32 {
        match &self.random_width_loss {
            Some(n) => {
                let mut n = n.clone();
                n.next_float(1.0, rand)
            }
            None => self.widthloss,
        }
    }

    fn get_block_id(
        &self,
        rand: &mut LcgRandom,
        width: f32,
        blocks: &TreeGenBlocks,
        tree_sub_type: i32,
        other_log_chance: f64,
        params: &TreeGenParams,
    ) -> i32 {
        if width >= 0.3 && !self.no_logs {
            if blocks.other_log_block_code.is_none() || rand.next_double() >= other_log_chance {
                blocks.log_block_id
            } else {
                blocks.other_log_block_id
            }
        } else {
            blocks.get_leaves(width, tree_sub_type)
        }
    }
}

#[derive(Debug, Clone)]
pub struct TreeGenTrunk {
    pub branch: TreeGenBranch,
    pub dx: f32,
    pub dz: f32,
    pub probability: f32,
    pub segment: i32,
}

#[derive(Debug, Clone, Default)]
pub struct TreeGenBlocks {
    pub log_block_code: String,
    pub other_log_block_code: Option<String>,
    pub other_log_chance: f64,
    pub leaves_block_code: String,
    pub leaves_branchy_block_code: String,
    pub vines_block_code: Option<String>,
    pub moss_decor_code: Option<String>,
    pub vines_end_block_code: Option<String>,
    pub trunk_segment_base: Option<String>,
    pub trunk_segment_variants: Option<Vec<String>>,
    pub leaves_levels: i32,
    pub log_block_id: i32,
    pub other_log_block_id: i32,
    pub leaves_block_id: i32,
    pub leaves_branchy_block_id: i32,
    pub trunk_segment_block_ids: Vec<i32>,
    pub moss_decor_id: i32,
    pub vines_block_id: i32,
    pub vines_end_block_id: i32,
    pub vines_block_ids: [i32; 4],
    pub vines_end_block_ids: [i32; 4],
    pub block_ids: HashSet<i32>,
    pub leaves_by_level: Vec<Vec<i32>>,
    leaf_level_factor: f32,
}

impl TreeGenBlocks {
    pub fn resolve(&mut self, registry: &dyn BlockRegistry) {
        self.log_block_id = registry.id(&self.log_block_code).unwrap_or(0);
        self.other_log_block_id = self
            .other_log_block_code
            .as_deref()
            .and_then(|code| registry.id(code))
            .unwrap_or(0);
        self.leaves_block_id = registry.id(&self.leaves_block_code).unwrap_or(0);
        self.leaves_branchy_block_id = registry.id(&self.leaves_branchy_block_code).unwrap_or(0);
        self.moss_decor_id = self
            .moss_decor_code
            .as_deref()
            .and_then(|code| registry.id(code))
            .unwrap_or(0);
        self.vines_block_id = self
            .vines_block_code
            .as_deref()
            .and_then(|code| registry.id(code))
            .unwrap_or(0);
        self.vines_end_block_id = self
            .vines_end_block_code
            .as_deref()
            .and_then(|code| registry.id(code))
            .unwrap_or(0);
        let facings = ["north", "east", "south", "west"];
        for (i, facing) in facings.iter().enumerate() {
            self.vines_block_ids[i] = self
                .vines_block_code
                .as_deref()
                .map(|c| {
                    c.rsplit_once('-')
                        .map(|(base, _)| format!("{base}-{facing}"))
                        .unwrap_or_else(|| c.to_string())
                })
                .and_then(|c| registry.id(&c))
                .unwrap_or(0);
            self.vines_end_block_ids[i] = self
                .vines_end_block_code
                .as_deref()
                .map(|c| {
                    c.rsplit_once('-')
                        .map(|(base, _)| format!("{base}-{facing}"))
                        .unwrap_or_else(|| c.to_string())
                })
                .and_then(|c| registry.id(&c))
                .unwrap_or(0);
        }
        if let (Some(base), Some(variants)) =
            (&self.trunk_segment_base, &self.trunk_segment_variants)
        {
            for variant in variants {
                let code = format!("{base}{variant}-ud");
                self.trunk_segment_block_ids
                    .push(registry.id(&code).unwrap_or(0));
            }
        }
        self.leaf_level_factor = 5.0;
        if self.leaves_levels == 0 {
            let parts: Vec<&str> = self.leaves_block_code.split('-').collect();
            let branchy_parts: Vec<&str> = self.leaves_branchy_block_code.split('-').collect();
            if parts.len() > 2
                && parts[1] == "grown"
                && self.leaves_branchy_block_code != "log-grown-baldcypress-ud"
            {
                let mut leaves = Vec::new();
                let mut branchy = Vec::new();
                for level in 1..=7 {
                    let leaf_code = format!("{}-grown{}-{}", parts[0], level, parts[2..].join("-"));
                    let branch_code = format!(
                        "{}-grown{}-{}",
                        branchy_parts[0],
                        level,
                        branchy_parts[2..].join("-")
                    );
                    let leaf = registry.id(&leaf_code);
                    let branch = registry.id(&branch_code);
                    if leaf.is_none() || branch.is_none() {
                        break;
                    }
                    leaves.push(leaf.unwrap());
                    branchy.push(branch.unwrap());
                }
                if !leaves.is_empty() {
                    self.leaves_by_level = vec![leaves, branchy];
                }
            }
            if self.leaves_by_level.is_empty() {
                self.leaves_by_level = vec![
                    vec![self.leaves_block_id],
                    vec![self.leaves_branchy_block_id],
                ];
            }
        } else {
            self.leaves_by_level = vec![vec![self.leaves_block_id]];
            self.leaf_level_factor = (self.leaves_levels as f32 - 0.5) / 0.3;
        }
        self.block_ids.insert(self.log_block_id);
        self.block_ids.insert(self.leaves_block_id);
        self.block_ids.insert(self.leaves_branchy_block_id);
        if self.other_log_block_id != 0 {
            self.block_ids.insert(self.other_log_block_id);
        }
        for level in &self.leaves_by_level {
            for id in level {
                self.block_ids.insert(*id);
            }
        }
    }

    pub fn get_leaves(&self, width: f32, tree_sub_type: i32) -> i32 {
        let index = ((width * self.leaf_level_factor + 0.5) as usize)
            .min(self.leaves_by_level.len().saturating_sub(1));
        let level = &self.leaves_by_level[index];
        level[tree_sub_type as usize % level.len()]
    }
}

#[derive(Debug, Clone)]
pub struct TreeGenConfig {
    pub code: String,
    pub y_offset: i32,
    pub size_multiplier: f32,
    pub size_var: NatFloat,
    pub trunks: Vec<TreeGenTrunk>,
    pub branches: Vec<TreeGenBranch>,
    pub tree_blocks: TreeGenBlocks,
}

impl TreeGenConfig {
    pub fn from_json(value: &Value, registry: &dyn BlockRegistry) -> Option<Self> {
        let mut value = value.clone();
        apply_inheritance_to_value(&mut value, "trunks");
        apply_inheritance_to_value(&mut value, "branches");
        let json: TreeGenConfigJson = serde_json::from_value(value).ok()?;
        let tree_blocks = TreeGenBlocks {
            log_block_code: json.tree_blocks.log_block_code,
            other_log_block_code: json.tree_blocks.other_log_block_code,
            other_log_chance: json.tree_blocks.other_log_chance,
            leaves_block_code: json.tree_blocks.leaves_block_code,
            leaves_branchy_block_code: json.tree_blocks.leaves_branchy_block_code,
            vines_block_code: json.tree_blocks.vines_block_code,
            moss_decor_code: json.tree_blocks.moss_decor_code,
            vines_end_block_code: json.tree_blocks.vines_end_block_code,
            trunk_segment_base: json.tree_blocks.trunk_segment_base,
            trunk_segment_variants: json.tree_blocks.trunk_segment_variants,
            leaves_levels: json.tree_blocks.leaves_levels,
            ..Default::default()
        };
        let trunks = json
            .trunks
            .iter()
            .map(|trunk| TreeGenTrunk {
                branch: convert_branch(&trunk.branch),
                dx: trunk.dx,
                dz: trunk.dz,
                probability: trunk.probability,
                segment: trunk.segment,
            })
            .collect();
        let branches = json.branches.iter().map(convert_branch).collect();
        let mut tree_blocks = tree_blocks;
        tree_blocks.resolve(registry);
        Some(Self {
            code: json.code,
            y_offset: json.y_offset,
            size_multiplier: json.size_multiplier,
            size_var: json.size_var,
            trunks,
            branches,
            tree_blocks,
        })
    }
}

fn convert_branch(branch: &TreeGenBranchJson) -> TreeGenBranch {
    TreeGenBranch {
        width_multiplier: branch.width_multiplier,
        widthloss: branch.widthloss,
        random_width_loss: branch.random_width_loss.clone(),
        widthloss_curve: branch.widthloss_curve,
        die_at: branch.die_at.clone(),
        gravity_drag: branch.gravity_drag,
        angle_vert: branch.angle_vert.clone(),
        angle_hori: branch.angle_hori.clone(),
        branch_width_loss_mul: branch.branch_width_loss_mul,
        angle_vert_evolve: branch.angle_vert_evolve.clone(),
        angle_hori_evolve: branch.angle_hori_evolve.clone(),
        no_logs: branch.no_logs,
        branch_start: branch.branch_start.clone(),
        branch_spacing: branch.branch_spacing.clone(),
        branch_vertical_angle: branch.branch_vertical_angle.clone(),
        branch_horizontal_angle: branch.branch_horizontal_angle.clone(),
        branch_width_multiplier: branch.branch_width_multiplier.clone(),
        branch_width_multiplier_evolve: branch.branch_width_multiplier_evolve.clone(),
        branch_quantity: branch.branch_quantity.clone(),
        branch_quantity_evolve: branch.branch_quantity_evolve.clone(),
    }
}

fn apply_inheritance_to_value(value: &mut Value, key: &str) {
    let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) else {
        return;
    };
    let snapshot = items.clone();
    for i in 1..items.len() {
        let Some(inherit) = items[i].get("inherit").cloned() else {
            continue;
        };
        let from = inherit.get("from").and_then(Value::as_i64).unwrap_or(-1);
        if from < 0 || from as usize >= i {
            continue;
        }
        let skip: Vec<String> = inherit
            .get("skip")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let base = snapshot[from as usize]
            .as_object()
            .cloned()
            .unwrap_or_default();
        if let Some(current) = items[i].as_object_mut() {
            for (k, v) in base {
                if k != "inherit" && !skip.contains(&k) {
                    current.insert(k, v);
                }
            }
        }
    }
}

pub trait TreeWorld {
    fn tree_get_block(&self, x: i32, y: i32, z: i32) -> i32;
    fn tree_set_block(&mut self, x: i32, y: i32, z: i32, id: i32);
    fn tree_map_size(&self) -> (i32, i32, i32);
    fn tree_rain_height(&self, x: i32, z: i32) -> i32;
    fn tree_get_fluid(&self, _x: i32, _y: i32, _z: i32) -> i32 {
        0
    }
    fn tree_is_side_solid(&self, _x: i32, _y: i32, _z: i32, _face: i32) -> bool {
        false
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TreeGenParams {
    pub size: f32,
    pub skip_forest_floor: bool,
    pub vines_growth_chance: f32,
    pub moss_growth_chance: f32,
    pub other_block_chance: f32,
    pub trees_in_chunk_generated: i32,
    pub hemisphere: i32,
}

impl Default for TreeGenParams {
    fn default() -> Self {
        Self {
            size: 1.0,
            skip_forest_floor: false,
            vines_growth_chance: 0.0,
            moss_growth_chance: 0.0,
            other_block_chance: 1.0,
            trees_in_chunk_generated: 0,
            hemisphere: 0,
        }
    }
}

pub struct TreeGen<'a> {
    pub config: TreeGenConfig,
    registry: &'a dyn BlockRegistry,
    pub places: std::cell::RefCell<Vec<(f32, f32)>>,
}

impl<'a> TreeGen<'a> {
    pub fn new(config: TreeGenConfig, registry: &'a dyn BlockRegistry) -> Self {
        Self {
            config,
            registry,
            places: std::cell::RefCell::new(Vec::new()),
        }
    }

    pub fn clear_places(&self) {
        self.places.borrow_mut().clear();
    }

    pub fn take_places(&self) -> Vec<(f32, f32)> {
        std::mem::take(&mut *self.places.borrow_mut())
    }

    pub fn grow_tree<W: TreeWorld>(
        &self,
        world: &mut W,
        pos: (i32, i32, i32),
        params: TreeGenParams,
        rand: &mut LcgRandom,
    ) {
        let trace_var = std::env::var("VS_TREE_TRACE").ok();
        let trace_self = trace_var
            .as_deref()
            .map(|value| value == format!("{},{},{}", pos.0, pos.1, pos.2))
            .unwrap_or(false);
        if trace_self {
            eprintln!("grow_tree START seed={} pos={:?}", rand.current_seed(), pos);
        }
        let tree_sub_type = rand.next_int(8);
        let mut size = params.size * self.config.size_multiplier;
        let mut size_var = self.config.size_var.clone();
        size += size_var.next_float(1.0, rand);
        if trace_self {
            eprintln!(
                "grow_tree pos={:?} subtype={} size_param={} size={} config={} yoffset={} leaves_levels={} leaf_ids={:?} factor={} leaves_code={} branchy_code={} log={}",
                pos, tree_sub_type, params.size, size, self.config.code, self.config.y_offset, self.config.tree_blocks.leaves_levels, self.config.tree_blocks.leaves_by_level, self.config.tree_blocks.leaf_level_factor, self.config.tree_blocks.leaves_block_code, self.config.tree_blocks.leaves_branchy_block_code, self.config.tree_blocks.log_block_code
            );
        }
        let base_pos = (pos.0, pos.1 + self.config.y_offset, pos.2);
        let trace_branch = trace_var
            .as_deref()
            .map(|value| value == format!("{},{},{}", base_pos.0, base_pos.1, base_pos.2))
            .unwrap_or(false);
        let trunk = self.config.trunks.first().cloned();
        let Some(first_trunk) = trunk else {
            return;
        };
        let trunk_height = first_trunk
            .branch
            .die_at
            .clone()
            .next_float(1.0, rand)
            .max(0.0);
        let trunk_width_loss = first_trunk.branch.width_loss(rand);
        for trunk in &self.config.trunks {
            if trace_var.is_some() {
                eprintln!(
                    "trunk loop len={} prob={}",
                    self.config.trunks.len(),
                    trunk.probability
                );
            }
            if rand.next_double() <= trunk.probability as f64 {
                let mut angle_vert = trunk.branch.angle_vert.clone();
                let mut angle_hori = trunk.branch.angle_hori.clone();
                self.grow_branch(
                    world,
                    0,
                    base_pos,
                    tree_sub_type,
                    trunk.dx,
                    0.0,
                    trunk.dz,
                    angle_vert.next_float(1.0, rand),
                    angle_hori.next_float(1.0, rand),
                    size * trunk.branch.width_multiplier,
                    trunk_height,
                    trunk_width_loss,
                    self.config.trunks.len() > 1,
                    params,
                    rand,
                    trace_branch,
                );
            }
        }
        let _ = params.skip_forest_floor;
        if trace_self {
            eprintln!("grow_tree END seed={}", rand.current_seed());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn grow_branch<W: TreeWorld>(
        &self,
        world: &mut W,
        depth: i32,
        base_pos: (i32, i32, i32),
        tree_sub_type: i32,
        mut dx: f32,
        mut dy: f32,
        mut dz: f32,
        angle_ver_start: f32,
        angle_hor_start: f32,
        mut cur_width: f32,
        die_at: f32,
        trunk_width_loss: f32,
        wide_trunk: bool,
        params: TreeGenParams,
        rand: &mut LcgRandom,
        trace: bool,
    ) {
        if depth > 30 {
            return;
        }
        if trace {
            eprintln!("branch depth={depth} base={},{},{} dx={dx} dy={dy} dz={dz} av={angle_ver_start} ah={angle_hor_start} w={cur_width} die={die_at} seed={}", base_pos.0, base_pos.1, base_pos.2, rand.current_seed());
        }
        let branch = if depth == 0 {
            &self.config.trunks[0].branch
        } else {
            self.config
                .branches
                .get((depth as usize - 1).min(self.config.branches.len().saturating_sub(1)))
                .unwrap_or(&self.config.trunks[0].branch)
        };
        let mut widthloss = if depth == 0 {
            trunk_width_loss
        } else {
            branch.width_loss(rand)
        };
        let widthloss_curve = branch.widthloss_curve;
        let mut branchspacing = branch.branch_spacing.clone().next_float(1.0, rand);
        let branchstart = branch.branch_start.clone().next_float(1.0, rand);
        let branch_quantity_start = branch.branch_quantity.clone().next_float(1.0, rand);
        let branch_width_multiplier_start =
            branch.branch_width_multiplier.clone().next_float(1.0, rand);
        let mut lastreldistance = 0.0f32;
        let totaldistance = cur_width / widthloss;
        let mut iteration = 0;
        let sequences_per_iteration = 1.0 / (cur_width / widthloss);
        while cur_width > 0.0 && iteration < 5000 {
            iteration += 1;
            cur_width -= widthloss;
            if widthloss_curve + cur_width / 20.0 < 1.0 {
                widthloss *= widthloss_curve + cur_width / 20.0;
            }
            let current_sequence = sequences_per_iteration * (iteration - 1) as f32;
            if cur_width < die_at {
                break;
            }
            let mut angle_ver_evolve = branch.angle_vert_evolve.clone();
            let mut angle_hor_evolve = branch.angle_hori_evolve.clone();
            let angle_ver = angle_ver_evolve.next_float(angle_ver_start, current_sequence);
            let angle_hor = angle_hor_evolve.next_float(angle_hor_start, current_sequence);
            let sin_angle_ver = fast_sin(angle_ver);
            let cos_angle_hor = fast_cos(angle_hor);
            let sin_angle_hor = fast_sin(angle_hor);
            let trunk_offset_x = (0.7 * sin_angle_ver * cos_angle_hor).clamp(-0.5, 0.5);
            let trunk_offset_z = (0.7 * sin_angle_ver * sin_angle_hor).clamp(-0.5, 0.5);
            let ddrag = branch.gravity_drag
                * ((dx as f64 * dx as f64 + dz as f64 * dz as f64).sqrt() as f32);
            dx += sin_angle_ver * cos_angle_hor / ddrag.abs().max(1.0);
            dy += (fast_cos(angle_ver) - ddrag).clamp(-1.0, 1.0);
            dz += sin_angle_ver * sin_angle_hor / ddrag.abs().max(1.0);
            let block_id = branch.get_block_id(
                rand,
                cur_width,
                &self.config.tree_blocks,
                tree_sub_type,
                self.config.tree_blocks.other_log_chance,
                &params,
            );
            if trace {
                eprintln!("  iter {iteration} depth={depth} curWidth={cur_width} widthloss={widthloss} dieAt={die_at} dx={dx} dy={dy} dz={dz} id={block_id} target={:?} seed={}", ((base_pos.0 as f32 + dx) as i32, (base_pos.1 as f32 + dy) as i32, (base_pos.2 as f32 + dz) as i32), rand.current_seed());
            }
            if block_id == 0 {
                break;
            }
            let current_pos = (
                (base_pos.0 as f32 + dx) as i32,
                (base_pos.1 as f32 + dy) as i32,
                (base_pos.2 as f32 + dz) as i32,
            );
            let resume = self.get_place_resume_state(world, current_pos, block_id, wide_trunk);
            if trace {
                eprintln!(
                    "  resume {resume} at {current_pos:?} current={}",
                    world.tree_get_block(current_pos.0, current_pos.1, current_pos.2)
                );
            }
            match resume {
                0 => {}
                1 => {
                    world.tree_set_block(current_pos.0, current_pos.1, current_pos.2, block_id);
                    self.place_block_etc(
                        world,
                        block_id,
                        current_pos,
                        rand,
                        dx,
                        dz,
                        &params,
                        trace,
                    );
                }
                _ => return,
            }
            let reldistance =
                ((dx as f64 * dx as f64 + dy as f64 * dy as f64 + dz as f64 * dz as f64).sqrt()
                    as f32)
                    / totaldistance;
            if reldistance >= branchstart
                && reldistance > lastreldistance + branchspacing * (1.0 - reldistance)
            {
                branchspacing = branch.branch_spacing.clone().next_float(1.0, rand);
                lastreldistance = reldistance;
                let mut branch_quantity = if !branch.branch_quantity_evolve.no_value_set {
                    let mut bq = branch.branch_quantity_evolve.clone();
                    bq.next_float(branch_quantity_start, current_sequence)
                } else {
                    branch.branch_quantity.clone().next_float(1.0, rand)
                };
                if rand.next_double() < (branch_quantity % 1.0) as f64 {
                    branch_quantity += 1.0;
                }
                cur_width = self.grow_branches_here(
                    world,
                    branch_quantity as i32,
                    branch,
                    depth + 1,
                    rand,
                    cur_width,
                    branch_width_multiplier_start,
                    current_sequence,
                    angle_hor,
                    dx + trunk_offset_x,
                    dy,
                    dz + trunk_offset_z,
                    base_pos,
                    tree_sub_type,
                    trunk_width_loss,
                    params,
                    trace,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn grow_branches_here<W: TreeWorld>(
        &self,
        world: &mut W,
        mut branch_quantity: i32,
        branch: &TreeGenBranch,
        new_depth: i32,
        rand: &mut LcgRandom,
        mut cur_width: f32,
        branch_width_multiplier_start: f32,
        current_sequence: f32,
        angle_hor: f32,
        dx: f32,
        dy: f32,
        dz: f32,
        base_pos: (i32, i32, i32),
        tree_sub_type: i32,
        trunk_width_loss: f32,
        params: TreeGenParams,
        trace: bool,
    ) -> f32 {
        let mut prev_hor_angle = 0.0f32;
        let min_horangle_dist =
            (std::f32::consts::PI / 5.0).min(branch.branch_horizontal_angle.var / 5.0);
        let mut first = true;
        while branch_quantity > 0 {
            branch_quantity -= 1;
            cur_width *= branch.branch_width_loss_mul;
            let mut hor_angle =
                angle_hor + branch.branch_horizontal_angle.clone().next_float(1.0, rand);
            let mut tries = 10;
            while !first && (hor_angle - prev_hor_angle).abs() < min_horangle_dist && tries > 0 {
                tries -= 1;
                let new_angle =
                    angle_hor + branch.branch_horizontal_angle.clone().next_float(1.0, rand);
                if (hor_angle - prev_hor_angle).abs() < (new_angle - prev_hor_angle).abs() {
                    hor_angle = new_angle;
                }
            }
            let child_width = if !branch.branch_width_multiplier_evolve.no_value_set {
                let mut bwm = branch.branch_width_multiplier_evolve.clone();
                cur_width * bwm.next_float(branch_width_multiplier_start, current_sequence)
            } else {
                branch
                    .branch_width_multiplier
                    .clone()
                    .next_float(cur_width, rand)
            };
            let angle_vert = branch.branch_vertical_angle.clone().next_float(1.0, rand);
            let die_at = branch.die_at.clone().next_float(1.0, rand).max(0.0);
            self.grow_branch(
                world,
                new_depth,
                base_pos,
                tree_sub_type,
                dx,
                dy,
                dz,
                angle_vert,
                hor_angle,
                child_width,
                die_at,
                trunk_width_loss,
                false,
                params,
                rand,
                trace,
            );
            first = false;
            prev_hor_angle = angle_hor + hor_angle;
        }
        cur_width
    }

    #[allow(clippy::too_many_arguments)]
    fn place_block_etc<W: TreeWorld>(
        &self,
        world: &mut W,
        block_id: i32,
        pos: (i32, i32, i32),
        rand: &mut LcgRandom,
        dx: f32,
        _dz: f32,
        params: &TreeGenParams,
        trace: bool,
    ) {
        self.places.borrow_mut().push((dx, _dz));
        if trace {
            eprintln!(
                "place_etc id={block_id} mat={} mosschance={} mossid={} vinechance={} vineid={}",
                self.registry.material(block_id),
                params.moss_growth_chance,
                self.config.tree_blocks.moss_decor_id,
                params.vines_growth_chance,
                self.config.tree_blocks.vines_block_id
            );
        }
        if self.registry.material(block_id) == 4
            && params.moss_growth_chance > 0.0
            && self.config.tree_blocks.moss_decor_id != 0
        {
            let rnd = rand.next_double();
            if trace {
                eprintln!(
                    "moss rnd={rnd} chance={} seed={}",
                    params.moss_growth_chance,
                    rand.current_seed()
                );
            }
            let mut face_index = if params.hemisphere != 0 { 2 } else { 0 };
            let mut i = 2;
            while i >= 0 && rnd <= (params.moss_growth_chance * i as f32) as f64 {
                face_index += rand.next_int(4);
                if trace {
                    eprintln!("moss int i={i} seed={}", rand.current_seed());
                }
                i -= 1;
            }
        }
        if params.vines_growth_chance > 0.0
            && rand.next_double() < params.vines_growth_chance as f64
            && self.config.tree_blocks.vines_block_id != 0
        {
            if trace {
                eprintln!("vines pass seed={}", rand.current_seed());
            }
            let facing = rand.next_int(4) as usize;
            let mut cnt = 1.0 + rand.next_int(11) as f32 * (params.vines_growth_chance + 0.2);
            let dirs = [(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0)];
            let dir = dirs[facing];
            let mut vine_pos = (pos.0 + dir.0, pos.1, pos.2 + dir.2);
            while world.tree_get_block(vine_pos.0, vine_pos.1, vine_pos.2) == 0 && cnt > 0.0 {
                cnt -= 1.0;
                let is_end = cnt <= 0.0;
                self.place_vine(world, vine_pos, facing, is_end);
                vine_pos.1 -= 1;
            }
        }
    }

    fn place_vine<W: TreeWorld>(
        &self,
        world: &mut W,
        pos: (i32, i32, i32),
        facing: usize,
        is_end: bool,
    ) -> bool {
        let current = world.tree_get_block(pos.0, pos.1, pos.2);
        if current != 0 {
            return false;
        }
        let dirs = [(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0)];
        let dir = dirs[facing];
        let neighbor = (pos.0 - dir.0, pos.1, pos.2 - dir.2);
        let ids = if is_end {
            &self.config.tree_blocks.vines_end_block_ids
        } else {
            &self.config.tree_blocks.vines_block_ids
        };
        if ids[facing] != 0
            && world.tree_is_side_solid(neighbor.0, neighbor.1, neighbor.2, facing as i32)
        {
            world.tree_set_block(pos.0, pos.1, pos.2, ids[facing]);
            return true;
        }
        let above = world.tree_get_block(pos.0, pos.1 + 1, pos.2);
        if let Some(code) = self.registry.code(above) {
            if code.starts_with("wildvine") {
                let idx = if code.ends_with("-north") {
                    0
                } else if code.ends_with("-east") {
                    1
                } else if code.ends_with("-south") {
                    2
                } else if code.ends_with("-west") {
                    3
                } else {
                    facing
                };
                if ids[idx] != 0 {
                    world.tree_set_block(pos.0, pos.1, pos.2, ids[idx]);
                    return true;
                }
            }
        }
        for f in 0..4 {
            let d = dirs[f];
            let n = (pos.0 - d.0, pos.1, pos.2 - d.2);
            if ids[f] != 0 && world.tree_is_side_solid(n.0, n.1, n.2, f as i32) {
                world.tree_set_block(pos.0, pos.1, pos.2, ids[f]);
                return true;
            }
        }
        false
    }

    fn get_place_resume_state<W: TreeWorld>(
        &self,
        world: &W,
        pos: (i32, i32, i32),
        desired_id: i32,
        wide_trunk: bool,
    ) -> i32 {
        let (sx, sy, sz) = world.tree_map_size();
        if pos.0 < 0 || pos.1 < 0 || pos.2 < 0 || pos.0 >= sx || pos.1 >= sy || pos.2 >= sz {
            return -1;
        }
        let current_id = world.tree_get_block(pos.0, pos.1, pos.2);
        if current_id == -1 {
            return 0;
        }
        if current_id == 0 {
            return 1;
        }
        let current_material = self.registry.material(current_id);
        let desired_material = self.registry.material(desired_id);
        let current_fertility = self.registry.fertility(current_id);
        let current_replaceable = self.registry.replaceable(current_id);
        let desired_replaceable = self.registry.replaceable(desired_id);
        if (current_fertility == 0 || desired_material != 4)
            && current_material != 5
            && current_replaceable < 6000
            && !wide_trunk
            && !self.config.tree_blocks.block_ids.contains(&current_id)
        {
            return -1;
        }
        if desired_replaceable <= current_replaceable {
            1
        } else {
            0
        }
    }
}
