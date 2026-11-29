//! Server-side mechanical power, ported from `Vintagestory.GameContent.Mechanics`.
//!
//! Vanilla creates and merges mechanical networks as blocks are placed, broken
//! and loaded. Every 20 ms tick a network advances its angle, every fifth tick
//! it re-runs `MechanicalNetwork.updateNetwork`, every fortieth tick it
//! broadcasts its state, and every tenth tick it updates overheat/smoke. This
//! module keeps the same node classes, propagation directions, geared ratios,
//! torque/resistance equations, source target speeds, gear exits and network
//! lifecycle. Network speed/angle/torque carry across block edits and chunk
//! unloading exactly where vanilla carries them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, RwLock};

use vs_assets::AssetRegistry;
use vs_proto as proto;

use crate::blocks::effective_block_id;
use crate::session::ServerState;

type Pos = (i32, i32, i32);
type ChunkKey = (i32, i32, i32);

const LARGE_GEAR_RATIO: f32 = 5.5;
const WATERWHEEL_RESISTANCE: f32 = 0.003;
const WINDMILL_RESISTANCE: f32 = 0.003;
const CREATIVE_ROTOR_RESISTANCE: f32 = 0.3;
const AXLE_RESISTANCE: f32 = 0.0005;
const LARGE_GEAR_RESISTANCE: f32 = 0.004;
const PULVERIZER_RESISTANCE: f32 = 0.085;
const PULVERIZER_IDLE_RESISTANCE: f32 = 0.005;
const TOGGLE_HAMMER_RESISTANCE: f32 = 0.125;
const SEA_LEVEL: f32 = 110.0;
const TAU: f32 = std::f32::consts::TAU;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Face {
    North,
    East,
    South,
    West,
    Up,
    Down,
}

const ALL_FACES: [Face; 6] = [
    Face::North,
    Face::East,
    Face::South,
    Face::West,
    Face::Up,
    Face::Down,
];
const HORIZONTAL_FACES: [Face; 4] = [Face::North, Face::East, Face::South, Face::West];

impl Face {
    fn index(self) -> usize {
        match self {
            Self::North => 0,
            Self::East => 1,
            Self::South => 2,
            Self::West => 3,
            Self::Up => 4,
            Self::Down => 5,
        }
    }

    fn offset(self) -> (i32, i32, i32) {
        match self {
            Self::North => (0, 0, -1),
            Self::East => (1, 0, 0),
            Self::South => (0, 0, 1),
            Self::West => (-1, 0, 0),
            Self::Up => (0, 1, 0),
            Self::Down => (0, -1, 0),
        }
    }

    fn opposite(self) -> Self {
        match self {
            Self::North => Self::South,
            Self::East => Self::West,
            Self::South => Self::North,
            Self::West => Self::East,
            Self::Up => Self::Down,
            Self::Down => Self::Up,
        }
    }

    fn is_horizontal(self) -> bool {
        matches!(self, Self::North | Self::East | Self::South | Self::West)
    }

    fn is_vertical(self) -> bool {
        !self.is_horizontal()
    }

    fn axis(self) -> u8 {
        match self {
            Self::East | Self::West => 0,
            Self::North | Self::South => 1,
            Self::Up | Self::Down => 2,
        }
    }

    /// `BlockFacing.IsAdjacent`: vertical connects to horizontal, horizontal
    /// connects to vertical, and horizontal faces on different axes connect.
    fn is_adjacent(self, other: Self) -> bool {
        if self.is_vertical() {
            return other.is_horizontal();
        }
        if other.is_vertical() {
            return true;
        }
        self.axis() != other.axis()
    }

    fn first_letter(self) -> u8 {
        match self {
            Self::North => b'n',
            Self::East => b'e',
            Self::South => b's',
            Self::West => b'w',
            Self::Up => b'u',
            Self::Down => b'd',
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "n" | "north" => Self::North,
            "e" | "east" => Self::East,
            "s" | "south" => Self::South,
            "w" | "west" => Self::West,
            "u" | "up" => Self::Up,
            "d" | "down" => Self::Down,
            _ => return None,
        })
    }

    fn from_first_letter(letter: u8) -> Option<Self> {
        Some(match letter {
            b'n' => Self::North,
            b'e' => Self::East,
            b's' => Self::South,
            b'w' => Self::West,
            b'u' => Self::Up,
            b'd' => Self::Down,
            _ => return None,
        })
    }

    fn from_index(index: i32) -> Option<Self> {
        Some(match index {
            0 => Self::North,
            1 => Self::East,
            2 => Self::South,
            3 => Self::West,
            4 => Self::Up,
            5 => Self::Down,
            _ => return None,
        })
    }

    fn word(self) -> &'static str {
        match self {
            Self::North => "north",
            Self::East => "east",
            Self::South => "south",
            Self::West => "west",
            Self::Up => "up",
            Self::Down => "down",
        }
    }

    fn letter_str(self) -> &'static str {
        match self {
            Self::North => "n",
            Self::East => "e",
            Self::South => "s",
            Self::West => "w",
            Self::Up => "u",
            Self::Down => "d",
        }
    }

    /// `BlockFacing.GetCW()`: HORIZONTALS_ANGLEORDER is E, N, W, S.
    fn clockwise(self) -> Option<Self> {
        let angle = match self {
            Self::East => 0,
            Self::North => 1,
            Self::West => 2,
            Self::South => 3,
            _ => return None,
        };
        Some(match (angle + 3) % 4 {
            0 => Self::East,
            1 => Self::North,
            2 => Self::West,
            _ => Self::South,
        })
    }

    fn counter_clockwise(self) -> Option<Self> {
        let angle = match self {
            Self::East => 0,
            Self::North => 1,
            Self::West => 2,
            Self::South => 3,
            _ => return None,
        };
        Some(match (angle + 1) % 4 {
            0 => Self::East,
            1 => Self::North,
            2 => Self::West,
            _ => Self::South,
        })
    }
}

fn add(pos: Pos, offset: (i32, i32, i32)) -> Pos {
    (pos.0 + offset.0, pos.1 + offset.1, pos.2 + offset.2)
}

fn add_face(pos: Pos, face: Face) -> Pos {
    add(pos, face.offset())
}

fn chunk_key(pos: Pos) -> ChunkKey {
    (
        pos.0.div_euclid(32),
        pos.1.div_euclid(32),
        pos.2.div_euclid(32),
    )
}

fn bit(face: Face) -> u8 {
    1 << face.index()
}

fn face_mask(faces: &[Face]) -> u8 {
    faces.iter().fold(0, |mask, face| mask | bit(*face))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MechanicalKind {
    WaterWheel,
    Windmill,
    Axle,
    Transmission,
    SpurGear,
    AngledGear,
    LargeGear,
    Toggle,
    Brake,
    Pulverizer,
    Consumer,
    ArchimedesScrew,
    CreativeRotor,
}

impl MechanicalKind {
    fn is_source(self) -> bool {
        matches!(
            self,
            Self::WaterWheel | Self::Windmill | Self::CreativeRotor
        )
    }

    /// Pulverizer/Toggle cap a network speed when they join it.
    fn scales_on_join(self) -> bool {
        matches!(self, Self::Pulverizer | Self::Toggle)
    }
}

/// Immutable per-block mechanical description. Everything here comes from the
/// block type itself; per-network values live in `NodeState`.
#[derive(Clone, Debug)]
struct NodeSpec {
    kind: MechanicalKind,
    block_id: i32,
    /// Variant orientation string, e.g. `ns`, `we`, `es`, `nn`, `north`.
    orientation: String,
    /// First orientation direction. For rotors this is the power-output face.
    facing: Face,
    /// Precomputed connector mask for the simple classes.
    faces: u8,
    resistance: f32,
    power_mul: f32,
}

#[derive(Clone, Copy, Debug)]
struct PowerPath {
    out_facing: Face,
    invert: bool,
    gearing_ratio: f32,
    from_pos: Option<Pos>,
    turn_dir: Option<Face>,
}

impl PowerPath {
    fn network_dir(&self) -> Face {
        self.turn_dir
            .unwrap_or(if self.invert {
                self.out_facing.opposite()
            } else {
                self.out_facing
            })
    }

    fn is_inverted_towards(&self, pos: Pos) -> bool {
        match self.from_pos {
            Some(from) => add_face(from, self.network_dir()) != pos,
            None => self.invert,
        }
    }

    fn propagated_clone(
        &self,
        out_facing: Face,
        invert: bool,
        turn_dir: Option<Face>,
        from_pos: Option<Pos>,
    ) -> Self {
        Self {
            out_facing,
            invert,
            gearing_ratio: self.gearing_ratio,
            from_pos,
            turn_dir,
        }
    }
}

#[derive(Clone, Debug)]
struct NodeState {
    network_id: i64,
    propagation_dir: Face,
    geared_ratio: f32,
    /// Transmission clutch state. Disengaged transmissions do not bridge.
    engaged: bool,
    overheat: f32,
    // Rotor state (`BEBehaviorMPRotor`).
    capable_speed: f32,
    water_flow_rate: f32,
    water_blocked: bool,
    water_dir: f32,
    wind_speed: f32,
    turbulence_exposed: bool,
    wind_initialized: bool,
    // Brake resistance ramps over time (`BEBehaviorMPBrake`).
    brake_resistance: f32,
}

impl Default for NodeState {
    fn default() -> Self {
        Self {
            network_id: 0,
            propagation_dir: Face::North,
            geared_ratio: 1.0,
            engaged: false,
            overheat: 0.0,
            capable_speed: 0.0,
            water_flow_rate: 0.0,
            water_blocked: false,
            water_dir: 0.0,
            wind_speed: 0.0,
            turbulence_exposed: false,
            wind_initialized: false,
            brake_resistance: 0.0,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Network {
    id: i64,
    nodes: HashSet<Pos>,
    /// Insertion order, mirroring .NET Dictionary enumeration for source
    /// selection during a rebuild.
    order: Vec<Pos>,
    speed: f32,
    total_available_torque: f32,
    network_resistance: f32,
    network_torque: f32,
    angle: f32,
    turn_dir_cw: bool,
    direction_has_reversed: bool,
    fully_loaded: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct NetworkInfo {
    speed: f32,
    angle: f32,
    total_available_torque: f32,
    network_resistance: f32,
    network_torque: f32,
}

pub struct MechanicalManager {
    /// Node speed after the network gear ratio: `network.Speed * GearedRatio`.
    pub speeds: RwLock<HashMap<Pos, f32>>,
    pub revision: AtomicI64,
    known_nodes: RwLock<HashMap<Pos, NodeSpec>>,
    states: Mutex<HashMap<Pos, NodeState>>,
    networks: Mutex<HashMap<i64, Network>>,
    next_network_id: AtomicI64,
    official_nodes: RwLock<HashMap<ChunkKey, Vec<(Pos, NodeSpec)>>>,
    loaded_chunks: Mutex<HashSet<ChunkKey>>,
    player_chunks: Mutex<HashMap<i32, (ChunkKey, Vec<ChunkKey>)>>,
    chunk_counts: Mutex<HashMap<ChunkKey, usize>>,
    previous_networks: Mutex<HashSet<i64>>,
    tick_number: AtomicI64,
}

impl Default for MechanicalManager {
    fn default() -> Self {
        Self::new()
    }
}

impl MechanicalManager {
    pub fn new() -> Self {
        Self {
            speeds: RwLock::new(HashMap::new()),
            revision: AtomicI64::new(0),
            known_nodes: RwLock::new(HashMap::new()),
            states: Mutex::new(HashMap::new()),
            networks: Mutex::new(HashMap::new()),
            next_network_id: AtomicI64::new(1),
            official_nodes: RwLock::new(HashMap::new()),
            loaded_chunks: Mutex::new(HashSet::new()),
            player_chunks: Mutex::new(HashMap::new()),
            chunk_counts: Mutex::new(HashMap::new()),
            previous_networks: Mutex::new(HashSet::new()),
            tick_number: AtomicI64::new(0),
        }
    }

    /// One 20 ms server tick, matching `MechanicalPowerMod.OnServerGameTick`.
    pub fn tick(&self, state: &ServerState, dt: f32) {
        let tick = self.tick_number.fetch_add(1, Ordering::AcqRel) + 1;

        // MechanicalNetwork.ServerTick always advances the visual angle first.
        self.advance_angles(dt);

        if tick % 5 == 0 {
            self.reconcile(state);
            self.update_networks(state);
            self.tick_secondary(state, tick);
            self.publish_speeds();
            let speeds = self.speeds.read().expect("mechanical speeds").clone();
            state.stations.tick_mechanical(state, &speeds, 0.1);
        }
        if tick % 40 == 0 {
            self.broadcast_networks(state);
        }
        if tick % 10 == 0 {
            self.overheat_tick(state);
        }
        self.revision.fetch_add(1, Ordering::Release);
    }

    fn advance_angles(&self, dt: f32) {
        let mut networks = self.networks.lock().expect("mechanical networks");
        for network in networks.values_mut() {
            if !network.fully_loaded || network.nodes.is_empty() {
                continue;
            }
            // UpdateAngle(speed * dt * 50), then angle += speed / 10.
            network.angle = (network.angle + network.speed * dt * 5.0).rem_euclid(TAU);
        }
    }

    fn reconcile(&self, state: &ServerState) {
        let (new_chunks, removed_chunks) = self.refresh_loaded_chunks(state);
        if !removed_chunks.is_empty() {
            let mut cache = self.official_nodes.write().expect("mechanical node cache");
            for key in &removed_chunks {
                cache.remove(key);
            }
        }

        let mut topology_changed = false;
        if !new_chunks.is_empty() {
            topology_changed |= self.scan_chunks(state, &new_chunks);
        }

        let dirty = state.world.take_mechanical_dirty();
        if !dirty.is_empty() {
            let Some(assets) = state.assets.as_deref() else {
                return;
            };
            let mut nodes = self.known_nodes.write().expect("mechanical nodes");
            let mut states = self.states.lock().expect("mechanical states");
            for pos in dirty {
                let id = effective_block_id(state, pos);
                let new_spec = assets.block(id).and_then(node_spec);
                let old_spec = nodes.get(&pos).cloned();
                if old_spec.as_ref().map(|spec| spec.block_id)
                    == new_spec.as_ref().map(|spec| spec.block_id)
                {
                    continue;
                }
                if old_spec
                    .as_ref()
                    .is_some_and(|spec| spec.kind == MechanicalKind::LargeGear)
                {
                    for change in crate::blocks::large_gear_removal_changes(state, pos) {
                        state.worldsim.set_block(state, change.pos, change.id);
                        state.world.broadcast_block_edit(change.pos, change.id, None);
                        state.worldsim.on_block_change(state, change.pos);
                    }
                }
                if old_spec.is_some() {
                    nodes.remove(&pos);
                    states.remove(&pos);
                }
                if let Some(spec) = new_spec {
                    nodes.insert(pos, spec.clone());
                    states.insert(pos, NodeState::default());
                    ensure_mechanical_station(state, pos, &spec);
                }
                topology_changed = true;
            }
        }

        // A clutch toggle changes transmission bridging without changing any
        // block id.
        {
            let nodes = self.known_nodes.read().expect("mechanical nodes");
            let transmissions: Vec<Pos> = nodes
                .iter()
                .filter(|(_, spec)| spec.kind == MechanicalKind::Transmission)
                .map(|(pos, _)| *pos)
                .collect();
            drop(nodes);
            if !transmissions.is_empty() {
                let mut states = self.states.lock().expect("mechanical states");
                for pos in transmissions {
                    let Some(station) = state.stations.station(pos) else {
                        continue;
                    };
                    if station.data().kind != crate::stations::StationKind::Transmission {
                        continue;
                    }
                    crate::session::recompute_transmission_engagement(state, pos);
                    let engaged = state
                        .stations
                        .station(pos)
                        .map(|station| station.data().transmission_engaged)
                        .unwrap_or(false);
                    let entry = states.entry(pos).or_default();
                    if entry.engaged != engaged {
                        entry.engaged = engaged;
                        topology_changed = true;
                    }
                }
            }
        }

        let loaded = self.loaded_chunks.lock().expect("loaded chunks");
        if topology_changed {
            self.rebuild_networks(state, &loaded);
        } else {
            self.refresh_loaded_flags(&loaded);
            self.ensure_transmission_states(state);
        }
    }

    /// Maintain the union of loaded chunks incrementally. Each player's chunk
    /// column only changes when they cross a chunk boundary, so 1k players do
    /// not force a 600k-key rebuild every 100 ms.
    fn refresh_loaded_chunks(&self, state: &ServerState) -> (Vec<ChunkKey>, Vec<ChunkKey>) {
        let (radius, y_count) = {
            let official = state.world.official();
            let worldgen = state.chunks.has_worldgen();
            let y_count = official
                .as_ref()
                .map(|world| world.chunk_y_count())
                .unwrap_or(8);
            let radius = if official.is_some() || worldgen {
                state.config.chunk_radius
            } else {
                state.config.flat_radius
            }
            .clamp(0, 64);
            (radius, y_count)
        };
        let mut players = self.player_chunks.lock().expect("player chunks");
        let mut counts = self.chunk_counts.lock().expect("chunk counts");
        let mut loaded = self.loaded_chunks.lock().expect("loaded chunks");
        let mut seen_players = HashSet::new();
        let mut new_chunks = Vec::new();
        let mut removed_chunks = Vec::new();

        for player in state.world.players() {
            if !player.is_ready() {
                continue;
            }
            let id = player.client_id;
            seen_players.insert(id);
            let p = player.position();
            let center = (
                (p.x.floor() as i32).div_euclid(32),
                0,
                (p.z.floor() as i32).div_euclid(32),
            );
            if players.get(&id).map(|(old, _)| *old) == Some(center) {
                continue;
            }
            let mut keys = Vec::new();
            for dx in -radius..=radius {
                for dz in -radius..=radius {
                    for y in 0..y_count {
                        keys.push((center.0 + dx, y, center.2 + dz));
                    }
                }
            }
            if let Some((_, old_keys)) = players.get(&id) {
                for key in old_keys {
                    let Some(count) = counts.get_mut(key) else {
                        continue;
                    };
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        counts.remove(key);
                        if loaded.remove(key) {
                            removed_chunks.push(*key);
                        }
                    }
                }
            }
            for key in &keys {
                let count = counts.entry(*key).or_insert(0);
                *count += 1;
                if *count == 1 && loaded.insert(*key) {
                    new_chunks.push(*key);
                }
            }
            players.insert(id, (center, keys));
        }
        let stale: Vec<i32> = players
            .keys()
            .copied()
            .filter(|id| !seen_players.contains(id))
            .collect();
        for id in stale {
            if let Some((_, old_keys)) = players.remove(&id) {
                for key in old_keys {
                    let Some(count) = counts.get_mut(&key) else {
                        continue;
                    };
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        counts.remove(&key);
                        if loaded.remove(&key) {
                            removed_chunks.push(key);
                        }
                    }
                }
            }
        }
        (new_chunks, removed_chunks)
    }

    /// Build the vanilla 3x3 large-gear multiblock around `center`: convert
    /// orthogonal angled gears to cage gears and fill the remaining cells
    /// with `mpmultiblockwood` fake blocks.
    pub fn on_large_gear_placed(&self, state: &ServerState, center: Pos) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let Some(center_block) = assets.block(effective_block_id(state, center)) else {
            return;
        };
        if center_block.blockclass.as_deref() != Some("BlockLargeGear3m") {
            return;
        }
        let Some(fake_id) = assets
            .block_by_code("mpmultiblockwood")
            .and_then(|block| block.block_id)
        else {
            return;
        };
        let mut parts = Vec::new();
        for dx in -1..=1 {
            for dz in -1..=1 {
                if dx == 0 && dz == 0 {
                    continue;
                }
                let part = (center.0 + dx, center.1, center.2 + dz);
                let current_id = effective_block_id(state, part);
                let current = assets.block(current_id);
                let current_class = current.and_then(|block| block.blockclass.as_deref());
                if (dx == 0 || dz == 0) && current_class == Some("BlockAngledGears") {
                    let letter = if dx == 1 {
                        "e"
                    } else if dx == -1 {
                        "w"
                    } else if dz == 1 {
                        "s"
                    } else {
                        "n"
                    };
                    let cage_code = format!("angledgears-{letter}{letter}");
                    if let Some(cage_id) = assets
                        .block_by_code(&cage_code)
                        .and_then(|block| block.block_id)
                    {
                        state.worldsim.set_block(state, part, cage_id);
                        state.world.broadcast_block_edit(part, cage_id, None);
                        state.worldsim.on_block_change(state, part);
                    }
                    continue;
                }
                let replaceable = current_id == 0
                    || current
                        .and_then(|block| block.replacable)
                        .unwrap_or(0)
                        > 0;
                if !replaceable || current_class == Some("BlockMPMultiblockGear") {
                    continue;
                }
                state.worldsim.set_block(state, part, fake_id);
                state.world.broadcast_block_edit(part, fake_id, None);
                parts.push(part);
            }
        }
        self.send_multiblock_part_entities(state, &parts, center);
    }

    /// Send the `MPMultiblock` block entity for fake large-gear cells.
    pub fn send_multiblock_part_entities(&self, state: &ServerState, parts: &[Pos], center: Pos) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let Some(fake_id) = assets
            .block_by_code("mpmultiblockwood")
            .and_then(|block| block.block_id)
        else {
            return;
        };
        let fake_code = assets
            .block(fake_id)
            .and_then(|block| block.code.clone())
            .unwrap_or_else(|| "mpmultiblockwood".to_string());
        let compress = state.config.compress_packets();
        for part in parts {
            if effective_block_id(state, *part) != fake_id {
                continue;
            }
            let tree = vec![
                ("posx".to_string(), crate::treeattr::Attr::Int(part.0)),
                ("posy".to_string(), crate::treeattr::Attr::Int(part.1)),
                ("posz".to_string(), crate::treeattr::Attr::Int(part.2)),
                (
                    "blockCode".to_string(),
                    crate::treeattr::Attr::Str(fake_code.clone()),
                ),
                ("cx".to_string(), crate::treeattr::Attr::Int(center.0)),
                ("cy".to_string(), crate::treeattr::Attr::Int(center.1)),
                ("cz".to_string(), crate::treeattr::Attr::Int(center.2)),
            ];
            let entity = proto::BlockEntity {
                pos_x: Some(part.0),
                pos_y: Some(part.1),
                pos_z: Some(part.2),
                classname: Some("MPMultiblock".to_string()),
                data: Some(crate::treeattr::encode(&tree)),
            };
            let frame: std::sync::Arc<[u8]> = crate::packets::frame(
                &crate::packets::block_entities(vec![entity]),
                compress,
            )
            .into();
            state.world.broadcast_around(
                crate::world::Position {
                    x: part.0 as f64 + 0.5,
                    y: part.1 as f64 + 0.5,
                    z: part.2 as f64 + 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                64.0,
                frame,
                None,
            );
        }
    }

    /// Re-send the principal block entity after a fake large-gear cell has
    /// been placed (for example when a cage gear is broken).
    pub fn refresh_multiblock_part(&self, state: &ServerState, part: Pos) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let Some(block) = assets.block(effective_block_id(state, part)) else {
            return;
        };
        if block.blockclass.as_deref() != Some("BlockMPMultiblockGear") {
            return;
        }
        if let Some(center) = crate::blocks::adjacent_large_gear(state, part) {
            self.send_multiblock_part_entities(state, &[part], center);
        }
    }

    /// Vanilla mechanical placement rules. `target` is the new block
    /// position and `face` is the clicked block face (N/E/S/W/U/D). Returns
    /// the variant id selected from the surrounding connectors, or `None` to
    /// fall back to the generic held-block orientation.
    pub fn placement_block_id(
        &self,
        state: &ServerState,
        held_id: i32,
        target: Pos,
        face: i32,
    ) -> Option<i32> {
        let assets = state.assets.as_deref()?;
        let held = assets.block(held_id)?;
        let class = held.blockclass.as_deref()?;
        let clicked = Face::from_index(face);
        let nodes = self.known_nodes.read().expect("mechanical nodes").clone();
        let neighbor_spec = |pos: Pos| {
            assets
                .block(effective_block_id(state, pos))
                .and_then(node_spec)
        };
        let accepts = |pos: Pos, direction: Face| {
            neighbor_spec(pos).is_some_and(|spec| {
                has_connector(&spec, direction.opposite(), held_id, &nodes, pos)
            })
        };
        let variant = |code: &str, value: &str| {
            crate::blocks::block_with_variant(state, held_id, code, value)
        };

        match class {
            "BlockWindmillRotor" | "BlockWaterWheel" | "BlockCreativeRotor" => {
                for direction in HORIZONTAL_FACES {
                    let neighbor = add_face(target, direction);
                    if accepts(neighbor, direction) {
                        return variant("side", direction.opposite().word());
                    }
                }
                None
            }
            "BlockAxle" => {
                for direction in ALL_FACES {
                    let neighbor = add_face(target, direction);
                    if accepts(neighbor, direction) {
                        let axis = if direction.is_horizontal() {
                            if matches!(direction, Face::North | Face::South) {
                                "ns"
                            } else {
                                "we"
                            }
                        } else {
                            "ud"
                        };
                        return variant("rotation", axis);
                    }
                }
                None
            }
            "BlockTransmission" | "BlockToggle" => {
                for direction in HORIZONTAL_FACES {
                    let neighbor = add_face(target, direction);
                    if accepts(neighbor, direction) {
                        let axis = if matches!(direction, Face::North | Face::South) {
                            "ns"
                        } else {
                            "we"
                        };
                        return variant("orientation", axis);
                    }
                }
                None
            }
            "BlockBrake" => {
                if !clicked?.is_horizontal() {
                    return None;
                }
                for direction in HORIZONTAL_FACES {
                    let neighbor = add_face(target, direction);
                    if accepts(neighbor, direction) {
                        let side = direction.clockwise()?;
                        return variant("side", side.word());
                    }
                }
                None
            }
            "BlockPulverizer" => {
                for direction in HORIZONTAL_FACES {
                    let neighbor = add_face(target, direction);
                    if accepts(neighbor, direction) {
                        let side = direction.counter_clockwise()?;
                        return variant("side", side.word());
                    }
                }
                None
            }
            "BlockSpurGear" => {
                let direction = clicked?.opposite();
                let neighbor = add_face(target, direction);
                if accepts(neighbor, direction) {
                    return variant("orientation", direction.letter_str());
                }
                None
            }
            "BlockAngledGears" => {
                // Placing a gear onto a large-gear fake cell produces a cage
                // gear oriented along its outward axle (or toward the hub if
                // there is no outward connector yet).
                let target_block = assets.block(effective_block_id(state, target));
                if target_block
                    .as_ref()
                    .and_then(|block| block.blockclass.as_deref())
                    == Some("BlockMPMultiblockGear")
                {
                    if let Some(center) = crate::blocks::adjacent_large_gear(state, target) {
                        for direction in HORIZONTAL_FACES {
                            let neighbor = add_face(target, direction);
                            if neighbor != center && accepts(neighbor, direction) {
                                let orientation = format!(
                                    "{}{}",
                                    direction.letter_str(),
                                    direction.letter_str()
                                );
                                return variant("orientation", &orientation);
                            }
                        }
                        let direction = if center.0 < target.0 {
                            Face::East
                        } else if center.0 > target.0 {
                            Face::West
                        } else if center.2 < target.2 {
                            Face::South
                        } else {
                            Face::North
                        };
                        let orientation = format!(
                            "{}{}",
                            direction.letter_str(),
                            direction.letter_str()
                        );
                        return variant("orientation", &orientation);
                    }
                }
                let mut connectors = Vec::new();
                for direction in ALL_FACES {
                    let neighbor = add_face(target, direction);
                    if accepts(neighbor, direction) {
                        connectors.push(direction);
                    }
                }
                let first = *connectors.first()?;
                let second = connectors
                    .iter()
                    .copied()
                    .skip(1)
                    .find(|other| other.is_adjacent(first));
                if let Some(second) = second {
                    let candidate = format!("{}{}", second.letter_str(), first.letter_str());
                    if let Some(id) = variant("orientation", &candidate) {
                        return Some(id);
                    }
                    let reversed = format!("{}{}", first.letter_str(), second.letter_str());
                    return variant("orientation", &reversed);
                }
                variant("orientation", first.letter_str())
            }
            "BlockClutch" => {
                for direction in HORIZONTAL_FACES {
                    let neighbor = add_face(target, direction);
                    let is_transmission = assets
                        .block(effective_block_id(state, neighbor))
                        .and_then(|block| block.blockclass.as_deref())
                        == Some("BlockTransmission");
                    if is_transmission {
                        return variant("side", direction.word());
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn scan_chunks(&self, state: &ServerState, chunks: &[ChunkKey]) -> bool {
        let Some(assets) = state.assets.as_deref() else {
            return false;
        };
        let keys: HashSet<ChunkKey> = chunks.iter().copied().collect();
        let mut found: HashMap<Pos, NodeSpec> = HashMap::new();
        for (pos, id) in state.world.blocks_in_chunks(&keys) {
            if let Some(spec) = assets.block(id).and_then(node_spec) {
                found.insert(pos, spec);
            }
        }
        if let Some(official) = state.world.official() {
            for key in chunks {
                let cached = self
                    .official_nodes
                    .read()
                    .expect("mechanical node cache")
                    .get(key)
                    .cloned();
                let candidates = if let Some(cached) = cached {
                    cached
                } else {
                    let mut chunk_nodes = Vec::new();
                    if let Some(chunk) = official.chunk(*key) {
                        for entity in &chunk.block_entities {
                            let (Some(x), Some(y), Some(z)) =
                                (entity.pos_x, entity.pos_y, entity.pos_z)
                            else {
                                continue;
                            };
                            let pos = (x, y, z);
                            let index = ((x & 31) + (z & 31) * 32 + (y & 31) * 1024) as usize;
                            let id = chunk.blocks.get(index).copied().unwrap_or(0);
                            if let Some(spec) = assets.block(id).and_then(node_spec) {
                                chunk_nodes.push((pos, spec));
                            }
                        }
                    }
                    self.official_nodes
                        .write()
                        .expect("mechanical node cache")
                        .insert(*key, chunk_nodes.clone());
                    chunk_nodes
                };
                for (pos, spec) in candidates {
                    if state.world.edited_block(pos).is_none() {
                        found.insert(pos, spec);
                    }
                }
            }
        }

        let mut changed = false;
        let mut nodes = self.known_nodes.write().expect("mechanical nodes");
        let mut states = self.states.lock().expect("mechanical states");
        for (pos, spec) in found {
            if nodes.get(&pos).map(|old| old.block_id) == Some(spec.block_id) {
                continue;
            }
            nodes.insert(pos, spec.clone());
            states.insert(pos, NodeState::default());
            ensure_mechanical_station(state, pos, &spec);
            changed = true;
        }
        changed
    }

    /// Recompute connected components, carry network state across topology
    /// changes and re-run vanilla network discovery from each rotor.
    fn rebuild_networks(&self, state: &ServerState, loaded: &HashSet<ChunkKey>) {
        let nodes = self.known_nodes.read().expect("mechanical nodes").clone();
        let mut states = self.states.lock().expect("mechanical states").clone();
        let old_networks = self.networks.lock().expect("mechanical networks").clone();

        self.ensure_transmission_states_locked(state, &mut states);

        let mut positions: Vec<Pos> = nodes.keys().copied().collect();
        // Visit rotor sources first so a disengaged transmission attaches to
        // the source side as a leaf, like vanilla discovery does.
        positions.sort_unstable_by_key(|pos| (!nodes[pos].kind.is_source(), *pos));
        let mut seen: HashSet<Pos> = HashSet::new();
        let mut components: Vec<Vec<Pos>> = Vec::new();
        for start in positions {
            if !seen.insert(start) {
                continue;
            }
            let mut component = Vec::new();
            let mut queue = VecDeque::from([start]);
            while let Some(pos) = queue.pop_front() {
                component.push(pos);
                let spec = &nodes[&pos];
                if spec.kind == MechanicalKind::Transmission
                    && !states.get(&pos).map(|state| state.engaged).unwrap_or(false)
                {
                    continue;
                }
                for face in ALL_FACES {
                    let next = add_face(pos, face);
                    let Some(other) = nodes.get(&next) else {
                        continue;
                    };
                    if !has_connector(other, face.opposite(), spec.block_id, &nodes, next)
                        || !has_connector(spec, face, other.block_id, &nodes, pos)
                    {
                        continue;
                    }
                    if seen.insert(next) {
                        queue.push_back(next);
                    }
                }
            }
            component.sort_unstable();
            components.push(component);
        }

        let mut old_ids_by_pos: HashMap<Pos, i64> = HashMap::new();
        for (id, network) in &old_networks {
            for pos in &network.nodes {
                old_ids_by_pos.insert(*pos, *id);
            }
        }

        let mut result: HashMap<i64, Network> = HashMap::new();
        let mut touched: HashSet<Pos> = HashSet::new();
        for component in components {
            let component_set: HashSet<Pos> = component.iter().copied().collect();
            let sources: Vec<Pos> = component
                .iter()
                .copied()
                .filter(|pos| nodes[pos].kind.is_source())
                .collect();
            if sources.is_empty() {
                for pos in &component {
                    if let Some(node_state) = states.get_mut(pos) {
                        node_state.network_id = 0;
                    }
                }
                touched.extend(component.iter().copied());
                continue;
            }

            let mut overlap: HashMap<i64, usize> = HashMap::new();
            for pos in &component {
                if let Some(id) = old_ids_by_pos.get(pos) {
                    *overlap.entry(*id).or_insert(0) += 1;
                }
            }
            let exact = overlap.len() == 1
                && overlap
                    .keys()
                    .all(|id| old_networks.get(id).is_some_and(|net| net.nodes == component_set));
            if exact {
                let id = *overlap.keys().next().unwrap();
                let mut network = old_networks[&id].clone();
                network.nodes = component_set;
                network.fully_loaded = network
                    .nodes
                    .iter()
                    .all(|pos| loaded.contains(&chunk_key(*pos)));
                for pos in &component {
                    if let Some(node_state) = states.get_mut(pos) {
                        node_state.network_id = id;
                    }
                }
                result.insert(id, network);
                continue;
            }

            // A component that lost nodes rebuilds into fresh network ids,
            // exactly like mechanicalPowerMod.RebuildNetwork. A pure addition
            // joins and retains the receiving network id.
            let rebuild = overlap
                .keys()
                .any(|id| old_networks.get(id).is_some_and(|net| !net.nodes.is_subset(&component_set)));
            let survivor = overlap
                .iter()
                .map(|(id, count)| (*count, *id))
                .max_by(|left, right| left.0.cmp(&right.0).then(right.1.cmp(&left.1)))
                .map(|(_, id)| id);
            let base = survivor.and_then(|id| old_networks.get(&id)).cloned();
            let network_id = if !rebuild {
                survivor.unwrap_or_else(|| self.next_network_id())
            } else {
                self.next_network_id()
            };

            touched.extend(component.iter().copied());
            let old_propagation: HashMap<Pos, Face> = sources
                .iter()
                .filter_map(|pos| {
                    states
                        .get(pos)
                        .map(|node_state| (*pos, node_state.propagation_dir))
                })
                .collect();
            let root = choose_source(&sources, base.as_ref());
            let root_old_propagation = old_propagation
                .get(&root)
                .copied()
                .unwrap_or(Face::North);

            for pos in &component {
                if let Some(node_state) = states.get_mut(pos) {
                    node_state.network_id = 0;
                }
            }

            let mut network = Network {
                id: network_id,
                nodes: HashSet::new(),
                order: Vec::new(),
                speed: base.as_ref().map(|net| net.speed).unwrap_or(0.0),
                total_available_torque: base
                    .as_ref()
                    .map(|net| net.total_available_torque)
                    .unwrap_or(0.0),
                network_resistance: base
                    .as_ref()
                    .map(|net| net.network_resistance)
                    .unwrap_or(0.0),
                network_torque: if rebuild {
                    0.0
                } else {
                    base.as_ref().map(|net| net.network_torque).unwrap_or(0.0)
                },
                angle: base.as_ref().map(|net| net.angle).unwrap_or(0.0),
                turn_dir_cw: base.as_ref().map(|net| net.turn_dir_cw).unwrap_or(true),
                direction_has_reversed: false,
                fully_loaded: false,
            };

            start_source(
                &mut network,
                root,
                &nodes,
                &mut states,
            );

            if rebuild {
                if let Some(node_state) = states.get(&root) {
                    if node_state.propagation_dir == root_old_propagation.opposite() {
                        if let Some(base) = &base {
                            network.speed = -base.speed;
                            network.total_available_torque = -base.total_available_torque;
                        }
                    }
                }
            }

            if network.nodes.is_empty() {
                continue;
            }
            network.fully_loaded = network
                .nodes
                .iter()
                .all(|pos| loaded.contains(&chunk_key(*pos)));
            result.insert(network_id, network);

            // Directed exits can leave a second rotor unreachable from the
            // first network even though the blocks touch. Vanilla creates a
            // separate network for it; do the same.
            loop {
                let remaining: Vec<Pos> = sources
                    .iter()
                    .copied()
                    .filter(|pos| {
                        states
                            .get(pos)
                            .map(|state| state.network_id == 0)
                            .unwrap_or(false)
                    })
                    .collect();
                if remaining.is_empty() {
                    break;
                }
                let extra_root = choose_source(&remaining, base.as_ref());
                let extra_id = self.next_network_id();
                let mut extra = Network {
                    id: extra_id,
                    speed: base.as_ref().map(|net| net.speed).unwrap_or(0.0),
                    total_available_torque: base
                        .as_ref()
                        .map(|net| net.total_available_torque)
                        .unwrap_or(0.0),
                    network_resistance: base
                        .as_ref()
                        .map(|net| net.network_resistance)
                        .unwrap_or(0.0),
                    angle: base.as_ref().map(|net| net.angle).unwrap_or(0.0),
                    turn_dir_cw: base.as_ref().map(|net| net.turn_dir_cw).unwrap_or(true),
                    ..Default::default()
                };
                start_source(&mut extra, extra_root, &nodes, &mut states);
                if extra.nodes.is_empty() {
                    break;
                }
                if rebuild {
                    if let (Some(old_propagation), Some(node_state)) = (
                        old_propagation.get(&extra_root),
                        states.get(&extra_root),
                    ) {
                        if node_state.propagation_dir == old_propagation.opposite() {
                            if let Some(base) = &base {
                                extra.speed = -base.speed;
                                extra.total_available_torque = -base.total_available_torque;
                            }
                        }
                    }
                }
                extra.fully_loaded = extra
                    .nodes
                    .iter()
                    .all(|pos| loaded.contains(&chunk_key(*pos)));
                result.insert(extra_id, extra);
            }
        }

        let removed: Vec<i64> = old_networks
            .keys()
            .filter(|id| !result.contains_key(id))
            .copied()
            .collect();
        *self.networks.lock().expect("mechanical networks") = result;
        *self.states.lock().expect("mechanical states") = states;
        self.publish_speeds();
        for id in removed {
            state.world.broadcast(
                &crate::packets::custom_packet(23, 1, network_removed_payload(id)),
                None,
            );
        }
        if !touched.is_empty() {
            let touched: Vec<Pos> = touched.into_iter().collect();
            self.broadcast_block_entity_updates(state, &touched);
        }
    }

    fn broadcast_block_entity_updates(&self, state: &ServerState, positions: &[Pos]) {
        let nodes = self.known_nodes.read().expect("mechanical nodes").clone();
        let states = self.states.lock().expect("mechanical states").clone();
        let compress = state.config.compress_packets();
        for pos in positions {
            let entities =
                self.block_entities_for_positions(state, &[*pos], &nodes, &states);
            if entities.is_empty() {
                continue;
            }
            let frame: std::sync::Arc<[u8]> =
                crate::packets::frame(&crate::packets::block_entities(entities), compress).into();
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
    }

    fn ensure_transmission_states(&self, state: &ServerState) {
        let mut states = self.states.lock().expect("mechanical states");
        self.ensure_transmission_states_locked(state, &mut states);
    }

    fn ensure_transmission_states_locked(
        &self,
        state: &ServerState,
        states: &mut HashMap<Pos, NodeState>,
    ) {
        let nodes = self.known_nodes.read().expect("mechanical nodes");
        for (pos, spec) in nodes.iter() {
            if spec.kind != MechanicalKind::Transmission {
                continue;
            }
            let engaged = state
                .stations
                .station(*pos)
                .map(|station| station.data().transmission_engaged)
                .unwrap_or(false);
            states.entry(*pos).or_default().engaged = engaged;
        }
    }

    fn refresh_loaded_flags(&self, loaded: &HashSet<ChunkKey>) {
        let mut networks = self.networks.lock().expect("mechanical networks");
        for network in networks.values_mut() {
            network.fully_loaded = !network.nodes.is_empty()
                && network
                    .nodes
                    .iter()
                    .all(|pos| loaded.contains(&chunk_key(*pos)));
        }
    }

    fn update_networks(&self, state: &ServerState) {
        if state.assets.is_none() {
            return;
        }
        let nodes = self.known_nodes.read().expect("mechanical nodes").clone();
        let mut states = self.states.lock().expect("mechanical states");
        let mut networks = self.networks.lock().expect("mechanical networks");
        let mut changed_block_entities: Vec<Pos> = Vec::new();

        for network in networks.values_mut() {
            if !network.fully_loaded || network.nodes.is_empty() {
                continue;
            }
            if network.direction_has_reversed {
                network.speed = -network.speed;
                network.direction_has_reversed = false;
            }

            // A waterwheel's CheckWater timer can reverse its propagation
            // direction. Apply that before the network update, as SetPropagationDirection does.
            let order = network.order.clone();
            for pos in &order {
                let spec = &nodes[pos];
                if spec.kind != MechanicalKind::WaterWheel {
                    continue;
                }
                let Some(node_state) = states.get_mut(pos) else {
                    continue;
                };
                if node_state.water_dir == 0.0 {
                    continue;
                }
                let desired = if node_state.water_dir < 0.0 {
                    spec.facing.opposite()
                } else {
                    spec.facing
                };
                if node_state.propagation_dir != desired {
                    set_propagation_direction(
                        *pos,
                        spec,
                        node_state,
                        PowerPath {
                            out_facing: desired,
                            invert: false,
                            gearing_ratio: 1.0,
                            from_pos: None,
                            turn_dir: None,
                        },
                        network,
                    );
                    changed_block_entities.push(*pos);
                }
            }

            let speed = network.speed;
            let mut total_torque = 0.0f32;
            let mut total_resistance = 0.0f32;
            for pos in &order {
                let Some(node_state) = states.get_mut(pos) else {
                    continue;
                };
                let spec = &nodes[pos];
                let ratio = node_state.geared_ratio;
                let (torque, resistance) =
                    node_torque(state, *pos, spec, node_state, speed * ratio);
                total_torque += ratio * torque;
                total_resistance += ratio.abs() * resistance;
                total_resistance += speed * speed * ratio * ratio / 1000.0;
            }
            network.network_torque = total_torque;
            network.network_resistance = total_resistance;

            let unused = total_torque.abs() - total_resistance;
            let torque_sign = if total_torque >= 0.0 { 1.0 } else { -1.0 };
            let drag = (network.nodes.len().max(1) as f32).powf(0.25);
            let step = 1.0 / drag;
            let wrong_turn_sense = network.speed * torque_sign < 0.0;
            if unused > 0.0 && !wrong_turn_sense {
                network.speed += (step * unused).min(0.05) * torque_sign;
            } else {
                let mut change = unused;
                if wrong_turn_sense {
                    change = -total_resistance;
                }
                if change < -network.speed.abs() {
                    change = -network.speed.abs();
                }
                if change < -1e-6 || network.speed.abs() > 1e-6 {
                    let sign = if network.speed < 0.0 { -1.0 } else { 1.0 };
                    network.speed = (network.speed.abs() + step * change).max(1e-6) * sign;
                } else if unused.abs() > 0.0 {
                    network.speed = torque_sign / 1_000_000.0;
                }
            }

            if unused > network.total_available_torque.abs() {
                if total_torque > 0.0 {
                    network.total_available_torque =
                        total_torque.min(network.total_available_torque + step);
                } else {
                    network.total_available_torque = total_torque
                        .min(-1e-8)
                        .max(network.total_available_torque - step);
                }
            } else {
                network.total_available_torque *= 0.9;
            }
            network.turn_dir_cw = network.speed >= 0.0;
        }
        drop(networks);
        drop(states);
        if !changed_block_entities.is_empty() {
            self.broadcast_block_entity_updates(state, &changed_block_entities);
        }
    }

    fn publish_speeds(&self) {
        let networks = self.networks.lock().expect("mechanical networks");
        let states = self.states.lock().expect("mechanical states");
        let mut speeds = HashMap::new();
        for network in networks.values() {
            for pos in &network.nodes {
                if let Some(state) = states.get(pos) {
                    speeds.insert(*pos, network.speed * state.geared_ratio);
                }
            }
        }
        *self.speeds.write().expect("mechanical speeds") = speeds;
    }

    fn tick_secondary(&self, state: &ServerState, tick: i64) {
        let Some(assets) = state.assets.as_deref() else {
            return;
        };
        let loaded = self.loaded_chunks.lock().expect("loaded chunks");
        let nodes = self.known_nodes.read().expect("mechanical nodes").clone();
        let mut states = self.states.lock().expect("mechanical states");
        let mut obstructed_windmills: Vec<(Pos, i32, String)> = Vec::new();

        let windmills: Vec<(Pos, f32)> = nodes
            .iter()
            .filter(|(_, spec)| spec.kind == MechanicalKind::Windmill)
            .map(|(pos, _)| {
                let sail = station_sail_length(state, *pos);
                (*pos, sail * 1.5)
            })
            .collect();

        for (pos, spec) in &nodes {
            if !loaded.contains(&chunk_key(*pos)) {
                continue;
            }
            let node_state = states.entry(*pos).or_default();
            match spec.kind {
                MechanicalKind::Brake => {
                    let engaged = state
                        .stations
                        .station(*pos)
                        .map(|station| station.data().brake_engaged)
                        .unwrap_or(false);
                    // BEBrake.OnEvery50Ms (registered with 100 ms interval).
                    node_state.brake_resistance = (node_state.brake_resistance
                        + 0.1 / if engaged { 20.0 } else { -10.0 })
                        .clamp(0.0, 3.0);
                }
                MechanicalKind::WaterWheel if tick % 50 == 0 => {
                    if !waterwheel_complete(state, *pos) {
                        node_state.water_flow_rate = 0.0;
                    } else {
                        let (flow, blocked, dir) =
                            water_flow_rate(state, assets, *pos, spec.facing);
                        node_state.water_flow_rate = flow;
                        node_state.water_blocked = blocked;
                        if flow > 0.0 {
                            node_state.water_dir = dir;
                        }
                    }
                }
                MechanicalKind::Windmill if tick % 50 == 0 => {
                    node_state.wind_speed = wind_speed(state, *pos);
                    let sail = station_sail_length(state, *pos);
                    if sail > 0.0
                        && (!node_state.wind_initialized
                            || pseudo_random(state.config.seed as u64, tick / 50, *pos) < 0.1)
                    {
                        let radius = sail * 1.5;
                        let mut nearest = f32::MAX;
                        for (other, other_radius) in &windmills {
                            if other == pos {
                                continue;
                            }
                            let dx = (pos.0 - other.0) as f32;
                            let dy = (pos.1 - other.1) as f32;
                            let dz = (pos.2 - other.2) as f32;
                            let distance = (dx * dx + dy * dy + dz * dz).sqrt();
                            nearest = nearest.min((distance - other_radius).max(0.0));
                        }
                        let exposed = nearest < radius;
                        node_state.wind_initialized = true;
                        if node_state.turbulence_exposed != exposed {
                            node_state.turbulence_exposed = exposed;
                            if let Some(station) = state.stations.station(*pos) {
                                let mut data = station.data();
                                data.turbulence_exposed = exposed;
                                data.dirty = true;
                            }
                        }
                        let axis_z = matches!(
                            spec.orientation.as_str(),
                            "north" | "south" | "n" | "s"
                        );
                        if crate::session::windmill_obstructed(
                            state,
                            assets,
                            *pos,
                            axis_z,
                            sail as i32 + 1,
                        ) {
                            if let Some(station) = state.stations.station(*pos) {
                                let mut data = station.data();
                                data.sail_length = 0;
                                data.dirty = true;
                            }
                            let code = assets
                                .block(effective_block_id(state, *pos))
                                .and_then(|block| block.code.clone())
                                .unwrap_or_default();
                            obstructed_windmills.push((*pos, sail as i32, code));
                        }
                    }
                }
                _ => {}
            }
        }
        drop(states);
        for (pos, sail_length, code) in obstructed_windmills {
            crate::session::broadcast_station(state, pos, None);
            let packet = crate::packets::sound(
                "sounds/effect/toolbreak",
                pos.0 as f64 + 0.5,
                pos.1 as f64 + 0.5,
                pos.2 as f64 + 0.5,
                1.0,
                20.0,
                1.0,
                0,
            );
            let frame: std::sync::Arc<[u8]> =
                crate::packets::frame(&packet, state.config.compress_packets()).into();
            state.world.broadcast_around(
                crate::world::Position {
                    x: pos.0 as f64 + 0.5,
                    y: pos.1 as f64 + 0.5,
                    z: pos.2 as f64 + 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                },
                20.0,
                frame,
                None,
            );
            if let Some(stack) = crate::session::windmill_sail_stack(state, &code) {
                for _ in 0..sail_length.max(0) {
                    crate::session::spawn_station_drop(state, stack.clone(), pos, false);
                }
            }
        }
    }

    fn broadcast_networks(&self, state: &ServerState) {
        let networks = self.networks.lock().expect("mechanical networks").clone();
        let mut current = HashSet::new();
        for (id, network) in &networks {
            if !network.fully_loaded || network.nodes.is_empty() {
                continue;
            }
            current.insert(*id);
            let info = NetworkInfo {
                speed: network.speed,
                angle: network.angle,
                total_available_torque: network.total_available_torque,
                network_resistance: network.network_resistance,
                network_torque: network.network_torque,
            };
            state.world.broadcast(
                &crate::packets::custom_packet(23, 0, mech_network_payload(*id, info)),
                None,
            );
        }
        let mut previous = self
            .previous_networks
            .lock()
            .expect("mechanical previous networks");
        for id in previous.iter() {
            if !current.contains(id) {
                state.world.broadcast(
                    &crate::packets::custom_packet(23, 1, network_removed_payload(*id)),
                    None,
                );
            }
        }
        *previous = current;
    }

    fn overheat_tick(&self, state: &ServerState) {
        let networks = self.networks.lock().expect("mechanical networks").clone();
        let mut states = self.states.lock().expect("mechanical states");
        let mut smoke = Vec::new();
        for network in networks.values() {
            if !network.fully_loaded || network.nodes.is_empty() {
                continue;
            }
            for pos in &network.order {
                let Some(node_state) = states.get_mut(pos) else {
                    continue;
                };
                let node_speed = (node_state.geared_ratio * network.speed).abs();
                if node_speed > 4.5 {
                    smoke.push(*pos);
                    if node_speed > 5.5 {
                        node_state.overheat =
                            (node_state.overheat + (node_speed - 2.5) / 10.0).min(1.1);
                    }
                } else {
                    node_state.overheat =
                        (node_state.overheat + (node_speed - 2.5) / 10.0).max(0.0);
                }
                // Vanilla's random branch is disabled until stable
                // (`OnFirePlaced` is commented out); keep the same no-op.
                if node_state.overheat > 1.0
                    && pseudo_random(state.config.seed as u64, self.tick_number.load(Ordering::Relaxed), *pos)
                        < 0.03
                {
                }
            }
        }
        drop(states);
        let compress = state.config.compress_packets();
        for pos in smoke {
            let frame: std::sync::Arc<[u8]> = crate::packets::frame(
                &crate::packets::spawn_particles("simple", smoke_particle_data(pos)),
                compress,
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
                32.0,
                frame,
                None,
            );
        }
    }

    /// Block entities in `chunks`, including the client-side network fields
    /// (`networkid`, `turnDirFromFacing`, `g`).
    pub fn block_entities_in_chunks(
        &self,
        state: &ServerState,
        chunks: &HashSet<ChunkKey>,
    ) -> Vec<proto::BlockEntity> {
        let nodes = self.known_nodes.read().expect("mechanical nodes").clone();
        let states = self.states.lock().expect("mechanical states").clone();
        let positions: Vec<Pos> = nodes
            .keys()
            .copied()
            .filter(|pos| chunks.contains(&chunk_key(*pos)))
            .collect();
        let mut entities = self.block_entities_for_positions(state, &positions, &nodes, &states);
        // Large-gear fake cells are not mechanical nodes but the client needs
        // their MPMultiblock principal to redirect breaking and tooltips.
        let mut seen = HashSet::new();
        for (center, spec) in &nodes {
            if spec.kind != MechanicalKind::LargeGear {
                continue;
            }
            for dx in -1..=1 {
                for dz in -1..=1 {
                    if dx == 0 && dz == 0 {
                        continue;
                    }
                    let part = (center.0 + dx, center.1, center.2 + dz);
                    if !chunks.contains(&chunk_key(part)) || !seen.insert(part) {
                        continue;
                    }
                    if let Some(entity) = multiblock_part_entity(state, part, *center) {
                        entities.push(entity);
                    }
                }
            }
        }
        entities
    }

    /// Build one current block entity for a position (station, official save
    /// entity or generic mechanical entity). Used by coverable axles and other
    /// in-place station changes that need an immediate client update.
    pub fn block_entity_at(
        &self,
        state: &ServerState,
        pos: Pos,
    ) -> Option<proto::BlockEntity> {
        let nodes = self.known_nodes.read().expect("mechanical nodes").clone();
        if !nodes.contains_key(&pos) {
            let assets = state.assets.as_deref()?;
            return generic_mechanical_entity(state, assets, pos);
        }
        let states = self.states.lock().expect("mechanical states").clone();
        self.block_entities_for_positions(state, &[pos], &nodes, &states)
            .into_iter()
            .next()
    }

    pub fn network_block_entities(
        &self,
        state: &ServerState,
        network_id: i64,
    ) -> Vec<proto::BlockEntity> {
        let nodes = self.known_nodes.read().expect("mechanical nodes").clone();
        let states = self.states.lock().expect("mechanical states").clone();
        let positions: Vec<Pos> = {
            let networks = self.networks.lock().expect("mechanical networks");
            networks
                .get(&network_id)
                .map(|network| network.nodes.iter().copied().collect())
                .unwrap_or_default()
        };
        self.block_entities_for_positions(state, &positions, &nodes, &states)
    }

    /// Add the authoritative mechanical fields to any station block entity
    /// before it is sent to clients. Station updates otherwise overwrite the
    /// network id/direction/ratio with a plain entity tree.
    pub fn decorate_block_entity(&self, pos: Pos, entity: &mut proto::BlockEntity) {
        let node_state = self
            .states
            .lock()
            .expect("mechanical states")
            .get(&pos)
            .cloned();
        if let Some(node_state) = node_state {
            inject_network_fields(entity, &node_state);
        }
    }

    fn block_entities_for_positions(
        &self,
        state: &ServerState,
        positions: &[Pos],
        nodes: &HashMap<Pos, NodeSpec>,
        states: &HashMap<Pos, NodeState>,
    ) -> Vec<proto::BlockEntity> {
        let Some(assets) = state.assets.as_deref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for pos in positions {
            let _spec = &nodes[pos];
            let node_state = states.get(pos).cloned().unwrap_or_default();
            let mut entity = if let Some(_station) = state.stations.station(*pos) {
                let id = effective_block_id(state, *pos);
                let Some(code) = assets.block(id).and_then(|block| block.code.as_deref()) else {
                    continue;
                };
                match state.stations.block_entity(*pos, assets, code) {
                    Some(entity) => entity,
                    None => continue,
                }
            } else if state.world.edited_block(*pos).is_none() {
                if let Some(entity) = state
                    .world
                    .official()
                    .and_then(|official| official.block_entity_at(*pos))
                {
                    entity
                } else {
                    match generic_mechanical_entity(state, assets, *pos) {
                        Some(entity) => entity,
                        None => continue,
                    }
                }
            } else {
                match generic_mechanical_entity(state, assets, *pos) {
                    Some(entity) => entity,
                    None => continue,
                }
            };
            inject_network_fields(&mut entity, &node_state);
            out.push(entity);
        }
        out
    }

    fn next_network_id(&self) -> i64 {
        self.next_network_id.fetch_add(1, Ordering::AcqRel)
    }
}

/// `Client request` handling for `MechClientRequestPacket`.
pub fn decode_client_request(data: &[u8]) -> Option<i64> {
    let mut offset = 0usize;
    let mut id = 0i64;
    while offset < data.len() {
        let mut key = 0u64;
        let mut shift = 0;
        loop {
            let byte = *data.get(offset)?;
            offset += 1;
            key |= ((byte & 0x7f) as u64) << shift;
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
        if key & 7 == 0 {
            let mut value = 0u64;
            let mut shift = 0;
            loop {
                let byte = *data.get(offset)?;
                offset += 1;
                value |= ((byte & 0x7f) as u64) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
                shift += 7;
                if shift > 63 {
                    return None;
                }
            }
            if key >> 3 == 1 {
                id = value as i64;
            }
        } else {
            break;
        }
    }
    (id > 0).then_some(id)
}

fn multiblock_part_entity(
    state: &ServerState,
    part: Pos,
    center: Pos,
) -> Option<proto::BlockEntity> {
    let assets = state.assets.as_deref()?;
    let id = effective_block_id(state, part);
    let block = assets.block(id)?;
    if block.blockclass.as_deref() != Some("BlockMPMultiblockGear") {
        return None;
    }
    let code = block.code.clone().unwrap_or_default();
    let tree = vec![
        ("posx".to_string(), crate::treeattr::Attr::Int(part.0)),
        ("posy".to_string(), crate::treeattr::Attr::Int(part.1)),
        ("posz".to_string(), crate::treeattr::Attr::Int(part.2)),
        ("blockCode".to_string(), crate::treeattr::Attr::Str(code)),
        ("cx".to_string(), crate::treeattr::Attr::Int(center.0)),
        ("cy".to_string(), crate::treeattr::Attr::Int(center.1)),
        ("cz".to_string(), crate::treeattr::Attr::Int(center.2)),
    ];
    Some(proto::BlockEntity {
        pos_x: Some(part.0),
        pos_y: Some(part.1),
        pos_z: Some(part.2),
        classname: Some("MPMultiblock".to_string()),
        data: Some(crate::treeattr::encode(&tree)),
    })
}

fn generic_mechanical_entity(
    state: &ServerState,
    assets: &AssetRegistry,
    pos: Pos,
) -> Option<proto::BlockEntity> {
    let id = effective_block_id(state, pos);
    let block = assets.block(id)?;
    let classname = block.entity_class.clone()?;
    let code = block.code.clone().unwrap_or_default();
    let mut tree = vec![
        ("posx".to_string(), crate::treeattr::Attr::Int(pos.0)),
        ("posy".to_string(), crate::treeattr::Attr::Int(pos.1)),
        ("posz".to_string(), crate::treeattr::Attr::Int(pos.2)),
        ("blockCode".to_string(), crate::treeattr::Attr::Str(code)),
    ];
    if let Some(cover) = state.world.cover_at(pos) {
        tree.push((
            "wallStack".to_string(),
            crate::treeattr::Attr::ItemStack(Some(crate::treeattr::ItemStackAttr {
                class: 0,
                id: cover,
                size: 1,
                attributes: Vec::new(),
            })),
        ));
    }
    Some(proto::BlockEntity {
        pos_x: Some(pos.0),
        pos_y: Some(pos.1),
        pos_z: Some(pos.2),
        classname: Some(classname),
        data: Some(crate::treeattr::encode(&tree)),
    })
}

fn inject_network_fields(entity: &mut proto::BlockEntity, node_state: &NodeState) {
    if let Some(data) = entity.data.take() {
        if let Ok((mut tree, _)) = crate::treeattr::decode(&data) {
            let mut set = |key: &str, value: crate::treeattr::Attr| {
                if let Some(entry) = tree.iter_mut().find(|(name, _)| name == key) {
                    entry.1 = value;
                } else {
                    tree.push((key.to_string(), value));
                }
            };
            set(
                "networkid",
                crate::treeattr::Attr::Long(node_state.network_id),
            );
            set(
                "turnDirFromFacing",
                crate::treeattr::Attr::Int(node_state.propagation_dir.index() as i32),
            );
            set("g", crate::treeattr::Attr::Float(node_state.geared_ratio));
            entity.data = Some(crate::treeattr::encode(&tree));
        }
    }
}

fn ensure_mechanical_station(state: &ServerState, pos: Pos, spec: &NodeSpec) {
    if matches!(
        spec.kind,
        MechanicalKind::Pulverizer
            | MechanicalKind::Windmill
            | MechanicalKind::WaterWheel
            | MechanicalKind::CreativeRotor
            | MechanicalKind::Transmission
            | MechanicalKind::Brake
            | MechanicalKind::Toggle
    ) {
        crate::session::ensure_station_for_block(state, pos);
    }
}

fn creative_rotor_settings(state: &ServerState, pos: Pos) -> (i32, i32) {
    state
        .stations
        .station(pos)
        .map(|station| {
            let data = station.data();
            (data.power_setting, data.speed_setting)
        })
        .unwrap_or((3, 3))
}

fn waterwheel_complete(state: &ServerState, pos: Pos) -> bool {
    state
        .stations
        .station(pos)
        .map(|station| {
            let data = station.data();
            data.kind != crate::stations::StationKind::Waterwheel || data.construct_stage >= 6
        })
        .unwrap_or(true)
}

fn station_sail_length(state: &ServerState, pos: Pos) -> f32 {
    state
        .stations
        .station(pos)
        .map(|station| station.data().sail_length)
        .unwrap_or(0)
        .max(0) as f32
}

fn has_connector(
    spec: &NodeSpec,
    face: Face,
    for_block_id: i32,
    nodes: &HashMap<Pos, NodeSpec>,
    pos: Pos,
) -> bool {
    match spec.kind {
        MechanicalKind::Axle
        | MechanicalKind::Transmission
        | MechanicalKind::Toggle
        | MechanicalKind::Pulverizer
        | MechanicalKind::Brake
        | MechanicalKind::Consumer
        | MechanicalKind::ArchimedesScrew
        | MechanicalKind::WaterWheel
        | MechanicalKind::Windmill
        | MechanicalKind::CreativeRotor => spec.faces & bit(face) != 0,
        MechanicalKind::SpurGear => {
            if face != spec.facing {
                for_block_id == spec.block_id && face != spec.facing.opposite()
            } else {
                true
            }
        }
        MechanicalKind::AngledGear => {
            let dirs = spec.orientation.as_bytes();
            if dirs.len() == 1 && spec.facing.is_adjacent(face) {
                return true;
            }
            angled_is_oriented_to(&spec.orientation, face)
        }
        MechanicalKind::LargeGear => {
            if face == Face::Up || face == Face::Down {
                true
            } else {
                nodes
                    .get(&add_face(pos, face))
                    .is_some_and(|other| other.kind == MechanicalKind::AngledGear)
            }
        }
    }
}

fn angled_is_oriented_to(orientation: &str, face: Face) -> bool {
    let dirs = orientation.as_bytes();
    if dirs.is_empty() {
        return false;
    }
    if dirs[0] == face.first_letter() {
        return true;
    }
    if dirs.len() == 1 {
        return false;
    }
    if dirs[0] == dirs[1] {
        return dirs[0] == face.opposite().first_letter();
    }
    dirs[1] == face.first_letter()
}

fn angled_facings(orientation: &str) -> Vec<Face> {
    let dirs = orientation.as_bytes();
    let mut facings: Vec<Face> = dirs
        .iter()
        .filter_map(|letter| Face::from_first_letter(*letter))
        .collect();
    if facings.len() == 2 && facings[0] == facings[1] {
        facings[1] = facings[0].opposite();
    }
    facings
}

fn angled_turn_dirs(orientation: &str) -> (Option<Face>, Option<Face>) {
    match orientation {
        "es" => (Some(Face::East), Some(Face::South)),
        "ws" => (Some(Face::West), Some(Face::South)),
        "nw" => (Some(Face::North), Some(Face::West)),
        "sd" => (Some(Face::South), Some(Face::Down)),
        "ed" => (Some(Face::East), Some(Face::Down)),
        "wd" => (Some(Face::West), Some(Face::Down)),
        "nd" => (Some(Face::North), Some(Face::Down)),
        "nu" => (Some(Face::North), Some(Face::Up)),
        "eu" => (Some(Face::East), Some(Face::Up)),
        "su" => (Some(Face::South), Some(Face::Up)),
        "wu" => (Some(Face::West), Some(Face::Up)),
        "en" => (Some(Face::East), Some(Face::North)),
        _ => (None, None),
    }
}

fn get_exits(
    spec: &NodeSpec,
    node_state: &NodeState,
    path: PowerPath,
    nodes: &HashMap<Pos, NodeSpec>,
    pos: Pos,
) -> Vec<PowerPath> {
    match spec.kind {
        MechanicalKind::WaterWheel => default_exits(path, pos),
        MechanicalKind::Windmill
        | MechanicalKind::CreativeRotor
        | MechanicalKind::Consumer => Vec::new(),
        MechanicalKind::Transmission => {
            if !node_state.engaged {
                return Vec::new();
            }
            default_exits(path, pos)
        }
        MechanicalKind::SpurGear => spur_gear_exits(spec, node_state, path, nodes, pos),
        MechanicalKind::AngledGear => angled_gear_exits(spec, node_state, path),
        MechanicalKind::LargeGear => large_gear_exits(path, nodes, pos),
        _ => default_exits(path, pos),
    }
}

fn default_exits(path: PowerPath, pos: Pos) -> Vec<PowerPath> {
    vec![
        path,
        PowerPath {
            out_facing: path.out_facing.opposite(),
            invert: !path.invert,
            gearing_ratio: path.gearing_ratio,
            from_pos: Some(pos),
            turn_dir: None,
        },
    ]
}

fn spur_gear_exits(
    spec: &NodeSpec,
    node_state: &NodeState,
    path: PowerPath,
    nodes: &HashMap<Pos, NodeSpec>,
    pos: Pos,
) -> Vec<PowerPath> {
    let facing = spec.facing;
    let (left, right, above, below) = if facing.is_horizontal() {
        if path.out_facing.opposite() == facing {
            (
                path.out_facing.clockwise().unwrap_or(Face::North),
                path.out_facing.counter_clockwise().unwrap_or(Face::South),
                Face::Up,
                Face::Down,
            )
        } else {
            (
                facing.clockwise().unwrap_or(Face::North),
                facing.counter_clockwise().unwrap_or(Face::South),
                Face::Up,
                Face::Down,
            )
        }
    } else {
        (Face::West, Face::East, Face::North, Face::South)
    };
    let same = |face: Face| {
        nodes
            .get(&add_face(pos, face))
            .is_some_and(|other| other.block_id == spec.block_id)
    };
    let do_left = same(left);
    let do_right = same(right);
    let do_above = same(above);
    let do_below = same(below);

    let axial = if path.out_facing.opposite() == facing {
        path
    } else {
        path.propagated_clone(
            facing,
            path.invert,
            Some(node_state.propagation_dir),
            None,
        )
    };
    let side = |face: Face| {
        path.propagated_clone(
            face,
            !path.invert,
            Some(node_state.propagation_dir.opposite()),
            None,
        )
    };

    let mut bools: u8 = 0;
    if do_left {
        bools |= 1;
    }
    if do_right {
        bools |= 2;
    }
    if do_above {
        bools |= 4;
    }
    if do_below {
        bools |= 8;
    }
    if bools == 0 {
        return vec![axial];
    }
    if bools.count_ones() == 1 {
        let dir = match bools {
            1 => left,
            2 => right,
            4 => above,
            _ => below,
        };
        return vec![axial, side(dir)];
    }
    let mut paths = vec![axial];
    if do_left {
        paths.push(side(left));
    }
    if do_right {
        paths.push(side(right));
    }
    if do_above {
        paths.push(side(above));
    }
    if do_below {
        paths.push(side(below));
    }
    paths
}

fn large_gear_exits(
    path: PowerPath,
    nodes: &HashMap<Pos, NodeSpec>,
    pos: Pos,
) -> Vec<PowerPath> {
    let has_gear = |face: Face| {
        nodes
            .get(&add_face(pos, face))
            .is_some_and(|other| other.kind == MechanicalKind::AngledGear)
    };
    if path.out_facing == Face::Up || path.out_facing == Face::Down {
        let mut paths = vec![
            path,
            PowerPath {
                out_facing: path.out_facing.opposite(),
                invert: !path.invert,
                gearing_ratio: path.gearing_ratio,
                from_pos: None,
                turn_dir: None,
            },
        ];
        let side_invert = (path.out_facing == Face::Down) ^ path.invert;
        for face in HORIZONTAL_FACES {
            if has_gear(face) {
                paths.push(PowerPath {
                    out_facing: face,
                    invert: side_invert,
                    gearing_ratio: path.gearing_ratio * LARGE_GEAR_RATIO,
                    from_pos: None,
                    turn_dir: None,
                });
            }
        }
        return paths;
    }

    let invert = path.is_inverted_towards(pos);
    let mut paths = vec![
        PowerPath {
            out_facing: Face::Down,
            invert,
            gearing_ratio: path.gearing_ratio / LARGE_GEAR_RATIO,
            from_pos: None,
            turn_dir: None,
        },
        PowerPath {
            out_facing: Face::Up,
            invert: !invert,
            gearing_ratio: path.gearing_ratio / LARGE_GEAR_RATIO,
            from_pos: None,
            turn_dir: None,
        },
    ];
    let sides_invert = (path.out_facing == Face::Down) ^ !invert;
    for face in HORIZONTAL_FACES {
        if has_gear(face) {
            paths.push(PowerPath {
                out_facing: face,
                invert: sides_invert,
                gearing_ratio: path.gearing_ratio,
                from_pos: None,
                turn_dir: None,
            });
        }
    }
    paths
}

fn angled_gear_exits(spec: &NodeSpec, node_state: &NodeState, path: PowerPath) -> Vec<PowerPath> {
    let orientation = &spec.orientation;
    let dirs = orientation.as_bytes();
    if dirs.len() < 2 || dirs[0] != dirs[1] {
        let mut invert = path.invert;
        let mut connectors = angled_facings(orientation);
        let mut input_side = path.out_facing;
        if !connectors.contains(&input_side) {
            input_side = input_side.opposite();
            invert = !invert;
        }
        connectors.retain(|face| *face != input_side);
        connectors
            .into_iter()
            .map(|path_facing| PowerPath {
                out_facing: path_facing,
                invert: if path_facing == input_side {
                    invert
                } else {
                    !invert
                },
                gearing_ratio: node_state.geared_ratio,
                from_pos: None,
                turn_dir: None,
            })
            .collect()
    } else {
        let orientation_face = spec.facing;
        vec![
            PowerPath {
                out_facing: orientation_face.opposite(),
                invert: if orientation_face == path.out_facing {
                    !path.invert
                } else {
                    path.invert
                },
                gearing_ratio: node_state.geared_ratio,
                from_pos: None,
                turn_dir: None,
            },
            PowerPath {
                out_facing: orientation_face,
                invert: if orientation_face == path.out_facing {
                    path.invert
                } else {
                    !path.invert
                },
                gearing_ratio: node_state.geared_ratio,
                from_pos: None,
                turn_dir: None,
            },
        ]
    }
}

fn set_propagation_direction(
    pos: Pos,
    spec: &NodeSpec,
    node_state: &mut NodeState,
    path: PowerPath,
    network: &mut Network,
) {
    match spec.kind {
        MechanicalKind::LargeGear => {
            let mut turn_dir = path.network_dir();
            if turn_dir != Face::Up && turn_dir != Face::Down {
                turn_dir = if path.is_inverted_towards(pos) {
                    Face::Up
                } else {
                    Face::Down
                };
                node_state.geared_ratio = path.gearing_ratio / LARGE_GEAR_RATIO;
            } else {
                node_state.geared_ratio = path.gearing_ratio;
            }
            apply_direction_reversal(node_state, turn_dir, network);
            node_state.propagation_dir = turn_dir;
        }
        MechanicalKind::AngledGear => {
            let mut turn_dir = path.network_dir();
            let (turn_dir1, turn_dir2) = angled_turn_dirs(&spec.orientation);
            if let (Some(first), Some(second)) = (turn_dir1, turn_dir2) {
                if turn_dir == first {
                    turn_dir = second.opposite();
                } else if turn_dir == second {
                    turn_dir = first.opposite();
                } else if turn_dir == second.opposite() {
                    turn_dir = first;
                } else if turn_dir == first.opposite() {
                    turn_dir = second;
                }
            }
            apply_direction_reversal(node_state, turn_dir, network);
            node_state.propagation_dir = turn_dir;
            node_state.geared_ratio = path.gearing_ratio;
        }
        _ => {
            let turn_dir = path.network_dir();
            apply_direction_reversal(node_state, turn_dir, network);
            node_state.propagation_dir = turn_dir;
            node_state.geared_ratio = path.gearing_ratio;
        }
    }
}

fn apply_direction_reversal(node_state: &mut NodeState, turn_dir: Face, network: &mut Network) {
    if node_state.network_id != 0 && node_state.propagation_dir == turn_dir.opposite() {
        if !network.direction_has_reversed {
            network.turn_dir_cw = !network.turn_dir_cw;
        }
        network.direction_has_reversed = true;
    }
}

fn choose_source(sources: &[Pos], base: Option<&Network>) -> Pos {
    if let Some(base) = base {
        for pos in &base.order {
            if sources.contains(pos) {
                return *pos;
            }
        }
    }
    let mut sorted = sources.to_vec();
    sorted.sort_unstable();
    sorted[0]
}

fn start_source(
    network: &mut Network,
    root: Pos,
    nodes: &HashMap<Pos, NodeSpec>,
    states: &mut HashMap<Pos, NodeState>,
) {
    let spec = &nodes[&root];
    let node_state = states.get_mut(&root).expect("source state");
    let propagation = if spec.kind == MechanicalKind::WaterWheel && node_state.water_dir < 0.0 {
        spec.facing.opposite()
    } else {
        spec.facing
    };
    node_state.network_id = network.id;
    node_state.propagation_dir = propagation;
    node_state.geared_ratio = 1.0;
    network.nodes.insert(root);
    network.order.push(root);
    apply_join_cap(network, spec, node_state);

    let path = PowerPath {
        out_facing: propagation,
        invert: false,
        gearing_ratio: 1.0,
        from_pos: None,
        turn_dir: None,
    };

    // Power producers spread from their output face. Waterwheels additionally
    // connect the opposite axle end (BEBehaviorMPWaterWheel.CreateJoin...).
    let exits: Vec<PowerPath> = if spec.kind == MechanicalKind::WaterWheel {
        vec![
            path,
            PowerPath {
                out_facing: propagation.opposite(),
                invert: true,
                gearing_ratio: 1.0,
                from_pos: Some(root),
                turn_dir: None,
            },
        ]
    } else {
        vec![path]
    };

    for exit in exits {
        let next = add_face(root, exit.out_facing);
        let Some(other) = nodes.get(&next) else {
            continue;
        };
        if has_connector(other, exit.out_facing.opposite(), spec.block_id, nodes, next) {
            join_and_spread(network, next, exit, nodes, states);
        }
    }

}

fn apply_join_cap(network: &mut Network, spec: &NodeSpec, node_state: &NodeState) {
    if spec.kind.scales_on_join() {
        let speed = (network.speed * node_state.geared_ratio).abs() * 1.6;
        if speed > 1.0 {
            network.speed /= speed;
        }
    }
}

fn join_and_spread(
    network: &mut Network,
    pos: Pos,
    path: PowerPath,
    nodes: &HashMap<Pos, NodeSpec>,
    states: &mut HashMap<Pos, NodeState>,
) {
    let spec = nodes[&pos].clone();
    {
        let node_state = states.get_mut(&pos).expect("node state");
        if node_state.network_id == network.id {
            return;
        }
        set_propagation_direction(pos, &spec, node_state, path, network);
        node_state.network_id = network.id;
        network.nodes.insert(pos);
        network.order.push(pos);
        apply_join_cap(network, &spec, node_state);
    }
    let exits = {
        let node_state = states.get(&pos).expect("node state");
        get_exits(&spec, node_state, path, nodes, pos)
    };
    for exit in exits {
        let next = add_face(pos, exit.out_facing);
        let Some(other) = nodes.get(&next) else {
            continue;
        };
        if has_connector(other, exit.out_facing.opposite(), spec.block_id, nodes, next) {
            join_and_spread(network, next, exit, nodes, states);
        }
    }
}

fn node_torque(
    state: &ServerState,
    pos: Pos,
    spec: &NodeSpec,
    node_state: &mut NodeState,
    node_speed: f32,
) -> (f32, f32) {
    match spec.kind {
        MechanicalKind::WaterWheel => {
            let target = node_state.water_flow_rate.min(0.3);
            let torque_factor = node_state.water_flow_rate;
            let base_resistance = if node_state.water_blocked {
                1.0
            } else {
                WATERWHEEL_RESISTANCE
            };
            rotor_torque(
                spec,
                node_state,
                node_speed,
                target,
                torque_factor,
                base_resistance,
                0.05,
            )
        }
        MechanicalKind::Windmill => {
            let target = node_state.wind_speed.min(0.6);
            let sail_length = station_sail_length(state, pos);
            let torque_factor = sail_length / 4.0
                * spec.power_mul
                * if node_state.turbulence_exposed { 0.5 } else { 1.0 };
            rotor_torque(
                spec,
                node_state,
                node_speed,
                target,
                torque_factor,
                WINDMILL_RESISTANCE,
                0.05,
            )
        }
        MechanicalKind::CreativeRotor => {
            let (power, speed) = creative_rotor_settings(state, pos);
            rotor_torque(
                spec,
                node_state,
                node_speed,
                0.1 * speed as f32,
                0.5 * power as f32,
                CREATIVE_ROTOR_RESISTANCE,
                1.0,
            )
        }
        _ => (
            0.0,
            node_resistance(state, pos, spec, node_state),
        ),
    }
}

fn rotor_torque(
    spec: &NodeSpec,
    node_state: &mut NodeState,
    node_speed: f32,
    target_speed: f32,
    torque_factor: f32,
    resistance_base: f32,
    acceleration: f32,
) -> (f32, f32) {
    node_state.capable_speed += (target_speed - node_state.capable_speed) * acceleration;
    let dir = if node_state.propagation_dir == spec.facing {
        1.0
    } else {
        -1.0
    };
    let abs_speed = node_speed.abs();
    let excess_speed = abs_speed - node_state.capable_speed;
    let wrong_direction = dir * node_speed < 0.0;
    let resistance = if wrong_direction {
        resistance_base * torque_factor * (0.8f32).min(abs_speed * 400.0)
    } else if excess_speed > 0.0 {
        resistance_base * (0.2f32).min(excess_speed * excess_speed * 80.0)
    } else {
        0.0
    };
    let power = if wrong_direction {
        node_state.capable_speed
    } else {
        node_state.capable_speed - abs_speed
    };
    (power.max(0.0) * torque_factor * dir, resistance)
}

fn node_resistance(
    state: &ServerState,
    pos: Pos,
    spec: &NodeSpec,
    node_state: &NodeState,
) -> f32 {
    match spec.kind {
        MechanicalKind::Axle
        | MechanicalKind::Transmission
        | MechanicalKind::SpurGear
        | MechanicalKind::AngledGear => AXLE_RESISTANCE,
        MechanicalKind::LargeGear => LARGE_GEAR_RESISTANCE,
        MechanicalKind::Toggle => {
            if toggle_has_hammer(state, pos, spec) {
                TOGGLE_HAMMER_RESISTANCE
            } else {
                AXLE_RESISTANCE
            }
        }
        MechanicalKind::Brake => node_state.brake_resistance,
        MechanicalKind::Pulverizer => state
            .stations
            .station(pos)
            .map(|station| {
                if station.data().has_axle {
                    PULVERIZER_RESISTANCE
                } else {
                    PULVERIZER_IDLE_RESISTANCE
                }
            })
            .unwrap_or(PULVERIZER_IDLE_RESISTANCE),
        MechanicalKind::Consumer | MechanicalKind::ArchimedesScrew => spec.resistance,
        MechanicalKind::WaterWheel | MechanicalKind::Windmill | MechanicalKind::CreativeRotor => {
            WATERWHEEL_RESISTANCE
        }
    }
}

fn toggle_has_hammer(state: &ServerState, pos: Pos, spec: &NodeSpec) -> bool {
    let face = spec.facing;
    let Some(left) = face.clockwise() else {
        return false;
    };
    let Some(right) = face.counter_clockwise() else {
        return false;
    };
    for side in [left, right] {
        let neighbour = add_face(pos, side);
        if state.stations.station(neighbour).is_none() {
            crate::session::ensure_station_for_block(state, neighbour);
        }
        if let Some(station) = state.stations.station(neighbour) {
            let data = station.data();
            if data.kind == crate::stations::StationKind::HelveHammer && data.hammer_stack.is_some()
            {
                return true;
            }
        }
    }
    false
}

fn node_spec(block: &vs_proto::BlockType) -> Option<NodeSpec> {
    let class = block.blockclass.as_deref()?;
    let code = block.code.as_deref().unwrap_or_default();
    let short = code.rsplit(':').next().unwrap_or(code);
    let suffix = short.rsplit('-').next().unwrap_or(short);
    let behavior = |name: &str| -> Option<serde_json::Value> {
        let text = block.entity_behaviors.as_deref()?;
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        value
            .as_array()?
            .iter()
            .find(|entry| entry.get("Name").and_then(|name| name.as_str()) == Some(name))
            .and_then(|entry| entry.get("properties"))
            .cloned()
    };
    let make = |kind, faces: u8, facing, resistance, power_mul| {
        Some(NodeSpec {
            kind,
            block_id: block.block_id.unwrap_or(0),
            orientation: suffix.to_string(),
            facing,
            faces,
            resistance,
            power_mul,
        })
    };
    match class {
        "BlockWaterwheel" => {
            let side = Face::from_code(suffix)?;
            make(
                MechanicalKind::WaterWheel,
                face_mask(&[side, side.opposite()]),
                side.opposite(),
                WATERWHEEL_RESISTANCE,
                1.0,
            )
        }
        "BlockWindmillRotor" => {
            let side = Face::from_code(suffix)?;
            let power_mul = behavior("MPWindmillRotor")
                .and_then(|value| {
                    value
                        .get("powerMulByType")
                        .and_then(|values| values.as_object())
                        .and_then(|values| {
                            let mut best: Option<(usize, f32)> = None;
                            for (pattern, number) in values {
                                if let Some(prefix) = pattern.strip_suffix('*') {
                                    if short.starts_with(prefix) {
                                        let score = prefix.len();
                                        if best.is_none_or(|(current, _)| score > current) {
                                            best = Some((score, number.as_f64().unwrap_or(1.0) as f32));
                                        }
                                    }
                                }
                            }
                            best.map(|(_, value)| value)
                        })
                        .or_else(|| {
                            value
                                .get("powerMul")
                                .and_then(|number| number.as_f64())
                                .map(|number| number as f32)
                        })
                })
                .unwrap_or(1.0);
            make(
                MechanicalKind::Windmill,
                bit(side.opposite()),
                side.opposite(),
                WINDMILL_RESISTANCE,
                power_mul,
            )
        }
        "BlockCreativeRotor" => {
            let side = Face::from_code(suffix)?;
            make(
                MechanicalKind::CreativeRotor,
                bit(side.opposite()),
                side.opposite(),
                CREATIVE_ROTOR_RESISTANCE,
                1.0,
            )
        }
        "BlockAxle" => {
            let faces = axis_mask(suffix)?;
            make(
                MechanicalKind::Axle,
                faces,
                Face::from_code(suffix).unwrap_or(Face::North),
                AXLE_RESISTANCE,
                1.0,
            )
        }
        "BlockTransmission" => {
            let faces = axis_mask(suffix)?;
            make(
                MechanicalKind::Transmission,
                faces,
                Face::from_code(&suffix[..1]).unwrap_or(Face::North),
                AXLE_RESISTANCE,
                1.0,
            )
        }
        "BlockToggle" => {
            let faces = axis_mask(suffix)?;
            make(
                MechanicalKind::Toggle,
                faces,
                Face::from_code(&suffix[..1]).unwrap_or(Face::North),
                AXLE_RESISTANCE,
                1.0,
            )
        }
        "BlockBrake" => {
            let side = Face::from_code(suffix)?;
            let left = side.clockwise()?;
            let right = side.counter_clockwise()?;
            make(
                MechanicalKind::Brake,
                face_mask(&[left, right]),
                side,
                0.0,
                1.0,
            )
        }
        "BlockSpurGear" => {
            let face = Face::from_code(&suffix[..1])?;
            make(
                MechanicalKind::SpurGear,
                bit(face),
                face,
                AXLE_RESISTANCE,
                1.0,
            )
        }
        "BlockAngledGears" => {
            let face = Face::from_code(&suffix[..1])?;
            make(
                MechanicalKind::AngledGear,
                face_mask(&angled_facings(suffix)),
                face,
                AXLE_RESISTANCE,
                1.0,
            )
        }
        "BlockLargeGear3m" => make(
            MechanicalKind::LargeGear,
            face_mask(&ALL_FACES),
            Face::Up,
            LARGE_GEAR_RESISTANCE,
            1.0,
        ),
        "BlockMPConsumer" => {
            let side = Face::from_code(suffix)?;
            let resistance = behavior("MPConsumer")
                .and_then(|value| value.get("resistance").and_then(|value| value.as_f64()))
                .unwrap_or(0.1) as f32;
            make(MechanicalKind::Consumer, bit(side), side, resistance, 1.0)
        }
        "BlockQuern" => {
            let resistance = behavior("MPConsumer")
                .and_then(|value| value.get("resistance").and_then(|value| value.as_f64()))
                .unwrap_or(0.1) as f32;
            make(
                MechanicalKind::Consumer,
                face_mask(&[Face::Up, Face::Down]),
                Face::Up,
                resistance,
                1.0,
            )
        }
        "BlockGrindingWheel" => {
            let side = Face::from_code(suffix)?;
            let left = side.clockwise()?;
            let right = side.counter_clockwise()?;
            let resistance = behavior("MPConsumer")
                .and_then(|value| value.get("resistance").and_then(|value| value.as_f64()))
                .unwrap_or(0.1) as f32;
            make(
                MechanicalKind::Consumer,
                face_mask(&[left, right]),
                side,
                resistance,
                1.0,
            )
        }
        "BlockPulverizer" => {
            let side = Face::from_code(suffix)?;
            let faces = face_mask(&ALL_FACES) & !bit(side) & !bit(side.opposite());
            make(
                MechanicalKind::Pulverizer,
                faces,
                side,
                PULVERIZER_RESISTANCE,
                1.0,
            )
        }
        "BlockArchimedesScrew" => {
            let resistance = behavior("MPArchimedesScrew")
                .and_then(|value| value.get("resistance").and_then(|value| value.as_f64()))
                .unwrap_or(0.015) as f32;
            make(
                MechanicalKind::ArchimedesScrew,
                face_mask(&[Face::Up, Face::Down]),
                Face::Up,
                resistance,
                1.0,
            )
        }
        _ => None,
    }
}

fn axis_mask(code: &str) -> Option<u8> {
    Some(match code {
        "ns" => face_mask(&[Face::North, Face::South]),
        "we" => face_mask(&[Face::East, Face::West]),
        "ud" => face_mask(&[Face::Up, Face::Down]),
        _ => return None,
    })
}

fn water_flow_rate(
    state: &ServerState,
    assets: &AssetRegistry,
    pos: Pos,
    facing: Face,
) -> (f32, bool, f32) {
    let wheel = facing.clockwise().or_else(|| facing.counter_clockwise());
    let Some(wheel) = wheel else {
        return (0.0, true, 0.0);
    };
    let (wheel_x, _, wheel_z) = wheel.offset();
    let axial = facing.offset();
    let axial = (axial.0 as f32, axial.1 as f32, axial.2 as f32);
    let radius = 1;
    let points = 4 + radius * 4;
    let mut moment = 0.0f32;
    let mut first_water: Option<(Pos, i32)> = None;
    let mut first_push: Option<(f32, f32, f32)> = None;
    let mut first_water_level = 0;
    let mut last_water: Option<(Pos, i32)> = None;
    let mut last_push: Option<(f32, f32, f32)> = None;
    let mut last_water_level = 0;
    for index in 0..points {
        let angle = TAU * index as f32 / points as f32;
        let radius_f = radius as f32 + 0.5;
        let mut dx = (angle.sin() * radius_f) as i32;
        let dy = (angle.cos() * radius_f) as i32;
        let dz = dx * wheel_z;
        dx *= wheel_x;
        let sample = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
        let solid_id = effective_block_id(state, sample);
        let Some(solid) = assets.block(solid_id) else {
            continue;
        };
        let block_side = if dy.abs() >= (dx + dz).abs() {
            if dy > 0 {
                Face::Down
            } else {
                Face::Up
            }
        } else if dx == 0 {
            if dz > 0 {
                Face::North
            } else {
                Face::South
            }
        } else if dx > 0 {
            Face::West
        } else {
            Face::East
        };
        if solid
            .side_solid_flags
            .get(block_side.index())
            .copied()
            .unwrap_or(0)
            != 0
        {
            return (0.0, true, 0.0);
        }

        let (fluid_id, fluid) = if is_fluid_block(solid) {
            (solid_id, solid)
        } else {
            let fluid_id = fluid_block_id(state, sample);
            let Some(fluid) = assets.block(fluid_id) else {
                continue;
            };
            (fluid_id, fluid)
        };
        if fluid_id == 0 {
            continue;
        }
        let code = fluid.code.as_deref().unwrap_or_default();
        if !code.contains("water") || code.contains("-still-") {
            continue;
        }
        let speed = block_attribute_f32(fluid, "flowspeed")
            .or_else(|| block_attribute_f32(fluid, "flowSpeed"))
            .unwrap_or(0.0);
        if speed <= 1.5 {
            continue;
        }
        let Some(push) = block_push_vector(fluid, code) else {
            continue;
        };
        let len = ((dx * dx + dy * dy + dz * dz) as f32).sqrt();
        if len <= 0.0 {
            continue;
        }
        let n = (dx as f32 / len, dy as f32 / len, dz as f32 / len);
        let cross = (
            n.1 * axial.2 - n.2 * axial.1,
            n.2 * axial.0 - n.0 * axial.2,
            n.0 * axial.1 - n.1 * axial.0,
        );
        moment += cross.0 * push.0 + cross.1 * push.1 + cross.2 * push.2;
        last_water = Some((sample, fluid_id));
        last_push = Some(push);
        last_water_level = code
            .rsplit('-')
            .next()
            .and_then(|part| part.parse::<i32>().ok())
            .unwrap_or(0);
        if first_water.is_none() {
            first_water = Some((sample, fluid_id));
            first_push = Some(push);
            first_water_level = last_water_level;
        }
    }
    moment *= radius as f32;
    if moment > 0.0 {
        last_water = first_water;
        last_push = first_push;
        last_water_level = first_water_level;
    }
    if let Some((water_pos, _)) = last_water {
        // BEBehaviorMPWaterWheel.CheckWater converts rapid water at the wheel
        // exit back to normal water so the rapids do not eat the whole stream.
        let mut pos = add_face(water_pos, Face::Down);
        if !replace_rapid_water(state, assets, pos) && last_water_level > 1 {
            pos = add_face(water_pos, Face::Up);
            if let Some((px, _, pz)) = last_push {
                let len = (px * px + pz * pz).sqrt();
                if len > 0.0 {
                    let (px, pz) = (px / len, pz / len);
                    let mut next = (
                        pos.0 + (px * 1.5) as i32,
                        pos.1,
                        pos.2 + (pz * 1.5) as i32,
                    );
                    if !replace_rapid_water(state, assets, next)
                        && px.abs() + pz.abs() > 1.0
                    {
                        next.0 = pos.0;
                        if !replace_rapid_water(state, assets, next) {
                            next.0 = pos.0 + px as i32;
                            next.2 = pos.2;
                            replace_rapid_water(state, assets, next);
                        }
                    }
                }
            }
        }
    }
    let flow_rate = (moment * 750.0).abs();
    let torque_dir = if moment > 0.0 {
        -1.0
    } else if moment < 0.0 {
        1.0
    } else {
        0.0
    };
    (flow_rate, false, torque_dir)
}

fn short_code(code: &str) -> &str {
    code.rsplit(':').next().unwrap_or(code)
}

fn replace_rapid_water(state: &ServerState, assets: &AssetRegistry, pos: Pos) -> bool {
    let fluid_id = fluid_block_id(state, pos);
    if fluid_id == 0 {
        return false;
    }
    let Some(block) = assets.block(fluid_id) else {
        return false;
    };
    let code = block.code.as_deref().unwrap_or_default();
    let short = short_code(code);
    if !short.starts_with("rapidwater-") {
        return false;
    }
    let normal = format!("water-{}", &short["rapidwater-".len()..]);
    let Some(normal) = assets.block_by_code(&normal).and_then(|block| block.block_id) else {
        return false;
    };
    state.world.set_liquid_block(pos, normal);
    state.world.broadcast_fluid_edit(pos, normal, None);
    state
        .worldsim
        .schedule(pos, crate::worldsim::TickKind::Fluid, 2);
    for face in HORIZONTAL_FACES {
        state
            .worldsim
            .schedule(add_face(pos, face), crate::worldsim::TickKind::Fluid, 2);
    }
    true
}

fn is_fluid_block(block: &vs_proto::BlockType) -> bool {
    let code = block.code.as_deref().unwrap_or_default();
    code.contains("water") || code.contains("lava")
}

fn fluid_block_id(state: &ServerState, pos: Pos) -> i32 {
    if let Some(id) = state.world.liquid_edit(pos) {
        if id != 0 {
            return id;
        }
    }
    if let Some(id) = state.world.official_fluid_block(pos) {
        if id != 0 {
            return id;
        }
    }
    state.world.generated_fluid_block(pos).unwrap_or(0)
}

fn block_attribute_f32(block: &vs_proto::BlockType, key: &str) -> Option<f32> {
    let attributes = block.attributes.as_deref()?;
    let value: serde_json::Value = serde_json::from_str(attributes).ok()?;
    value.get(key)?.as_f64().map(|value| value as f32)
}

fn block_push_vector(block: &vs_proto::BlockType, code: &str) -> Option<(f32, f32, f32)> {
    let attributes = block.attributes.as_deref()?;
    let value: serde_json::Value = serde_json::from_str(attributes).ok()?;
    if let Some(push) = value.get("pushVector") {
        return Some((
            push.get("x")?.as_f64()? as f32,
            push.get("y")?.as_f64()? as f32,
            push.get("z")?.as_f64()? as f32,
        ));
    }
    let short = code.rsplit(':').next().unwrap_or(code);
    if let Some(push_vectors) = value.get("pushVectorByType").and_then(|value| value.as_object()) {
        let mut best: Option<(usize, (f32, f32, f32))> = None;
        for (pattern, push) in push_vectors {
            let Some(prefix) = pattern.strip_suffix('*') else {
                continue;
            };
            if short.starts_with(prefix) {
                let vector = (
                    push.get("x").and_then(|value| value.as_f64()).unwrap_or(0.0) as f32,
                    push.get("y").and_then(|value| value.as_f64()).unwrap_or(0.0) as f32,
                    push.get("z").and_then(|value| value.as_f64()).unwrap_or(0.0) as f32,
                );
                if best.is_none_or(|(score, _)| prefix.len() > score) {
                    best = Some((prefix.len(), vector));
                }
            }
        }
        if let Some((_, vector)) = best {
            return Some(vector);
        }
    }
    None
}

fn wind_speed(state: &ServerState, pos: Pos) -> f32 {
    if let Some(speed) = state.weather.wind_speed_at(
        state,
        crate::world::Position {
            x: pos.0 as f64,
            y: pos.1 as f64,
            z: pos.2 as f64,
            yaw: 0.0,
            pitch: 0.0,
        },
    ) {
        return speed;
    }
    let strength = wind_pattern_strength(
        state.world.total_seconds() as f64 / 3600.0,
        state.config.seed as u64,
    );
    let height = pos.1 as f32;
    let mut speed = if height > SEA_LEVEL {
        strength * (0.9 + (height - SEA_LEVEL) / 100.0).max(1.0)
    } else {
        strength / (1.0 + (SEA_LEVEL - height) / 4.0)
    };
    if speed > 1.5 {
        speed = 1.5;
    }
    speed
}

/// Values from `assets/game/config/windpatterns/*.json`. The pattern sequence
/// is deterministic from the world seed because the full weather simulation
/// (region weather RNG + SimplexNoise strength noise) is not ported.
struct WindPattern {
    weight: f32,
    duration_avg: f32,
    duration_var: f32,
    strength_avg: f32,
    strength_var: f32,
}

const WIND_PATTERNS: &[WindPattern] = &[
    WindPattern {
        weight: 1.0,
        duration_avg: 6.0,
        duration_var: 12.0,
        strength_avg: 0.0,
        strength_var: 0.05,
    },
    WindPattern {
        weight: 1.0,
        duration_avg: 6.0,
        duration_var: 48.0,
        strength_avg: 0.15,
        strength_var: 0.05,
    },
    WindPattern {
        weight: 1.0,
        duration_avg: 6.0,
        duration_var: 24.0,
        strength_avg: 0.3,
        strength_var: 0.05,
    },
    WindPattern {
        weight: 1.0,
        duration_avg: 6.0,
        duration_var: 36.0,
        strength_avg: 0.6,
        strength_var: 0.15,
    },
    WindPattern {
        weight: 0.4,
        duration_avg: 4.0,
        duration_var: 6.0,
        strength_avg: 1.0,
        strength_var: 0.1,
    },
];

fn wind_pattern_strength(total_hours: f64, seed: u64) -> f32 {
    let total_weight: f32 = WIND_PATTERNS.iter().map(|pattern| pattern.weight).sum();
    let mut start = 0.0f64;
    let mut index = 0u64;
    loop {
        let choice = mix_unit(seed, index * 3 + 1) * total_weight;
        let mut selected = 0usize;
        let mut accumulated = 0.0f32;
        for (position, pattern) in WIND_PATTERNS.iter().enumerate() {
            accumulated += pattern.weight;
            if choice <= accumulated {
                selected = position;
                break;
            }
        }
        let pattern = &WIND_PATTERNS[selected];
        let duration_roll = mix_unit(seed, index * 3 + 2);
        let duration =
            (pattern.duration_avg + pattern.duration_var * duration_roll * duration_roll) as f64;
        if total_hours < start + duration {
            let strength_roll = mix_unit(seed, index * 3 + 3);
            return pattern.strength_avg + pattern.strength_var * strength_roll * strength_roll;
        }
        start += duration;
        index += 1;
        if index > 1_000_000 {
            return 0.0;
        }
    }
}

fn mix_unit(seed: u64, value: u64) -> f32 {
    let mut z = seed.wrapping_add(value.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z >> 40) as f32 / ((1u64 << 24) as f32)
}

fn pseudo_random(seed: u64, tick: i64, pos: Pos) -> f32 {
    let value = (pos.0 as i64 as u64)
        .wrapping_mul(0x9e37_79b9)
        .wrapping_add((pos.2 as i64 as u64).wrapping_mul(0x85eb_ca6b))
        .wrapping_add((pos.1 as i64 as u64).wrapping_mul(0xc2b2_ae35))
        .wrapping_add(tick as u64);
    mix_unit(seed, value)
}

/// Vanilla `MechanicalPowerMod.smokeParticles` payload.
fn smoke_particle_data(pos: Pos) -> Vec<u8> {
    let mut out = Vec::with_capacity(150);
    write_f32(&mut out, 0.25);
    write_f32(&mut out, 0.0);
    write_vec3d(&mut out, pos.0 as f64, pos.1 as f64, pos.2 as f64);
    write_vec3d(&mut out, 1.0, 1.0, 1.0);
    write_vec3f(&mut out, -1.0 / 32.0, 0.1, -1.0 / 32.0);
    write_vec3f(&mut out, 1.0 / 32.0, 0.1, 1.0 / 32.0);
    write_f32(&mut out, 2.0);
    write_f32(&mut out, -1.0 / 160.0);
    write_f32(&mut out, 0.2);
    write_f32(&mut out, 1.0);
    write_i32(&mut out, 0x9628_2828u32 as i32);
    write_i32(&mut out, 0);
    write_i32(&mut out, 0);
    out.push(0);
    out.push(0);
    // OpacityEvolve = QUADRATIC(-15).
    out.push(0);
    out.push(5);
    write_f32(&mut out, -15.0);
    // Red/Green/Blue absent.
    out.push(1);
    out.push(1);
    out.push(1);
    // SizeEvolve = LINEAR(-0.25).
    out.push(0);
    out.push(1);
    write_f32(&mut out, -0.25);
    out.push(1); // SelfPropelled
    out.push(1); // ColorByBlock == null
    out.push(1); // ColorByItem == null
    out.push(1); // ClimateColorMap == null
    out.push(1); // SeasonColorMap == null
    write_f32(&mut out, 0.0); // Bounciness
    out.push(0); // Async
    write_i32(&mut out, 0); // LightEmission
    out.push(0); // IgnoreUserConfig
    out
}

fn write_f32(out: &mut Vec<u8>, value: f32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_f64(out: &mut Vec<u8>, value: f64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_vec3d(out: &mut Vec<u8>, x: f64, y: f64, z: f64) {
    write_f64(out, x);
    write_f64(out, y);
    write_f64(out, z);
}

fn write_vec3f(out: &mut Vec<u8>, x: f32, y: f32, z: f32) {
    write_f32(out, x);
    write_f32(out, y);
    write_f32(out, z);
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn write_fixed32(out: &mut Vec<u8>, tag: u64, value: f32) {
    write_varint(out, (tag << 3) | 5);
    out.extend_from_slice(&value.to_le_bytes());
}

fn mech_network_payload(id: i64, info: NetworkInfo) -> Vec<u8> {
    // proto-net orders public fields alphabetically: angle, direction,
    // networkId, networkResistance, networkTorque, speed,
    // totalAvailableTorque.
    let mut out = Vec::with_capacity(40);
    write_fixed32(&mut out, 1, info.angle);
    write_varint(&mut out, 2 << 3);
    write_varint(&mut out, if info.speed >= 0.0 { 1 } else { u64::MAX });
    write_varint(&mut out, 3 << 3);
    write_varint(&mut out, id as u64);
    write_fixed32(&mut out, 4, info.network_resistance);
    write_fixed32(&mut out, 5, info.network_torque);
    write_fixed32(&mut out, 6, info.speed);
    write_fixed32(&mut out, 7, info.total_available_torque);
    out
}

fn network_removed_payload(id: i64) -> Vec<u8> {
    let mut out = Vec::new();
    write_varint(&mut out, 1 << 3);
    write_varint(&mut out, id as u64);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: MechanicalKind, orientation: &str, facing: Face) -> NodeSpec {
        NodeSpec {
            kind,
            block_id: 1,
            orientation: orientation.to_string(),
            facing,
            faces: face_mask(&ALL_FACES),
            resistance: 0.0,
            power_mul: 1.0,
        }
    }

    #[test]
    fn mechanical_block_classes_are_classified() {
        let mut block = vs_proto::BlockType::default();
        block.block_id = Some(1);
        block.blockclass = Some("BlockWaterwheel".to_string());
        block.code = Some("waterwheel-3m-north".to_string());
        let waterwheel = node_spec(&block).expect("waterwheel");
        assert_eq!(waterwheel.kind, MechanicalKind::WaterWheel);
        assert_eq!(waterwheel.facing, Face::South);
        let waterwheel_exits = get_exits(
            &waterwheel,
            &NodeState::default(),
            PowerPath {
                out_facing: Face::South,
                invert: false,
                gearing_ratio: 1.0,
                from_pos: None,
                turn_dir: None,
            },
            &HashMap::new(),
            (0, 0, 0),
        );
        assert_eq!(
            waterwheel_exits.len(),
            2,
            "waterwheel must pass power through both axle ends"
        );

        block.blockclass = Some("BlockPulverizer".to_string());
        block.code = Some("pulverizerframe-north".to_string());
        let pulverizer = node_spec(&block).expect("pulverizer");
        assert_eq!(pulverizer.kind, MechanicalKind::Pulverizer);
        assert_eq!(pulverizer.faces & bit(Face::North), 0);
        assert_ne!(pulverizer.faces & bit(Face::East), 0);

        block.blockclass = Some("BlockAxle".to_string());
        block.code = Some("woodenaxle-we".to_string());
        let axle = node_spec(&block).expect("axle");
        assert_eq!(axle.kind, MechanicalKind::Axle);
        assert_ne!(axle.faces & bit(Face::East), 0);
        assert_ne!(axle.faces & bit(Face::West), 0);
        assert_eq!(axle.faces & bit(Face::North), 0);

        block.blockclass = Some("BlockQuern".to_string());
        block.code = Some("quern-granite".to_string());
        let quern = node_spec(&block).expect("quern");
        assert_eq!(quern.kind, MechanicalKind::Consumer);
        assert_eq!(quern.faces, face_mask(&[Face::Up, Face::Down]));

        block.blockclass = Some("BlockGrindingWheel".to_string());
        block.code = Some("grindingwheel-wood-north".to_string());
        let wheel = node_spec(&block).expect("grinding wheel");
        assert_eq!(wheel.kind, MechanicalKind::Consumer);
        assert_ne!(wheel.faces & bit(Face::East), 0);
        assert_ne!(wheel.faces & bit(Face::West), 0);
        assert_eq!(wheel.faces & bit(Face::North), 0);
    }

    #[test]
    fn spur_gear_connects_its_axis_and_sideways_gears() {
        let mut nodes = HashMap::new();
        let gear = spec(MechanicalKind::SpurGear, "n", Face::North);
        nodes.insert((0, 0, 0), gear.clone());
        nodes.insert((1, 0, 0), gear.clone());
        nodes.insert((0, 0, -1), gear.clone());
        assert!(has_connector(&gear, Face::North, 1, &nodes, (0, 0, 0)));
        assert!(!has_connector(&gear, Face::South, 1, &nodes, (0, 0, 0)));
        assert!(has_connector(&gear, Face::East, 1, &nodes, (0, 0, 0)));
        assert!(!has_connector(&gear, Face::East, 2, &nodes, (0, 0, 0)));
    }

    #[test]
    fn spur_gear_exits_follow_vanilla_paths() {
        let mut nodes = HashMap::new();
        let gear = spec(MechanicalKind::SpurGear, "n", Face::North);
        nodes.insert((0, 0, 0), gear.clone());
        nodes.insert((1, 0, 0), gear.clone());
        let mut state = NodeState::default();
        state.propagation_dir = Face::North;
        let path = PowerPath {
            out_facing: Face::North,
            invert: false,
            gearing_ratio: 1.0,
            from_pos: None,
            turn_dir: None,
        };
        let exits = spur_gear_exits(&gear, &state, path, &nodes, (0, 0, 0));
        assert_eq!(exits.len(), 2);
        assert_eq!(exits[1].out_facing, Face::East);
        assert!(exits[1].invert);
    }

    #[test]
    fn large_gear_applies_vanilla_5_5_ratio_and_side_exits() {
        let mut nodes = HashMap::new();
        let large = spec(MechanicalKind::LargeGear, "", Face::Up);
        let gear = spec(MechanicalKind::AngledGear, "ee", Face::East);
        nodes.insert((0, 0, 0), large.clone());
        nodes.insert((1, 0, 0), gear);
        let state = NodeState::default();
        // Input from below: up/down outputs divide by 5.5 and the side output
        // keeps the input ratio but is inverted.
        let path = PowerPath {
            out_facing: Face::South,
            invert: false,
            gearing_ratio: 1.0,
            from_pos: None,
            turn_dir: None,
        };
        let exits = large_gear_exits(path, &nodes, (0, 0, 0));
        let down = exits
            .iter()
            .find(|path| path.out_facing == Face::Down)
            .unwrap();
        assert!((down.gearing_ratio - 1.0 / 5.5).abs() < 1e-5);
        let side = exits
            .iter()
            .find(|path| path.out_facing == Face::East)
            .unwrap();
        assert!((side.gearing_ratio - 1.0).abs() < 1e-5);
        assert!(side.invert);
    }

    #[test]
    fn network_packet_uses_alphabetical_proto_fields() {
        let payload = mech_network_payload(
            7,
            NetworkInfo {
                speed: -2.0,
                angle: 1.5,
                total_available_torque: 3.0,
                network_resistance: 4.0,
                network_torque: 5.0,
            },
        );
        assert_eq!(payload[0], (1 << 3) | 5);
        assert_eq!(&payload[1..5], &1.5f32.to_le_bytes());
        assert_eq!(payload[5], 2 << 3);
        for byte in &payload[6..15] {
            assert_eq!(*byte, 0xff);
        }
        assert_eq!(payload[15], 0x01);
    }

    #[test]
    fn client_request_decoder_reads_network_id() {
        let mut payload = Vec::new();
        write_varint(&mut payload, 1 << 3);
        write_varint(&mut payload, 99);
        assert_eq!(decode_client_request(&payload), Some(99));
    }

    #[test]
    fn smoke_particles_match_vanilla_layout() {
        let payload = smoke_particle_data((5, 6, 7));
        assert_eq!(&payload[0..4], &0.25f32.to_le_bytes());
        assert_eq!(&payload[4..8], &0.0f32.to_le_bytes());
        assert_eq!(&payload[8..16], &5.0f64.to_le_bytes());
        // 0.25 + 0 = 2 floats, minpos 3 doubles, addpos 3 doubles,
        // minvel 3 floats, addvel 3 floats, 4 floats, color + vertex + model.
        let offset = 4 + 4 + 24 + 24 + 12 + 12 + 16;
        assert_eq!(&payload[offset..offset + 4], &(0x9628_2828u32 as i32).to_le_bytes());
    }

    #[test]
    fn network_ids_start_at_one_and_increment() {
        let manager = MechanicalManager::new();
        assert_eq!(manager.next_network_id(), 1);
        assert_eq!(manager.next_network_id(), 2);
    }
}
