//! Block properties and layered block access used by the AI, physics and
//! spawner ports.
//!
//! Mirrors the `Block` fields vanilla reads at runtime (`CanStep`,
//! `AllowStepWhenStuck`, `Climbable`, `SideSolid`, `LiquidLevel`,
//! `LiquidCode`, `DragMultiplier`, `WalkSpeedMultiplier`, `BlockMaterial`,
//! `GetTraversalCost`) and the `BlockLayersAccess` layer selection of
//! `ChunkData.GetBlockId`.

use std::collections::HashMap;
use std::sync::Arc;

use vs_assets::AssetRegistry;

use crate::collision::Collision;

use super::geom::Cuboidf;

/// `EnumBlockMaterial` indices.
pub mod material {
    pub const AIR: i32 = 0;
    pub const SOIL: i32 = 1;
    pub const GRAVEL: i32 = 2;
    pub const SAND: i32 = 3;
    pub const WOOD: i32 = 4;
    pub const LEAVES: i32 = 5;
    pub const STONE: i32 = 6;
    pub const ORE: i32 = 7;
    pub const WATER: i32 = 8;
    pub const SNOW: i32 = 9;
    pub const ICE: i32 = 10;
    pub const PLANT: i32 = 13;
    pub const LAVA: i32 = 17;
}

/// `BlockLayersAccess` constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// Solid block, or the fluid when the solid layer is air.
    Default,
    Solid,
    Fluid,
    /// Fluid when present, otherwise solid.
    FluidOrSolid,
    /// Fluid when it has any solid side, otherwise solid.
    MostSolid,
}

/// `EnumAICreatureType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CreatureType {
    #[default]
    Default,
    LandCreature,
    Humanoid,
    HeatProofCreature,
    SeaCreature,
}

impl CreatureType {
    pub fn parse(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "landcreature" => Self::LandCreature,
            "humanoid" => Self::Humanoid,
            "heatproofcreature" => Self::HeatProofCreature,
            "seacreature" => Self::SeaCreature,
            _ => Self::Default,
        }
    }
}

/// Which `GetTraversalCost` override a block class uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraversalKind {
    Base,
    /// `BlockWater`, `BlockWaterflowing`, `BlockWaterfall`.
    Water {
        boiling: bool,
    },
    /// `BlockLava`.
    Lava,
    /// `BlockFirepit`, `BlockPitkiln`, `BlockCoalPile`: cost depends on the
    /// block entity burning state.
    Burnable,
    /// `BlockToolMold`, `BlockIngotMold`: cost depends on mold temperature.
    Mold,
}

#[derive(Debug, Clone)]
pub struct BlockProps {
    pub id: i32,
    pub code: String,
    pub class: String,
    pub collision_boxes: Vec<Cuboidf>,
    pub can_step: bool,
    pub allow_step_when_stuck: bool,
    pub climbable: bool,
    pub side_solid: [bool; 6],
    pub liquid_level: i32,
    /// `Block.MaterialDensity` (kg/m3; water 1000).
    pub material_density: i32,
    pub liquid_code: Option<String>,
    pub is_liquid: bool,
    pub drag_multiplier: f32,
    pub walk_speed_multiplier: f32,
    pub humanoid_traversal_cost: f32,
    pub material: i32,
    pub replaceable: i32,
    pub traversal: TraversalKind,
    pub light_absorption: i32,
    pub tags: Vec<i32>,
    /// `Block.PushVector` (`attributes.pushVector`); `None` = still.
    pub push_vector: Option<super::geom::Vec3d>,
    /// `BlockForFluidsLayer.InsideDamage` and its damage type.
    pub inside_damage: f32,
    pub inside_damage_type: String,
    /// `VertexFlags.WindMode`.
    pub wind_mode: i32,
    /// `Block.TopMiddlePos`.
    pub top_middle: super::geom::Vec3d,
    /// Raw `Block.Attributes`.
    pub attributes: Option<std::sync::Arc<serde_json::Value>>,
    /// Collision boxes depend on block-entity state (doors, trapdoors,
    /// microblocks, anvil parts, multiblock fillers).
    pub dynamic_boxes: bool,
}

impl BlockProps {
    #[cfg(test)]
    pub(crate) fn test_default() -> Self {
        Self::air()
    }

    fn air() -> Self {
        Self {
            id: 0,
            code: "air".to_string(),
            class: String::new(),
            collision_boxes: Vec::new(),
            can_step: true,
            allow_step_when_stuck: false,
            climbable: false,
            side_solid: [false; 6],
            liquid_level: 0,
            material_density: 1,
            liquid_code: None,
            is_liquid: false,
            drag_multiplier: 1.0,
            walk_speed_multiplier: 1.0,
            humanoid_traversal_cost: 1.0,
            material: material::AIR,
            replaceable: 9999,
            traversal: TraversalKind::Base,
            light_absorption: 0,
            tags: Vec::new(),
            push_vector: None,
            wind_mode: 0,
            top_middle: super::geom::Vec3d::new(0.5, 1.0, 0.5),
            attributes: None,
            inside_damage: 0.0,
            inside_damage_type: String::new(),
            dynamic_boxes: false,
        }
    }

    fn unknown(id: i32) -> Self {
        Self {
            id,
            code: format!("unknown-{id}"),
            collision_boxes: vec![Cuboidf::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0)],
            side_solid: [true; 6],
            material: material::STONE,
            replaceable: 0,
            light_absorption: 99,
            ..Self::air()
        }
    }

    fn from_proto(
        block: &vs_proto::BlockType,
        parsed: &mut HashMap<String, Option<std::sync::Arc<serde_json::Value>>>,
    ) -> Self {
        // Block variants often carry identical attribute text: parse each
        // distinct text once and share the tree.
        let shared_attributes: Option<std::sync::Arc<serde_json::Value>> =
            block.attributes.as_deref().and_then(|text| {
                if let Some(found) = parsed.get(text) {
                    return found.clone();
                }
                let value = serde_json::from_str(text).ok().map(std::sync::Arc::new);
                parsed.insert(text.to_string(), value.clone());
                value
            });
        let attributes: Option<&serde_json::Value> = shared_attributes.as_deref();
        let attr_bool = |key: &str| {
            attributes
                .as_ref()
                .and_then(|attrs| attrs.get(key))
                .and_then(|v| v.as_bool())
        };
        let attr_f32 = |key: &str| {
            attributes
                .as_ref()
                .and_then(|attrs| attrs.get(key))
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
        };
        let scale = |value: Option<i32>| value.unwrap_or(0) as f32 / 10_000.0;
        let collision_boxes = block
            .collision_boxes
            .iter()
            .map(|cube| {
                Cuboidf::new(
                    scale(cube.minx),
                    scale(cube.miny),
                    scale(cube.minz),
                    scale(cube.maxx),
                    scale(cube.maxy),
                    scale(cube.maxz),
                )
            })
            .collect();
        let mut side_solid = [false; 6];
        // `SmallBoolArray(int[])`: one int per face.
        for (i, flag) in block.side_solid_flags.iter().take(6).enumerate() {
            side_solid[i] = *flag != 0;
        }
        let class = block.blockclass.clone().unwrap_or_default();
        let has_behavior = |name: &str| {
            block.behaviors.iter().any(|b| {
                b.code
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(name))
            })
        };
        let traversal = match class.as_str() {
            "BlockWater" | "BlockWaterflowing" | "BlockWaterfall" => TraversalKind::Water {
                boiling: has_behavior("Steaming"),
            },
            "BlockLava" => TraversalKind::Lava,
            "BlockFirepit" | "BlockPitkiln" | "BlockCoalPile" => TraversalKind::Burnable,
            "BlockToolMold" | "BlockIngotMold" => TraversalKind::Mold,
            _ => TraversalKind::Base,
        };
        let matter_state = block.matter_state.unwrap_or(0);
        let liquid_code = block.liquid_code.clone().filter(|code| !code.is_empty());
        Self {
            id: block.block_id.unwrap_or(0),
            code: block.code.clone().unwrap_or_default(),
            class,
            collision_boxes,
            can_step: attr_bool("canStep").unwrap_or(true),
            allow_step_when_stuck: attr_bool("allowStepWhenStuck") == Some(true),
            climbable: block.climbable.unwrap_or(0) > 0,
            side_solid,
            liquid_level: block.liquid_level.unwrap_or(0),
            material_density: block.material_density.unwrap_or(9999),
            liquid_code,
            is_liquid: matter_state == 1,
            drag_multiplier: block
                .drag_multiplier_float
                .map(|v| v as f32 / 10_000.0)
                .unwrap_or(1.0),
            walk_speed_multiplier: block
                .walk_speed_float
                .map(|v| v as f32 / 10_000.0)
                .unwrap_or(1.0),
            humanoid_traversal_cost: attr_f32("humanoidTraversalCost").unwrap_or(1.0),
            material: block.block_material.unwrap_or(0),
            replaceable: block.replacable.unwrap_or(0),
            traversal,
            light_absorption: block.light_absorption.unwrap_or(0),
            tags: block.tags.clone(),
            push_vector: attributes
                .as_ref()
                .and_then(|a| a.get("pushVector"))
                .and_then(|v| {
                    Some(super::geom::Vec3d::new(
                        v.get("x").and_then(|x| x.as_f64()).unwrap_or(0.0),
                        v.get("y").and_then(|x| x.as_f64()).unwrap_or(0.0),
                        v.get("z").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    ))
                }),
            wind_mode: (block.vertex_flags.unwrap_or(0) >> 25) & 0xF,
            top_middle: {
                let boxes: Vec<&vs_proto::Cube> = if !block.collision_boxes.is_empty() {
                    block.collision_boxes.iter().collect()
                } else {
                    block.selection_boxes.iter().collect()
                };
                match boxes.first() {
                    Some(b) => super::geom::Vec3d::new(
                        ((scale(b.minx) + scale(b.maxx)) / 2.0) as f64,
                        boxes.iter().map(|c| scale(c.maxy)).fold(f32::MIN, f32::max) as f64,
                        ((scale(b.minz) + scale(b.maxz)) / 2.0) as f64,
                    ),
                    None => super::geom::Vec3d::new(0.5, 1.0, 0.5),
                }
            },
            attributes: shared_attributes.clone(),
            inside_damage: attr_f32("insideDamage").unwrap_or(0.0),
            inside_damage_type: attributes
                .as_ref()
                .and_then(|a| a.get("damageType"))
                .and_then(|v| v.as_str())
                .unwrap_or("Fire")
                .to_string(),
            dynamic_boxes: ["Door", "Trapdoor", "Micro", "Chisel", "Anvil", "Multiblock"]
                .iter()
                .any(|needle| block.blockclass.as_deref().unwrap_or("").contains(needle)),
        }
    }

    pub fn side_solid_any(&self) -> bool {
        self.side_solid.iter().any(|s| *s)
    }

    /// `Block.GetTraversalCost(pos, creatureType)` without block-entity
    /// state: burning hearths and hot molds are resolved by the caller via
    /// [`BlockAccess::traversal_cost`].
    fn base_traversal_cost(&self, creature: CreatureType) -> f32 {
        if creature == CreatureType::Humanoid {
            return self.humanoid_traversal_cost;
        }
        (1.0 - self.walk_speed_multiplier) * 2.0
    }
}

/// Immutable per-block-id property table built once from the asset registry.
pub struct BlockTable {
    by_id: Vec<Arc<BlockProps>>,
    by_code: HashMap<String, i32>,
    air: Arc<BlockProps>,
}

impl BlockTable {
    pub fn new(assets: Option<&AssetRegistry>) -> Self {
        let mut by_id: Vec<Arc<BlockProps>> = Vec::new();
        let mut by_code = HashMap::new();
        let air = Arc::new(BlockProps::air());
        let mut parsed_attributes = HashMap::new();
        if let Some(assets) = assets {
            for block in assets.blocks() {
                let Some(id) = block.block_id else { continue };
                if id < 0 {
                    continue;
                }
                let props = BlockProps::from_proto(block, &mut parsed_attributes);
                let idx = id as usize;
                if by_id.len() <= idx {
                    by_id.resize(idx + 1, Arc::clone(&air));
                }
                if let Some(code) = block.code.as_deref() {
                    by_code.insert(code.to_string(), id);
                }
                by_id[idx] = Arc::new(props);
            }
        }
        if by_id.is_empty() {
            by_id.push(Arc::clone(&air));
        }
        Self {
            by_id,
            by_code,
            air,
        }
    }

    /// One table per asset registry, shared by every system that needs it
    /// (mob AI, projectiles). Each table holds per-block properties for the
    /// whole registry (~35 MiB), so building it twice doubled that cost.
    pub fn shared(assets: Option<&AssetRegistry>) -> Arc<Self> {
        use std::sync::{Mutex, Weak};
        static SHARED: Mutex<Option<(usize, Weak<BlockTable>)>> = Mutex::new(None);
        let key = assets.map_or(0, |assets| assets as *const AssetRegistry as usize);
        let mut shared = SHARED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((cached_key, table)) = shared.as_ref() {
            if *cached_key == key {
                if let Some(table) = table.upgrade() {
                    return table;
                }
            }
        }
        let table = Arc::new(Self::new(assets));
        *shared = Some((key, Arc::downgrade(&table)));
        table
    }

    pub fn get(&self, id: i32) -> Arc<BlockProps> {
        if id <= 0 {
            return Arc::clone(&self.air);
        }
        self.by_id
            .get(id as usize)
            .cloned()
            .unwrap_or_else(|| Arc::new(BlockProps::unknown(id)))
    }

    pub fn id_by_code(&self, code: &str) -> Option<i32> {
        self.by_code.get(code).copied()
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }
}

/// Block-entity derived traversal state that `GetTraversalCost` overrides
/// need. Implemented by the server world.
pub trait BlockEntityState {
    fn is_burning(&self, pos: (i32, i32, i32)) -> bool;
    fn mold_temperature(&self, pos: (i32, i32, i32)) -> f32;
}

pub struct NoBlockEntityState;

impl BlockEntityState for NoBlockEntityState {
    fn is_burning(&self, _pos: (i32, i32, i32)) -> bool {
        false
    }
    fn mold_temperature(&self, _pos: (i32, i32, i32)) -> f32 {
        20.0
    }
}

/// `IBlockAccessor` over the server world for one simulation pass.
pub struct BlockAccess<'a> {
    pub collision: &'a Collision<'a>,
    pub table: &'a BlockTable,
    pub be_state: &'a dyn BlockEntityState,
    /// World height (`MapSizeY`). Positions outside `[0, map_height)` are
    /// invalid like `IsValidPos`.
    pub map_height: i32,
    /// Per-access memo of (solid, fluid) ids; a `BlockAccess` lives for one
    /// entity tick or one pathfinding batch (like `ICachingBlockAccessor`).
    layers: std::cell::RefCell<HashMap<(i32, i32, i32), (i32, i32), FxBuild>>,
    boxes: std::cell::RefCell<HashMap<(i32, i32, i32, i32), Boxes, FxBuild>>,
}

/// Shared, cheaply clonable collision box list.
#[derive(Clone, Default)]
pub struct Boxes(Option<std::rc::Rc<[Cuboidf]>>);

impl std::ops::Deref for Boxes {
    type Target = [Cuboidf];
    fn deref(&self) -> &[Cuboidf] {
        self.0.as_deref().unwrap_or(&[])
    }
}

impl IntoIterator for Boxes {
    type Item = Cuboidf;
    type IntoIter = BoxesIter;
    fn into_iter(self) -> BoxesIter {
        BoxesIter(self, 0)
    }
}

pub struct BoxesIter(Boxes, usize);

impl Iterator for BoxesIter {
    type Item = Cuboidf;
    fn next(&mut self) -> Option<Cuboidf> {
        let v = self.0.get(self.1).copied();
        self.1 += 1;
        v
    }
}

/// Fx hash (rustc's) for small integer-tuple keys; SipHash dominates the
/// memo lookups otherwise.
#[derive(Default, Clone, Copy)]
pub struct FxBuild;

pub struct FxHasher(u64);

impl std::hash::BuildHasher for FxBuild {
    type Hasher = FxHasher;
    fn build_hasher(&self) -> FxHasher {
        FxHasher(0)
    }
}

impl FxHasher {
    #[inline]
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.add(u64::from(b));
        }
    }
    #[inline]
    fn write_i32(&mut self, v: i32) {
        self.add(v as u32 as u64);
    }
    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.add(v);
    }
    #[inline]
    fn write_usize(&mut self, v: usize) {
        self.add(v as u64);
    }
}

impl<'a> BlockAccess<'a> {
    pub fn new(
        collision: &'a Collision<'a>,
        table: &'a BlockTable,
        be_state: &'a dyn BlockEntityState,
        map_height: i32,
    ) -> Self {
        Self {
            collision,
            table,
            be_state,
            map_height,
            layers: Default::default(),
            boxes: Default::default(),
        }
    }

    fn layers(&self, x: i32, y: i32, z: i32) -> (i32, i32) {
        if let Some(v) = self.layers.borrow().get(&(x, y, z)) {
            return *v;
        }
        let v = (
            self.collision.solid_layer(x, y, z),
            self.collision.fluid_layer(x, y, z),
        );
        self.layers.borrow_mut().insert((x, y, z), v);
        v
    }

    pub fn block_id(&self, x: i32, y: i32, z: i32, layer: Layer) -> i32 {
        if !self.is_valid_pos(x, y, z) {
            return 0;
        }
        let (solid, fluid) = self.layers(x, y, z);
        match layer {
            Layer::Solid => solid,
            Layer::Fluid => fluid,
            Layer::Default => {
                let solid = solid;
                if solid != 0 {
                    solid
                } else {
                    fluid
                }
            }
            Layer::FluidOrSolid => {
                let fluid = fluid;
                if fluid != 0 {
                    fluid
                } else {
                    solid
                }
            }
            Layer::MostSolid => {
                let fluid = fluid;
                if fluid == 0 || !self.table.get(fluid).side_solid_any() {
                    solid
                } else {
                    fluid
                }
            }
        }
    }

    pub fn block(&self, x: i32, y: i32, z: i32, layer: Layer) -> Arc<BlockProps> {
        self.table.get(self.block_id(x, y, z, layer))
    }

    /// `Block.GetCollisionBoxes(blockAccessor, pos)` (empty for none).
    pub fn collision_boxes(&self, x: i32, y: i32, z: i32, id: i32) -> Boxes {
        if id <= 0 {
            return Boxes::default();
        }
        if let Some(v) = self.boxes.borrow().get(&(x, y, z, id)) {
            return v.clone();
        }
        let list = self.collision_boxes_uncached(x, y, z, id);
        let v = if list.is_empty() {
            Boxes::default()
        } else {
            Boxes(Some(list.into()))
        };
        self.boxes.borrow_mut().insert((x, y, z, id), v.clone());
        v
    }

    fn collision_boxes_uncached(&self, x: i32, y: i32, z: i32, id: i32) -> Vec<Cuboidf> {
        let props = self.table.get(id);
        if props.collision_boxes.is_empty()
            && !props.dynamic_boxes
            && self.collision.cover_free(x, y, z)
        {
            // Fast path: no static boxes and no block-entity driven shape
            // (plants, liquids, air).
            return Vec::new();
        }
        self.collision
            .block_boxes(x, y, z, id)
            .into_iter()
            .map(|b| {
                Cuboidf::new(
                    b.x1 as f32,
                    b.y1 as f32,
                    b.z1 as f32,
                    b.x2 as f32,
                    b.y2 as f32,
                    b.z2 as f32,
                )
            })
            .collect()
    }

    /// `IBlockAccessor.IsValidPos`.
    /// Y is the internal Y: every dimension repeats `[0, MapSizeY)`.
    pub fn is_valid_pos(&self, _x: i32, y: i32, _z: i32) -> bool {
        y >= 0 && y % crate::dimensions::DIMENSION_BLOCKS < self.map_height
    }

    /// `IBlockAccessor.IsNotTraversable` → `WorldMap.IsMovementRestrictedPos`:
    /// true outside the loaded/valid world.
    pub fn is_not_traversable(&self, x: f64, y: f64, z: f64) -> bool {
        let _ = (x, z);
        y < 0.0 || y % crate::dimensions::DIMENSION_HEIGHT >= self.map_height as f64
    }

    /// `Block.GetTraversalCost(pos, creatureType)` including the overrides.
    pub fn traversal_cost(
        &self,
        props: &BlockProps,
        pos: (i32, i32, i32),
        creature: CreatureType,
    ) -> f32 {
        match props.traversal {
            TraversalKind::Base => props.base_traversal_cost(creature),
            TraversalKind::Water { boiling } => {
                if creature == CreatureType::SeaCreature && !boiling {
                    0.0
                } else if !boiling || creature == CreatureType::HeatProofCreature {
                    5.0
                } else {
                    99999.0
                }
            }
            TraversalKind::Lava => 99999.0,
            TraversalKind::Burnable => {
                if matches!(
                    creature,
                    CreatureType::LandCreature | CreatureType::Humanoid
                ) {
                    if self.be_state.is_burning(pos) {
                        10000.0
                    } else {
                        1.0
                    }
                } else {
                    props.base_traversal_cost(creature)
                }
            }
            TraversalKind::Mold => {
                if matches!(
                    creature,
                    CreatureType::LandCreature | CreatureType::Humanoid
                ) && self.be_state.mold_temperature(pos) > 300.0
                {
                    10000.0
                } else {
                    0.0
                }
            }
        }
    }

    /// `IBlockAccessor.GetRainMapHeightAt`.
    pub fn rain_map_height(&self, x: i32, z: i32) -> i32 {
        self.collision.rain_height(x, z)
    }
}
