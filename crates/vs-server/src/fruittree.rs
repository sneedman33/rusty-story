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

fn planting_hours(state: &ServerState) -> f64 {
    state.world.total_seconds() as f64 / 3600.0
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
    let (_, value) = dynprops.first()?;
    let Attr::Tree(props) = value else {
        return None;
    };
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
        let mut map = vec![("treeType".to_string(), Attr::Str(tree_type.to_string()))];
        map.push((
            tree_type.to_string(),
            Attr::Tree(write_props(tree_type, props)),
        ));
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
        let mut map = vec![("treeType".to_string(), Attr::Str(tree_type.clone()))];
        map.push((
            tree_type.clone(),
            Attr::Tree(write_props(&tree_type, &props)),
        ));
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

fn set_part(
    state: &ServerState,
    pos: (i32, i32, i32),
    code: &str,
    tree_type: &str,
    root_pos: (i32, i32, i32),
    direction: i32,
    part: i32,
    part_height: i32,
    vdrive: f32,
    hdrive: f32,
) -> bool {
    let Some(id) = block_id(state, code) else {
        return false;
    };
    state.world.set_block(pos, id);
    state.world.broadcast_block_edit(pos, id, None);
    let _ = crate::session::ensure_station_for_block(state, pos);
    state.stations.with_station_data(pos, |data| {
        data.entity_class = if part == 3 {
            "DynamicTreeFoliage".to_string()
        } else {
            "DynamicTreeBranch".to_string()
        };
        let mut tree = extra::decode_tree(&data.extra);
        tree_set(&mut tree, "treeType", Attr::Str(tree_type.to_string()));
        tree_set(&mut tree, "rootOffX", Attr::Int(root_pos.0 - pos.0));
        tree_set(&mut tree, "rootOffY", Attr::Int(root_pos.1 - pos.1));
        tree_set(&mut tree, "rootOffZ", Attr::Int(root_pos.2 - pos.2));
        tree_set(&mut tree, "growthDir", Attr::Int(direction));
        tree_set(&mut tree, "partType", Attr::Int(part));
        tree_set(&mut tree, "height", Attr::Int(part_height));
        tree_set(&mut tree, "foliageState", Attr::Int(1));
        tree_set(&mut tree, "vdrive", Attr::Float(vdrive));
        tree_set(&mut tree, "hdrive", Attr::Float(hdrive));
        tree_set(
            &mut tree,
            "lastGrowthAttemptTotalDays",
            Attr::Double(seconds_to_days(state.world.total_seconds())),
        );
        data.extra = crate::treeattr::encode(&tree);
        data.dirty = true;
    });
    extra::broadcast(state, pos);
    true
}

fn replaceable(state: &ServerState, pos: (i32, i32, i32)) -> bool {
    let id = crate::blocks::effective_block_id(state, pos);
    if id == 0 {
        return true;
    }
    state
        .assets
        .as_deref()
        .and_then(|assets| assets.block(id))
        .map(|block| block.replacable.unwrap_or(0) >= 6000)
        .unwrap_or(false)
}

fn try_grow_to(
    state: &ServerState,
    pos: (i32, i32, i32),
    tree_type: &str,
    root_pos: (i32, i32, i32),
    part: i32,
    direction: i32,
    part_height: i32,
    vdrive: f32,
    hdrive: f32,
) -> bool {
    let target = match direction {
        0 => (pos.0, pos.1, pos.2 - 1),
        1 => (pos.0 + 1, pos.1, pos.2),
        2 => (pos.0, pos.1, pos.2 + 1),
        3 => (pos.0 - 1, pos.1, pos.2),
        4 => (pos.0, pos.1 + 1, pos.2),
        _ => (pos.0, pos.1 - 1, pos.2),
    };
    if !replaceable(state, target) {
        return false;
    }
    let code = match part {
        0 => "fruittree-stem",
        2 => "fruittree-cutting",
        3 => "fruittree-foliage",
        _ => "fruittree-branch",
    };
    set_part(
        state,
        target,
        code,
        tree_type,
        root_pos,
        direction,
        part,
        part_height,
        vdrive,
        hdrive,
    )
}

fn random01(state: &ServerState, salt: i64) -> f64 {
    let value = (state.world.total_seconds() as u64)
        .wrapping_mul(0x9e3779b97f4a7c15)
        .wrapping_add(salt as u64)
        .wrapping_mul(0xbf58476d1ce4e5b9);
    ((value >> 11) as f64) / ((1u64 << 53) as f64)
}

fn grow_part(state: &ServerState, pos: (i32, i32, i32), tree: &Tree) -> bool {
    let Some(tree_type) = part_tree_type(tree) else {
        return false;
    };
    let root_pos = part_root(tree, pos);
    let part = part_type(tree);
    let direction = growth_dir(tree);
    let part_height = height(tree);
    let vdrive = tree_float(tree, "vdrive").unwrap_or(1.0);
    let hdrive = tree_float(tree, "hdrive").unwrap_or(1.0);
    let mut tries = tree_int(tree, "growTries").unwrap_or(0);
    if tries > 60 || foliage_state(tree) == 5 {
        return false;
    }
    let now = seconds_to_days(state.world.total_seconds());
    let mut last = tree_double(tree, "lastGrowthAttemptTotalDays").unwrap_or(now);
    let root_tree = station_tree(state, root_pos);
    let props = props_from_tree(&root_tree).unwrap_or_default();
    let step = f64::from(props.growth_step_days.max(1.0));
    if now - last < step {
        return false;
    }
    let mut changed = false;
    while now - last >= step && tries <= 60 {
        let temp = current_temp(state, pos);
        if temp >= 12.0 {
            match part {
                2 => {
                    // Cutting roots or dies.
                    let root = random01(state, (pos.0 as i64) << 22 ^ pos.2 as i64);
                    if root <= 0.6 {
                        if let Some(id) = block_id(state, "fruittree-branch") {
                            state.world.exchange_block(pos, id);
                            state.world.broadcast_block_edit(pos, id, None);
                        }
                        extra::update_tree(state, pos, |tree| {
                            tree_set(tree, "partType", Attr::Int(1));
                            tree_set(tree, "growTries", Attr::Int(tries + 4));
                        });
                        let _ = try_grow_to(
                            state,
                            pos,
                            &tree_type,
                            root_pos,
                            3,
                            direction,
                            part_height + 1,
                            vdrive,
                            hdrive,
                        );
                        changed = true;
                        tries += 4;
                    } else {
                        extra::update_tree(state, pos, |tree| {
                            tree_set(tree, "foliageState", Attr::Int(5));
                        });
                        extra::broadcast(state, pos);
                        break;
                    }
                }
                0 => {
                    // Stem grows leaves/branches upwards or sideways.
                    let target = (pos.0, pos.1 + 1, pos.2);
                    if replaceable(state, target) {
                        changed |= try_grow_to(
                            state,
                            pos,
                            &tree_type,
                            root_pos,
                            3,
                            direction,
                            part_height + 1,
                            vdrive,
                            hdrive,
                        );
                    } else {
                        let side: i32 = 0;
                        changed |= try_grow_to(
                            state,
                            pos,
                            &tree_type,
                            root_pos,
                            1,
                            side,
                            part_height,
                            vdrive,
                            hdrive,
                        );
                    }
                }
                _ => {
                    // Branches extend along their growth direction and form
                    // leafy side shoots.
                    let forward = try_grow_to(
                        state,
                        pos,
                        &tree_type,
                        root_pos,
                        if tries % 3 == 0 { 1 } else { 3 },
                        direction,
                        part_height,
                        vdrive,
                        hdrive,
                    );
                    changed |= forward;
                    for side in [0i32, 1, 2, 3] {
                        if random01(state, (pos.0 as i64) * 31 + side as i64) < 0.25 {
                            changed |= try_grow_to(
                                state,
                                pos,
                                &tree_type,
                                root_pos,
                                3,
                                side,
                                part_height,
                                vdrive,
                                hdrive,
                            );
                        }
                    }
                    if part_height < 3 && tries > 20 {
                        if let Some(id) = block_id(state, "fruittree-stem") {
                            state.world.exchange_block(pos, id);
                            state.world.broadcast_block_edit(pos, id, None);
                        }
                        extra::update_tree(state, pos, |tree| {
                            tree_set(tree, "partType", Attr::Int(0));
                        });
                    }
                }
            }
        }
        last += step;
        tries += 1;
    }
    extra::update_tree(state, pos, |tree| {
        tree_set(tree, "growTries", Attr::Int(tries));
        tree_set(tree, "lastGrowthAttemptTotalDays", Attr::Double(last));
    });
    changed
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
            let mut map = vec![("treeType".to_string(), Attr::Str(tree_type.clone()))];
            map.push((
                tree_type.clone(),
                Attr::Tree(write_props(&tree_type, &props)),
            ));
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
