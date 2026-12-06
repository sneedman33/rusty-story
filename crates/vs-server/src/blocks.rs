//! Multi-block and interactive block helpers.
//!
//! Legacy doors are two blocks (lower/upper half) with different variants for
//! closed and opened. Newer doors are one block-entity base plus invisible
//! `multiblock-monolithic-*` filler cells for their width/height footprint.
//! Both kinds must update every part together, otherwise the client sees one
//! state and the server collides with another.

use vs_assets::AssetRegistry;

use crate::collision;
use crate::session::ServerState;

#[derive(Debug, Clone, Copy)]
pub struct BlockChange {
    pub pos: (i32, i32, i32),
    pub id: i32,
}

/// Build the block-entity update that tells a client a door's facing and
/// open state. Keeping this in sync matters for other players and for rejoins.
pub fn is_trapdoor_block(assets: &AssetRegistry, id: i32) -> bool {
    assets.block(id).is_some_and(|block| {
        block.blockclass.as_deref() == Some("BlockTrapdoor")
            || block
                .code
                .as_deref()
                .is_some_and(|code| code.starts_with("trapdoor-"))
    })
}

pub fn adopt_official_trapdoor(
    state: &ServerState,
    entity: &vs_proto::BlockEntity,
) -> bool {
    let (Some(x), Some(y), Some(z)) = (entity.pos_x, entity.pos_y, entity.pos_z) else {
        return false;
    };
    let pos = (x, y, z);
    let Some(assets) = state.assets.as_deref() else {
        return false;
    };
    if !is_trapdoor_block(assets, effective_block_id(state, pos)) {
        return false;
    }
    let Some(data) = entity.data.as_deref() else {
        return false;
    };
    let Ok((tree, _)) = crate::treeattr::decode(data) else {
        return false;
    };
    let int = |key: &str| {
        tree.iter().find_map(|(name, value)| {
            if name == key {
                if let crate::treeattr::Attr::Int(value) = value {
                    return Some(*value);
                }
            }
            None
        })
    };
    let opened = tree.iter().find_map(|(name, value)| {
        if name == "opened" {
            if let crate::treeattr::Attr::Bool(value) = value {
                return Some(*value);
            }
        }
        None
    });
    let Some(opened) = opened else {
        return false;
    };
    state.world.set_trapdoor_state(crate::world::TrapdoorState::new(
        pos,
        int("attachedFace").unwrap_or(4),
        int("rotDeg").unwrap_or(0),
        opened,
    ));
    true
}

pub fn trapdoor_block_entity(
    state: &ServerState,
    trapdoor: crate::world::TrapdoorState,
) -> Option<vs_proto::BlockEntity> {
    let assets = state.assets.as_deref()?;
    let id = effective_block_id(state, (trapdoor.x, trapdoor.y, trapdoor.z));
    let block = assets.block(id)?;
    let classname = block.entity_class.clone()?;
    let code = block.code.clone()?;
    let tree = vec![
        ("posx".to_string(), crate::treeattr::Attr::Int(trapdoor.x)),
        ("posy".to_string(), crate::treeattr::Attr::Int(trapdoor.y)),
        ("posz".to_string(), crate::treeattr::Attr::Int(trapdoor.z)),
        ("blockCode".to_string(), crate::treeattr::Attr::Str(code)),
        (
            "attachedFace".to_string(),
            crate::treeattr::Attr::Int(trapdoor.attached_face),
        ),
        (
            "rotDeg".to_string(),
            crate::treeattr::Attr::Int(trapdoor.rot_deg),
        ),
        (
            "opened".to_string(),
            crate::treeattr::Attr::Bool(trapdoor.opened),
        ),
    ];
    Some(vs_proto::BlockEntity {
        classname: Some(classname),
        pos_x: Some(trapdoor.x),
        pos_y: Some(trapdoor.y),
        pos_z: Some(trapdoor.z),
        data: Some(crate::treeattr::encode(&tree)),
    })
}

pub fn door_block_entity(
    state: &ServerState,
    door: crate::world::DoorState,
) -> Option<vs_proto::BlockEntity> {
    let assets = state.assets.as_deref()?;
    let id = effective_block_id(state, (door.x, door.y, door.z));
    if id <= 0 || !is_generic_door(assets, id) {
        return None;
    }
    let block = assets.block(id)?;
    let classname = block.entity_class.clone()?;
    let code = block.code.clone()?;
    let tree = vec![
        ("posx".to_string(), crate::treeattr::Attr::Int(door.x)),
        ("posy".to_string(), crate::treeattr::Attr::Int(door.y)),
        ("posz".to_string(), crate::treeattr::Attr::Int(door.z)),
        ("blockCode".to_string(), crate::treeattr::Attr::Str(code)),
        (
            "rotateYRad".to_string(),
            crate::treeattr::Attr::Float((door.rot as f32).to_radians()),
        ),
        (
            "opened".to_string(),
            crate::treeattr::Attr::Bool(door.opened),
        ),
        (
            "invertHandles".to_string(),
            crate::treeattr::Attr::Bool(door.invert_handles),
        ),
    ];
    Some(vs_proto::BlockEntity {
        classname: Some(classname),
        pos_x: Some(door.x),
        pos_y: Some(door.y),
        pos_z: Some(door.z),
        data: Some(crate::treeattr::encode(&tree)),
    })
}

/// Position that supplies drops when a door part is broken.
pub fn drop_position(state: &ServerState, pos: (i32, i32, i32)) -> (i32, i32, i32) {
    door_base(state, pos).map(|(base, _)| base).unwrap_or(pos)
}

/// Effective block at a position, including a synthesized door upper half for
/// worlds that only stored the lower half (or stale air above it).
/// Blocks stored in vanilla's separate fluid layer (`Block.ForFluidsLayer`).
pub fn is_fluid_layer_block(block: &vs_proto::BlockType) -> bool {
    if block.liquid_level.unwrap_or(0) > 0 {
        return true;
    }
    let class = block.blockclass.as_deref().unwrap_or("");
    class.contains("Water")
        || class.contains("Lava")
        || class == "BlockLakeIce"
        || class == "BlockBoilingWater"
}

pub fn effective_block_id(state: &ServerState, pos: (i32, i32, i32)) -> i32 {
    block_at(state, pos)
}

fn block_at(state: &ServerState, pos: (i32, i32, i32)) -> i32 {
    let explicit = state.world.edited_block(pos);
    if let Some(id) = explicit {
        if id != 0 {
            return id;
        }
        // An explicit air edit above a door lower half is stale: doors are
        // always two blocks. Treat it as the missing upper half so the top half
        // can be interacted with and collided against.
        if pos.1 > 0 {
            if let (Some(assets), Some(lower)) = (
                state.assets.as_deref(),
                state.world.edited_block((pos.0, pos.1 - 1, pos.2)),
            ) {
                if let Some(upper) = door_upper_id(assets, lower) {
                    return upper;
                }
            }
        }
        if let Some(fluid) = state.world.liquid_edit(pos) {
            if fluid != 0 {
                return fluid;
            }
        }
        return state.world.official_fluid_block(pos).unwrap_or(0);
    }
    if let Some(id) = state.world.official_solid_block(pos) {
        if id != 0 {
            return id;
        }
    }
    if let Some(fluid) = state.world.liquid_edit(pos) {
        if fluid != 0 {
            return fluid;
        }
    }
    if let Some(id) = state.world.official_block(pos) {
        return id;
    }
    if state.config.flat_world && pos.1 < state.config.ground_y {
        return collision::surface_block(state.assets.as_deref());
    }
    0
}

/// Block lookup for systems that do not have a `ServerState` (mobs, spawn
/// placement). Mirrors the same edit/official/flat precedence as `block_at`.
pub fn effective_block_for(
    world: &crate::world::World,
    assets: Option<&AssetRegistry>,
    flat: bool,
    ground_y: i32,
    pos: (i32, i32, i32),
) -> i32 {
    if let Some(id) = world.edited_block(pos) {
        if id != 0 {
            return id;
        }
        if let Some(fluid) = world.liquid_edit(pos) {
            if fluid != 0 {
                return fluid;
            }
        }
        return world.official_fluid_block(pos).unwrap_or(0);
    }
    if let Some(id) = world.official_solid_block(pos) {
        if id != 0 {
            return id;
        }
    }
    if let Some(fluid) = world.liquid_edit(pos) {
        if fluid != 0 {
            return fluid;
        }
    }
    if let Some(id) = world.official_block(pos) {
        return id;
    }
    if flat && pos.1 < ground_y {
        return collision::surface_block(assets);
    }
    0
}

fn block_code(assets: &AssetRegistry, id: i32) -> Option<String> {
    assets.block(id).and_then(|block| block.code.clone())
}

fn has_door_behavior(block: &vs_proto::BlockType) -> bool {
    block
        .behaviors
        .iter()
        .any(|behavior| behavior.code.as_deref() == Some("Door"))
}

/// Legacy two-block doors have `BlockDoor` plus explicit down/up variants.
pub fn is_legacy_door(assets: &AssetRegistry, id: i32) -> bool {
    let Some(block) = assets.block(id) else {
        return false;
    };
    let code = block.code.as_deref().unwrap_or("");
    if block.blockclass.as_deref() == Some("BlockDoor") {
        return true;
    }
    code.starts_with("door-") && code.split('-').any(|part| part == "down" || part == "up")
}

/// Newer doors are a `BlockGeneric` base with a `Door` behavior plus
/// `multiblock-monolithic-*` filler blocks for their width/height footprint.
pub fn is_generic_door(assets: &AssetRegistry, id: i32) -> bool {
    let Some(block) = assets.block(id) else {
        return false;
    };
    let code = block.code.as_deref().unwrap_or("");
    code.starts_with("door-")
        && block.blockclass.as_deref() != Some("BlockDoor")
        && block.blockclass.as_deref() != Some("BlockMultiblock")
        && has_door_behavior(block)
}

pub fn is_multiblock_filler(assets: &AssetRegistry, id: i32) -> bool {
    block_code(assets, id)
        .as_deref()
        .is_some_and(|code| code.starts_with("multiblock-monolithic-"))
}

fn parse_axis(part: &str) -> Option<i32> {
    if part == "0" {
        return Some(0);
    }
    let mut chars = part.chars();
    let sign = chars.next()?;
    let value = chars.as_str().parse::<i32>().ok()?;
    match sign {
        'p' => Some(value),
        'n' => Some(-value),
        _ => None,
    }
}

pub fn filler_delta(assets: &AssetRegistry, id: i32) -> Option<(i32, i32, i32)> {
    let code = block_code(assets, id)?;
    let rest = code.strip_prefix("multiblock-monolithic-")?;
    let mut parts = rest.split('-');
    let dx = parse_axis(parts.next()?)?;
    let dy = parse_axis(parts.next()?)?;
    let dz = parse_axis(parts.next()?)?;
    Some((dx, dy, dz))
}

fn axis_code(value: i32) -> String {
    if value < 0 {
        format!("n{}", -value)
    } else if value > 0 {
        format!("p{value}")
    } else {
        "0".to_string()
    }
}

pub fn filler_code(delta: (i32, i32, i32)) -> String {
    format!(
        "multiblock-monolithic-{}-{}-{}",
        axis_code(delta.0),
        axis_code(delta.1),
        axis_code(delta.2)
    )
}

/// Width and height in blocks from the door block's attributes.
pub fn door_dimensions(assets: &AssetRegistry, id: i32) -> (i32, i32) {
    let Some(block) = assets.block(id) else {
        return (1, 2);
    };
    let mut width = 1;
    let mut height = 2;
    if let Some(attributes) = block.attributes.as_deref() {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(attributes) {
            if let Some(value) = value.get("width").and_then(|value| value.as_i64()) {
                width = value as i32;
            }
            if let Some(value) = value.get("height").and_then(|value| value.as_i64()) {
                height = value as i32;
            }
        }
    }
    (width.max(1), height.max(1))
}

/// Base-relative offset for a coordinate in the door's local right/back/up
/// frame. Mirrors `BEBehaviorDoor.getAdjacentOffset`.
pub fn adjacent_offset(
    right: i32,
    back: i32,
    up: i32,
    rot: i32,
    invert_handles: bool,
) -> (i32, i32, i32) {
    let radians = (rot as f64).to_radians();
    let sin_right = (radians + std::f64::consts::FRAC_PI_2).sin().round() as i32;
    let cos_right = (radians + std::f64::consts::FRAC_PI_2).cos().round() as i32;
    let sin_back = radians.sin().round() as i32;
    let cos_back = radians.cos().round() as i32;
    let right = if invert_handles { -right } else { right };
    (
        right * sin_right - back * sin_back,
        up,
        right * cos_right - back * cos_back,
    )
}

/// Relative offsets of every block in a door footprint, including the base
/// `(0, 0, 0)` offset.
pub fn door_offsets(
    rot: i32,
    width: i32,
    height: i32,
    invert_handles: bool,
) -> Vec<(i32, i32, i32)> {
    let width = width.max(1);
    let height = height.max(1);
    let mut offsets = Vec::with_capacity((width * width * height) as usize);
    for right in 0..width {
        for up in 0..height {
            for back in 0..width {
                offsets.push(adjacent_offset(right, back, up, rot, invert_handles));
            }
        }
    }
    offsets
}

/// Resolve a clicked door base or filler cell to the base position and base
/// block id.
pub fn door_base(state: &ServerState, pos: (i32, i32, i32)) -> Option<((i32, i32, i32), i32)> {
    let assets = state.assets.as_deref()?;
    let id = block_at(state, pos);
    if is_generic_door(assets, id) {
        return Some((pos, id));
    }
    if is_multiblock_filler(assets, id) {
        let delta = filler_delta(assets, id)?;
        let base = (pos.0 - delta.0, pos.1 - delta.1, pos.2 - delta.2);
        let base_id = block_at(state, base);
        if is_generic_door(assets, base_id) {
            return Some((base, base_id));
        }
    }
    None
}

/// Compute the facing of a newly placed door from the player and hit point.
pub fn door_rotation(
    player: crate::world::Position,
    pos: (i32, i32, i32),
    face: i32,
    did_offset: bool,
    hit: Option<(f64, f64, f64)>,
) -> i32 {
    let (normal_x, normal_z) = match face {
        0 => (0, -1),
        1 => (1, 0),
        2 => (0, 1),
        3 => (-1, 0),
        _ => (0, 0),
    };
    let target = if did_offset {
        (pos.0 - normal_x, pos.1, pos.2 - normal_z)
    } else {
        pos
    };
    let (hit_x, _hit_y, hit_z) = hit.unwrap_or((0.5, 0.5, 0.5));
    let dx = player.x - (target.0 as f64 + hit_x);
    let dz = player.z - (target.2 as f64 + hit_z);
    let radians = dx.atan2(dz);
    let degrees = (radians / std::f64::consts::FRAC_PI_2).round() as i32 * 90;
    (degrees % 360 + 360) % 360
}

fn replace_part(code: &str, from: &str, to: &str) -> Option<String> {
    let mut found = false;
    let parts: Vec<&str> = code
        .split('-')
        .map(|part| {
            if part == from {
                found = true;
                to
            } else {
                part
            }
        })
        .collect();
    found.then(|| parts.join("-"))
}

/// Return the upper block id for a door lower-half id.
pub fn door_upper_id(assets: &AssetRegistry, id: i32) -> Option<i32> {
    let block = assets.block(id)?;
    let class = block.blockclass.as_deref().unwrap_or("");
    let code = block.code.as_deref()?;
    if class != "BlockDoor" && !code.starts_with("door-") {
        return None;
    }
    let upper_code = replace_part(code, "down", "up")?;
    assets
        .block_by_code(&upper_code)
        .and_then(|block| block.block_id)
}

/// Place a block, expanding multiblock doors into their footprint.
pub fn place_block(state: &ServerState, pos: (i32, i32, i32), id: i32) -> Vec<BlockChange> {
    place_block_rotated(state, pos, id, 0)
}

/// Place a block with an explicit door facing.
pub fn place_block_rotated(
    state: &ServerState,
    pos: (i32, i32, i32),
    id: i32,
    rot: i32,
) -> Vec<BlockChange> {
    let Some(assets) = state.assets.as_deref() else {
        return vec![BlockChange { pos, id }];
    };
    if is_generic_door(assets, id) {
        let (width, height) = door_dimensions(assets, id);
        state
            .world
            .set_door_state(crate::world::DoorState::new(pos, rot, width, height));
        let mut changes = vec![BlockChange { pos, id }];
        for delta in door_offsets(rot, width, height, false) {
            if delta == (0, 0, 0) {
                continue;
            }
            let filler_pos = (pos.0 + delta.0, pos.1 + delta.1, pos.2 + delta.2);
            let current = block_at(state, filler_pos);
            if current != 0 && !is_multiblock_filler(assets, current) {
                continue;
            }
            let Some(filler_id) = assets
                .block_by_code(&filler_code(delta))
                .and_then(|block| block.block_id)
            else {
                continue;
            };
            changes.push(BlockChange {
                pos: filler_pos,
                id: filler_id,
            });
        }
        return changes;
    }

    let Some(code) = block_code(assets, id) else {
        return vec![BlockChange { pos, id }];
    };
    if assets
        .block(id)
        .and_then(|block| block.blockclass.as_deref())
        == Some("BlockPulverizer")
    {
        let top = (pos.0, pos.1 + 1, pos.2);
        if block_at(state, top) == 0 {
            if let Some(top_id) = assets
                .block_by_code("mppulverizertop")
                .and_then(|block| block.block_id)
            {
                return vec![
                    BlockChange { pos, id },
                    BlockChange {
                        pos: top,
                        id: top_id,
                    },
                ];
            }
        }
    }
    if let Some(spec) = multiblock_spec(assets, id) {
        let origin = (
            pos.0 - spec.controller.0,
            pos.1 - spec.controller.1,
            pos.2 - spec.controller.2,
        );
        let mut changes = vec![BlockChange { pos, id }];
        for x in 0..spec.size.0 {
            for y in 0..spec.size.1 {
                for z in 0..spec.size.2 {
                    let delta = (
                        x - spec.controller.0,
                        y - spec.controller.1,
                        z - spec.controller.2,
                    );
                    if delta == (0, 0, 0) {
                        continue;
                    }
                    let filler_pos = (origin.0 + x, origin.1 + y, origin.2 + z);
                    let current = block_at(state, filler_pos);
                    if current != 0 && !is_multiblock_filler(assets, current) {
                        continue;
                    }
                    let Some(filler_id) = assets
                        .block_by_code(&filler_code_typed(&spec.kind, delta))
                        .and_then(|block| block.block_id)
                    else {
                        continue;
                    };
                    changes.push(BlockChange {
                        pos: filler_pos,
                        id: filler_id,
                    });
                }
            }
        }
        return changes;
    }
    if is_legacy_door(assets, id) {
        let lower_code = if code.split('-').any(|part| part == "up") {
            replace_part(&code, "up", "down").unwrap_or(code)
        } else {
            code
        };
        let upper_code = replace_part(&lower_code, "down", "up");
        let lower_id = assets
            .block_by_code(&lower_code)
            .and_then(|block| block.block_id)
            .unwrap_or(id);
        let mut changes = vec![BlockChange { pos, id: lower_id }];
        if let Some(upper_code) = upper_code {
            if let Some(upper_id) = assets
                .block_by_code(&upper_code)
                .and_then(|block| block.block_id)
            {
                changes.push(BlockChange {
                    pos: (pos.0, pos.1 + 1, pos.2),
                    id: upper_id,
                });
            }
        }
        return changes;
    }
    vec![BlockChange { pos, id }]
}

/// Remove a block. Every part of a multiblock door is removed together.

#[derive(Debug, Clone)]
pub struct MultiblockSpec {
    pub size: (i32, i32, i32),
    pub controller: (i32, i32, i32),
    pub kind: String,
}

pub fn multiblock_spec(assets: &AssetRegistry, id: i32) -> Option<MultiblockSpec> {
    let block = assets.block(id)?;
    let behavior = block
        .behaviors
        .iter()
        .find(|behavior| behavior.code.as_deref() == Some("Multiblock"))?;
    let value: serde_json::Value = behavior
        .attributes
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(serde_json::Value::Null);
    let number = |key: &str, default: i32| {
        value
            .get(key)
            .and_then(serde_json::Value::as_i64)
            .map(|value| value as i32)
            .unwrap_or(default)
    };
    let cposition = value.get("cposition");
    let controller = (
        cposition
            .and_then(|value| value.get("x"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(1) as i32,
        cposition
            .and_then(|value| value.get("y"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0) as i32,
        cposition
            .and_then(|value| value.get("z"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(1) as i32,
    );
    Some(MultiblockSpec {
        size: (
            number("sizex", 3).max(1),
            number("sizey", 3).max(1),
            number("sizez", 3).max(1),
        ),
        controller,
        kind: value
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("monolithic")
            .to_string(),
    })
}

pub fn filler_code_typed(kind: &str, delta: (i32, i32, i32)) -> String {
    format!(
        "multiblock-{}-{}-{}-{}",
        kind,
        axis_code(delta.0),
        axis_code(delta.1),
        axis_code(delta.2)
    )
}

/// Filler cell -> its controller position, for `BlockMultiblock`-style parts.
pub fn multiblock_controller(
    state: &ServerState,
    pos: (i32, i32, i32),
) -> Option<(i32, i32, i32)> {
    let assets = state.assets.as_deref()?;
    let id = block_at(state, pos);
    if assets
        .block(id)
        .and_then(|block| block.blockclass.as_deref())
        != Some("BlockMultiblock")
    {
        return None;
    }
    let delta = filler_delta(assets, id)?;
    let controller = (pos.0 - delta.0, pos.1 - delta.1, pos.2 - delta.2);
    multiblock_spec(assets, block_at(state, controller)).map(|_| controller)
}

pub fn break_block(state: &ServerState, pos: (i32, i32, i32)) -> Vec<BlockChange> {
    let Some(assets) = state.assets.as_deref() else {
        return vec![BlockChange { pos, id: 0 }];
    };
    if let Some(controller) = multiblock_controller(state, pos) {
        let controller_id = block_at(state, controller);
        if let Some(spec) = multiblock_spec(assets, controller_id) {
            let origin = (
                controller.0 - spec.controller.0,
                controller.1 - spec.controller.1,
                controller.2 - spec.controller.2,
            );
            let mut changes = vec![BlockChange {
                pos: controller,
                id: 0,
            }];
            for x in 0..spec.size.0 {
                for y in 0..spec.size.1 {
                    for z in 0..spec.size.2 {
                        let delta = (
                            x - spec.controller.0,
                            y - spec.controller.1,
                            z - spec.controller.2,
                        );
                        if delta == (0, 0, 0) {
                            continue;
                        }
                        let part_pos = (origin.0 + x, origin.1 + y, origin.2 + z);
                        let part_id = block_at(state, part_pos);
                        if is_multiblock_filler(assets, part_id) {
                            if let Some(part_delta) = filler_delta(assets, part_id) {
                                let part_base = (
                                    part_pos.0 - part_delta.0,
                                    part_pos.1 - part_delta.1,
                                    part_pos.2 - part_delta.2,
                                );
                                if part_base == controller {
                                    changes.push(BlockChange {
                                        pos: part_pos,
                                        id: 0,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            return changes;
        }
    }
    if let Some((base, base_id)) = door_base(state, pos) {
        let (width, height) = door_dimensions(assets, base_id);
        let door = state
            .world
            .door_state(base)
            .unwrap_or_else(|| crate::world::DoorState::new(base, 0, width, height));
        let mut changes = vec![BlockChange { pos: base, id: 0 }];
        for delta in door_offsets(
            door.rot,
            door.width.max(width),
            door.height.max(height),
            door.invert_handles,
        ) {
            if delta == (0, 0, 0) {
                continue;
            }
            let part_pos = (base.0 + delta.0, base.1 + delta.1, base.2 + delta.2);
            let part_id = block_at(state, part_pos);
            if is_multiblock_filler(assets, part_id) {
                if let Some(part_delta) = filler_delta(assets, part_id) {
                    let part_base = (
                        part_pos.0 - part_delta.0,
                        part_pos.1 - part_delta.1,
                        part_pos.2 - part_delta.2,
                    );
                    if part_base == base {
                        changes.push(BlockChange {
                            pos: part_pos,
                            id: 0,
                        });
                    }
                }
            }
        }
        state.world.remove_door_state(base);
        return changes;
    }

    let mut pos = pos;
    let mut id = block_at(state, pos);
    // The pulverizer's invisible top block delegates breaking to its base.
    if assets
        .block(id)
        .and_then(|block| block.blockclass.as_deref())
        == Some("BlockMPMultiblockPulverizer")
    {
        let base = (pos.0, pos.1 - 1, pos.2);
        let base_id = block_at(state, base);
        if assets
            .block(base_id)
            .and_then(|block| block.blockclass.as_deref())
            == Some("BlockPulverizer")
        {
            pos = base;
            id = base_id;
        }
    }
    // Breaking a fake large-gear cell breaks its center block instead.
    if assets
        .block(id)
        .and_then(|block| block.blockclass.as_deref())
        == Some("BlockMPMultiblockGear")
    {
        if let Some(center) = adjacent_large_gear(state, pos) {
            pos = center;
            id = block_at(state, center);
        }
    }
    let Some(block) = assets.block(id) else {
        return vec![BlockChange { pos, id: 0 }];
    };
    let code = block.code.as_deref().unwrap_or("");
    // Vanilla `BlockLayeredSlowDig.OnBlockBroken` drops one layer at a time
    // and replaces the block with the previous layer.
    if block.blockclass.as_deref() == Some("BlockCharcoalPile") {
        let amount = code
            .rsplit('-')
            .next()
            .and_then(|value| value.parse::<i32>().ok())
            .unwrap_or(1);
        let next = if amount > 1 {
            assets
                .block_by_code(&format!("charcoalpile-{}", (amount - 1).max(1)))
                .and_then(|block| block.block_id)
                .unwrap_or(0)
        } else {
            0
        };
        return vec![BlockChange { pos, id: next }];
    }
    let mut changes = vec![BlockChange { pos, id: 0 }];
    if block.blockclass.as_deref() == Some("BlockPulverizer") {
        let top = (pos.0, pos.1 + 1, pos.2);
        let top_id = block_at(state, top);
        if assets
            .block(top_id)
            .and_then(|block| block.code.as_deref())
            .is_some_and(|code| code == "mppulverizertop")
        {
            changes.push(BlockChange { pos: top, id: 0 });
        }
    }
    if is_legacy_door(assets, id) {
        let upper = code.split('-').any(|part| part == "up");
        let other_pos = (pos.0, pos.1 + if upper { -1 } else { 1 }, pos.2);
        let other_id = block_at(state, other_pos);
        if other_id > 0 && is_legacy_door(assets, other_id) {
            changes.push(BlockChange {
                pos: other_pos,
                id: 0,
            });
        }
    }
    if block.blockclass.as_deref() == Some("BlockLargeGear3m") {
        changes.extend(large_gear_removal_changes(state, pos));
    } else if block.blockclass.as_deref() == Some("BlockAngledGears") {
        // Breaking a cage gear on a large gear leaves its fake cell behind.
        let orientation = code.rsplit('-').next().unwrap_or("");
        let bytes = orientation.as_bytes();
        if bytes.len() == 2
            && bytes[0] == bytes[1]
            && adjacent_large_gear(state, pos).is_some()
        {
            if let Some(fake_id) = assets
                .block_by_code("mpmultiblockwood")
                .and_then(|block| block.block_id)
            {
                changes[0] = BlockChange { pos, id: 0 };
                changes.push(BlockChange { pos, id: fake_id });
            }
        }
    }
    changes
}

/// `BlockLargeGear3m.OnBlockRemoved`: remove fake cells and revert cage
/// gears to normal peg gears.
pub fn large_gear_removal_changes(state: &ServerState, pos: (i32, i32, i32)) -> Vec<BlockChange> {
    let Some(assets) = state.assets.as_deref() else {
        return Vec::new();
    };
    let fake_id = assets
        .block_by_code("mpmultiblockwood")
        .and_then(|block| block.block_id)
        .unwrap_or(0);
    let mut changes = Vec::new();
    for dx in -1..=1 {
        for dz in -1..=1 {
            if dx == 0 && dz == 0 {
                continue;
            }
            let part = (pos.0 + dx, pos.1, pos.2 + dz);
            let part_id = block_at(state, part);
            let Some(part_block) = assets.block(part_id) else {
                continue;
            };
            match part_block.blockclass.as_deref() {
                Some("BlockMPMultiblockGear") => {
                    if part_id == fake_id {
                        changes.push(BlockChange { pos: part, id: 0 });
                    }
                }
                Some("BlockAngledGears") => {
                    let part_code = part_block.code.as_deref().unwrap_or("");
                    let orientation = part_code.rsplit('-').next().unwrap_or("");
                    let bytes = orientation.as_bytes();
                    if bytes.len() == 2 && bytes[0] == bytes[1] {
                        let peg_code = format!("angledgears-{}", &orientation[..1]);
                        if let Some(peg_id) = assets
                            .block_by_code(&peg_code)
                            .and_then(|block| block.block_id)
                        {
                            changes.push(BlockChange { pos: part, id: peg_id });
                        }
                    }
                }
                _ => {}
            }
        }
    }
    changes
}

/// The large-gear center adjacent to a 3x3 fake/gear cell.
pub(crate) fn adjacent_large_gear(
    state: &ServerState,
    pos: (i32, i32, i32),
) -> Option<(i32, i32, i32)> {
    let assets = state.assets.as_deref()?;
    for dx in -1..=1 {
        for dz in -1..=1 {
            if dx == 0 && dz == 0 {
                continue;
            }
            let center = (pos.0 + dx, pos.1, pos.2 + dz);
            if assets
                .block(block_at(state, center))
                .and_then(|block| block.blockclass.as_deref())
                == Some("BlockLargeGear3m")
            {
                return Some(center);
            }
        }
    }
    None
}

/// Toggle a door, trapdoor or fence gate. Returns every block that changed.
// Interactive block entities handled here are doors, trapdoors and fence
// gates. Chests, barrels, ovens and mechanical blocks are simulated through
// `stations`/`mechanical`; fluids and falling blocks live in `worldsim`.
pub fn toggle_block(state: &ServerState, pos: (i32, i32, i32)) -> Option<Vec<BlockChange>> {
    let assets = state.assets.as_deref()?;
    if let Some((base, base_id)) = door_base(state, pos) {
        let (width, height) = door_dimensions(assets, base_id);
        let mut door = state
            .world
            .door_state(base)
            .unwrap_or_else(|| crate::world::DoorState::new(base, 0, width, height));
        door.opened = !door.opened;
        state.world.set_door_state(door);
        return Some(Vec::new());
    }

    let id = block_at(state, pos);
    if id <= 0 {
        return None;
    }
    let block = assets.block(id)?;
    let class = block.blockclass.as_deref().unwrap_or("");
    let code = block.code.as_deref()?;
    let is_door = is_legacy_door(assets, id);
    let is_trapdoor = class == "BlockTrapdoor" || code.starts_with("trapdoor-");
    let is_gate = class.to_ascii_lowercase().contains("fencegate") || code.contains("fencegate");
    if !is_door && !is_trapdoor && !is_gate {
        return None;
    }

    if is_trapdoor {
        let modern = !code
            .split('-')
            .any(|part| part == "opened" || part == "closed");
        if modern {
            let mut trapdoor = state.world.trapdoor_state(pos).unwrap_or_else(|| {
                crate::world::TrapdoorState::new(pos, 4, 0, false)
            });
            trapdoor.opened = !trapdoor.opened;
            state.world.set_trapdoor_state(trapdoor);
            return Some(Vec::new());
        }
    }

    let opened = code.split('-').any(|part| part == "opened");
    let state_from = if opened { "opened" } else { "closed" };
    let state_to = if opened { "closed" } else { "opened" };
    let new_code = replace_part(code, state_from, state_to)?;
    let new_id = assets
        .block_by_code(&new_code)
        .and_then(|block| block.block_id)?;
    let mut changes = vec![BlockChange { pos, id: new_id }];

    if is_door {
        let upper = code.split('-').any(|part| part == "up");
        let other_pos = (pos.0, pos.1 + if upper { -1 } else { 1 }, pos.2);
        let other_id = block_at(state, other_pos);
        if other_id > 0 && is_legacy_door(assets, other_id) {
            let other_part = if upper { "down" } else { "up" };
            let other_code =
                replace_part(&new_code, if upper { "up" } else { "down" }, other_part)?;
            if let Some(other_new_id) = assets
                .block_by_code(&other_code)
                .and_then(|block| block.block_id)
            {
                changes.push(BlockChange {
                    pos: other_pos,
                    id: other_new_id,
                });
            }
        }
    }
    Some(changes)
}

/// `Block.Activate` from an entity (`ActivateBlockAction`): doors,
/// trapdoors, fence gates and `ExchangeOnInteract` blocks open or close to
/// match `opened` (toggle when `None`); `Container` blocks broadcast the lid
/// open packet and close it again after `close_ms` (default 2000 ms).
pub fn activate_block(
    state: &std::sync::Arc<ServerState>,
    pos: (i32, i32, i32),
    opened: Option<bool>,
    close_ms: Option<i64>,
    entity_id: i64,
) {
    let Some(assets) = state.assets.as_deref() else {
        return;
    };
    let id = effective_block_id(state, pos);
    let Some(block) = assets.block(id) else {
        return;
    };
    let is_container = block
        .behaviors
        .iter()
        .any(|behavior| behavior.code.as_deref() == Some("Container"));
    if is_container {
        container_lid(state, pos, entity_id, true);
        let state = std::sync::Arc::clone(state);
        let delay = close_ms.unwrap_or(2000).max(0) as u64;
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            container_lid(&state, pos, entity_id, false);
        });
        return;
    }
    let door_base = door_base(state, pos).map(|(base, _)| base);
    let current = if let Some(base) = door_base {
        state.world.door_state(base).map(|door| door.opened).unwrap_or(false)
    } else if let Some(trapdoor) = state.world.trapdoor_state(pos) {
        trapdoor.opened
    } else {
        block
            .code
            .as_deref()
            .unwrap_or("")
            .split('-')
            .any(|part| part == "opened")
    };
    if opened.is_some_and(|wanted| wanted == current) {
        return;
    }
    let Some(changes) = toggle_block(state, pos) else {
        return;
    };
    for change in changes {
        state.world.set_block(change.pos, change.id);
        state.world.broadcast_block_edit(change.pos, change.id, None);
    }
    if let Some(base) = door_base {
        if let Some(door) = state.world.door_state(base) {
            if let Some(entity) = door_block_entity(state, door) {
                state
                    .world
                    .broadcast(&crate::packets::block_entities(vec![entity]), None);
            }
        }
    }
    if let Some(trapdoor) = state.world.trapdoor_state(pos) {
        if let Some(entity) = trapdoor_block_entity(state, trapdoor) {
            state
                .world
                .broadcast(&crate::packets::block_entities(vec![entity]), None);
        }
    }
}

/// `BlockBehaviorContainer.Activate`: `OpenContainerLidPacket` (block entity
/// packet 5001) plus the container's open/close sound.
fn container_lid(state: &ServerState, pos: (i32, i32, i32), entity_id: i64, opened: bool) {
    // protobuf-net: EntityId (field 1, varint), Opened (field 2, varint).
    let mut data = Vec::with_capacity(12);
    data.push(0x08);
    let mut value = entity_id as u64;
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            data.push(byte);
            break;
        }
        data.push(byte | 0x80);
    }
    if opened {
        data.extend_from_slice(&[0x10, 0x01]);
    }
    state.world.broadcast(
        &crate::packets::block_entity_message(pos.0, pos.1, pos.2, 5001, data),
        None,
    );
    let sound_key = if opened { "openSound" } else { "closeSound" };
    let sound = state
        .assets
        .as_deref()
        .and_then(|assets| assets.block(effective_block_id(state, pos)))
        .and_then(|block| block.attributes.as_deref())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|value| value.get(sound_key).and_then(|v| v.as_str()).map(str::to_string))
        .unwrap_or_else(|| {
            if opened {
                "sounds/block/chestopen".to_string()
            } else {
                "sounds/block/chestclose".to_string()
            }
        });
    let packet = crate::packets::sound(
        &sound,
        pos.0 as f64 + 0.5,
        pos.1 as f64 + 0.5,
        pos.2 as f64 + 0.5,
        1.0,
        32.0,
        1.0,
        0,
    );
    state.world.broadcast(&packet, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decor_index_prefers_chunk_local_coordinates() {
        assert_eq!(decor_index3d((33, 100, 66)), (4 * 32 + 2) * 32 + 1);
        assert_eq!(decor_index3d((-1, -1, -1)), (31 * 32 + 31) * 32 + 31);
        let key = (1 << 24) + (2 << 16) + 5;
        assert_eq!(decor_index3d_from_key(key), 5);
        assert_eq!(decor_face_from_key(key), 1);
    }

    #[test]
    fn door_rotation_faces_the_player() {
        let base = crate::world::Position {
            x: 0.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        assert_eq!(
            door_rotation(
                crate::world::Position { z: 2.5, ..base },
                (0, 100, 0),
                4,
                false,
                None
            ),
            0
        );
        assert_eq!(
            door_rotation(
                crate::world::Position { x: 2.5, ..base },
                (0, 100, 0),
                4,
                false,
                None
            ),
            90
        );
        assert_eq!(
            door_rotation(
                crate::world::Position { z: -1.5, ..base },
                (0, 100, 0),
                4,
                false,
                None
            ),
            180
        );
        assert_eq!(
            door_rotation(
                crate::world::Position { x: -1.5, ..base },
                (0, 100, 0),
                4,
                false,
                None
            ),
            270
        );
    }

    #[test]
    fn toggles_door_code_variants() {
        assert_eq!(
            replace_part("door-plank-north-down-closed-left", "closed", "opened").as_deref(),
            Some("door-plank-north-down-opened-left")
        );
        assert_eq!(
            replace_part("trapdoor-closed-up-north", "closed", "opened").as_deref(),
            Some("trapdoor-opened-up-north")
        );
    }
}

#[cfg(test)]
mod door_tests {
    use super::*;
    use crate::collision::Collision;
    use crate::config::Config;
    use crate::fixtures::Fixtures;
    use crate::metrics::Metrics;
    use crate::world::World;
    use clap::Parser;
    use std::sync::Arc;

    fn registry() -> AssetRegistry {
        AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
            .or_else(|_| AssetRegistry::load(std::path::Path::new("data/serverassets.frame")))
            .unwrap()
    }

    fn state_with_door() -> (std::path::PathBuf, Arc<ServerState>, Arc<World>) {
        let dir = std::env::temp_dir().join(format!(
            "vs-door-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server"]);
        let world = Arc::new(World::load(&dir, false));
        let assets = std::sync::Arc::new(registry());
        let state = Arc::new(ServerState::new(
            config,
            Fixtures::default(),
            Some(Arc::clone(&assets)),
            Arc::clone(&world),
            Arc::new(Metrics::default()),
            None,
        ));
        (dir, state, world)
    }

    fn apply(state: &ServerState, changes: Vec<BlockChange>) {
        for change in changes {
            state.world.set_block(change.pos, change.id);
        }
    }

    #[test]
    fn log_section_placement_uses_neighbour_rotation_and_segment() {
        let (dir, state, _world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let held = assets
            .block_by_code("logsection-placed-redwood-ne-ud")
            .and_then(|block| block.block_id)
            .unwrap();
        let plain = logsection_block_id(&state, held, (0, 100, 0), 0, 0.0, false);
        assert_eq!(
            assets.block(plain).and_then(|block| block.code.as_deref()),
            Some("logsection-placed-redwood-ne-ns")
        );

        let neighbor = assets
            .block_by_code("logsection-placed-redwood-ne-we")
            .and_then(|block| block.block_id)
            .unwrap();
        state.world.set_block((0, 100, -1), neighbor);
        let oriented = logsection_block_id(&state, held, (0, 100, 0), 4, 0.0, false);
        assert_eq!(
            assets
                .block(oriented)
                .and_then(|block| block.code.as_deref()),
            Some("logsection-placed-redwood-nw-we")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn modern_trapdoor_toggles_its_block_entity_state() {
        let (dir, state, _world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let trapdoor = assets
            .block_by_code("trapdoor-solid-aged-1")
            .and_then(|block| block.block_id)
            .unwrap();
        let pos = (0, 100, 0);
        state.world.set_block(pos, trapdoor);
        state.world.set_trapdoor_state(crate::world::TrapdoorState::new(
            pos, 4, 90, false,
        ));
        let changes = toggle_block(&state, pos).expect("trapdoor toggle");
        assert!(changes.is_empty(), "modern trapdoor must not change its block id");
        let door = state.world.trapdoor_state(pos).unwrap();
        assert!(door.opened);
        assert_eq!(door.attached_face, 4);
        assert_eq!(door.rot_deg, 90);
        let entity = trapdoor_block_entity(&state, door).expect("trapdoor entity");
        let (tree, _) = crate::treeattr::decode(entity.data.as_deref().unwrap()).unwrap();
        assert!(tree.iter().any(|(key, value)| {
            key == "opened" && matches!(value, crate::treeattr::Attr::Bool(true))
        }));
        assert!(tree.iter().any(|(key, value)| {
            key == "attachedFace" && matches!(value, crate::treeattr::Attr::Int(4))
        }));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn torch_orientation_uses_the_clicked_face() {
        let (dir, state, _world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let torch_id = assets
            .block_by_code("torch-basic-lit-up")
            .and_then(|block| block.block_id)
            .unwrap();
        for (face, orientation) in [
            (0, "north"),
            (1, "east"),
            (2, "south"),
            (3, "west"),
            (4, "up"),
        ] {
            let placed = oriented_block_id(&state, torch_id, face, 0.0);
            let code = assets.block(placed).and_then(|block| block.code.clone());
            assert_eq!(
                code.as_deref(),
                Some(format!("torch-basic-lit-{orientation}").as_str()),
                "face {face} produced {code:?}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wall_and_ground_torches_survive_the_support_tick() {
        let (dir, state, world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let soil = assets
            .block_by_code("soil-medium-normal")
            .and_then(|block| block.block_id)
            .unwrap();
        let torch = assets
            .block_by_code("torch-basic-lit-up")
            .and_then(|block| block.block_id)
            .unwrap();

        // Wall torch: orientation south attaches to the block to its north.
        world.set_block((0, 100, 0), soil);
        let south = oriented_block_id(&state, torch, 2, 0.0);
        state.worldsim.set_block(&state, (0, 100, 1), south);
        state.worldsim.tick(&state, 1.0);
        assert_eq!(
            effective_block_id(&state, (0, 100, 1)),
            south,
            "supported wall torch was removed"
        );

        // Ground torch with a solid block below.
        world.set_block((5, 100, 0), soil);
        let up = oriented_block_id(&state, torch, 4, 0.0);
        state.worldsim.set_block(&state, (5, 101, 0), up);
        state.worldsim.tick(&state, 1.0);
        assert_eq!(
            effective_block_id(&state, (5, 101, 0)),
            up,
            "supported ground torch was removed"
        );

        // Unsupported wall torch must still be removed.
        let unsupported = oriented_block_id(&state, torch, 2, 0.0);
        state.worldsim.set_block(&state, (10, 100, 1), unsupported);
        state.worldsim.tick(&state, 1.0);
        assert_eq!(
            effective_block_id(&state, (10, 100, 1)),
            0,
            "unsupported wall torch should be removed"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_air_above_lower_half_still_blocks_and_toggles() {
        let (dir, state, world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let lower_id = assets
            .block_by_code("door-plank-north-down-closed-left")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_block((0, 100, 0), lower_id);
        // Older builds could leave an explicit air edit above the lower half.
        world.set_block((0, 101, 0), 0);

        let config = Config::parse_from(["vs-server"]);
        let collision = Collision::new(&world, Some(assets), &config, 1);
        let old = crate::world::Position {
            x: 0.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let desired = crate::world::Position { z: 1.5, ..old };
        let (resolved, corrected) = collision.resolve(old, desired);
        assert!(
            corrected,
            "stale air above a door made the upper half passable: {resolved:?}"
        );

        // Clicking the stale-air top position must toggle the lower half too.
        let toggled = toggle_block(&state, (0, 101, 0)).expect("top half did not toggle");
        assert_eq!(toggled.len(), 2);
        apply(&state, toggled);
        let lower = world.edited_block((0, 100, 0)).unwrap();
        let upper = world.edited_block((0, 101, 0)).unwrap();
        assert!(assets
            .block(lower)
            .unwrap()
            .code
            .as_ref()
            .unwrap()
            .contains("-opened-"));
        assert!(assets
            .block(upper)
            .unwrap()
            .code
            .as_ref()
            .unwrap()
            .contains("-opened-"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repair_replaces_stale_air_and_mismatched_halves() {
        let (dir, state, world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let lower_id = assets
            .block_by_code("door-plank-north-down-closed-left")
            .and_then(|block| block.block_id)
            .unwrap();
        let upper_opened_id = assets
            .block_by_code("door-plank-north-up-opened-left")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_block((0, 100, 0), lower_id);
        world.set_block((0, 101, 0), 0);
        world.set_block((5, 100, 0), lower_id);
        world.set_block((5, 101, 0), upper_opened_id);

        let repaired = repair_doors(&world, assets);
        assert!(repaired >= 2, "repair missed stale/mismatched halves");

        let upper = world.edited_block((0, 101, 0)).unwrap();
        assert_eq!(
            assets.block(upper).unwrap().code.as_deref(),
            Some("door-plank-north-up-closed-left")
        );
        let mismatched = world.edited_block((5, 101, 0)).unwrap();
        assert_eq!(
            assets.block(mismatched).unwrap().code.as_deref(),
            Some("door-plank-north-up-closed-left")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn generic_door_places_fillers_blocks_top_and_toggles_from_top() {
        let (dir, state, world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let door_id = assets
            .block_by_code("door-sleek-windowed-walnut")
            .and_then(|block| block.block_id)
            .unwrap();

        let placed = place_block_rotated(&state, (0, 100, 0), door_id, 0);
        assert_eq!(placed.len(), 2, "sleek door did not place its upper filler");
        apply(&state, placed);
        let base = world.edited_block((0, 100, 0)).unwrap();
        let top = world.edited_block((0, 101, 0)).unwrap();
        assert_eq!(base, door_id);
        assert_eq!(
            assets.block(top).unwrap().code.as_deref(),
            Some("multiblock-monolithic-0-p1-0")
        );
        assert_eq!(world.door_state((0, 100, 0)).unwrap().height, 2);

        let config = Config::parse_from(["vs-server"]);
        let start = crate::world::Position {
            x: 0.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let through = crate::world::Position { z: 1.5, ..start };
        let closed = Collision::new(&world, Some(assets), &config, 1);
        let (resolved, corrected) = closed.resolve(start, through);
        assert!(
            corrected,
            "closed sleek door did not block through its top half: {resolved:?}"
        );

        // Clicking the top filler must toggle the base door state and let the
        // player pass through.
        let toggled = toggle_block(&state, (0, 101, 0)).expect("top filler did not toggle");
        assert!(toggled.is_empty());
        assert!(world.door_state((0, 100, 0)).unwrap().opened);

        let opened = Collision::new(&world, Some(assets), &config, 1);
        let (resolved, corrected) = opened.resolve(start, through);
        assert!(
            !corrected,
            "opened sleek door still blocked the doorway: {resolved:?}"
        );

        // Breaking the top filler removes the whole door.
        let broken = break_block(&state, (0, 101, 0));
        assert_eq!(broken.len(), 2);
        apply(&state, broken);
        assert_eq!(world.edited_block((0, 100, 0)), Some(0));
        assert_eq!(world.edited_block((0, 101, 0)), Some(0));
        assert!(world.door_state((0, 100, 0)).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn door_block_entity_encodes_facing_and_state() {
        let (dir, state, world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let door_id = assets
            .block_by_code("door-sleek-windowed-walnut")
            .and_then(|block| block.block_id)
            .unwrap();
        let placed = place_block_rotated(&state, (4, 100, 0), door_id, 90);
        apply(&state, placed);
        let mut door = world.door_state((4, 100, 0)).unwrap();
        door.opened = true;
        world.set_door_state(door);
        let entity = door_block_entity(&state, door).expect("door entity");
        assert_eq!(entity.classname.as_deref(), Some("Generic"));
        assert_eq!(entity.pos_x, Some(4));
        let (tree, _) = crate::treeattr::decode(entity.data.as_deref().unwrap()).unwrap();
        let opened = tree
            .iter()
            .find(|(key, _)| key == "opened")
            .map(|(_, value)| value);
        assert!(matches!(opened, Some(crate::treeattr::Attr::Bool(true))));
        let rotate = tree
            .iter()
            .find(|(key, _)| key == "rotateYRad")
            .map(|(_, value)| value);
        match rotate {
            Some(crate::treeattr::Attr::Float(value)) => {
                assert!((*value - std::f32::consts::FRAC_PI_2).abs() < 1e-5)
            }
            other => panic!("missing rotateYRad: {other:?}"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn generic_door_repair_adds_missing_fillers() {
        let (dir, state, world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let door_id = assets
            .block_by_code("door-sleek-windowed-walnut")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_block((3, 100, 0), door_id);

        let repaired = repair_doors(&world, assets);
        assert_eq!(repaired, 1);
        let top = world.edited_block((3, 101, 0)).unwrap();
        assert_eq!(
            assets.block(top).unwrap().code.as_deref(),
            Some("multiblock-monolithic-0-p1-0")
        );
        assert!(world.door_state((3, 100, 0)).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn generic_gate_places_its_full_footprint() {
        let (dir, state, world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let gate_id = assets
            .block_by_code("door-2x2gate-maple")
            .and_then(|block| block.block_id)
            .unwrap();

        let placed = place_block_rotated(&state, (10, 100, 0), gate_id, 0);
        assert_eq!(placed.len(), 8, "2x2 gate did not place its 8 cells");
        apply(&state, placed);
        let door = world.door_state((10, 100, 0)).unwrap();
        assert_eq!((door.width, door.height), (2, 2));
        // Base and the cell one block up and one block north are both present.
        assert!(world.edited_block((10, 101, 0)).is_some());
        assert!(world.edited_block((10, 100, -1)).is_some());
        assert!(world.edited_block((11, 101, -1)).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn generic_door_state_survives_save_and_load() {
        let (dir, state, world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let door_id = assets
            .block_by_code("door-sleek-windowed-walnut")
            .and_then(|block| block.block_id)
            .unwrap();
        let placed = place_block_rotated(&state, (7, 100, 0), door_id, 90);
        apply(&state, placed);
        let expected_top = assets
            .block_by_code("multiblock-monolithic-0-p1-0")
            .and_then(|block| block.block_id)
            .unwrap();
        world.save_if_dirty().unwrap();
        drop(state);
        drop(world);

        let loaded = World::load(&dir, false);
        let door = loaded.door_state((7, 100, 0)).expect("door state was lost");
        assert_eq!(door.rot, 90);
        assert!(!door.opened);
        assert_eq!(loaded.edited_block((7, 101, 0)), Some(expected_top));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn upper_half_alone_blocks_player_head() {
        let (dir, state, world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let upper_id = assets
            .block_by_code("door-plank-north-up-closed-left")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_block((0, 101, 0), upper_id);
        let config = Config::parse_from(["vs-server"]);
        let collision = Collision::new(&world, Some(assets), &config, 1);
        let old = crate::world::Position {
            x: 0.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let desired = crate::world::Position { z: 1.5, ..old };
        let (resolved, corrected) = collision.resolve(old, desired);
        assert!(
            corrected,
            "upper door half did not block movement: {resolved:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_upper_half_is_synthesized_for_collision() {
        let (dir, state, world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let lower_id = assets
            .block_by_code("door-plank-north-down-closed-left")
            .and_then(|block| block.block_id)
            .unwrap();
        // Simulate a world saved by an older server that only stored the lower
        // half. The client still renders a two-block door.
        world.set_block((0, 100, 0), lower_id);
        let config = Config::parse_from(["vs-server"]);
        let collision = Collision::new(&world, Some(assets), &config, 1);
        let old = crate::world::Position {
            x: 0.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let desired = crate::world::Position { z: 1.5, ..old };
        let (resolved, corrected) = collision.resolve(old, desired);
        assert!(
            corrected,
            "upper door half was passable without a saved upper block: {resolved:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn door_places_toggles_and_breaks_both_halves() {
        let (dir, state, world) = state_with_door();
        let assets = state.assets.as_deref().unwrap();
        let door_id = assets
            .block_by_code("door-plank-north-down-closed-left")
            .and_then(|block| block.block_id)
            .unwrap();

        let placed = place_block(&state, (0, 100, 0), door_id);
        assert_eq!(placed.len(), 2, "door did not place both halves");
        apply(&state, placed);
        let lower = world.edited_block((0, 100, 0)).unwrap();
        let upper = world.edited_block((0, 101, 0)).unwrap();
        let lower_code = assets.block(lower).unwrap().code.clone().unwrap();
        let upper_code = assets.block(upper).unwrap().code.clone().unwrap();
        assert!(lower_code.contains("-down-closed-"));
        assert!(upper_code.contains("-up-closed-"));

        // Closed door: thin slab on the north edge; walking through is blocked.
        let config = Config::parse_from(["vs-server"]);
        let closed = Collision::new(&world, Some(assets), &config, 1);
        let start = crate::world::Position {
            x: 0.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let through = crate::world::Position { z: 1.5, ..start };
        let (resolved, corrected) = closed.resolve(start, through);
        assert!(corrected, "closed door did not block movement");
        assert!(
            resolved.z < 0.6,
            "closed door collision was too thin: {resolved:?}"
        );

        // Toggle creates an opened door and moves the collision box to the side.
        let toggled = toggle_block(&state, (0, 100, 0)).expect("door did not toggle");
        assert_eq!(toggled.len(), 2);
        apply(&state, toggled);
        let lower = world.edited_block((0, 100, 0)).unwrap();
        let upper = world.edited_block((0, 101, 0)).unwrap();
        assert!(assets
            .block(lower)
            .unwrap()
            .code
            .as_ref()
            .unwrap()
            .contains("-opened-"));
        assert!(assets
            .block(upper)
            .unwrap()
            .code
            .as_ref()
            .unwrap()
            .contains("-opened-"));

        let opened = Collision::new(&world, Some(assets), &config, 1);
        let (resolved, corrected) = opened.resolve(start, through);
        assert!(
            !corrected,
            "opened door still blocked the doorway: {resolved:?}"
        );

        // Breaking the upper half removes the lower half too.
        let broken = break_block(&state, (0, 101, 0));
        assert_eq!(broken.len(), 2);
        apply(&state, broken);
        assert_eq!(world.edited_block((0, 100, 0)), Some(0));
        assert_eq!(world.edited_block((0, 101, 0)), Some(0));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Repair saved two-block doors that only have one half in the world edit map.
///
/// This also migrates worlds created before door placement expanded both
/// halves, where the client rendered the predicted upper half but the server
/// only persisted the lower one.
pub fn repair_doors(world: &crate::world::World, assets: &AssetRegistry) -> usize {
    let mut repaired = 0;
    for (pos, id) in world.all_blocks() {
        let Some(block) = assets.block(id) else {
            continue;
        };
        if is_generic_door(assets, id) {
            let (width, height) = door_dimensions(assets, id);
            let mut door = world
                .door_state(pos)
                .unwrap_or_else(|| crate::world::DoorState::new(pos, 0, width, height));
            door.width = door.width.max(width);
            door.height = door.height.max(height);
            world.set_door_state(door);
            for delta in door_offsets(door.rot, door.width, door.height, door.invert_handles) {
                if delta == (0, 0, 0) {
                    continue;
                }
                let filler_pos = (pos.0 + delta.0, pos.1 + delta.1, pos.2 + delta.2);
                match world.edited_block(filler_pos) {
                    None | Some(0) => {}
                    Some(current) if is_multiblock_filler(assets, current) => continue,
                    Some(_) => continue,
                }
                let Some(filler_id) = assets
                    .block_by_code(&filler_code(delta))
                    .and_then(|block| block.block_id)
                else {
                    continue;
                };
                world.set_block(filler_pos, filler_id);
                repaired += 1;
            }
            continue;
        }
        let Some(code) = block.code.as_deref() else {
            continue;
        };
        if !is_legacy_door(assets, id) {
            continue;
        }
        let upper = code.split('-').any(|part| part == "up");
        let other_part = if upper { "down" } else { "up" };
        let other_pos = (pos.0, pos.1 + if upper { -1 } else { 1 }, pos.2);
        let Some(other_code) = replace_part(code, if upper { "up" } else { "down" }, other_part)
        else {
            continue;
        };
        let Some(other_id) = assets
            .block_by_code(&other_code)
            .and_then(|block| block.block_id)
        else {
            continue;
        };
        match world.edited_block(other_pos) {
            None | Some(0) => {}
            Some(current) if current == other_id => continue,
            Some(current) => {
                // Do not overwrite a real non-door block that happens to sit
                // above/below the door.
                if !is_legacy_door(assets, current) {
                    continue;
                }
            }
        }
        world.set_block(other_pos, other_id);
        repaired += 1;
    }
    repaired
}

/// Choose the orientation variant of a block for the face the player is
/// placing against. Logs select their axis from the clicked face; stairs and
/// other `OmniRotatable` blocks face the player's horizontal look direction.
/// Blocks without orientation variants are returned unchanged.
pub fn oriented_block_id(state: &ServerState, id: i32, face: i32, player_yaw: f32) -> i32 {
    let Some(assets) = state.assets.as_deref() else {
        return id;
    };
    let Some(block) = assets.block(id) else {
        return id;
    };
    if is_generic_door(assets, id) || is_legacy_door(assets, id) {
        return id;
    }
    if block
        .blockclass
        .as_deref()
        .is_some_and(|class| class.contains("Door") || class.contains("Trapdoor"))
    {
        return id;
    }
    if block.variant.is_empty() {
        return id;
    }
    let yaw_cardinal = horizontal_facing(player_yaw);
    let axis = match face {
        0 | 2 => "ns",
        1 | 3 => "we",
        _ => "ud",
    };
    let vertical = if face == 5 { "down" } else { "up" };
    let face_name = match face {
        0 => Some("north"),
        1 => Some("east"),
        2 => Some("south"),
        3 => Some("west"),
        4 => Some("up"),
        5 => Some("down"),
        _ => None,
    };
    let short_face_name = match face {
        0 => Some("n"),
        1 => Some("e"),
        2 => Some("s"),
        3 => Some("w"),
        4 => Some("u"),
        5 => Some("d"),
        _ => None,
    };
    let mut target: Vec<(String, String)> = block
        .variant
        .iter()
        .filter_map(|part| Some((part.code.clone()?, part.value.clone()?)))
        .collect();
    let mut changed = false;
    for (code, value) in target.iter_mut() {
        let replacement = match code.as_str() {
            "rotation" if matches!(value.as_str(), "ud" | "ns" | "we") => Some(axis),
            // Ground/side-attachable blocks (torches, lamps, lichen) use the
            // clicked face as their `orientation`. Mechanical blocks may use
            // short (n/e/s/w/u/d) or axis (ns/we/ud) spellings.
            "orientation" => match value.as_str() {
                "ud" | "ns" | "we" => Some(axis),
                "n" | "e" | "s" | "w" | "u" | "d" => short_face_name,
                _ => face_name,
            },
            "verticalorientation" | "v" => Some(vertical),
            "horizontalorientation" | "facing" | "side" | "rot" => Some(yaw_cardinal),
            _ => None,
        };
        if let Some(replacement) = replacement {
            if value != replacement {
                *value = replacement.to_string();
                changed = true;
            }
        }
    }
    if !changed {
        return id;
    }
    let family = block
        .code
        .as_deref()
        .unwrap_or_default()
        .split('-')
        .next()
        .unwrap_or_default();
    assets
        .assets
        .blocks
        .iter()
        .find(|candidate| {
            candidate.block_id != Some(id)
                && candidate
                    .code
                    .as_deref()
                    .unwrap_or_default()
                    .split('-')
                    .next()
                    == Some(family)
                && candidate.variant.len() == target.len()
                && target.iter().all(|(code, value)| {
                    candidate.variant.iter().any(|part| {
                        part.code.as_deref() == Some(code.as_str())
                            && part.value.as_deref() == Some(value.as_str())
                    })
                })
        })
        .and_then(|candidate| candidate.block_id)
        .unwrap_or(id)
}

/// `BlockLogSection.TryPlaceBlock`: quarter-log sections choose their rotation
/// from touching sections (falling back to the clicked face) and their bark
/// segment from a 2x2 neighbourhood, including the alternating vertical
/// bark-face rule.
pub fn logsection_block_id(
    state: &ServerState,
    id: i32,
    pos: (i32, i32, i32),
    face: i32,
    player_yaw: f32,
    shift: bool,
) -> i32 {
    let Some(assets) = state.assets.as_deref() else {
        return id;
    };
    let Some(block) = assets.block(id) else {
        return id;
    };
    if block.blockclass.as_deref() != Some("BlockLogSection") {
        return id;
    }
    let variant_value = |block: &vs_proto::BlockType, code: &str| {
        block
            .variant
            .iter()
            .find(|part| part.code.as_deref() == Some(code))
            .and_then(|part| part.value.clone())
    };
    let neighbor = |offset: (i32, i32, i32)| {
        let p = (pos.0 + offset.0, pos.1 + offset.1, pos.2 + offset.2);
        let neighbor_id = effective_block_id(state, p);
        assets.block(neighbor_id).and_then(|neighbor| {
            (neighbor.blockclass.as_deref() == Some("BlockLogSection")).then(|| {
                (
                    variant_value(neighbor, "segment").unwrap_or_else(|| "ne".to_string()),
                    variant_value(neighbor, "rotation").unwrap_or_else(|| "ud".to_string()),
                )
            })
        })
    };
    // Vanilla indexes: 0 north, 1 east, 2 south, 3 west, 4 up, 5 down.
    let around = [
        neighbor((0, 0, -1)),
        neighbor((1, 0, 1)),
        neighbor((-1, 0, 1)),
        neighbor((-1, 0, -1)),
        neighbor((1, 1, 0)),
        neighbor((0, -2, 0)),
    ];
    let mut any: [Option<String>; 3] = [None, None, None];
    let mut any_count = [0i32; 3];
    for entry in around.iter().flatten() {
        let rotation = entry.1.as_str();
        let mut placed = false;
        for index in 0..3 {
            if any[index].as_deref().is_none_or(|value| value == rotation) {
                any[index] = Some(rotation.to_string());
                any_count[index] += 1;
                placed = true;
                break;
            }
        }
        if !placed {
            any[2] = Some(rotation.to_string());
            any_count[2] += 1;
        }
    }
    if any_count[1] > any_count[0] {
        any[0] = any[1].clone();
        any_count[0] = any_count[1];
    }
    let mut rotation = if any_count[2] > any_count[0] {
        any[2].clone()
    } else {
        any[0].clone()
    }
    .unwrap_or_else(|| match face {
        0 | 2 => "ns".to_string(),
        1 | 3 => "we".to_string(),
        _ => "ud".to_string(),
    });
    if shift {
        rotation = match face {
            0 | 2 => "ns".to_string(),
            1 | 3 => "we".to_string(),
            _ => "ud".to_string(),
        };
    }
    let _ = player_yaw;
    let bark_faces = |segment: &str, rotation: &str| -> (i32, i32) {
        match rotation {
            "ud" => {
                let mut chars = segment.chars();
                let first = chars.next().unwrap_or('n');
                let second = chars.next().unwrap_or('e');
                let index = |c: char| match c {
                    'n' => 0,
                    'e' => 1,
                    's' => 2,
                    'w' => 3,
                    _ => 0,
                };
                (index(first), index(second))
            }
            "we" => match segment {
                "ne" => (4, 0),
                "se" => (5, 0),
                "nw" => (4, 2),
                "sw" => (5, 2),
                _ => (0, 1),
            },
            "ns" => match segment {
                "ne" => (4, 1),
                "se" => (5, 1),
                "nw" => (4, 3),
                "sw" => (5, 3),
                _ => (0, 1),
            },
            _ => (0, 1),
        }
    };
    let (f1, f2) = match rotation.as_str() {
        "ud" => (4, 5),
        "we" => (3, 1),
        _ => (0, 2),
    };
    let mut filtered: [Option<(String, String)>; 6] = [None, None, None, None, None, None];
    for (index, entry) in around.into_iter().enumerate() {
        let Some((segment, neighbor_rotation)) = entry else {
            continue;
        };
        if neighbor_rotation != rotation {
            continue;
        }
        if index != f1 && index != f2 {
            let (bark1, bark2) = bark_faces(&segment, &neighbor_rotation);
            if index as i32 != bark1 && index as i32 != bark2 {
                continue;
            }
        }
        filtered[index] = Some((segment, neighbor_rotation));
    }
    let normal = match rotation.as_str() {
        "we" => [4usize, 0, 5, 2, 3, 1],
        "ns" => [4usize, 1, 5, 3, 0, 2],
        _ => [0usize, 1, 2, 3, 4, 5],
    };
    let mut segment: Option<String> = None;
    if filtered[normal[0]].is_some() && filtered[normal[2]].is_none() {
        let above_segment = &filtered[normal[0]].as_ref().unwrap().0;
        segment = Some(format!(
            "s{}",
            above_segment.chars().nth(1).unwrap_or('e')
        ));
    }
    if filtered[normal[2]].is_some() && filtered[normal[0]].is_none() {
        let below_segment = &filtered[normal[2]].as_ref().unwrap().0;
        segment = Some(format!(
            "n{}",
            below_segment.chars().nth(1).unwrap_or('e')
        ));
    }
    if filtered[normal[1]].is_some() && filtered[normal[3]].is_none() {
        let side_segment = &filtered[normal[1]].as_ref().unwrap().0;
        segment = Some(format!(
            "{}w",
            side_segment.chars().next().unwrap_or('n')
        ));
    }
    if filtered[normal[3]].is_some() && filtered[normal[1]].is_none() {
        let side_segment = &filtered[normal[3]].as_ref().unwrap().0;
        segment = Some(format!(
            "{}e",
            side_segment.chars().next().unwrap_or('n')
        ));
    }
    let segment = segment
        .or_else(|| filtered[normal[5]].as_ref().map(|entry| entry.0.clone()))
        .or_else(|| filtered[normal[4]].as_ref().map(|entry| entry.0.clone()))
        .unwrap_or_else(|| "ne".to_string());
    let family = block
        .code
        .as_deref()
        .unwrap_or_default()
        .split('-')
        .next()
        .unwrap_or_default()
        .to_string();
    let mut target: Vec<(String, String)> = block
        .variant
        .iter()
        .filter_map(|part| Some((part.code.clone()?, part.value.clone()?)))
        .collect();
    for (code, value) in target.iter_mut() {
        match code.as_str() {
            "segment" => *value = segment.clone(),
            "rotation" => *value = rotation.clone(),
            _ => {}
        }
    }
    assets
        .assets
        .blocks
        .iter()
        .find(|candidate| {
            candidate
                .code
                .as_deref()
                .unwrap_or_default()
                .split('-')
                .next()
                == Some(family.as_str())
                && candidate.variant.len() == target.len()
                && target.iter().all(|(code, value)| {
                    candidate.variant.iter().any(|part| {
                        part.code.as_deref() == Some(code.as_str())
                            && part.value.as_deref() == Some(value.as_str())
                    })
                })
        })
        .and_then(|candidate| candidate.block_id)
        .unwrap_or(id)
}

/// Return the block id for the same block family with one variant replaced.
/// Used by vanilla mechanical placement rules that choose a variant from the
/// surrounding network rather than from the held stack.
pub fn block_with_variant(state: &ServerState, id: i32, code: &str, value: &str) -> Option<i32> {
    let assets = state.assets.as_deref()?;
    let block = assets.block(id)?;
    let mut target: Vec<(String, String)> = block
        .variant
        .iter()
        .filter_map(|part| Some((part.code.clone()?, part.value.clone()?)))
        .collect();
    let mut found = false;
    for (existing, current) in target.iter_mut() {
        if existing == code {
            *current = value.to_string();
            found = true;
        }
    }
    if !found {
        return None;
    }
    let family = block
        .code
        .as_deref()
        .unwrap_or_default()
        .split('-')
        .next()
        .unwrap_or_default();
    assets
        .assets
        .blocks
        .iter()
        .find(|candidate| {
            candidate.block_id != Some(id)
                && candidate
                    .code
                    .as_deref()
                    .unwrap_or_default()
                    .split('-')
                    .next()
                    == Some(family)
                && candidate.variant.len() == target.len()
                && target.iter().all(|(code, value)| {
                    candidate.variant.iter().any(|part| {
                        part.code.as_deref() == Some(code.as_str())
                            && part.value.as_deref() == Some(value.as_str())
                    })
                })
        })
        .and_then(|candidate| candidate.block_id)
}

pub(crate) fn horizontal_facing(yaw: f32) -> &'static str {
    // Vanilla `BlockFacing.HorizontalFromYaw`: (yaw / 90 - 1) mod 4 with
    // angle order east, north, west, south. Yaw 0 therefore faces south.
    let degrees = yaw.to_degrees();
    let index = (((degrees / 90.0).round() as i32 - 1).rem_euclid(4)) as usize;
    ["east", "north", "west", "south"][index]
}

/// Chunk-local decor index (`WorldChunk.ToIndex3d`): `(y * 32 + z) * 32 + x`.
pub fn decor_index3d(pos: (i32, i32, i32)) -> i32 {
    let x = pos.0.rem_euclid(32);
    let y = pos.1.rem_euclid(32);
    let z = pos.2.rem_euclid(32);
    (y * 32 + z) * 32 + x
}

/// Packed decor key -> chunk-local block index.
pub fn decor_index3d_from_key(key: i32) -> i32 {
    key & 0x7fff
}

/// Packed decor key -> face index (0 north, 1 east, 2 south, 3 west, 4 up, 5 down).
pub fn decor_face_from_key(key: i32) -> i32 {
    ((key >> 24) & 0xff) % 6
}

/// Packed decor key for a face-only decor (no subposition or rotation),
/// matching `DecorBits.FaceAndSubpositionToIndex`.
pub fn decor_key(index3d: i32, face: i32) -> i32 {
    let face = face.rem_euclid(6);
    (face << 24) + index3d
}

pub const DECOR_FACE_CODES: [&str; 6] = ["north", "east", "south", "west", "up", "down"];
const DECOR_FACE_OPPOSITE: [i32; 6] = [2, 3, 0, 1, 5, 4];
/// `BlockFacing.HORIZONTALS_ANGLEORDER` (east, north, west, south) as indices.
const HORIZONTALS_ANGLE_ORDER: [i32; 4] = [1, 0, 3, 2];
/// `BlockFacing.HorizontalAngleIndex` for north, east, south, west.
const HORIZONTAL_ANGLE_INDEX: [i32; 4] = [2, 3, 0, 1];

/// Server-side copy of the `BlockBehaviorDecor` properties that affect
/// placement (`BlockBehaviorDecor.Initialize`).
#[derive(Debug, Clone)]
pub struct DecorBehavior {
    pub sides: Vec<i32>,
    pub sided_variants: bool,
    pub nw_orientable: bool,
    pub thickness: f32,
    pub removable: bool,
    pub can_attach_to_anything: bool,
}

pub fn block_decor_behavior(
    assets: &AssetRegistry,
    block: &vs_proto::BlockType,
) -> Option<DecorBehavior> {
    let behavior = block
        .behaviors
        .iter()
        .find(|behavior| behavior.code.as_deref() == Some("Decor"))?;
    let value: serde_json::Value = behavior
        .attributes
        .as_deref()
        .and_then(|attributes| serde_json::from_str(attributes).ok())
        .unwrap_or(serde_json::Value::Null);
    let sides = value
        .get("sides")
        .and_then(serde_json::Value::as_array)
        .map(|sides| {
            sides
                .iter()
                .filter_map(serde_json::Value::as_str)
                .filter_map(|side| {
                    DECOR_FACE_CODES
                        .iter()
                        .position(|code| code.starts_with(&side[..1.min(side.len())]))
                        .map(|index| index as i32)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let _ = assets;
    Some(DecorBehavior {
        sides,
        sided_variants: value
            .get("sidedVariants")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        nw_orientable: value
            .get("nwOrientable")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        thickness: value
            .get("thickness")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(1.0 / 32.0) as f32,
        removable: value
            .get("removable")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        can_attach_to_anything: value
            .get("canAttachToAnything")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    })
}

pub fn block_is_decor(assets: &AssetRegistry, id: i32) -> bool {
    assets
        .block(id)
        .and_then(|block| block_decor_behavior(assets, block))
        .is_some()
}

fn decor_behavior_for_id(assets: &AssetRegistry, id: i32) -> Option<DecorBehavior> {
    let block = assets.block(id)?;
    block_decor_behavior(assets, block)
}

fn decor_variant_id(
    assets: &AssetRegistry,
    id: i32,
    face: i32,
    yaw: f32,
    behavior: &DecorBehavior,
) -> Option<i32> {
    if behavior.sided_variants {
        let code = assets.block(id)?.code.clone()?;
        let mut parts: Vec<&str> = code.split('-').collect();
        *parts.last_mut()? = DECOR_FACE_CODES[DECOR_FACE_OPPOSITE[face as usize] as usize];
        return assets
            .block_by_code(&parts.join("-"))
            .and_then(|block| block.block_id);
    }
    if behavior.nw_orientable {
        let code = assets.block(id)?.code.clone()?;
        let mut parts: Vec<&str> = code.split('-').collect();
        // `Block.SuggestedHVOrientation`: east/west-facing players orient the
        // long axis along Z ("ns"), north/south-facing players along X ("we").
        let east_west = matches!(horizontal_facing(yaw), "east" | "west");
        *parts.last_mut()? = if east_west { "we" } else { "ns" };
        return assets
            .block_by_code(&parts.join("-"))
            .and_then(|block| block.block_id);
    }
    Some(id)
}

/// Microblock decor slot for a physical face, including the model rotation
/// (`BlockEntityMicroBlock.SetDecor` / `BlockEntityChisel.Interact`).
pub fn microblock_decor_slot(face: i32, rotation_degrees: i32) -> usize {
    if face >= 4 {
        return face as usize;
    }
    let angle = HORIZONTAL_ANGLE_INDEX[face as usize];
    let index = (angle - rotation_degrees / 90).rem_euclid(4);
    HORIZONTALS_ANGLE_ORDER[index as usize] as usize
}

fn decor_drop(state: &ServerState, pos: (i32, i32, i32), face: i32, decor_id: i32) {
    if decor_id <= 0 || !state.config.item_drops {
        return;
    }
    let (nx, ny, nz) = match face {
        0 => (0.0, 0.0, -1.0),
        1 => (1.0, 0.0, 0.0),
        2 => (0.0, 0.0, 1.0),
        3 => (-1.0, 0.0, 0.0),
        4 => (0.0, 1.0, 0.0),
        _ => (0.0, -1.0, 0.0),
    };
    let position = crate::world::Position {
        x: pos.0 as f64 + 0.5 + nx * 0.75,
        y: pos.1 as f64 + 0.5 + ny * 0.75,
        z: pos.2 as f64 + 0.5 + nz * 0.75,
        yaw: 0.0,
        pitch: 0.0,
    };
    let stack = vs_proto::ItemStack {
        item_class: Some(0),
        item_id: Some(decor_id),
        stack_size: Some(1),
        attributes: None,
    };
    let outcome = state
        .entities
        .spawn_item_unmerged(stack, position, (0.0, 0.05, 0.0));
    if let Some(frame) = outcome.spawn_frame {
        state
            .world
            .broadcast_around(outcome.position, 64.0, frame, None);
    } else if let Some(frame) = outcome.update_frame {
        state
            .world
            .broadcast_around(outcome.position, 64.0, frame, None);
    }
}

fn decor_chunk(pos: (i32, i32, i32)) -> (i32, i32, i32) {
    (
        pos.0.div_euclid(32),
        pos.1.div_euclid(32),
        pos.2.div_euclid(32),
    )
}

fn broadcast_decors(state: &ServerState, chunk: (i32, i32, i32), entries: &[(i32, i32)]) {
    let frame: std::sync::Arc<[u8]> = crate::packets::frame(
        &crate::packets::set_decors(
            crate::official::to_chunk_index(chunk.0, chunk.1, chunk.2),
            entries,
        ),
        state.config.compress_packets(),
    )
    .into();
    let center = crate::world::Position {
        x: chunk.0 as f64 * 32.0 + 16.0,
        y: chunk.1 as f64 * 32.0 + 16.0,
        z: chunk.2 as f64 * 32.0 + 16.0,
        yaw: 0.0,
        pitch: 0.0,
    };
    state.world.broadcast_around(center, 160.0, frame, None);
}

fn block_decor_removable(assets: &AssetRegistry, id: i32) -> bool {
    decor_behavior_for_id(assets, id).is_some_and(|decor| decor.removable)
}

fn existing_block_decor(
    state: &ServerState,
    pos: (i32, i32, i32),
    face: i32,
) -> Option<i32> {
    let chunk = decor_chunk(pos);
    let index3d = decor_index3d(pos);
    state
        .world
        .decor_entries(chunk)
        .into_iter()
        .find(|(key, _)| {
            decor_index3d_from_key(*key) == index3d && decor_face_from_key(*key) == face
        })
        .map(|(_, id)| id)
}

fn set_block_decor(
    state: &ServerState,
    pos: (i32, i32, i32),
    face: i32,
    decor_id: i32,
) {
    let chunk = decor_chunk(pos);
    let index3d = decor_index3d(pos);
    let key = decor_key(index3d, face);
    let mut entries = state.world.decor_entries(chunk);
    entries.retain(|(candidate, _)| *candidate != key);
    if decor_id > 0 {
        entries.push((key, decor_id));
    }
    state.world.set_decor_entries(chunk, entries.clone());
    broadcast_decors(state, chunk, &entries);
}

fn clear_microblock_decor(
    state: &ServerState,
    pos: (i32, i32, i32),
    face: i32,
    drop_item: bool,
) {
    let Some(mut micro) = state.world.microblock_at(pos) else {
        return;
    };
    let slot = microblock_decor_slot(face, micro.rotation);
    let Some(ids) = micro.decor_ids.as_mut() else {
        return;
    };
    if slot >= ids.len() {
        return;
    }
    let old = ids[slot];
    if old == 0 {
        return;
    }
    ids[slot] = 0;
    if drop_item {
        decor_drop(state, pos, face, old);
    }
    state.world.set_microblock(pos, micro.clone());
    let classname = state
        .assets
        .as_deref()
        .and_then(|assets| assets.block(effective_block_id(state, pos)))
        .and_then(|block| block.entity_class.clone())
        .unwrap_or_else(|| "MicroBlock".to_string());
    let entity = crate::microblock::block_entity(pos, &classname, &micro);
    let frame: std::sync::Arc<[u8]> = crate::packets::frame(
        &crate::packets::block_entities(vec![entity]),
        state.config.compress_packets(),
    )
    .into();
    state.world.broadcast_around(
        crate::world::Position {
            x: pos.0 as f64 + 0.5,
            y: pos.1 as f64 + 0.5,
            z: pos.2 as f64 + 0.5,
            yaw: 0.0,
            pitch: 0.0,
        },
        64.0,
        frame,
        None,
    );
}

/// Remove every decor attached to `pos` (regular and microblock). Returns the
/// ids that were removed. Chunk decors drop their item, like
/// `WorldChunk.BreakAllDecorFast`; microblock decor is part of the block
/// entity and vanilla loses it with the shape.
pub fn break_all_decors(state: &ServerState, pos: (i32, i32, i32)) -> Vec<i32> {
    let chunk = decor_chunk(pos);
    let index3d = decor_index3d(pos);
    let entries = state.world.decor_entries(chunk);
    let mut remaining = Vec::with_capacity(entries.len());
    let mut removed = Vec::new();
    for (key, id) in entries {
        if decor_index3d_from_key(key) == index3d {
            removed.push((decor_face_from_key(key), id));
        } else {
            remaining.push((key, id));
        }
    }
    for (face, id) in &removed {
        decor_drop(state, pos, *face, *id);
    }
    if !removed.is_empty() {
        state.world.set_decor_entries(chunk, remaining.clone());
        broadcast_decors(state, chunk, &remaining);
    }
    if state.world.microblock_at(pos).is_some() {
        for face in 0..6 {
            clear_microblock_decor(state, pos, face, false);
        }
    }
    removed.into_iter().map(|(_, id)| id).collect()
}

/// Remove the decor on one face (packet mode 2 and the knife interaction).
pub fn break_decor_face(state: &ServerState, pos: (i32, i32, i32), face: i32) -> Vec<i32> {
    if state.world.microblock_at(pos).is_some() {
        let old = state
            .world
            .microblock_at(pos)
            .and_then(|micro| {
                micro.decor_ids.as_ref().and_then(|ids| {
                    ids.get(microblock_decor_slot(face, micro.rotation))
                        .copied()
                })
            })
            .unwrap_or(0);
        clear_microblock_decor(state, pos, face, true);
        return if old > 0 { vec![old] } else { Vec::new() };
    }
    let chunk = decor_chunk(pos);
    let index3d = decor_index3d(pos);
    let entries = state.world.decor_entries(chunk);
    let mut remaining = Vec::with_capacity(entries.len());
    let mut removed = Vec::new();
    for (key, id) in entries {
        if decor_index3d_from_key(key) == index3d && decor_face_from_key(key) == face {
            removed.push((key, id));
        } else {
            remaining.push((key, id));
        }
    }
    for (key, id) in &removed {
        decor_drop(state, pos, decor_face_from_key(*key), *id);
    }
    if !removed.is_empty() {
        state.world.set_decor_entries(chunk, remaining.clone());
        broadcast_decors(state, chunk, &remaining);
    }
    removed.into_iter().map(|(_, id)| id).collect()
}

/// Result of a decor placement attempt in the block-place packet.
pub enum DecorPlaceResult {
    NotDecor,
    Placed,
    Failed(&'static str),
}

/// `BlockBehaviorDecor.TryPlaceBlock`. `pos` is the position from the block
/// place packet (the targeted block, not the attached cell).
#[allow(clippy::too_many_arguments)]
pub fn try_place_decor(
    state: &ServerState,
    pos: (i32, i32, i32),
    face: i32,
    did_offset: bool,
    yaw: f32,
    hit: Option<(f64, f64, f64)>,
    held_id: i32,
    survival: bool,
) -> DecorPlaceResult {
    let Some(assets) = state.assets.as_deref() else {
        return DecorPlaceResult::NotDecor;
    };
    let Some(behavior) = decor_behavior_for_id(assets, held_id) else {
        return DecorPlaceResult::NotDecor;
    };
    let face = face.clamp(0, 5);
    if !behavior.sides.contains(&face) {
        return DecorPlaceResult::Failed("cannotplacedecorhere");
    }
    let target = if did_offset {
        // `blockSel.Position.AddCopy(blockSel.Face.Opposite)`.
        let (ox, oy, oz) = match face {
            0 => (0, 0, 1),
            1 => (-1, 0, 0),
            2 => (0, 0, -1),
            3 => (1, 0, 0),
            4 => (0, -1, 0),
            _ => (0, 1, 0),
        };
        (pos.0 + ox, pos.1 + oy, pos.2 + oz)
    } else {
        pos
    };
    let Some(decor_id) = decor_variant_id(assets, held_id, face, yaw, &behavior) else {
        return DecorPlaceResult::Failed("decorvariantnotfound");
    };
    let attaching_id = effective_block_id(state, target);
    if attaching_id <= 0 {
        return DecorPlaceResult::Failed("decorrequiressolid");
    }
    if let Some(mut micro) = state.world.microblock_at(target) {
        let accepts = assets
            .block(decor_id)
            .and_then(|block| block.attributes.as_deref())
            .and_then(|attributes| serde_json::from_str::<serde_json::Value>(attributes).ok())
            .and_then(|value| {
                value
                    .get("chiselBlockAttachable")
                    .and_then(serde_json::Value::as_bool)
            })
            .unwrap_or(true);
        if !accepts {
            return DecorPlaceResult::Failed("decorrequiressolid");
        }
        let slot = microblock_decor_slot(face, micro.rotation);
        if let Some(ids) = micro.decor_ids.as_mut() {
            if let Some(old) = ids.get(slot).copied().filter(|id| *id > 0) {
                if survival {
                    decor_drop(state, target, face, old);
                }
            }
        }
        let ids = micro.decor_ids.get_or_insert_with(|| vec![0; 6]);
        ids.resize(6, 0);
        ids[slot] = decor_id;
        state.world.set_microblock(target, micro.clone());
        let classname = assets
            .block(attaching_id)
            .and_then(|block| block.entity_class.clone())
            .unwrap_or_else(|| "MicroBlock".to_string());
        let entity = crate::microblock::block_entity(target, &classname, &micro);
        let frame: std::sync::Arc<[u8]> = crate::packets::frame(
            &crate::packets::block_entities(vec![entity]),
            state.config.compress_packets(),
        )
        .into();
        state.world.broadcast_around(
            crate::world::Position {
                x: target.0 as f64 + 0.5,
                y: target.1 as f64 + 0.5,
                z: target.2 as f64 + 0.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            64.0,
            frame,
            None,
        );
        return DecorPlaceResult::Placed;
    }

    let attaching = assets.block(attaching_id);
    let attaching_code = attaching
        .and_then(|block| block.code.as_deref())
        .unwrap_or_default();
    if attaching_code.starts_with("snow") || attaching_code.contains("ice") {
        return DecorPlaceResult::Failed("decorrequiressolid");
    }
    let allow_overlays = attaching
        .and_then(|block| block.attributes.as_deref())
        .and_then(|attributes| serde_json::from_str::<serde_json::Value>(attributes).ok())
        .and_then(|value| {
            value
                .get("allowOverlays")
                .and_then(serde_json::Value::as_bool)
        });
    let supported = if allow_overlays == Some(true) {
        true
    } else if allow_overlays == Some(false) {
        false
    } else if behavior.can_attach_to_anything {
        true
    } else {
        crate::worldsim::side_solid(assets, attaching_id, face as usize)
    };
    if !supported {
        return DecorPlaceResult::Failed("decorrequiressolid");
    }
    let _ = hit;
    let old = existing_block_decor(state, target, face);
    if survival {
        if let Some(old) = old.filter(|id| block_decor_removable(assets, *id)) {
            decor_drop(state, target, face, old);
        }
    }
    set_block_decor(state, target, face, decor_id);
    DecorPlaceResult::Placed
}
