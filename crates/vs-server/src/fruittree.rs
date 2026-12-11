//! Dynamic fruit trees: procedural branch growth, the root seasonal state
//! machine, foliage states and fruit harvest.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vs_proto as proto;

use crate::extra;
use crate::treeattr::{Attr, Tree};
use crate::session::ServerState;
use crate::world::PlayerHandle;

const DAYS_PER_YEAR: f64 = 108.0;
const NON_FLOWERING_YOUNG_DAYS: f64 = 30.0;
const STATE_UPDATE_DAYS: f64 = 1.0 / 3.0;

#[derive(Debug, Clone, Default)]
struct Props {
    state: i32,
    last_check: f64,
    last_change: f64,
    vernalized_hours: f64,
    flowering_days: f32,
    fruiting_days: f32,
    ripe_days: f32,
    growth_step_days: f32,
    root_size_mul: f32,
    die_below_temp: f32,
    cycle_type: i32,
    vernalization_hours: f32,
    vernalization_temp: f32,
    loose_leaves_below_temp: f32,
    blossom_at_year_rel: f32,
    enter_dormancy_temp: f32,
    leave_dormancy_temp: f32,
}

fn tree_set(tree: &mut Tree, key: &str, value: Attr) {
    extra::tree_set(tree, key, value);
}

fn tree_int(tree: &Tree, key: &str) -> Option<i32> {
    extra::tree_int(tree, key)
}

fn tree_float(tree: &Tree, key: &str) -> Option<f32> {
    extra::tree_float(tree, key)
}

fn tree_double(tree: &Tree, key: &str) -> Option<f64> {
    extra::tree_double(tree, key)
}

fn tree_bool(tree: &Tree, key: &str) -> Option<bool> {
    extra::tree_bool(tree, key)
}

fn tree_string(tree: &Tree, key: &str) -> Option<String> {
    extra::tree_string(tree, key)
}

fn station_tree(state: &ServerState, pos: (i32, i32, i32)) -> Tree {
    state
        .stations
        .station(pos)
        .map(|station| extra::stored_tree(&station.data()))
        .unwrap_or_default()
}

fn part_root(tree: &Tree, pos: (i32, i32, i32)) -> (i32, i32, i32) {
    (
        pos.0 + tree_int(tree, "rootOffX").unwrap_or(0),
        pos.1 + tree_int(tree, "rootOffY").unwrap_or(0),
        pos.2 + tree_int(tree, "rootOffZ").unwrap_or(0),
    )
}

fn part_type(tree: &Tree) -> i32 {
    tree_int(tree, "partType").unwrap_or(1)
}

fn foliage_state(tree: &Tree) -> i32 {
    tree_int(tree, "foliageState").unwrap_or(1)
}

fn growth_dir(tree: &Tree) -> i32 {
    tree_int(tree, "growthDir").unwrap_or(4)
}

fn height(tree: &Tree) -> i32 {
    tree_int(tree, "height").unwrap_or(0)
}

fn side_growth(tree: &Tree) -> i32 {
    tree_int(tree, "sideGrowth").unwrap_or(0)
}

fn part_tree_type(tree: &Tree) -> Option<String> {
    tree_string(tree, "treeType").filter(|value| !value.is_empty())
}

fn seconds_to_days(seconds: i64) -> f64 {
    seconds as f64 / 86_400.0
}

fn block_code(state: &ServerState, pos: (i32, i32, i32)) -> String {
    extra::block_code(state, pos)
}

fn block_id(state: &ServerState, code: &str) -> Option<i32> {
    extra::block_id_by_code(state, code)
}

fn current_temp(state: &ServerState, pos: (i32, i32, i32)) -> f32 {
    extra::temperature_at(state, pos)
}

fn prop_number(value: &serde_json::Value, key: &str, default: f32) -> f32 {
    value
        .get(key)
        .and_then(|entry| {
            entry
                .as_f64()
                .or_else(|| entry.get("avg").and_then(serde_json::Value::as_f64))
        })
        .map(|value| value as f32)
        .unwrap_or(default)
}

fn type_props(state: &ServerState, pos: (i32, i32, i32), tree_type: &str) -> Props {
    let attributes = extra::block_attributes(state, pos);
    let value = attributes
        .get("fruittreeProperties")
        .and_then(|value| value.get(tree_type))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let compact = attributes
        .get("fruittreeProperties")
        .and_then(|value| value.get("base"))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let get = |key: &str, fallback: f32| {
        if value.get(key).is_some() {
            prop_number(&value, key, fallback)
        } else {
            prop_number(&compact, key, fallback)
        }
    };
    Props {
        state: 4,
        last_check: 0.0,
        last_change: 0.0,
        vernalized_hours: 0.0,
        flowering_days: get("floweringDays", 4.5),
        fruiting_days: get("fruitingDays", 21.0),
        ripe_days: get("ripeDays", 9.0),
        growth_step_days: get("growthStepDays", 5.0),
        root_size_mul: get("rootSizeMul", 1.0),
        die_below_temp: get("dieBelowTemp", -20.0),
        cycle_type: if value
            .get("cycleType")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| value.eq_ignore_ascii_case("evergreen"))
        {
            1
        } else {
            0
        },
        vernalization_hours: get("vernalizationHours", 250.0),
        vernalization_temp: get("vernalizationTemp", 3.0),
        loose_leaves_below_temp: get("looseLeavesBelowTemp", 0.0),
        blossom_at_year_rel: get("blossomAtYearRel", 0.4),
        enter_dormancy_temp: get("enterDormancyTemp", -3.0),
        leave_dormancy_temp: get("leaveDormancyTemp", 19.0),
    }
}

fn props_from_tree(tree: &Tree) -> Option<Props> {
    let dynprops = tree.iter().find_map(|(key, value)| {
        if key == "dynproprs" {
            if let Attr::Tree(subtree) = value {
                return Some(subtree);
            }
        }
        None
    })?;
    // Vanilla stores only `treeType -> props` subtrees; skip any other
    // entries older saves may carry.
    let props = dynprops.iter().find_map(|(_, value)| match value {
        Attr::Tree(props) => Some(props),
        _ => None,
    })?;
    Some(Props {
        state: tree_int(props, "rootFruitTreeState").unwrap_or(4),
        last_check: tree_double(props, "lastCheckAtTotalDays").unwrap_or(0.0),
        last_change: tree_double(props, "lastStateChangeTotalDays").unwrap_or(0.0),
        vernalized_hours: tree_double(props, "vernalizedHours").unwrap_or(0.0),
        flowering_days: tree_float(props, "floweringDays").unwrap_or(4.5),
        fruiting_days: tree_float(props, "fruitingDays").unwrap_or(21.0),
        ripe_days: tree_float(props, "ripeDays").unwrap_or(9.0),
        growth_step_days: tree_float(props, "growthStepDays").unwrap_or(5.0),
        root_size_mul: tree_float(props, "rootSizeMul").unwrap_or(1.0),
        die_below_temp: tree_float(props, "dieBelowTemp").unwrap_or(-20.0),
        cycle_type: tree_int(props, "cycleType").unwrap_or(0),
        vernalization_hours: tree_float(props, "vernalizationHours").unwrap_or(250.0),
        vernalization_temp: tree_float(props, "vernalizationTemp").unwrap_or(3.0),
        loose_leaves_below_temp: tree_float(props, "looseLeavesBelowTemp").unwrap_or(0.0),
        blossom_at_year_rel: tree_float(props, "blossomAtYearRel").unwrap_or(0.4),
        enter_dormancy_temp: tree_float(props, "enterDormancyTemp").unwrap_or(-3.0),
        leave_dormancy_temp: tree_float(props, "leaveDormancyTemp").unwrap_or(19.0),
    })
}

fn write_props(tree_type: &str, props: &Props) -> Tree {
    vec![
        ("rootFruitTreeState".to_string(), Attr::Int(props.state)),
        (
            "lastCheckAtTotalDays".to_string(),
            Attr::Double(props.last_check),
        ),
        (
            "lastStateChangeTotalDays".to_string(),
            Attr::Double(props.last_change),
        ),
        (
            "vernalizedHours".to_string(),
            Attr::Double(props.vernalized_hours),
        ),
        (
            "floweringDays".to_string(),
            Attr::Float(props.flowering_days),
        ),
        (
            "fruitingDays".to_string(),
            Attr::Float(props.fruiting_days),
        ),
        ("ripeDays".to_string(), Attr::Float(props.ripe_days)),
        (
            "growthStepDays".to_string(),
            Attr::Float(props.growth_step_days),
        ),
        ("rootSizeMul".to_string(), Attr::Float(props.root_size_mul)),
        ("dieBelowTemp".to_string(), Attr::Float(props.die_below_temp)),
        ("cycleType".to_string(), Attr::Int(props.cycle_type)),
        (
            "vernalizationHours".to_string(),
            Attr::Float(props.vernalization_hours),
        ),
        (
            "vernalizationTemp".to_string(),
            Attr::Float(props.vernalization_temp),
        ),
        (
            "looseLeavesBelowTemp".to_string(),
            Attr::Float(props.loose_leaves_below_temp),
        ),
        (
            "blossomAtYearRel".to_string(),
            Attr::Float(props.blossom_at_year_rel),
        ),
        (
            "enterDormancyTemp".to_string(),
            Attr::Float(props.enter_dormancy_temp),
        ),
        (
            "leaveDormancyTemp".to_string(),
            Attr::Float(props.leave_dormancy_temp),
        ),
        ("treeType".to_string(), Attr::Str(tree_type.to_string())),
    ]
}

fn store_props(state: &ServerState, pos: (i32, i32, i32), tree_type: &str, props: &Props) {
    extra::update_tree(state, pos, |tree| {
        let map = vec![(
            tree_type.to_string(),
            Attr::Tree(write_props(tree_type, props)),
        )];
        tree_set(tree, "dynproprs", Attr::Tree(map));
    });
}

fn ensure_root_props(state: &ServerState, pos: (i32, i32, i32)) -> Option<(String, Props)> {
    let tree = station_tree(state, pos);
    let tree_type = part_tree_type(&tree)?;
    if let Some(props) = props_from_tree(&tree) {
        return Some((tree_type, props));
    }
    let mut props = type_props(state, pos, &tree_type);
    let now_days = seconds_to_days(state.world.total_seconds());
    props.last_change = now_days;
    props.last_check = now_days;
    store_props(state, pos, &tree_type, &props);
    Some((tree_type, props))
}

fn foliage_for_state(state: i32, harvested: bool) -> i32 {
    match state {
        0 => 1, // Young -> plain
        1 => 2, // Flowering
        2 => 3, // Fruiting
        3 => {
            if harvested {
                1
            } else {
                4
            }
        }
        4 => 1, // Empty
        5 => 1, // Enter dormancy
        6 | 7 => 0, // Dormant
        8 => 5, // Dead
        _ => 1,
    }
}

fn update_parts(state: &ServerState, root_pos: (i32, i32, i32), root_state: i32) {
    let positions = state.stations.all_positions();
    for pos in positions {
        let Some(station) = state.stations.station(pos) else {
            continue;
        };
        let classname = station.data().entity_class.clone();
        if !matches!(classname.as_str(), "DynamicTreeBranch" | "DynamicTreeFoliage") {
            continue;
        }
        let tree = extra::stored_tree(&station.data());
        if part_root(&tree, pos) != root_pos {
            continue;
        }
        if classname == "DynamicTreeBranch"
            && !matches!(part_type(&tree), 0 | 1 | 2)
        {
            continue;
        }
        let harvested = tree_bool(&tree, "harvested").unwrap_or(false);
        let next = foliage_for_state(root_state, harvested);
        if foliage_state(&tree) == next {
            continue;
        }
        extra::update_tree(state, pos, |tree| {
            tree_set(tree, "foliageState", Attr::Int(next));
        });
        extra::broadcast(state, pos);
    }
}

// ---------------------------------------------------------------------------
// Root state machine
// ---------------------------------------------------------------------------

fn step_root(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let tree = station_tree(state, pos);
    let Some((tree_type, mut props)) = ensure_root_props(state, pos) else {
        return false;
    };
    let now_days = seconds_to_days(state.world.total_seconds());
    let mut last = tree_double(&tree, "lastRootTickTotalDays").unwrap_or(now_days);
    let planted = tree_double(&tree, "treePlantedTotalDays").unwrap_or(now_days);
    if tree_double(&tree, "lastRootTickTotalDays").is_none() {
        extra::update_tree(state, pos, |tree| {
            tree_set(tree, "lastRootTickTotalDays", Attr::Double(now_days));
            tree_set(tree, "treePlantedTotalDays", Attr::Double(now_days));
        });
        last = now_days;
    }
    if now_days - last < STATE_UPDATE_DAYS {
        return false;
    }
    let temperature = current_temp(state, pos);
    let mut changed = false;
    let mut working = props.state;
    while now_days - last >= STATE_UPDATE_DAYS {
        let last_day = last;
        let temp = temperature;
        if props.die_below_temp > temp + if working == 6 { 3.0 } else { 0.0 } {
            working = 8;
            props.last_change = last_day;
            changed = true;
            break;
        }
        let young = last_day - planted < NON_FLOWERING_YOUNG_DAYS;
        let year_rel = (last_day / DAYS_PER_YEAR).rem_euclid(1.0) as f32;
        match working {
            0 => {
                if props.cycle_type == 1 {
                    if !young && (year_rel - props.blossom_at_year_rel).abs() < 0.125 {
                        working = 1;
                        props.last_change = last_day;
                        changed = true;
                    }
                } else if temp < props.enter_dormancy_temp {
                    working = 5;
                    props.last_change = last_day;
                    changed = true;
                }
            }
            1 => {
                if props.last_change + f64::from(props.flowering_days) < last_day {
                    working = if temp < props.enter_dormancy_temp { 4 } else { 2 };
                    props.last_change = last_day;
                    changed = true;
                }
            }
            2 => {
                if props.last_change + f64::from(props.fruiting_days) < last_day {
                    working = 3;
                    props.last_change = last_day;
                    changed = true;
                }
            }
            3 => {
                if props.last_change + f64::from(props.ripe_days) < last_day {
                    working = 4;
                    props.last_change = last_day;
                    changed = true;
                }
            }
            4 => {
                if props.cycle_type == 1 {
                    if (year_rel - props.blossom_at_year_rel).abs() < 0.125 {
                        working = 1;
                        props.last_change = last_day;
                        changed = true;
                    }
                } else if temp < props.enter_dormancy_temp {
                    working = 5;
                    props.last_change = last_day;
                    changed = true;
                }
            }
            5 => {
                if props.cycle_type == 0 && props.last_change + 3.0 < last_day {
                    working = 6;
                    props.last_change = last_day;
                    changed = true;
                }
            }
            6 => {
                if temp <= props.vernalization_temp {
                    props.vernalized_hours += STATE_UPDATE_DAYS * 24.0;
                }
                if temp >= 20.0
                    || (temp > 15.0 && last_day - props.last_check > 3.0)
                {
                    working = 4;
                    props.last_change = last_day;
                    changed = true;
                } else if props.vernalized_hours > f64::from(props.vernalization_hours) {
                    working = 7;
                    props.last_change = last_day;
                    changed = true;
                }
            }
            7 => {
                if temp >= 15.0 || (temp > 10.0 && last_day - props.last_check > 3.0) {
                    working = 1;
                    props.last_change = last_day;
                    changed = true;
                }
            }
            _ => {}
        }
        props.last_check = last_day;
        last += STATE_UPDATE_DAYS;
    }
    props.state = working;
    extra::update_tree(state, pos, |tree| {
        tree_set(tree, "lastRootTickTotalDays", Attr::Double(last));
        let map = vec![(
            tree_type.clone(),
            Attr::Tree(write_props(&tree_type, &props)),
        )];
        tree_set(tree, "dynproprs", Attr::Tree(map));
    });
    if changed {
        update_parts(state, pos, working);
        extra::broadcast(state, pos);
    }
    changed
}

// ---------------------------------------------------------------------------
// Growth
// ---------------------------------------------------------------------------

/// `BlockFacing.ALLFACES` order: N, E, S, W, U, D.
const FACES: [(i32, i32, i32); 6] = [(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0), (0, 1, 0), (0, -1, 0)];
const FACE_UP: i32 = 4;

const PART_STEM: i32 = 0;
const PART_BRANCH: i32 = 1;
const PART_CUTTING: i32 = 2;
const PART_LEAVES: i32 = 3;

fn offset(pos: (i32, i32, i32), face: i32, len: i32) -> (i32, i32, i32) {
    let (dx, dy, dz) = FACES[face.clamp(0, 5) as usize];
    (pos.0 + dx * len, pos.1 + dy * len, pos.2 + dz * len)
}

/// `Api.World.Rand` stand-in: a process-wide SplitMix64 stream.
pub(crate) fn rand_f64() -> f64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEED: AtomicU64 = AtomicU64::new(0);
    if SEED.load(Ordering::Relaxed) == 0 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x1234_5678);
        let _ = SEED.compare_exchange(0, nanos | 1, Ordering::Relaxed, Ordering::Relaxed);
    }
    let mut z = SEED.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed)
        .wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    ((z >> 11) as f64) / ((1u64 << 53) as f64)
}

/// Ids of the stem/branch/foliage blocks (`FruitTreeGrowingBranchBH.Initialize`).
struct PartBlocks {
    stem: i32,
    branch: i32,
    leaves: i32,
}

fn part_blocks(state: &ServerState) -> Option<PartBlocks> {
    Some(PartBlocks {
        stem: block_id(state, "fruittree-stem")?,
        branch: block_id(state, "fruittree-branch")?,
        leaves: block_id(state, "fruittree-foliage")?,
    })
}

fn block_at(state: &ServerState, pos: (i32, i32, i32)) -> i32 {
    crate::blocks::effective_block_id(state, pos)
}

/// `Block.IsReplacableBy(leavesBlock)`.
fn replaceable_by(state: &ServerState, pos: (i32, i32, i32), by: i32) -> bool {
    let id = block_at(state, pos);
    if id == 0 {
        return true;
    }
    let Some(assets) = state.assets.as_deref() else {
        return false;
    };
    let Some(block) = assets.block(id) else {
        return false;
    };
    let here = block.replacable.unwrap_or(0);
    let other = assets
        .block(by)
        .and_then(|block| block.replacable)
        .unwrap_or(0);
    let liquid = block.liquid_level.unwrap_or(0) > 0;
    (liquid || here >= 6000) && other < here
}

fn remove_part_block(state: &ServerState, pos: (i32, i32, i32)) {
    state.world.set_block(pos, 0);
    state.world.broadcast_block_edit(pos, 0, None);
    state.stations.remove(pos);
}

/// Live growth state of one branch (`BlockEntityFruitTreeBranch` +
/// `FruitTreeGrowingBranchBH` fields).
struct Grower {
    pos: (i32, i32, i32),
    root: (i32, i32, i32),
    tree_type: String,
    part: i32,
    dir: i32,
    height: i32,
    side_growth: i32,
    tries: i32,
    vdrive: f32,
    hdrive: f32,
    last: f64,
    changed: bool,
}

/// `FruitTreeGrowingBranchBH.TryGrowTo`.
fn try_grow_to(
    state: &ServerState,
    blocks: &PartBlocks,
    own: &mut Grower,
    part: i32,
    face: i32,
    len: i32,
    hdrive: Option<f32>,
) -> bool {
    let target = offset(own.pos, face, len);
    let block = match part {
        PART_BRANCH => blocks.branch,
        PART_LEAVES => blocks.leaves,
        _ => blocks.stem,
    };
    let here = block_at(state, target);
    let allowed = (part == PART_LEAVES && replaceable_by(state, target, blocks.leaves))
        || (part == PART_BRANCH && here == blocks.leaves)
        || (part == PART_STEM && here == blocks.branch);
    if !allowed {
        return false;
    }
    let root_is_branch = state
        .stations
        .station(own.root)
        .is_some_and(|station| station.data().entity_class == "DynamicTreeBranch");
    if !root_is_branch {
        return false;
    }
    if state.stations.station(target).is_some() {
        state.stations.remove(target);
    }
    state.world.set_block(target, block);
    state.world.broadcast_block_edit(target, block, None);
    let _ = crate::session::ensure_station_for_block(state, target);
    let (_, dy, _) = FACES[face as usize];
    let vertical = face >= 4;
    let child_vdrive = own.vdrive - if vertical { 1.0 } else { 0.0 };
    let child_hdrive = hdrive.unwrap_or(own.hdrive - if vertical { 0.0 } else { 1.0 });
    let normal = FACES[face as usize];
    let height = own.height + dy;
    let last = own.last;
    let root = own.root;
    let tree_type = own.tree_type.clone();
    state.stations.with_station_data(target, |data| {
        data.entity_class = if part == PART_LEAVES {
            "DynamicTreeFoliage".to_string()
        } else {
            "DynamicTreeBranch".to_string()
        };
        let mut tree: Tree = Vec::new();
        tree_set(&mut tree, "partType", Attr::Int(part));
        tree_set(&mut tree, "foliageState", Attr::Int(1));
        tree_set(&mut tree, "growthDir", Attr::Int(face));
        tree_set(&mut tree, "treeType", Attr::Str(tree_type.clone()));
        tree_set(&mut tree, "height", Attr::Int(height));
        tree_set(&mut tree, "fruitingSide", Attr::Int(0));
        tree_set(&mut tree, "harvested", Attr::Bool(false));
        tree_set(&mut tree, "rootOffX", Attr::Int(root.0 - target.0));
        tree_set(&mut tree, "rootOffY", Attr::Int(root.1 - target.1));
        tree_set(&mut tree, "rootOffZ", Attr::Int(root.2 - target.2));
        if part != PART_LEAVES {
            tree_set(&mut tree, "sideGrowth", Attr::Int(0));
            tree_set(&mut tree, "parentX", Attr::Int(normal.0));
            tree_set(&mut tree, "parentY", Attr::Int(normal.1));
            tree_set(&mut tree, "parentZ", Attr::Int(normal.2));
            tree_set(&mut tree, "growTries", Attr::Int(0));
            tree_set(&mut tree, "lastGrowthAttemptTotalDays", Attr::Double(last));
            tree_set(&mut tree, "vdrive", Attr::Float(child_vdrive));
            tree_set(&mut tree, "hdrive", Attr::Float(child_hdrive));
        }
        data.extra = crate::treeattr::encode(&tree);
        data.dirty = true;
    });
    extra::broadcast(state, target);
    own.changed = true;
    true
}

/// Set the root's seasonal state for this tree type.
fn set_root_state(state: &ServerState, root: (i32, i32, i32), tree_type: &str, value: i32) {
    let tree = station_tree(state, root);
    let mut props = props_from_tree(&tree).unwrap_or_else(|| type_props(state, root, tree_type));
    props.state = value;
    store_props(state, root, tree_type, &props);
}

fn type_prop(state: &ServerState, pos: (i32, i32, i32), tree_type: &str, key: &str, default: f32) -> f32 {
    let attributes = extra::block_attributes(state, pos);
    let props = attributes.get("fruittreeProperties");
    match props.and_then(|value| value.get(tree_type)) {
        Some(value) if value.get(key).is_some() => prop_number(value, key, default),
        _ => props
            .and_then(|value| value.get("base"))
            .map(|value| prop_number(value, key, default))
            .unwrap_or(default),
    }
}

/// `FruitTreeGrowingBranchBH.TryGrow`.
fn try_grow(state: &ServerState, blocks: &PartBlocks, own: &mut Grower) {
    if own.tree_type.is_empty() {
        return;
    }
    match own.part {
        PART_STEM => {
            let up = block_at(state, offset(own.pos, FACE_UP, 1));
            if up == 0 {
                try_grow_to(state, blocks, own, PART_LEAVES, FACE_UP, 1, None);
                own.tries /= 2;
            } else if up == blocks.leaves {
                try_grow_to(state, blocks, own, PART_BRANCH, FACE_UP, 1, None);
            } else {
                let mut faces = [0i32, 1, 2, 3, 4, 5];
                for i in (1..faces.len()).rev() {
                    let j = (rand_f64() * (i + 1) as f64) as usize;
                    faces.swap(i, j.min(i));
                }
                for face in faces {
                    if own.side_growth & (1 << face) == 0 {
                        continue;
                    }
                    let n = block_at(state, offset(own.pos, face, 1));
                    if n == blocks.leaves {
                        try_grow_to(state, blocks, own, PART_BRANCH, face, 1, Some(1.0));
                    } else if n == 0 {
                        try_grow_to(state, blocks, own, PART_LEAVES, face, 1, None);
                    }
                }
            }
        }
        PART_CUTTING => {
            if own.tries < 1 {
                return;
            }
            let vertical = own.dir >= 4;
            let chance = type_prop(
                state,
                own.pos,
                &own.tree_type,
                if vertical { "cuttingRootingChance" } else { "cuttingGraftChance" },
                if vertical { 0.6 } else { 0.25 },
            );
            if f64::from(chance) >= rand_f64() {
                state.world.exchange_block(own.pos, blocks.branch);
                state.world.broadcast_block_exchange(own.pos, blocks.branch, None);
                own.tries += 4;
                own.part = PART_BRANCH;
                set_root_state(state, own.root, &own.tree_type, 0);
                let dir = own.dir;
                try_grow_to(state, blocks, own, PART_LEAVES, dir, 1, None);
            } else {
                set_root_state(state, own.root, &own.tree_type, 8);
                extra::update_tree(state, own.pos, |tree| {
                    tree_set(tree, "foliageState", Attr::Int(5));
                });
            }
            own.changed = true;
        }
        PART_BRANCH => {
            let up = block_at(state, offset(own.pos, FACE_UP, 1));
            if own.dir == FACE_UP {
                if own.tries > 5 && up == blocks.leaves && own.vdrive > 0.0 {
                    try_grow_to(state, blocks, own, PART_BRANCH, FACE_UP, 1, None);
                    try_grow_to(state, blocks, own, PART_LEAVES, FACE_UP, 2, None);
                    return;
                }
                let grow_stem = own.tries > 20 && up == blocks.branch && own.height < 3;
                let grow_thin =
                    own.tries > 20 && up == blocks.branch && own.height >= 3 && rand_f64() < 0.05;
                if grow_stem || grow_thin {
                    if grow_stem {
                        state.world.exchange_block(own.pos, blocks.stem);
                        state.world.broadcast_block_exchange(own.pos, blocks.stem, None);
                        own.part = PART_STEM;
                        own.changed = true;
                    }
                    for face in 0..4i32 {
                        let npos = offset(own.pos, face, 1);
                        if block_at(state, npos) != blocks.leaves {
                            continue;
                        }
                        if own.height >= 2 && rand_f64() < 0.6 && own.hdrive > 0.0 {
                            if try_grow_to(state, blocks, own, PART_BRANCH, face, 1, None) {
                                own.side_growth |= 1 << face;
                                try_grow_to(state, blocks, own, PART_LEAVES, face, 2, None);
                            }
                            continue;
                        }
                        let has_branch =
                            (0..4).any(|n| block_at(state, offset(npos, n, 1)) == blocks.branch);
                        if !has_branch {
                            remove_part_block(state, npos);
                        }
                    }
                } else if replaceable_by(state, offset(own.pos, FACE_UP, 1), blocks.leaves) {
                    try_grow_to(state, blocks, own, PART_LEAVES, FACE_UP, 1, None);
                } else if own.height > 0 {
                    let face = ((rand_f64() * 4.0) as i32).min(3);
                    try_grow_to(state, blocks, own, PART_LEAVES, face, 1, None);
                }
                return;
            }
            if rand_f64() > 0.5 {
                let dir = own.dir;
                let n = block_at(state, offset(own.pos, dir, 1));
                let part = if n == blocks.leaves && own.hdrive > 0.0 {
                    PART_BRANCH
                } else {
                    PART_LEAVES
                };
                try_grow_to(state, blocks, own, part, dir, 1, None);
                return;
            }
            let mut k = 0;
            for face in 0..5i32 {
                if rand_f64() < 0.4 && k < 2 {
                    try_grow_to(state, blocks, own, PART_LEAVES, face, 1, None);
                    k += 1;
                }
            }
        }
        _ => {}
    }
}

/// `FruitTreeGrowingBranchBH.OnTick`.
fn grow_part(state: &ServerState, pos: (i32, i32, i32), tree: &Tree) -> bool {
    let root = part_root(tree, pos);
    let root_ok = state
        .stations
        .station(root)
        .is_some_and(|station| station.data().entity_class == "DynamicTreeBranch");
    if !root_ok {
        return false;
    }
    let Some(tree_type) = part_tree_type(tree) else {
        return false;
    };
    let Some(blocks) = part_blocks(state) else {
        return false;
    };
    let now = seconds_to_days(state.world.total_seconds());
    let tries = tree_int(tree, "growTries").unwrap_or(0);
    if tries > 60 || foliage_state(tree) == 5 {
        extra::update_tree(state, pos, |tree| {
            tree_set(tree, "lastGrowthAttemptTotalDays", Attr::Double(now));
        });
        return false;
    }
    let stored_last = tree_double(tree, "lastGrowthAttemptTotalDays").unwrap_or(0.0);
    let stored_last = if stored_last == 0.0 { now } else { stored_last };
    let last = stored_last.max(now - DAYS_PER_YEAR * 4.0);
    if now - last < 0.5 {
        return false;
    }
    let root_tree = station_tree(state, root);
    let Some(props) = props_from_tree(&root_tree) else {
        return false;
    };
    let step = f64::from(props.growth_step_days);
    if step <= 0.0 {
        return false;
    }
    let mut own = Grower {
        pos,
        root,
        tree_type,
        part: part_type(tree),
        dir: growth_dir(tree),
        height: height(tree),
        side_growth: side_growth(tree),
        tries,
        vdrive: tree_float(tree, "vdrive").unwrap_or(0.0),
        hdrive: tree_float(tree, "hdrive").unwrap_or(0.0),
        last,
        changed: false,
    };
    let start_part = own.part;
    let start_side = own.side_growth;
    let position = crate::world::Position {
        x: pos.0 as f64 + 0.5,
        y: pos.1 as f64 + 0.5,
        z: pos.2 as f64 + 0.5,
        yaw: 0.0,
        pitch: 0.0,
    };
    let climate = crate::climate::get(state);
    while now - own.last > step {
        // Vanilla samples `(int)lastGrowthAttemptTotalDays + hoursPerDay / 2`.
        let temp = climate
            .sample_at_days(state, position, own.last.trunc() + 12.0)
            .temperature;
        if temp < 12.0 {
            own.last += step;
            continue;
        }
        try_grow(state, &blocks, &mut own);
        own.last += step;
        own.tries += 1;
    }
    extra::update_tree(state, pos, |tree| {
        tree_set(tree, "growTries", Attr::Int(own.tries));
        tree_set(tree, "lastGrowthAttemptTotalDays", Attr::Double(own.last));
        tree_set(tree, "partType", Attr::Int(own.part));
        tree_set(tree, "sideGrowth", Attr::Int(own.side_growth));
    });
    if own.part != start_part || own.side_growth != start_side || own.changed {
        extra::broadcast(state, pos);
    }
    own.changed
}

/// `BlockEntityFruitTreeBranch.Initialize` with `FastForwardGrowth` for a
/// worldgen tree (`BlockFruitTreeBranch.TryPlaceBlockForWorldGen`): make the
/// root branch and backdate its growth so the next ticks grow the tree.
pub fn adopt_generated(state: &ServerState, pos: (i32, i32, i32), data: &[u8]) {
    if state.stations.station(pos).is_some() {
        return;
    }
    let Some(blocks) = part_blocks(state) else {
        return;
    };
    if block_at(state, pos) != blocks.branch {
        return;
    }
    let Ok((generated, _)) = crate::treeattr::decode(data) else {
        return;
    };
    let Some(tree_type) = part_tree_type(&generated) else {
        return;
    };
    let Some(fast_forward) = tree_float(&generated, "fastForwardGrowth") else {
        return;
    };
    let _ = crate::session::ensure_station_for_block(state, pos);
    if state.stations.station(pos).is_none() {
        return;
    }
    let now_days = seconds_to_days(state.world.total_seconds());
    let mut props = type_props(state, pos, &tree_type);
    props.last_change = now_days;
    props.last_check = now_days;
    props.vernalized_hours +=
        rand_f64() * f64::from(props.vernalization_hours) * 2.0;
    let vdrive = (3.0 + rand_f64() as f32) * props.root_size_mul;
    let hdrive = props.root_size_mul;
    let last = now_days - 20.0 - f64::from(fast_forward) * 600.0;
    state.stations.with_station_data(pos, |data| {
        data.entity_class = "DynamicTreeBranch".to_string();
        let mut tree: Tree = Vec::new();
        tree_set(&mut tree, "partType", Attr::Int(PART_BRANCH));
        tree_set(&mut tree, "foliageState", Attr::Int(1));
        tree_set(&mut tree, "growthDir", Attr::Int(FACE_UP));
        tree_set(&mut tree, "treeType", Attr::Str(tree_type.clone()));
        tree_set(&mut tree, "height", Attr::Int(0));
        tree_set(&mut tree, "fruitingSide", Attr::Int(0));
        tree_set(&mut tree, "harvested", Attr::Bool(false));
        tree_set(&mut tree, "rootOffX", Attr::Int(0));
        tree_set(&mut tree, "rootOffY", Attr::Int(0));
        tree_set(&mut tree, "rootOffZ", Attr::Int(0));
        tree_set(&mut tree, "sideGrowth", Attr::Int(0));
        tree_set(&mut tree, "growTries", Attr::Int(0));
        tree_set(&mut tree, "lastGrowthAttemptTotalDays", Attr::Double(last));
        tree_set(&mut tree, "vdrive", Attr::Float(vdrive));
        tree_set(&mut tree, "hdrive", Attr::Float(hdrive));
        tree_set(&mut tree, "treePlantedTotalDays", Attr::Double(now_days));
        tree_set(&mut tree, "lastRootTickTotalDays", Attr::Double(now_days));
        let map = vec![(tree_type.clone(), Attr::Tree(write_props(&tree_type, &props)))];
        tree_set(&mut tree, "dynproprs", Attr::Tree(map));
        data.extra = crate::treeattr::encode(&tree);
        data.dirty = true;
    });
    extra::broadcast(state, pos);
}

// ---------------------------------------------------------------------------
// Placement
// ---------------------------------------------------------------------------

pub fn on_placed(state: &ServerState, pos: (i32, i32, i32), held: Option<&proto::ItemStack>) {
    let code = block_code(state, pos);
    let tree = station_tree(state, pos);
    let held_type = held.and_then(|stack| {
        stack
            .attributes
            .as_deref()
            .and_then(|data| crate::treeattr::decode(data).ok())
            .and_then(|(tree, _)| tree_string(&tree, "type"))
    });
    let mut resolved_type = held_type.or_else(|| part_tree_type(&tree));
    let (root_pos, part, direction) = if code.contains("-foliage") {
        (pos, 3, 4)
    } else if code.contains("-cutting") {
        (pos, 2, 4)
    } else {
        // Branch/stem placed next to an existing tree: attach to its root.
        let mut root = None;
        for (dx, dy, dz) in [
            (0, -1, 0),
            (0, 0, -1),
            (1, 0, 0),
            (0, 0, 1),
            (-1, 0, 0),
            (0, 1, 0),
        ] {
            let neighbour = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
            let ntree = station_tree(state, neighbour);
            if matches!(part_type(&ntree), 0 | 1 | 2) {
                root = Some(part_root(&ntree, neighbour));
                if resolved_type.is_none() {
                    resolved_type = part_tree_type(&ntree);
                }
                break;
            }
        }
        (root.unwrap_or(pos), 1, 4)
    };
    let tree_type = resolved_type.unwrap_or_else(|| "pinkapple".to_string());
    let now_days = seconds_to_days(state.world.total_seconds());
    extra::update_tree(state, pos, |tree| {
        tree_set(tree, "treeType", Attr::Str(tree_type.clone()));
        tree_set(tree, "rootOffX", Attr::Int(root_pos.0 - pos.0));
        tree_set(tree, "rootOffY", Attr::Int(root_pos.1 - pos.1));
        tree_set(tree, "rootOffZ", Attr::Int(root_pos.2 - pos.2));
        tree_set(tree, "partType", Attr::Int(part));
        tree_set(tree, "growthDir", Attr::Int(direction));
        tree_set(tree, "foliageState", Attr::Int(1));
        tree_set(tree, "height", Attr::Int(0));
        tree_set(tree, "growTries", Attr::Int(0));
        tree_set(tree, "vdrive", Attr::Float(3.0));
        tree_set(tree, "hdrive", Attr::Float(1.0));
        tree_set(tree, "lastGrowthAttemptTotalDays", Attr::Double(now_days));
        if root_pos == pos {
            tree_set(tree, "treePlantedTotalDays", Attr::Double(now_days));
            tree_set(tree, "lastRootTickTotalDays", Attr::Double(now_days));
            let props = type_props(state, pos, &tree_type);
            let mut props = Props {
                last_change: now_days,
                last_check: now_days,
                ..props
            };
            if part == 2 {
                props.state = 0;
            }
            let map = vec![(
                tree_type.clone(),
                Attr::Tree(write_props(&tree_type, &props)),
            )];
            tree_set(tree, "dynproprs", Attr::Tree(map));
        }
    });
    extra::broadcast(state, pos);
}

// ---------------------------------------------------------------------------
// Tick and harvest
// ---------------------------------------------------------------------------

pub fn step(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let tree = station_tree(state, pos);
    let classname = state
        .stations
        .station(pos)
        .map(|station| station.data().entity_class.clone())
        .unwrap_or_default();
    match classname.as_str() {
        "DynamicTreeBranch" => {
            let mut changed = false;
            if part_root(&tree, pos) == pos {
                changed |= step_root(state, pos);
            }
            changed |= grow_part(state, pos, &tree);
            changed
        }
        "DynamicTreeFoliage" => false,
        _ => false,
    }
}

fn harvest_drops(
    state: &ServerState,
    root_pos: (i32, i32, i32),
    tree_type: &str,
) -> Vec<proto::ItemStack> {
    let attributes = extra::block_attributes(state, root_pos);
    let Some(stacks) = attributes
        .get("fruittreeProperties")
        .and_then(|value| value.get(tree_type))
        .and_then(|value| value.get("fruitStacks"))
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    let mut drops = Vec::new();
    for value in stacks {
        let Some(code) = value.get("code").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let item_class = match value
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("item")
        {
            "block" => 0,
            _ => 1,
        };
        let Some(id) = extra::item_id_for_code(state, code, item_class) else {
            continue;
        };
        let quantity = value
            .get("quantity")
            .and_then(|quantity| {
                quantity
                    .get("avg")
                    .and_then(serde_json::Value::as_f64)
                    .or_else(|| quantity.as_f64())
            })
            .unwrap_or(1.0);
        let count = quantity.round().max(1.0) as i32;
        drops.push(proto::ItemStack {
            item_class: Some(item_class),
            item_id: Some(id),
            stack_size: Some(count),
            attributes: None,
        });
    }
    drops
}

pub fn begin_or_finish_harvest(
    state: &ServerState,
    player: &PlayerHandle,
    pos: (i32, i32, i32),
    use_type: i32,
) -> bool {
    let key = (player.client_id, pos);
    let tree = station_tree(state, pos);
    if !matches!(part_type(&tree), 1 | 3) || foliage_state(&tree) != 4 {
        if use_type == 0 || use_type == 1 {
            state.fruit_harvests.lock().expect("fruit harvest lock").remove(&key);
        }
        return false;
    }
    if use_type == 2 {
        state
            .fruit_harvests
            .lock()
            .expect("fruit harvest lock")
            .insert(key, Instant::now());
        return true;
    }
    if use_type == 1 {
        let started = state
            .fruit_harvests
            .lock()
            .expect("fruit harvest lock")
            .get(&key)
            .copied();
        let Some(started) = started else {
            return false;
        };
        if started.elapsed() < Duration::from_millis(1100) {
            return true;
        }
        state.fruit_harvests.lock().expect("fruit harvest lock").remove(&key);
        let root_pos = part_root(&tree, pos);
        let root_tree = station_tree(state, root_pos);
        let Some(tree_type) = part_tree_type(&root_tree) else {
            return true;
        };
        for stack in harvest_drops(state, root_pos, &tree_type) {
            extra::give_or_drop(state, player, stack, pos);
        }
        extra::update_tree(state, pos, |tree| {
            tree_set(tree, "foliageState", Attr::Int(1));
            tree_set(tree, "harvested", Attr::Bool(true));
        });
        extra::broadcast(state, pos);
        return true;
    }
    if use_type == 0 {
        state.fruit_harvests.lock().expect("fruit harvest lock").remove(&key);
        return true;
    }
    false
}

/// Remove a broken branch's unsupported foliage and propagate branch loss to
/// neighbouring branches, matching `BlockEntityFruitTreeBranch.OnBlockBroken`.
pub fn on_branch_broken(state: &ServerState, pos: (i32, i32, i32)) {
    for (dx, dy, dz) in [
        (0, 0, -1),
        (1, 0, 0),
        (0, 0, 1),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
    ] {
        let neighbour = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
        let class = state
            .stations
            .station(neighbour)
            .map(|station| station.data().entity_class.clone())
            .unwrap_or_default();
        if class == "DynamicTreeFoliage" {
            let mut supported = false;
            for (sx, _, sz) in [(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0)] {
                let side = (neighbour.0 + sx, neighbour.1, neighbour.2 + sz);
                if side == pos {
                    continue;
                }
                if state
                    .stations
                    .station(side)
                    .is_some_and(|station| station.data().entity_class == "DynamicTreeBranch")
                {
                    supported = true;
                    break;
                }
            }
            if !supported {
                state.world.set_block(neighbour, 0);
                state.world.broadcast_block_edit(neighbour, 0, None);
                state.stations.remove(neighbour);
            }
        } else if class == "DynamicTreeBranch" && (dx != 0 || dz != 0) {
            let tree = station_tree(state, neighbour);
            let tries = tree_int(&tree, "growTries").unwrap_or(0);
            extra::update_tree(state, neighbour, |tree| {
                tree_set(tree, "growTries", Attr::Int((tries - 5).max(0)));
                let h = tree_float(tree, "hdrive").unwrap_or(1.0);
                tree_set(tree, "hdrive", Attr::Float(h + 1.0));
            });
        }
    }
}

#[allow(dead_code)]
fn _unused(_: HashMap<(), ()>, _: Mutex<()>) {}

