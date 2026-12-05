//! Minimal server-side player collision.
//!
//! The official client is authoritative for its own movement, but the server
//! still resolves terrain penetration so a client cannot walk through blocks.
//! Flat worlds, official `.vcdbs` saves and saved block edits all provide a
//! block description. Replay worlds keep their captured chunk bytes opaque, so
//! collision is disabled there.
//!
//! The algorithm is a small axis-separated sweep: the requested movement is
//! split into short steps, X/Z/Y are applied independently, and a step that
//! would put the player AABB inside a solid block is discarded (which gives
//! sliding along walls for free).

use std::sync::Arc;

use vs_assets::AssetRegistry;

use crate::config::Config;
use crate::official::OfficialWorld;
use crate::world::{Position, World};

/// Player collision box from `assets/game/entities/humanoid/player.json`.
const PLAYER_HALF_WIDTH: f64 = 0.3;
const PLAYER_HEIGHT: f64 = 1.85;
/// Keep motions below this before considering a step blocked, to avoid
/// floating-point jitter against a face.
const EPSILON: f64 = 1e-5;
const MAX_SUBSTEP: f64 = 0.05;
const MAX_STEPS: usize = 64;
/// A single client position packet should move less than this. Larger jumps
/// mean the server lost position packets (client paused, UDP gap, reconnect)
/// and sweeping the old->new segment would leave the player stuck on terrain
/// that the client already walked around.
const RESYNC_DISTANCE: f64 = 8.0;

#[derive(Clone, Copy)]
pub struct CollisionBox {
    pub x1: f64,
    pub y1: f64,
    pub z1: f64,
    pub x2: f64,
    pub y2: f64,
    pub z2: f64,
}

/// Rotate an axis-aligned box in 90 degree steps around the block center.
fn rotate_box(mut cube: CollisionBox, degrees: i32) -> CollisionBox {
    let mut degrees = ((degrees % 360) + 360) % 360;
    while degrees >= 90 {
        let (x1, z1, x2, z2) = (cube.x1, cube.z1, cube.x2, cube.z2);
        cube.x1 = z1;
        cube.x2 = z2;
        cube.z1 = 1.0 - x2;
        cube.z2 = 1.0 - x1;
        degrees -= 90;
    }
    cube
}

pub struct Collision<'a> {
    world: &'a World,
    assets: Option<&'a AssetRegistry>,
    official: Option<Arc<OfficialWorld>>,
    flat: bool,
    replay: bool,
    ground_y: i32,
    ground_block: i32,
}

impl<'a> Collision<'a> {
    pub fn new(
        world: &'a World,
        assets: Option<&'a AssetRegistry>,
        config: &Config,
        ground_block: i32,
    ) -> Self {
        Self::from_parts(
            world,
            assets,
            config.flat_world,
            config.replay_world,
            config.ground_y,
            ground_block,
        )
    }

    pub fn from_parts(
        world: &'a World,
        assets: Option<&'a AssetRegistry>,
        flat: bool,
        replay: bool,
        ground_y: i32,
        ground_block: i32,
    ) -> Self {
        Self {
            world,
            assets,
            official: world.official(),
            flat,
            replay,
            ground_y,
            ground_block,
        }
    }

    fn block_at(&self, x: i32, y: i32, z: i32) -> i32 {
        let explicit = self.world.edited_block((x, y, z));
        if let Some(id) = explicit {
            if id != 0 {
                return id;
            }
            // Stale air above a legacy lower half is still a door top.
            if y > 0 {
                if let (Some(assets), Some(lower)) =
                    (self.assets, self.world.edited_block((x, y - 1, z)))
                {
                    if let Some(upper) = crate::blocks::door_upper_id(assets, lower) {
                        return upper;
                    }
                }
            }
            return 0;
        }
        // `World::official_block` also falls back to native worldgen columns
        // that have not been written to the vanilla save yet. Using only the
        // `OfficialWorld` cache here makes newly generated terrain empty for
        // server-simulated entities, so dropped items fall through the ground.
        if let Some(id) = self.world.official_block((x, y, z)) {
            return id;
        }
        if self.flat && y < self.ground_y {
            return self.ground_block;
        }
        0
    }

    /// True when this collision view has no terrain description (replay
    /// worlds), so callers must not treat empty space as authoritative.
    pub fn is_blind(&self) -> bool {
        self.replay
            || (!self.flat
                && self.official.is_none()
                && self.world.block_count() == 0
                && !self.world.has_generated_columns())
    }

    /// `ChunkData.GetBlockId(index, layer)` for the solid layer
    /// (`BlockLayersAccess.Solid`).
    pub fn solid_layer(&self, x: i32, y: i32, z: i32) -> i32 {
        if let Some(id) = self.world.edited_block((x, y, z)) {
            if id != 0 {
                return id;
            }
            if y > 0 {
                if let (Some(assets), Some(lower)) =
                    (self.assets, self.world.edited_block((x, y - 1, z)))
                {
                    if let Some(upper) = crate::blocks::door_upper_id(assets, lower) {
                        return upper;
                    }
                }
            }
            return 0;
        }
        if let Some(id) = self.world.official_solid_block((x, y, z)) {
            return id;
        }
        if self.flat && y < self.ground_y {
            return self.ground_block;
        }
        0
    }

    /// `ChunkData.GetBlockId(index, layer)` for the fluid layer
    /// (`BlockLayersAccess.Fluid`).
    pub fn fluid_layer(&self, x: i32, y: i32, z: i32) -> i32 {
        if let Some(id) = self.world.liquid_edit((x, y, z)) {
            return id;
        }
        self.world.official_fluid_block((x, y, z)).unwrap_or(0)
    }

    /// `Block.GetCollisionBoxes(blockAccessor, pos)` including block-entity
    /// driven shapes (doors, trapdoors, microblocks, covers, anvil parts).
    pub fn block_boxes(&self, x: i32, y: i32, z: i32, block_id: i32) -> Vec<CollisionBox> {
        if block_id <= 0 {
            return Vec::new();
        }
        self.boxes_at(x, y, z, block_id)
    }

    /// No `BlockBehaviorCoverable` wall at this position.
    pub fn cover_free(&self, x: i32, y: i32, z: i32) -> bool {
        self.world.cover_at((x, y, z)).is_none()
    }

    /// `GetRainMapHeightAt`; 0 when unknown.
    pub fn rain_height(&self, x: i32, z: i32) -> i32 {
        self.world.rain_height_at(x, z).unwrap_or(0)
    }

    fn static_boxes(&self, block_id: i32) -> Vec<CollisionBox> {
        if block_id <= 0 {
            return Vec::new();
        }
        let Some(block) = self.assets.and_then(|assets| assets.block(block_id)) else {
            // Unknown block: assume a full cube rather than letting players
            // walk through a solid block.
            return vec![CollisionBox {
                x1: 0.0,
                y1: 0.0,
                z1: 0.0,
                x2: 1.0,
                y2: 1.0,
                z2: 1.0,
            }];
        };
        block
            .collision_boxes
            .iter()
            .filter_map(|cube| {
                let scale = |value: Option<i32>| value.unwrap_or(0) as f64 / 10_000.0;
                let x1 = scale(cube.minx);
                let y1 = scale(cube.miny);
                let z1 = scale(cube.minz);
                let x2 = scale(cube.maxx);
                let y2 = scale(cube.maxy);
                let z2 = scale(cube.maxz);
                (x2 > x1 && y2 > y1 && z2 > z1).then_some(CollisionBox {
                    x1,
                    y1,
                    z1,
                    x2,
                    y2,
                    z2,
                })
            })
            .collect()
    }

    /// Dynamic collision for newer block-entity doors and their multiblock
    /// filler cells.
    fn door_boxes(&self, x: i32, y: i32, z: i32, block_id: i32) -> Option<Vec<CollisionBox>> {
        let assets = self.assets?;
        let (base, base_id) = if crate::blocks::is_generic_door(assets, block_id) {
            ((x, y, z), block_id)
        } else if crate::blocks::is_multiblock_filler(assets, block_id) {
            let delta = crate::blocks::filler_delta(assets, block_id)?;
            let base = (x - delta.0, y - delta.1, z - delta.2);
            let base_id = self.world.edited_block(base)?;
            if !crate::blocks::is_generic_door(assets, base_id) {
                return None;
            }
            (base, base_id)
        } else {
            return None;
        };

        let (width, height) = crate::blocks::door_dimensions(assets, base_id);
        let door = self
            .world
            .door_state(base)
            .unwrap_or_else(|| crate::world::DoorState::new(base, 0, width, height));

        if base != (x, y, z) {
            let offset_inv = (base.0 - x, base.1 - y, base.2 - z);
            let same_column = |a: (i32, i32, i32), b: (i32, i32, i32)| a.0 == b.0 && a.2 == b.2;
            let right_back =
                crate::blocks::adjacent_offset(-1, -1, 0, door.rot, door.invert_handles);
            if same_column(offset_inv, right_back) {
                return Some(Vec::new());
            }
            let skip = if door.opened {
                crate::blocks::adjacent_offset(-1, 0, 0, door.rot, door.invert_handles)
            } else {
                crate::blocks::adjacent_offset(0, -1, 0, door.rot, door.invert_handles)
            };
            if same_column(offset_inv, skip) {
                return Some(Vec::new());
            }
        }

        let mut boxes = self.static_boxes(base_id);
        for cube in &mut boxes {
            *cube = rotate_box(*cube, door.rot);
            if door.opened {
                *cube = rotate_box(*cube, if door.invert_handles { 90 } else { -90 });
            }
        }
        Some(boxes)
    }

    fn trapdoor_boxes(
        &self,
        x: i32,
        y: i32,
        z: i32,
        block_id: i32,
    ) -> Option<Vec<CollisionBox>> {
        let assets = self.assets?;
        if !crate::blocks::is_trapdoor_block(assets, block_id) {
            return None;
        }
        let state = self
            .world
            .trapdoor_state((x, y, z))
            .unwrap_or_else(|| crate::world::TrapdoorState::new((x, y, z), 4, 0, false));
        let thickness = 0.1875;
        let cube = if state.opened {
            match state.attached_face {
                0 | 1 | 2 | 3 => CollisionBox {
                    x1: 0.0,
                    y1: 0.0,
                    z1: 0.0,
                    x2: 1.0,
                    y2: thickness,
                    z2: 1.0,
                },
                _ => match state.rot_deg.rem_euclid(360) {
                    0 => CollisionBox {
                        x1: 0.0,
                        y1: 0.0,
                        z1: 0.0,
                        x2: 1.0,
                        y2: 1.0,
                        z2: thickness,
                    },
                    90 => CollisionBox {
                        x1: 1.0 - thickness,
                        y1: 0.0,
                        z1: 0.0,
                        x2: 1.0,
                        y2: 1.0,
                        z2: 1.0,
                    },
                    180 => CollisionBox {
                        x1: 0.0,
                        y1: 0.0,
                        z1: 1.0 - thickness,
                        x2: 1.0,
                        y2: 1.0,
                        z2: 1.0,
                    },
                    _ => CollisionBox {
                        x1: 0.0,
                        y1: 0.0,
                        z1: 0.0,
                        x2: thickness,
                        y2: 1.0,
                        z2: 1.0,
                    },
                },
            }
        } else {
            match state.attached_face {
                0 => CollisionBox {
                    x1: 0.0,
                    y1: 0.0,
                    z1: 0.0,
                    x2: 1.0,
                    y2: 1.0,
                    z2: thickness,
                },
                1 => CollisionBox {
                    x1: 1.0 - thickness,
                    y1: 0.0,
                    z1: 0.0,
                    x2: 1.0,
                    y2: 1.0,
                    z2: 1.0,
                },
                2 => CollisionBox {
                    x1: 0.0,
                    y1: 0.0,
                    z1: 1.0 - thickness,
                    x2: 1.0,
                    y2: 1.0,
                    z2: 1.0,
                },
                3 => CollisionBox {
                    x1: 0.0,
                    y1: 0.0,
                    z1: 0.0,
                    x2: thickness,
                    y2: 1.0,
                    z2: 1.0,
                },
                5 => CollisionBox {
                    x1: 0.0,
                    y1: 1.0 - thickness,
                    z1: 0.0,
                    x2: 1.0,
                    y2: 1.0,
                    z2: 1.0,
                },
                _ => CollisionBox {
                    x1: 0.0,
                    y1: 0.0,
                    z1: 0.0,
                    x2: 1.0,
                    y2: thickness,
                    z2: 1.0,
                },
            }
        };
        Some(vec![cube])
    }

    /// `BlockAnvilPart.GetCollisionBoxes`: until the top half is inserted only
    /// the first (base) box is active.
    fn anvil_part_boxes(
        &self,
        x: i32,
        y: i32,
        z: i32,
        block_id: i32,
    ) -> Option<Vec<CollisionBox>> {
        let block = self.assets?.block(block_id)?;
        if block.blockclass.as_deref() != Some("BlockAnvilPart")
            || self.world.anvil_part_has_top((x, y, z))
        {
            return None;
        }
        let cube = block.collision_boxes.first()?;
        let scale = |value: Option<i32>| value.unwrap_or(0) as f64 / 10_000.0;
        let x1 = scale(cube.minx);
        let y1 = scale(cube.miny);
        let z1 = scale(cube.minz);
        let x2 = scale(cube.maxx);
        let y2 = scale(cube.maxy);
        let z2 = scale(cube.maxz);
        if x2 <= x1 || y2 <= y1 || z2 <= z1 {
            return None;
        }
        Some(vec![CollisionBox {
            x1,
            y1,
            z1,
            x2,
            y2,
            z2,
        }])
    }

    fn boxes_at(&self, x: i32, y: i32, z: i32, block_id: i32) -> Vec<CollisionBox> {
        if self.world.cover_at((x, y, z)).is_some() {
            // BlockBehaviorCoverable.GetCollisionBoxes returns the default
            // full cube while a wall block covers the axle.
            return vec![CollisionBox {
                x1: 0.0,
                y1: 0.0,
                z1: 0.0,
                x2: 1.0,
                y2: 1.0,
                z2: 1.0,
            }];
        }
        if let Some(boxes) = self.anvil_part_boxes(x, y, z, block_id) {
            return boxes;
        }
        if let Some(boxes) = self.trapdoor_boxes(x, y, z, block_id) {
            return boxes;
        }
        if let Some(block) = self.assets.and_then(|assets| assets.block(block_id)) {
            if block.blockclass.as_deref() == Some("BlockCoalPile") {
                return coal_pile_boxes(self.world.coal_pile_layers((x, y, z)));
            }
            if block.blockclass.as_deref() == Some("BlockSupportBeam") {
                if let Some(beams) = self.world.support_beams_at((x, y, z)) {
                    return support_beam_boxes(&beams);
                }
            }
            if matches!(
                block.blockclass.as_deref(),
                Some("BlockMicroBlock" | "BlockChisel")
            ) {
                if let Some(state) = self.world.microblock_at((x, y, z)) {
                    let boxes = state.collision_boxes();
                    if !boxes.is_empty() {
                        return boxes;
                    }
                }
            }
        }
        self.door_boxes(x, y, z, block_id)
            .unwrap_or_else(|| self.static_boxes(block_id))
    }

    fn collides(&self, x: f64, y: f64, z: f64) -> bool {
        self.collides_box(x, y, z, PLAYER_HALF_WIDTH, 0.0, PLAYER_HEIGHT)
    }

    /// AABB collision test with configurable half width and vertical offsets.
    ///
    /// `y` is the entity position; the box spans `y + min_y_offset` through
    /// `y + max_y_offset`. Players use `0..1.85`, ground items use
    /// `-0.14..0.14`.
    pub fn collides_box(
        &self,
        x: f64,
        y: f64,
        z: f64,
        half_width: f64,
        min_y_offset: f64,
        max_y_offset: f64,
    ) -> bool {
        let min_x = (x - half_width).floor() as i32;
        let max_x = (x + half_width).floor() as i32;
        let min_y = (y + min_y_offset).floor() as i32;
        let max_y = (y + max_y_offset).floor() as i32;
        let min_z = (z - half_width).floor() as i32;
        let max_z = (z + half_width).floor() as i32;
        for bx in min_x..=max_x {
            for by in min_y..=max_y {
                for bz in min_z..=max_z {
                    let block_id = self.block_at(bx, by, bz);
                    if block_id <= 0 {
                        continue;
                    }
                    for b in self.boxes_at(bx, by, bz, block_id) {
                        let ix1 = bx as f64 + b.x1;
                        let iy1 = by as f64 + b.y1;
                        let iz1 = bz as f64 + b.z1;
                        let ix2 = bx as f64 + b.x2;
                        let iy2 = by as f64 + b.y2;
                        let iz2 = bz as f64 + b.z2;
                        if x - half_width < ix2 - EPSILON
                            && x + half_width > ix1 + EPSILON
                            && y + min_y_offset < iy2 - EPSILON
                            && y + max_y_offset > iy1 + EPSILON
                            && z - half_width < iz2 - EPSILON
                            && z + half_width > iz1 + EPSILON
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// True when the point is inside a solid collision box.
    pub fn solid_at_point(&self, x: f64, y: f64, z: f64) -> bool {
        self.collides_box(x, y, z, 0.0, 0.0, 0.0)
    }

    /// True when an entity AABB is resting on a solid box within 2 cm.
    pub fn supported(
        &self,
        x: f64,
        y: f64,
        z: f64,
        half_width: f64,
        min_y_offset: f64,
        max_y_offset: f64,
    ) -> bool {
        let probe = y - 0.02;
        self.collides_box(x, probe, z, half_width, min_y_offset, max_y_offset)
    }

    /// Resolve a movement for an AABB with configurable dimensions.
    pub fn resolve_box(
        &self,
        old: Position,
        desired: Position,
        half_width: f64,
        min_y_offset: f64,
        max_y_offset: f64,
    ) -> (Position, bool) {
        if self.replay
            || (!self.flat
                && self.official.is_none()
                && self.world.block_count() == 0
                && !self.world.has_generated_columns())
        {
            // No usable terrain description in replay mode. Native worldgen
            // columns count as terrain even before the first block edit.
            return (desired, false);
        }
        let mut position = old;
        // Rotation is client-authoritative and independent of collision. Keep
        // it even when the client is standing still or the move is accepted
        // exactly; otherwise looking around while stationary is discarded and
        // the server keeps echoing the spawn rotation.
        position.yaw = desired.yaw;
        position.pitch = desired.pitch;
        // If the previous accepted position is already inside geometry (for
        // example after a server restart or a block is placed in the entity),
        // lift it out rather than rejecting every subsequent move.
        if self.collides_box(
            position.x,
            position.y,
            position.z,
            half_width,
            min_y_offset,
            max_y_offset,
        ) {
            for _ in 0..80 {
                position.y += 0.05;
                if !self.collides_box(
                    position.x,
                    position.y,
                    position.z,
                    half_width,
                    min_y_offset,
                    max_y_offset,
                ) {
                    break;
                }
            }
        }

        let dx = desired.x - old.x;
        let dy = desired.y - old.y;
        let dz = desired.z - old.z;

        // If the client reports a jump far larger than one tick of movement,
        // do not sweep from the old position: the client already moved while
        // the server was not receiving positions. Accept the absolute
        // position after checking that it is not inside solid terrain.
        if dx * dx + dy * dy + dz * dz > RESYNC_DISTANCE * RESYNC_DISTANCE {
            let mut position = desired;
            let mut free = !self.collides_box(
                position.x,
                position.y,
                position.z,
                half_width,
                min_y_offset,
                max_y_offset,
            );
            if !free {
                for _ in 0..80 {
                    position.y += 0.05;
                    if !self.collides_box(
                        position.x,
                        position.y,
                        position.z,
                        half_width,
                        min_y_offset,
                        max_y_offset,
                    ) {
                        free = true;
                        break;
                    }
                }
            }
            if free {
                position.yaw = desired.yaw;
                position.pitch = desired.pitch;
                return (position, true);
            }
            return (position, true);
        }

        let steps = ((dx.abs().max(dy.abs()).max(dz.abs()) / MAX_SUBSTEP).ceil() as usize)
            .clamp(1, MAX_STEPS);
        let step_x = dx / steps as f64;
        let step_y = dy / steps as f64;
        let step_z = dz / steps as f64;

        for _ in 0..steps {
            if step_x != 0.0 {
                let next = position.x + step_x;
                if !self.collides_box(
                    next,
                    position.y,
                    position.z,
                    half_width,
                    min_y_offset,
                    max_y_offset,
                ) {
                    position.x = next;
                }
            }
            if step_z != 0.0 {
                let next = position.z + step_z;
                if !self.collides_box(
                    position.x,
                    position.y,
                    next,
                    half_width,
                    min_y_offset,
                    max_y_offset,
                ) {
                    position.z = next;
                }
            }
            if step_y != 0.0 {
                let next = position.y + step_y;
                if !self.collides_box(
                    position.x,
                    next,
                    position.z,
                    half_width,
                    min_y_offset,
                    max_y_offset,
                ) {
                    position.y = next;
                }
            }
        }

        let corrected = (position.x - desired.x).abs() > EPSILON
            || (position.y - desired.y).abs() > EPSILON
            || (position.z - desired.z).abs() > EPSILON;
        (position, corrected)
    }

    /// Resolve a client-requested move against the world.
    ///
    /// Returns the accepted position and whether it differs from the request
    /// enough that the client should be corrected.
    pub fn resolve(&self, old: Position, desired: Position) -> (Position, bool) {
        self.resolve_box(old, desired, PLAYER_HALF_WIDTH, 0.0, PLAYER_HEIGHT)
    }
}

/// Choose a solid full-cube block for generated flat terrain.
pub fn surface_block(assets: Option<&AssetRegistry>) -> i32 {
    assets
        .and_then(|registry| {
            registry
                .block_by_code("rock-granite")
                .or_else(|| registry.block_by_code("soil-medium-normal"))
        })
        .and_then(|block| block.block_id)
        .unwrap_or(1)
}

/// Convenience wrapper used by the session position handlers.
pub fn resolve_player_position(
    world: &World,
    assets: Option<&AssetRegistry>,
    config: &Config,
    old: Position,
    desired: Position,
) -> (Position, bool) {
    Collision::new(world, assets, config, surface_block(assets)).resolve(old, desired)
}

/// Lift a saved player position out of terrain. Official saves store the last
/// logout position, which can be inside a block after world edits or a crash.
/// `BlockCoalPile.GetCollisionBoxes`: one slab `layers / 8` tall (at most a
/// full block), none for an empty pile.
pub fn coal_pile_boxes(layers: i32) -> Vec<CollisionBox> {
    if layers <= 0 {
        return Vec::new();
    }
    vec![CollisionBox {
        x1: 0.0,
        y1: 0.0,
        z1: 0.0,
        x2: 1.0,
        y2: f64::from(layers.min(8)) * 0.125,
        z2: 1.0,
    }]
}

pub fn lift_player_position(
    world: &World,
    assets: Option<&AssetRegistry>,
    config: &Config,
    mut position: Position,
) -> Position {
    let collision = Collision::new(world, assets, config, surface_block(assets));
    if collision.collides(position.x, position.y, position.z) {
        for _ in 0..80 {
            position.y += 0.05;
            if !collision.collides(position.x, position.y, position.z) {
                break;
            }
        }
    }
    position
}

/// Spawn height adjustment: place the player on top of the first free space at
/// the configured spawn column. Flat worlds start from `ground_y`; official
/// saves start from the saved spawn elevation.
pub fn spawn_position(
    world: &World,
    assets: Option<&AssetRegistry>,
    config: &Config,
    x: f64,
    z: f64,
) -> Position {
    let start_y = if config.flat_world {
        config.ground_y
    } else {
        config.spawn_y
    } as f64;
    let mut y = start_y;
    let collision = Collision::new(world, assets, config, surface_block(assets));
    while collision.collides(x, y, z) && y < start_y + 64.0 {
        y += 0.05;
    }
    Position {
        x,
        y,
        z,
        yaw: 0.0,
        pitch: std::f32::consts::PI,
    }
}

/// The official client clamps the first-person camera pitch to
/// `[1.5857964, 4.697389]` radians, with `PI` horizontal. Saved and default
/// positions written before this was understood store `0.0`, which is outside
/// that range: the client pins the camera at the top limit and the position
/// interpolator keeps pulling it back there.
pub fn normalize_player_pitch(position: &mut Position) {
    const MIN_PITCH: f32 = 1.5857964;
    const MAX_PITCH: f32 = 4.697389;
    if !position.pitch.is_finite()
        || position.pitch < MIN_PITCH
        || position.pitch > MAX_PITCH
    {
        position.pitch = std::f32::consts::PI;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn rotation_survives_an_unchanged_position() {
        let dir = std::env::temp_dir().join(format!("vs-rotation-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let world = World::load(&dir, false);
        let old = Position {
            x: 0.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let desired = Position {
            yaw: 1.0,
            pitch: 3.0,
            ..old
        };
        let (resolved, corrected) = resolve_player_position(&world, None, &config, old, desired);
        assert!(!corrected);
        assert_eq!(resolved.yaw, 1.0);
        assert_eq!(resolved.pitch, 3.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn flat_ground_blocks_downward_motion() {
        let dir = std::env::temp_dir().join(format!("vs-collision-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let world = World::load(&dir, false);
        let old = Position {
            x: 0.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let desired = Position { y: 98.5, ..old };
        let (resolved, corrected) = resolve_player_position(&world, None, &config, old, desired);
        assert!(corrected);
        assert!(resolved.y >= 100.0 - 1e-6);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// `BEBehaviorSupportBeam.GetCollisionBoxes`: a 1/3-block cube centred on
/// each beam's start point, with axes outside the block clamped to straddle
/// the nearest face.
fn support_beam_boxes(beams: &[crate::support_beams::PlacedBeam]) -> Vec<CollisionBox> {
    let size = 1.0f32 / 6.0;
    beams
        .iter()
        .map(|beam| {
            let mut c = [
                beam.start[0] - size,
                beam.start[1] - size,
                beam.start[2] - size,
                beam.start[0] + size,
                beam.start[1] + size,
                beam.start[2] + size,
            ];
            for axis in 0..3 {
                if c[axis] < 0.0 {
                    c[axis] = -size;
                    c[axis + 3] = size;
                }
                if c[axis] > 1.0 {
                    c[axis] = 1.0 - size;
                    c[axis + 3] = 1.0 + size;
                }
            }
            CollisionBox {
                x1: f64::from(c[0]),
                y1: f64::from(c[1]),
                z1: f64::from(c[2]),
                x2: f64::from(c[3]),
                y2: f64::from(c[4]),
                z2: f64::from(c[5]),
            }
        })
        .collect()
}

#[cfg(test)]
mod shape_tests {
    use super::*;
    use clap::Parser;
    use vs_proto as proto;

    fn registry() -> AssetRegistry {
        AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
            .or_else(|_| AssetRegistry::load(std::path::Path::new("data/serverassets.frame")))
            .unwrap()
    }

    fn temp_world(name: &str) -> (std::path::PathBuf, World) {
        let dir = std::env::temp_dir().join(format!("vs-collision-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let world = World::load(&dir, false);
        (dir, world)
    }

    #[test]
    fn support_beam_boxes_match_vanilla_clamping() {
        let beam = |start: [f32; 3]| crate::support_beams::PlacedBeam {
            start,
            end: start,
            block_id: 0,
            facing: 0,
        };
        let boxes = super::support_beam_boxes(&[beam([0.5, 0.0, 1.0]), beam([1.25, -0.5, 0.5])]);
        let s = 1.0 / 6.0;
        let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
        assert!(close(boxes[0].x1, 0.5 - s) && close(boxes[0].x2, 0.5 + s));
        assert!(close(boxes[0].y1, -s) && close(boxes[0].y2, s));
        assert!(close(boxes[0].z1, 1.0 - s) && close(boxes[0].z2, 1.0 + s));
        assert!(close(boxes[1].x1, 1.0 - s) && close(boxes[1].x2, 1.0 + s));
        assert!(close(boxes[1].y1, -s) && close(boxes[1].y2, s));
    }

    #[test]
    fn microblock_collision_uses_its_cuboids() {
        let registry = registry();
        let config = Config::parse_from(["vs-server"]);
        let (dir, world) = temp_world("microblock-cuboid");
        let chisel = registry
            .block_by_code("chiseledblock")
            .and_then(|block| block.block_id)
            .expect("chiseled block");
        world.set_block((0, 100, 0), chisel);
        let mut micro = crate::microblock::MicroblockState::full_cube(chisel);
        micro.cuboids = vec![crate::microblock::pack_cuboid(0, 0, 8, 16, 16, 16, 0)];
        world.set_microblock((0, 100, 0), micro);
        let collision = Collision::from_parts(
            &world,
            Some(&registry),
            true,
            false,
            100,
            surface_block(Some(&registry)),
        );
        let boxes = collision.boxes_at(0, 100, 0, chisel);
        assert_eq!(boxes.len(), 1);
        assert!((boxes[0].z1 - 0.5).abs() < 1e-6);
        assert!((boxes[0].z2 - 1.0).abs() < 1e-6);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn axle_cover_uses_a_full_collision_cube() {
        let registry = registry();
        let (dir, world) = temp_world("axle-cover");
        let axle = registry
            .block_by_code("woodenaxle-we")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_block((0, 100, 0), axle);
        let collision = Collision::from_parts(
            &world,
            Some(&registry),
            true,
            false,
            100,
            surface_block(Some(&registry)),
        );
        let bare = collision.boxes_at(0, 100, 0, axle);
        assert!(bare.iter().all(|cube| cube.y2 < 0.9));
        world.set_cover((0, 100, 0), 1);
        let covered = collision.boxes_at(0, 100, 0, axle);
        assert_eq!(covered.len(), 1);
        assert!((covered[0].x2 - 1.0).abs() < 1e-6);
        assert!((covered[0].y2 - 1.0).abs() < 1e-6);
        assert!((covered[0].z2 - 1.0).abs() < 1e-6);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn anvil_part_collision_adds_the_top_box_only_when_fitted() {
        let registry = registry();
        let (dir, world) = temp_world("anvil-part-collision");
        let part = registry
            .block_by_code("anvilpart-base-iron")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_block((0, 100, 0), part);
        let collision = Collision::from_parts(
            &world,
            Some(&registry),
            true,
            false,
            100,
            surface_block(Some(&registry)),
        );
        let empty = collision.boxes_at(0, 100, 0, part);
        assert_eq!(empty.len(), 1);
        assert!((empty[0].y1 - 0.0).abs() < 1e-6);
        assert!((empty[0].y2 - 0.3125).abs() < 1e-6);

        world.set_anvil_part_top((0, 100, 0), true);
        let fitted = collision.boxes_at(0, 100, 0, part);
        assert_eq!(fitted.len(), 2);
        assert!(fitted.iter().any(|cube| (cube.y2 - 0.625).abs() < 1e-6));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn trapdoor_collision_uses_open_state() {
        let registry = registry();
        let (dir, world) = temp_world("trapdoor-state");
        let trapdoor = registry
            .block_by_code("trapdoor-solid-aged-1")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_block((0, 100, 0), trapdoor);
        let collision = Collision::from_parts(
            &world,
            Some(&registry),
            true,
            false,
            100,
            surface_block(Some(&registry)),
        );
        world.set_trapdoor_state(crate::world::TrapdoorState::new((0, 100, 0), 4, 0, false));
        let closed = collision.boxes_at(0, 100, 0, trapdoor);
        assert_eq!(closed.len(), 1);
        assert!((closed[0].y2 - 0.1875).abs() < 1e-6);

        world.set_trapdoor_state(crate::world::TrapdoorState::new((0, 100, 0), 4, 0, true));
        let opened = collision.boxes_at(0, 100, 0, trapdoor);
        assert_eq!(opened.len(), 1);
        assert!((opened[0].z2 - 0.1875).abs() < 1e-6);
        assert!((opened[0].y2 - 1.0).abs() < 1e-6);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn chest_and_partial_blocks_block_horizontal_motion() {
        let registry = registry();
        let config = Config::parse_from(["vs-server"]);
        let (dir, world) = temp_world("chest-side");
        let chest = registry
            .block_by_code("chest-north")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_block((0, 100, 0), chest);
        let collision = Collision::new(
            &world,
            Some(&registry),
            &config,
            surface_block(Some(&registry)),
        );
        let old = Position {
            x: 2.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let desired = Position { x: 0.5, ..old };
        let (resolved, corrected) = collision.resolve(old, desired);
        assert!(corrected);
        assert!(
            resolved.x > 1.2,
            "player passed through a chest side: {resolved:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn large_position_jump_resyncs_instead_of_sticking_at_old_position() {
        let registry = registry();
        let config = Config::parse_from(["vs-server"]);
        let (dir, world) = temp_world("resync-jump");
        let wall = registry
            .block_by_code("rock-granite")
            .and_then(|block| block.block_id)
            .unwrap();
        for z in 3..=8 {
            for y in 100..=102 {
                world.set_block((6, y, z), wall);
            }
        }
        let collision = Collision::new(
            &world,
            Some(&registry),
            &config,
            surface_block(Some(&registry)),
        );
        let old = Position {
            x: 2.5,
            y: 100.0,
            z: 5.5,
            yaw: 0.4,
            pitch: 0.2,
        };
        let desired = Position {
            x: 12.5,
            y: 100.0,
            z: 5.5,
            yaw: 1.2,
            pitch: 0.1,
        };
        let (resolved, corrected) = collision.resolve(old, desired);
        assert!(corrected);
        assert!(
            (resolved.x - desired.x).abs() < 1e-6,
            "large client jump should resync past the wall: {resolved:?}"
        );
        assert!((resolved.yaw - desired.yaw).abs() < 1e-6);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn player_can_stand_on_top_of_a_chest() {
        let registry = registry();
        let config = Config::parse_from(["vs-server"]);
        let (_dir, world) = temp_world("chest-top");
        let chest = registry
            .block_by_code("chest-north")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_block((0, 100, 0), chest);
        let collision = Collision::new(
            &world,
            Some(&registry),
            &config,
            surface_block(Some(&registry)),
        );
        // Chest collision top is 0.8125; feet at 100.8125 are on the surface.
        let old = Position {
            x: 0.5,
            y: 100.8125,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
        };
        let desired = Position { x: 0.6, ..old };
        let (resolved, corrected) = collision.resolve(old, desired);
        assert!(!corrected, "standing on a chest was rejected: {resolved:?}");
    }

    #[test]
    fn ground_items_rest_on_partial_block_tops() {
        let registry = registry();
        let config = Config::parse_from(["vs-server"]);
        let (dir, world) = temp_world("item-slab");
        let slab = registry
            .block_by_code("plankslab-oak-north-free")
            .and_then(|block| block.block_id)
            .unwrap();
        world.set_block((0, 100, 0), slab);
        let assets = std::sync::Arc::new(registry);
        let manager = crate::item_entities::EntityManager::new(
            std::sync::Arc::new(world),
            Some(std::sync::Arc::clone(&assets)),
            &config,
        );
        let stack = proto::ItemStack {
            item_class: Some(1),
            item_id: Some(1),
            stack_size: Some(1),
            attributes: None,
        };
        let item = manager.spawn_item(
            stack,
            Position {
                x: 0.5,
                y: 102.0,
                z: 0.25,
                yaw: 0.0,
                pitch: 0.0,
            },
            (0.0, 0.0, 0.0),
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
        for _ in 0..120 {
            manager.step(0.1);
        }
        let position = manager.item_position(item.entity_id).unwrap();
        assert!(
            (position.y - 101.0).abs() < 0.05,
            "item did not rest with its feet on the slab top: {position:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
