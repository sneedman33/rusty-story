//! Port of `Vintagestory.Essentials.AStar`, `PathNodeSet`, `PathNode`,
//! `WaypointsTraverser`, `StraightLineTraverser` and `PathfindingAsync`.
//!
//! Vanilla traversers report progress through `Action` callbacks. Here the
//! traverser records the registering task (`owner`) and queues
//! [`TraverserEvent`]s that the task manager dispatches in the same order
//! vanilla would invoke the callbacks.

use std::collections::HashSet;

use super::blocks::{BlockAccess, CreatureType, Layer};
use super::geom::{angle_rad_distance, Cuboidf, Vec3d};
use super::physics::{
    CollisionTester, Habitat, PhysicsConfig, PhysicsState, OVERALL_SPEED_MULTIPLIER,
};
use super::Rng;

/// `Cardinal.ALL`: (dx, dz, diagonal).
const CARDINALS: [(i32, i32, bool); 8] = [
    (0, -1, false),
    (1, -1, true),
    (1, 0, false),
    (1, 1, true),
    (0, 1, false),
    (-1, 1, true),
    (-1, 0, false),
    (-1, -1, true),
];

#[derive(Debug, Clone)]
struct PathNode {
    x: i32,
    y: i32,
    z: i32,
    g_cost: f32,
    h_cost: f32,
    parent: Option<usize>,
    path_length: usize,
}

impl PathNode {
    fn f_cost(&self) -> f32 {
        self.g_cost + self.h_cost
    }

    /// `PathNode.distanceTo` (octile distance on XZ).
    fn distance_to(&self, x: i32, z: i32) -> f32 {
        let dx = (x - self.x).abs();
        let dz = (z - self.z).abs();
        if dx <= dz {
            (dz - dx) as f32 + 1.4142137 * dx as f32
        } else {
            (dx - dz) as f32 + 1.4142137 * dz as f32
        }
    }
}

/// `PathNodeSet`: four buckets by X/Z parity, each kept sorted so the
/// cheapest node is last.
#[derive(Default)]
struct PathNodeSet {
    buckets: [Vec<usize>; 4],
    size: usize,
}

impl PathNodeSet {
    fn clear(&mut self) {
        for b in &mut self.buckets {
            b.clear();
        }
        self.size = 0;
    }

    fn bucket(x: i32, z: i32) -> usize {
        // C# `%` keeps the sign; `(b + 4) % 4` folds negatives.
        (((z % 2) * 2 + x % 2 + 4) % 4) as usize
    }

    fn add(&mut self, nodes: &[PathNode], idx: usize) -> bool {
        let n = &nodes[idx];
        let bucket = Self::bucket(n.x, n.z);
        let set = &mut self.buckets[bucket];
        if set.iter().any(|&o| {
            let o = &nodes[o];
            o.x == n.x && o.y == n.y && o.z == n.z
        }) {
            return false;
        }
        let f = n.f_cost();
        let mut i = set.len() as isize - 1;
        while i >= 0 {
            let o = &nodes[set[i as usize]];
            if o.f_cost() < f || (o.f_cost() == f && o.h_cost < n.h_cost) {
                i -= 1;
            } else {
                break;
            }
        }
        set.insert((i + 1) as usize, idx);
        self.size += 1;
        true
    }

    fn remove_nearest(&mut self, nodes: &[PathNode]) -> Option<usize> {
        if self.size == 0 {
            return None;
        }
        let mut nearest: Option<usize> = None;
        let mut from = 0;
        for (b, set) in self.buckets.iter().enumerate() {
            if let Some(&last) = set.last() {
                let node = &nodes[last];
                let better = match nearest {
                    None => true,
                    Some(cur) => {
                        let c = &nodes[cur];
                        node.f_cost() < c.f_cost()
                            || (node.f_cost() == c.f_cost() && node.h_cost < c.h_cost)
                    }
                };
                if better {
                    nearest = Some(last);
                    from = b;
                }
            }
        }
        self.buckets[from].pop();
        self.size -= 1;
        nearest
    }

    fn try_find(&self, nodes: &[PathNode], x: i32, y: i32, z: i32) -> Option<usize> {
        let set = &self.buckets[Self::bucket(x, z)];
        set.iter().rev().copied().find(|&i| {
            let o = &nodes[i];
            o.x == x && o.y == y && o.z == z
        })
    }
}

/// `AStar`.
pub struct AStar {
    pub center_offset_x: f64,
    pub center_offset_z: f64,
    pub nodes_checked: i32,
    creature_type: CreatureType,
    nodes: Vec<PathNode>,
    open: PathNodeSet,
    closed: HashSet<(i32, i32, i32)>,
}

impl Default for AStar {
    fn default() -> Self {
        Self {
            center_offset_x: 0.5,
            center_offset_z: 0.5,
            nodes_checked: 0,
            creature_type: CreatureType::Default,
            nodes: Vec::new(),
            open: PathNodeSet::default(),
            closed: HashSet::new(),
        }
    }
}

impl AStar {
    #[allow(clippy::too_many_arguments)]
    pub fn find_path_as_waypoints(
        &mut self,
        ba: &BlockAccess<'_>,
        rng: &mut Rng,
        start: (i32, i32, i32),
        end: (i32, i32, i32),
        mode_min_flee_distance: f32,
        max_fall_height: i32,
        step_height: f32,
        coll_box: &Cuboidf,
        search_depth: i32,
        mh_tolerance: i32,
        creature_type: CreatureType,
    ) -> Option<Vec<Vec3d>> {
        let path = self.find_path_or_escape_path(
            ba,
            rng,
            start,
            end,
            mode_min_flee_distance,
            max_fall_height,
            step_height,
            coll_box,
            search_depth,
            mh_tolerance,
            creature_type,
        )?;
        Some(
            path.iter()
                .skip(1)
                .map(|&(x, y, z)| {
                    Vec3d::new(
                        x as f64 + self.center_offset_x,
                        y as f64,
                        z as f64 + self.center_offset_z,
                    )
                })
                .collect(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn find_path_or_escape_path(
        &mut self,
        ba: &BlockAccess<'_>,
        rng: &mut Rng,
        start: (i32, i32, i32),
        end: (i32, i32, i32),
        mode_min_flee_distance: f32,
        mut max_fall_height: i32,
        step_height: f32,
        coll_box: &Cuboidf,
        search_depth: i32,
        mh_tolerance: i32,
        creature_type: CreatureType,
    ) -> Option<Vec<(i32, i32, i32)>> {
        if coll_box.x_size() > 100.0 || coll_box.y_size() > 100.0 || coll_box.z_size() > 100.0 {
            return None;
        }
        self.creature_type = creature_type;
        self.center_offset_x = 0.3 + rng.next_double() * 0.4;
        self.center_offset_z = 0.3 + rng.next_double() * 0.4;
        self.nodes_checked = 0;
        self.nodes.clear();
        self.open.clear();
        self.closed.clear();
        self.nodes.push(PathNode {
            x: start.0,
            y: start.1,
            z: start.2,
            g_cost: 0.0,
            h_cost: 0.0,
            parent: None,
            path_length: 0,
        });
        let target = PathNode {
            x: end.0,
            y: end.1,
            z: end.2,
            g_cost: 0.0,
            h_cost: 0.0,
            parent: None,
            path_length: 0,
        };
        let dist_sq = mode_min_flee_distance * mode_min_flee_distance;
        self.open.add(&self.nodes, 0);
        let _ = &mut max_fall_height;
        while self.open.size > 0 {
            let checked = self.nodes_checked;
            self.nodes_checked += 1;
            if checked > search_depth {
                return None;
            }
            let nearest = self.open.remove_nearest(&self.nodes)?;
            let (nx, ny, nz) = {
                let n = &self.nodes[nearest];
                (n.x, n.y, n.z)
            };
            self.closed.insert((nx, ny, nz));
            if mode_min_flee_distance > 0.0 {
                let dx = (nx - start.0) as f32;
                let dy = (ny - start.1) as f32;
                let dz = (nz - start.2) as f32;
                if dx * dx + dy * dy + dz * dz > dist_sq {
                    return Some(self.retrace(nearest));
                }
            } else if (nx == target.x && ny == target.y && nz == target.z)
                || (mh_tolerance > 0
                    && (nx - target.x).abs() <= mh_tolerance
                    && (nz - target.z).abs() <= mh_tolerance
                    && (ny - target.y).abs() <= mh_tolerance)
            {
                return Some(self.retrace(nearest));
            }
            for &(cdx, cdz, diagonal) in &CARDINALS {
                let mut nb = PathNode {
                    x: nx + cdx,
                    y: ny,
                    z: nz + cdz,
                    g_cost: 0.0,
                    h_cost: 0.0,
                    parent: None,
                    path_length: 0,
                };
                let mut extra_cost = 0.0f32;
                if let Some(existing) = self.open.try_find(&self.nodes, nb.x, nb.y, nb.z) {
                    let base =
                        self.nodes[nearest].g_cost + self.nodes[nearest].distance_to(nb.x, nb.z);
                    if self.nodes[existing].g_cost > base + 0.0001
                        && self.traversable(
                            ba,
                            &mut nb,
                            step_height,
                            max_fall_height,
                            coll_box,
                            (cdx, cdz, diagonal),
                            &mut extra_cost,
                        )
                        && self.nodes[existing].g_cost > base + extra_cost + 0.0001
                    {
                        self.update_node(nearest, existing, extra_cost);
                    }
                } else if !self.closed.contains(&(nb.x, nb.y, nb.z))
                    && self.traversable(
                        ba,
                        &mut nb,
                        step_height,
                        max_fall_height,
                        coll_box,
                        (cdx, cdz, diagonal),
                        &mut extra_cost,
                    )
                {
                    let idx = self.nodes.len();
                    self.nodes.push(nb);
                    self.update_node(nearest, idx, extra_cost);
                    let h = if mode_min_flee_distance > 0.0 {
                        1.0 + mode_min_flee_distance
                            - self.nodes[idx].distance_to(target.x, target.z)
                    } else {
                        self.nodes[idx].distance_to(target.x, target.z)
                    };
                    self.nodes[idx].h_cost = h;
                    self.open.add(&self.nodes, idx);
                }
            }
        }
        None
    }

    fn update_node(&mut self, nearest: usize, neighbour: usize, extra_cost: f32) {
        let (g, len, nx, nz) = {
            let n = &self.nodes[nearest];
            (n.g_cost, n.path_length, n.x, n.z)
        };
        let nb = &mut self.nodes[neighbour];
        let d = {
            let dx = (nb.x - nx).abs();
            let dz = (nb.z - nz).abs();
            if dx <= dz {
                (dz - dx) as f32 + 1.4142137 * dx as f32
            } else {
                (dx - dz) as f32 + 1.4142137 * dz as f32
            }
        };
        nb.g_cost = g + d + extra_cost;
        nb.parent = Some(nearest);
        nb.path_length = len + 1;
    }

    /// `AStar.traversable`.
    #[allow(clippy::too_many_arguments)]
    fn traversable(
        &self,
        ba: &BlockAccess<'_>,
        node: &mut PathNode,
        step_height: f32,
        mut max_fall_height: i32,
        coll_box: &Cuboidf,
        from_dir: (i32, i32, bool),
        extra_cost: &mut f32,
    ) -> bool {
        let creature = self.creature_type;
        let (dir_x, dir_z, diagonal) = from_dir;
        let mut tmp_vec = Vec3d::new(
            node.x as f64 + self.center_offset_x,
            node.y as f64,
            node.z as f64 + self.center_offset_z,
        );
        if !CollisionTester::is_colliding(ba, coll_box, tmp_vec, false) {
            loop {
                let below = (node.x, node.y - 1, node.z);
                let mut block = ba.block(below.0, below.1, below.2, Layer::Solid);
                if !block.can_step {
                    return false;
                }
                let fluid = ba.block(below.0, below.1, below.2, Layer::Fluid);
                if fluid.is_liquid {
                    let cost = ba.traversal_cost(&fluid, below, creature);
                    if cost > 10000.0 {
                        return false;
                    }
                    *extra_cost += cost;
                    break;
                }
                if fluid.material == super::blocks::material::ICE {
                    block = fluid;
                }
                let boxes = ba.collision_boxes(below.0, below.1, below.2, block.id);
                if !boxes.is_empty() {
                    let cost = ba.traversal_cost(&block, below, creature);
                    if cost > 10000.0 {
                        return false;
                    }
                    *extra_cost += cost;
                    break;
                }
                tmp_vec.y -= 1.0;
                if CollisionTester::is_colliding(ba, coll_box, tmp_vec, false) {
                    return false;
                }
                node.y -= 1;
                max_fall_height -= 1;
                if max_fall_height < 0 {
                    return false;
                }
            }
            if diagonal {
                tmp_vec = tmp_vec.offset(
                    (-dir_x) as f32 as f64 / 2.0,
                    0.0,
                    (-dir_z) as f32 as f64 / 2.0,
                );
                if CollisionTester::is_colliding(ba, coll_box, tmp_vec, false) {
                    return false;
                }
            }
            let here = (node.x, node.y, node.z);
            let ublock = ba.block(here.0, here.1, here.2, Layer::Fluid);
            let ucost = ba.traversal_cost(&ublock, here, creature);
            if ucost > 10000.0 {
                return false;
            }
            *extra_cost += ucost;
            if diagonal && creature == CreatureType::Humanoid {
                let p1 = (node.x - dir_x, node.y, node.z);
                let c1 = ba.traversal_cost(&ba.block(p1.0, p1.1, p1.2, Layer::Fluid), p1, creature);
                *extra_cost += c1 - 1.0;
                if c1 > 10000.0 {
                    return false;
                }
                let p2 = (node.x, node.y, node.z - dir_z);
                let c2 = ba.traversal_cost(&ba.block(p2.0, p2.1, p2.2, Layer::Fluid), p2, creature);
                *extra_cost += c2 - 1.0;
                if c2 > 10000.0 {
                    return false;
                }
            }
            return true;
        }
        let here = (node.x, node.y, node.z);
        let block = ba.block(here.0, here.1, here.2, Layer::MostSolid);
        if !block.can_step {
            return false;
        }
        let upcost = ba.traversal_cost(&block, here, creature);
        if upcost > 10000.0 {
            return false;
        }
        if block.id != 0 {
            *extra_cost += upcost;
        }
        let lblock = ba.block(here.0, here.1, here.2, Layer::Fluid);
        let lcost = ba.traversal_cost(&lblock, here, creature);
        if lcost > 10000.0 {
            return false;
        }
        if lblock.id != 0 {
            *extra_cost += lcost;
        }
        let mut stepon_height_adjust = -1.0f32;
        let collboxes = ba.collision_boxes(here.0, here.1, here.2, block.id);
        if !collboxes.is_empty() {
            stepon_height_adjust += collboxes.iter().map(|c| c.y2).fold(f32::MIN, f32::max);
        }
        tmp_vec = Vec3d::new(
            node.x as f64 + self.center_offset_x,
            (node.y as f32 + step_height + stepon_height_adjust) as f64,
            node.z as f64 + self.center_offset_z,
        );
        if CollisionTester::get_colliding_collision_box(ba, coll_box, tmp_vec, false).is_none() {
            if !diagonal {
                node.y += (1.0 + stepon_height_adjust) as i32;
                return true;
            }
            if !collboxes.is_empty() {
                tmp_vec = tmp_vec.offset(
                    (-dir_x) as f32 as f64 / 2.0,
                    0.0,
                    (-dir_z) as f32 as f64 / 2.0,
                );
                if CollisionTester::is_colliding(ba, coll_box, tmp_vec, false) {
                    return false;
                }
                node.y += (1.0 + stepon_height_adjust) as i32;
                return true;
            }
        }
        false
    }

    fn retrace(&self, end: usize) -> Vec<(i32, i32, i32)> {
        let length = self.nodes[end].path_length;
        let mut path = vec![(0, 0, 0); length];
        let mut cur = Some(end);
        for i in (0..length).rev() {
            let Some(idx) = cur else { break };
            let n = &self.nodes[idx];
            path[i] = (n.x, n.y, n.z);
            cur = n.parent;
        }
        path
    }
}

/// Which traverser callback fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraverserEvent {
    GoalReached,
    Stuck,
    NoPath,
    FoundPath,
}

/// Opaque id of the task that registered the active callbacks.
pub type CallbackOwner = u32;

/// Which callbacks the registering task supplied (vanilla passes `null`
/// for unused ones).
#[derive(Debug, Clone, Copy, Default)]
pub struct Callbacks {
    pub owner: CallbackOwner,
    pub goal_reached: bool,
    pub stuck: bool,
    pub no_path: bool,
}

#[derive(Debug, Clone)]
pub struct PendingSearch {
    pub start: (i32, i32, i32),
    pub target: (i32, i32, i32),
    pub mode_min_flee_distance: f32,
    pub max_fall_height: i32,
    pub step_height: f32,
    pub collision_box: Cuboidf,
    pub search_depth: i32,
    pub mh_tolerance: i32,
    pub creature_type: CreatureType,
}

/// `PathfinderTask`: an async search shared with the pathfinding worker.
#[derive(Debug)]
pub struct PathfinderTask {
    pub search: PendingSearch,
    result: std::sync::Mutex<Option<Vec<Vec3d>>>,
    finished: std::sync::atomic::AtomicBool,
}

impl PathfinderTask {
    fn new(search: PendingSearch) -> Self {
        Self {
            search,
            result: std::sync::Mutex::new(None),
            finished: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn finished(&self) -> bool {
        self.finished.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Run the search (`PathfindingAsync.ProcessQueue`).
    pub fn solve(&self, astar: &mut AStar, ba: &BlockAccess<'_>, rng: &mut Rng) {
        let s = &self.search;
        let wps = astar.find_path_as_waypoints(
            ba,
            rng,
            s.start,
            s.target,
            s.mode_min_flee_distance,
            s.max_fall_height,
            s.step_height,
            &s.collision_box,
            s.search_depth,
            s.mh_tolerance,
            s.creature_type,
        );
        *self.result.lock().expect("path result lock") = wps;
        self.finished.store(true, std::sync::atomic::Ordering::Release);
    }

    fn take_result(&self) -> Option<Vec<Vec3d>> {
        self.result.lock().expect("path result lock").take()
    }
}

/// Static entity data the traversers need.
pub struct TraverserEntity<'a> {
    pub cfg: &'a PhysicsConfig,
    pub fall_damage: bool,
    pub fall_damage_multiplier: f32,
    pub reckless: bool,
    pub rotate_model_on_climb: bool,
    pub alive: bool,
}

/// `WaypointsTraverser`.
#[derive(Debug, Clone)]
pub struct WaypointsTraverser {
    min_turn_angle_per_sec: f32,
    max_turn_angle_per_sec: f32,
    pub creature_type: CreatureType,
    pub active: bool,
    target: Option<Vec3d>,
    moving_speed: f32,
    pub target_distance: f32,
    pub cur_turn_rad_per_sec: f32,
    stuck_counter: i32,
    waypoints: Option<Vec<Vec3d>>,
    new_waypoints: Option<Vec<Vec3d>>,
    async_search: Option<std::sync::Arc<PathfinderTask>>,
    /// Tasks created this tick, to hand to the pathfinding worker.
    pub queued: Vec<std::sync::Arc<PathfinderTask>>,
    waypoint_to_reach_index: usize,
    last_waypoint_inc_total_ms: i64,
    desired_target: Option<Vec3d>,
    callbacks: Callbacks,
    new_callbacks: Callbacks,
    moving_speed_new: f32,
    target_distance_new: f32,
    prev_pos: Vec3d,
    prev_prev_pos: Vec3d,
    prev_pos_accum: f32,
    sq_dist_to_target: f32,
    dist_check_accum: f32,
    last_dist_to_target: f32,
    /// Events produced by `OnGameTick`/`NavigateTo`, drained by the manager.
    pub events: Vec<(CallbackOwner, TraverserEvent)>,
}

impl WaypointsTraverser {
    pub fn new(
        min_turn_angle_per_sec: f32,
        max_turn_angle_per_sec: f32,
        creature_type: CreatureType,
    ) -> Self {
        Self {
            min_turn_angle_per_sec,
            max_turn_angle_per_sec,
            creature_type,
            active: false,
            target: None,
            moving_speed: 0.0,
            target_distance: 0.0,
            cur_turn_rad_per_sec: 0.0,
            stuck_counter: 0,
            waypoints: None,
            new_waypoints: None,
            async_search: None,
            queued: Vec::new(),
            waypoint_to_reach_index: 0,
            last_waypoint_inc_total_ms: 0,
            desired_target: None,
            callbacks: Callbacks::default(),
            new_callbacks: Callbacks::default(),
            moving_speed_new: 0.0,
            target_distance_new: 0.0,
            prev_pos: Vec3d::new(0.0, -2000.0, 0.0),
            prev_prev_pos: Vec3d::new(0.0, -1000.0, 0.0),
            prev_pos_accum: 0.0,
            sq_dist_to_target: 0.0,
            dist_check_accum: 0.0,
            last_dist_to_target: 0.0,
            events: Vec::new(),
        }
    }

    /// `CurrentTarget`.
    pub fn current_target(&self) -> Option<Vec3d> {
        self.waypoints.as_ref().and_then(|w| w.last().copied())
    }

    /// `Ready`.
    pub fn ready(&self) -> bool {
        self.waypoints.is_some() && self.async_search.is_none()
    }

    pub fn moving_speed(&self) -> f32 {
        self.moving_speed
    }

    pub fn owner(&self) -> CallbackOwner {
        self.callbacks.owner
    }

    fn emit(&mut self, owner: CallbackOwner, ev: TraverserEvent) {
        self.events.push((owner, ev));
    }

    /// `PathTraverserBase.WalkTowards` (base, without resetting waypoints).
    fn base_walk_towards(
        &mut self,
        st: &mut PhysicsState,
        rng: &mut Rng,
        elapsed_ms: i64,
        target: Option<Vec3d>,
        moving_speed: f32,
        target_distance: f32,
        callbacks: Callbacks,
    ) -> bool {
        self.stuck_counter = 0;
        self.callbacks = callbacks;
        self.moving_speed = moving_speed;
        self.target_distance = target_distance;
        self.target = target;
        self.active = true;
        self.begin_go(st, rng, elapsed_ms)
    }

    /// `WaypointsTraverser.WalkTowards`.
    pub fn walk_towards(
        &mut self,
        st: &mut PhysicsState,
        rng: &mut Rng,
        elapsed_ms: i64,
        target: Vec3d,
        moving_speed: f32,
        target_distance: f32,
        callbacks: Callbacks,
    ) -> bool {
        self.waypoints = Some(vec![target]);
        self.base_walk_towards(
            st,
            rng,
            elapsed_ms,
            Some(target),
            moving_speed,
            target_distance,
            callbacks,
        )
    }

    /// `FollowRoute`.
    pub fn follow_route(
        &mut self,
        st: &mut PhysicsState,
        rng: &mut Rng,
        elapsed_ms: i64,
        route: Vec<Vec3d>,
        moving_speed: f32,
        target_distance: f32,
        callbacks: Callbacks,
    ) {
        self.waypoints = Some(route);
        let desired = self.desired_target;
        self.base_walk_towards(
            st,
            rng,
            elapsed_ms,
            desired,
            moving_speed,
            target_distance,
            callbacks,
        );
    }

    fn max_fall_height_sync(&self, ent: &TraverserEntity<'_>) -> i32 {
        if ent.fall_damage {
            (8i32).min((3.51 / (ent.fall_damage_multiplier as f64).max(0.01)).round() as i32)
                - (self.moving_speed * 30.0) as i32
        } else {
            8
        }
    }

    fn max_fall_height_async(&self, ent: &TraverserEntity<'_>) -> i32 {
        if ent.fall_damage && !ent.reckless {
            4 - (self.moving_speed * 30.0) as i32
        } else {
            12
        }
    }

    /// `WaypointsTraverser.NavigateTo` (synchronous).
    #[allow(clippy::too_many_arguments)]
    pub fn navigate_to(
        &mut self,
        st: &mut PhysicsState,
        ent: &TraverserEntity<'_>,
        ba: &BlockAccess<'_>,
        astar: &mut AStar,
        rng: &mut Rng,
        elapsed_ms: i64,
        target: Vec3d,
        moving_speed: f32,
        target_distance: f32,
        callbacks: Callbacks,
        search_depth: i32,
        mh_tolerance: i32,
        creature_type: Option<CreatureType>,
    ) -> bool {
        self.desired_target = Some(target);
        self.new_callbacks = callbacks;
        self.moving_speed_new = moving_speed;
        self.target_distance_new = target_distance;
        if let Some(c) = creature_type {
            self.creature_type = c;
        }
        let start = st.pos.as_block_pos();
        if ba.is_not_traversable(start.0 as f64, start.1 as f64, start.2 as f64) {
            self.handle_no_path(st, rng, elapsed_ms);
            return false;
        }
        self.waypoint_to_reach_index = 0;
        let max_fall = self.max_fall_height_sync(ent);
        self.new_waypoints = astar.find_path_as_waypoints(
            ba,
            rng,
            start,
            target.as_block_pos(),
            -1.0,
            max_fall,
            ent.cfg.step_height,
            &ent.cfg.collision_box,
            search_depth,
            mh_tolerance,
            self.creature_type,
        );
        self.after_found_path(st, rng, elapsed_ms)
    }

    /// `WaypointsTraverser.FleeFrom` (synchronous escape path).
    #[allow(clippy::too_many_arguments)]
    pub fn flee_from(
        &mut self,
        st: &mut PhysicsState,
        ent: &TraverserEntity<'_>,
        ba: &BlockAccess<'_>,
        astar: &mut AStar,
        rng: &mut Rng,
        elapsed_ms: i64,
        target: Vec3d,
        moving_speed: f32,
        flee_distance: f32,
        callbacks: Callbacks,
        search_depth: i32,
        creature_type: Option<CreatureType>,
    ) -> bool {
        self.desired_target = Some(target);
        self.new_callbacks = callbacks;
        self.moving_speed_new = moving_speed;
        self.target_distance_new = 1.0;
        if let Some(c) = creature_type {
            self.creature_type = c;
        }
        let start = st.pos.as_block_pos();
        if ba.is_not_traversable(start.0 as f64, start.1 as f64, start.2 as f64) {
            self.handle_no_path(st, rng, elapsed_ms);
            return false;
        }
        self.waypoint_to_reach_index = 0;
        let max_fall = self.max_fall_height_sync(ent);
        self.new_waypoints = astar.find_path_as_waypoints(
            ba,
            rng,
            start,
            target.as_block_pos(),
            flee_distance,
            max_fall,
            ent.cfg.step_height,
            &ent.cfg.collision_box,
            search_depth,
            0,
            self.creature_type,
        );
        self.after_found_path(st, rng, elapsed_ms)
    }

    /// `WaypointsTraverser.NavigateTo_Async`.
    #[allow(clippy::too_many_arguments)]
    pub fn navigate_to_async(
        &mut self,
        st: &mut PhysicsState,
        ent: &TraverserEntity<'_>,
        ba: &BlockAccess<'_>,
        rng: &mut Rng,
        elapsed_ms: i64,
        target: Vec3d,
        moving_speed: f32,
        target_distance: f32,
        callbacks: Callbacks,
        search_depth: i32,
        mh_tolerance: i32,
        creature_type: Option<CreatureType>,
    ) -> bool {
        if self.async_search.is_some() {
            return false;
        }
        self.desired_target = Some(target);
        if let Some(c) = creature_type {
            self.creature_type = c;
        }
        self.new_callbacks = callbacks;
        self.moving_speed_new = moving_speed;
        self.target_distance_new = target_distance;
        let start = st.pos.as_block_pos();
        if ba.is_not_traversable(start.0 as f64, start.1 as f64, start.2 as f64) {
            self.handle_no_path(st, rng, elapsed_ms);
            return false;
        }
        self.waypoint_to_reach_index = 0;
        let task = std::sync::Arc::new(PathfinderTask::new(PendingSearch {
            start,
            target: target.as_block_pos(),
            mode_min_flee_distance: 0.0,
            max_fall_height: self.max_fall_height_async(ent),
            step_height: ent.cfg.step_height,
            collision_box: ent.cfg.collision_box,
            search_depth,
            mh_tolerance,
            creature_type: self.creature_type,
        }));
        self.queued.push(std::sync::Arc::clone(&task));
        self.async_search = Some(task);
        true
    }

    /// `WaypointsTraverser.Flee_Async`.
    #[allow(clippy::too_many_arguments)]
    pub fn flee_async(
        &mut self,
        st: &mut PhysicsState,
        ent: &TraverserEntity<'_>,
        ba: &BlockAccess<'_>,
        rng: &mut Rng,
        elapsed_ms: i64,
        flee_from_pos: Vec3d,
        flee_distance: f32,
        moving_speed: f32,
        callbacks: Callbacks,
        search_depth: i32,
        creature_type: Option<CreatureType>,
    ) -> bool {
        if self.async_search.is_some() {
            return false;
        }
        self.desired_target = None;
        if let Some(c) = creature_type {
            self.creature_type = c;
        }
        self.new_callbacks = callbacks;
        self.moving_speed_new = moving_speed;
        self.target_distance_new = 1.0;
        let start = st.pos.as_block_pos();
        if ba.is_not_traversable(start.0 as f64, start.1 as f64, start.2 as f64) {
            self.handle_no_path(st, rng, elapsed_ms);
            return false;
        }
        self.waypoint_to_reach_index = 0;
        let task = std::sync::Arc::new(PathfinderTask::new(PendingSearch {
            start,
            target: flee_from_pos.as_block_pos(),
            mode_min_flee_distance: flee_distance,
            max_fall_height: self.max_fall_height_async(ent),
            step_height: ent.cfg.step_height,
            collision_box: ent.cfg.collision_box,
            search_depth,
            mh_tolerance: 0,
            creature_type: self.creature_type,
        }));
        self.queued.push(std::sync::Arc::clone(&task));
        self.async_search = Some(task);
        true
    }

    /// `AfterFoundPath`.
    fn after_found_path(&mut self, st: &mut PhysicsState, rng: &mut Rng, elapsed_ms: i64) -> bool {
        let Some(mut wps) = self.new_waypoints.take() else {
            self.handle_no_path(st, rng, elapsed_ms);
            return false;
        };
        if let Some(t) = self.desired_target {
            wps.push(t);
        }
        self.waypoints = Some(wps);
        let cb = self.new_callbacks;
        self.base_walk_towards(
            st,
            rng,
            elapsed_ms,
            self.desired_target,
            self.moving_speed_new,
            self.target_distance_new,
            cb,
        );
        self.emit(cb.owner, TraverserEvent::FoundPath);
        true
    }

    /// `HandleNoPath`.
    fn handle_no_path(&mut self, st: &mut PhysicsState, rng: &mut Rng, elapsed_ms: i64) {
        let mut wps = Vec::new();
        if let Some(t) = self.desired_target {
            wps.push(t);
        }
        self.waypoints = Some(wps);
        let cb = self.new_callbacks;
        self.base_walk_towards(
            st,
            rng,
            elapsed_ms,
            self.desired_target,
            self.moving_speed_new,
            self.target_distance_new,
            cb,
        );
        if cb.no_path {
            self.active = false;
            self.emit(cb.owner, TraverserEvent::NoPath);
        }
    }

    fn begin_go(&mut self, st: &mut PhysicsState, rng: &mut Rng, elapsed_ms: i64) -> bool {
        st.controls.forward = true;
        self.cur_turn_rad_per_sec = self.min_turn_angle_per_sec
            + rng.next_double() as f32
                * (self.max_turn_angle_per_sec - self.min_turn_angle_per_sec);
        self.cur_turn_rad_per_sec *= 0.87266463;
        self.stuck_counter = 0;
        self.waypoint_to_reach_index = 0;
        self.last_waypoint_inc_total_ms = elapsed_ms;
        self.dist_check_accum = 0.0;
        self.prev_pos_accum = 0.0;
        true
    }

    /// `Stop`.
    pub fn stop(&mut self, st: &mut PhysicsState) {
        self.queued.clear();
        self.active = false;
        st.controls.forward = false;
        st.controls.walk_vector = Vec3d::ZERO;
        self.stuck_counter = 0;
        self.dist_check_accum = 0.0;
        self.prev_pos_accum = 0.0;
        self.async_search = None;
    }

    /// `Retarget`.
    pub fn retarget(&mut self) {
        self.active = true;
        self.dist_check_accum = 0.0;
        self.prev_pos_accum = 0.0;
        if let Some(w) = &self.waypoints {
            self.waypoint_to_reach_index = w.len().saturating_sub(1);
        }
    }

    /// Update the final waypoint/target in place (tasks mutate the shared
    /// `Vec3d` target object in vanilla, e.g. `targetPos.Set(...)`).
    pub fn set_desired_target(&mut self, target: Vec3d) {
        if let Some(d) = self.desired_target.as_mut() {
            *d = target;
        }
        if let Some(w) = self.waypoints.as_mut() {
            if let Some(last) = w.last_mut() {
                *last = target;
            }
        }
        if self.target.is_some() {
            self.target = Some(target);
        }
    }

    fn is_near_target(
        &mut self,
        st: &PhysicsState,
        offset: usize,
        near_horizontally: &mut bool,
    ) -> bool {
        let Some(wps) = self.waypoints.as_ref() else {
            return false;
        };
        if (wps.len() as isize) - 1 < (self.waypoint_to_reach_index + offset) as isize {
            return false;
        }
        let idx = (wps.len() - 1).min(self.waypoint_to_reach_index + offset);
        let target = wps[idx];
        let cur_y = st.pos.y;
        let mut sq = target.horizontal_square_distance_to(st.pos.x, st.pos.z) as f32;
        let vdistsq = (target.y - cur_y) * (target.y - cur_y);
        let above = cur_y > target.y;
        sq += (vdistsq - if above { 1.0 } else { 0.5 }).max(0.0) as f32;
        self.sq_dist_to_target = sq;
        if !*near_horizontally {
            let h = target.horizontal_square_distance_to(st.pos.x, st.pos.z);
            *near_horizontally = h < (self.target_distance * self.target_distance) as f64;
        }
        sq < self.target_distance * self.target_distance
    }

    /// `WaypointsTraverser.OnGameTick`.
    #[allow(clippy::too_many_arguments)]
    pub fn on_game_tick(
        &mut self,
        st: &mut PhysicsState,
        ent: &TraverserEntity<'_>,
        ba: &BlockAccess<'_>,
        astar: &mut AStar,
        rng: &mut Rng,
        elapsed_ms: i64,
        dt: f32,
    ) {
        if let Some(task) = self.async_search.as_ref() {
            // `if (!asyncSearchObject.Finished) return; AfterFoundPath();`
            if !task.finished() {
                if self.queued.iter().any(|q| std::sync::Arc::ptr_eq(q, task)) {
                    // No worker took it yet (tests / inline mode): solve now.
                    task.solve(astar, ba, rng);
                    self.queued.clear();
                } else {
                    return;
                }
            }
            let task = self.async_search.take().expect("async task");
            self.new_waypoints = task.take_result();
            self.after_found_path(st, rng, elapsed_ms);
        }
        if !self.active {
            return;
        }
        let mut near_horizontally = false;
        let mut offset = 0usize;
        let mut near_all = false;
        for _ in 0..3 {
            let o = offset;
            offset += 1;
            if self.is_near_target(st, o, &mut near_horizontally) {
                near_all = true;
                break;
            }
        }
        if near_all {
            self.waypoint_to_reach_index += offset;
            self.last_waypoint_inc_total_ms = elapsed_ms;
        }
        let wps_len = self.waypoints.as_ref().map_or(0, |w| w.len());
        if wps_len == 0 || self.waypoint_to_reach_index >= wps_len {
            if wps_len > 0 {
                self.target = Some(self.waypoints.as_ref().unwrap()[wps_len - 1]);
            }
            self.stop(st);
            let owner = self.callbacks.owner;
            if self.callbacks.goal_reached {
                self.emit(owner, TraverserEvent::GoalReached);
            }
            return;
        }
        let target =
            self.waypoints.as_ref().unwrap()[(wps_len - 1).min(self.waypoint_to_reach_index)];
        self.target = Some(target);

        let stuck_below_or_above =
            near_horizontally && !near_all && ent.cfg.habitat == Habitat::Land;
        let mut stuck = ((st.collided_vertically && st.controls.is_climbing)
            || (st.collided_horizontally && st.motion.y <= 0.0))
            | stuck_below_or_above
            || (st.collided_horizontally
                && wps_len > 1
                && self.waypoint_to_reach_index < wps_len
                && elapsed_ms - self.last_waypoint_inc_total_ms > 2000);
        let distsq = self.prev_prev_pos.square_distance_to(
            self.prev_pos.x,
            self.prev_pos.y,
            self.prev_pos.z,
        );
        stuck |= distsq < 0.0001 && rng.next_double() < (1.0 - distsq * 1.2).clamp(0.1, 0.9);
        self.prev_pos_accum += dt;
        if self.prev_pos_accum as f64 > 0.2 {
            self.prev_pos_accum = 0.0;
            self.prev_prev_pos = self.prev_pos;
            self.prev_pos = st.pos;
        }
        self.dist_check_accum += dt;
        if self.dist_check_accum > 2.0 {
            self.dist_check_accum = 0.0;
            if ((self.sq_dist_to_target - self.last_dist_to_target).abs() as f64) < 0.1 {
                stuck = true;
                self.stuck_counter += 30;
            } else if !stuck {
                self.stuck_counter = 0;
            }
            self.last_dist_to_target = self.sq_dist_to_target;
        }
        if stuck {
            self.stuck_counter += 1;
        }
        if OVERALL_SPEED_MULTIPLIER > 0.0
            && self.stuck_counter as f32 > 60.0 / OVERALL_SPEED_MULTIPLIER
        {
            self.stop(st);
            let owner = self.callbacks.owner;
            if self.callbacks.stuck {
                self.emit(owner, TraverserEvent::Stuck);
            }
            return;
        }

        let mut tv = Vec3d::new(
            (target.x - st.pos.x) as f32 as f64,
            (target.y - st.pos.y) as f32 as f64,
            (target.z - st.pos.z) as f32 as f64,
        );
        tv = normalize_f32(tv);
        let mut desired_yaw = 0.0f32;
        if self.sq_dist_to_target as f64 >= 0.01 {
            desired_yaw = (tv.x as f32).atan2(tv.z as f32);
        }
        let mut now_move_speed = self.moving_speed;
        if self.sq_dist_to_target < 1.0 {
            now_move_speed = 0.005f32.max(self.moving_speed * self.sq_dist_to_target.max(0.2));
        }
        let yaw_dist = angle_rad_distance(st.yaw, desired_yaw);
        let turn_speed =
            self.cur_turn_rad_per_sec * dt * OVERALL_SPEED_MULTIPLIER * self.moving_speed;
        st.yaw += yaw_dist.clamp(-turn_speed, turn_speed);
        st.yaw %= std::f32::consts::PI * 2.0;
        let cos_yaw = (st.yaw as f64).cos();
        let sin_yaw = (st.yaw as f64).sin();
        let mut walk = Vec3d::new(sin_yaw, (tv.y as f32).clamp(-1.0, 1.0) as f64, cos_yaw);
        walk.scale(
            (now_move_speed * OVERALL_SPEED_MULTIPLIER / 1.0f32.max(yaw_dist.abs() * 3.0)) as f64,
        );
        if ent.rotate_model_on_climb && st.controls.is_climbing && ent.alive {
            if let Some(face) = st.climbing_into_face {
                let n = super::geom::FACE_NORMALS[face];
                if sign_i(n.0) == sign_f(walk.x) {
                    walk.x = 0.0;
                }
                if sign_i(n.1) == sign_f(walk.y) {
                    walk.y = -walk.y;
                }
                if sign_i(n.2) == sign_f(walk.z) {
                    walk.z = 0.0;
                }
            }
        }
        st.controls.walk_vector = walk;
        let swim_off = ent.cfg.swimming_offset_y();
        if ent.cfg.habitat == Habitat::Underwater {
            st.controls.fly_vector = walk;
            let p = st.pos;
            let inblock = ba.block(p.x as i32, p.y as i32, p.z as i32, Layer::Fluid);
            let above = ba.block(p.x as i32, (p.y + 1.0) as i32, p.z as i32, Layer::Fluid);
            let mut sub = ((p.y as i32) as f32
                + inblock.liquid_level as f32 / 8.0
                + if above.is_liquid { 1.125 } else { 0.0 }
                - p.y as f32
                - swim_off as f32)
                .clamp(0.0, 1.0);
            sub = 1.0 - (sub + 0.5).min(1.0);
            if sub > 0.0 {
                st.controls.fly_vector.y = st
                    .controls
                    .fly_vector
                    .y
                    .clamp(-0.03999999910593033, -0.019999999552965164)
                    * (1.0 - sub) as f64;
                return;
            }
            let factor = self.moving_speed * OVERALL_SPEED_MULTIPLIER
                / ((tv.x * tv.x + tv.z * tv.z) as f32).sqrt();
            // Directly above/below the target the horizontal length is 0.
            st.controls.fly_vector.y = if factor.is_finite() { tv.y * factor as f64 } else { 0.0 };
        } else if st.swimming {
            st.controls.fly_vector = walk;
            let p = st.pos;
            let inblock = ba.block(p.x as i32, p.y as i32, p.z as i32, Layer::Fluid);
            let above = ba.block(p.x as i32, (p.y + 1.0) as i32, p.z as i32, Layer::Fluid);
            let mut sub = ((p.y as i32) as f32
                + inblock.liquid_level as f32 / 8.0
                + if above.is_liquid { 1.125 } else { 0.0 }
                - p.y as f32
                - swim_off as f32)
                .clamp(0.0, 1.0);
            sub = (sub + 0.5).min(1.0);
            st.controls.fly_vector.y = st
                .controls
                .fly_vector
                .y
                .clamp(0.019999999552965164, 0.03999999910593033)
                * sub as f64;
            if st.collided_horizontally {
                st.controls.fly_vector.y = 0.05000000074505806;
            }
        }
    }
}

fn normalize_f32(v: Vec3d) -> Vec3d {
    // `Vec3f.Normalize` in single precision.
    let (x, y, z) = (v.x as f32, v.y as f32, v.z as f32);
    let len = (x * x + y * y + z * z).sqrt();
    if len == 0.0 {
        return v;
    }
    Vec3d::new((x / len) as f64, (y / len) as f64, (z / len) as f64)
}

fn sign_i(v: i32) -> i32 {
    v.signum()
}

fn sign_f(v: f64) -> i32 {
    if v > 0.0 {
        1
    } else if v < 0.0 {
        -1
    } else {
        0
    }
}

/// `StraightLineTraverser` (used by flying/swimming tasks).
#[derive(Debug, Clone)]
pub struct StraightLineTraverser {
    min_turn_angle_per_sec: f32,
    max_turn_angle_per_sec: f32,
    pub active: bool,
    target: Vec3d,
    moving_speed: f32,
    pub target_distance: f32,
    cur_turn_rad_per_sec: f32,
    stuck_counter: i32,
    prev_pos: Vec3d,
    callbacks: Callbacks,
    pub events: Vec<(CallbackOwner, TraverserEvent)>,
}

impl StraightLineTraverser {
    pub fn new(min_turn: f32, max_turn: f32) -> Self {
        Self {
            min_turn_angle_per_sec: min_turn,
            max_turn_angle_per_sec: max_turn,
            active: false,
            target: Vec3d::ZERO,
            moving_speed: 0.0,
            target_distance: 0.0,
            cur_turn_rad_per_sec: 0.0,
            stuck_counter: 0,
            prev_pos: Vec3d::ZERO,
            callbacks: Callbacks::default(),
            events: Vec::new(),
        }
    }

    pub fn current_target(&self) -> Vec3d {
        self.target
    }

    #[allow(clippy::too_many_arguments)]
    pub fn walk_towards(
        &mut self,
        st: &mut PhysicsState,
        rng: &mut Rng,
        target: Vec3d,
        moving_speed: f32,
        target_distance: f32,
        callbacks: Callbacks,
    ) -> bool {
        self.stuck_counter = 0;
        self.callbacks = callbacks;
        self.moving_speed = moving_speed;
        self.target_distance = target_distance;
        self.target = target;
        self.active = true;
        st.controls.forward = true;
        self.cur_turn_rad_per_sec = self.min_turn_angle_per_sec
            + rng.next_double() as f32
                * (self.max_turn_angle_per_sec - self.min_turn_angle_per_sec);
        self.cur_turn_rad_per_sec *= 0.87266463;
        self.stuck_counter = 0;
        true
    }

    pub fn set_target(&mut self, target: Vec3d) {
        self.target = target;
    }

    pub fn stop(&mut self, st: &mut PhysicsState) {
        self.active = false;
        st.controls.forward = false;
        st.controls.walk_vector = Vec3d::ZERO;
        self.stuck_counter = 0;
    }

    pub fn on_game_tick(
        &mut self,
        st: &mut PhysicsState,
        ent: &TraverserEntity<'_>,
        ba: &BlockAccess<'_>,
        dt: f32,
    ) {
        if !self.active {
            return;
        }
        let t = self.target;
        let sq = if ent.cfg.habitat == Habitat::Land {
            t.square_distance_to(st.pos.x, t.y, st.pos.z)
        } else {
            t.square_distance_to(st.pos.x, st.pos.y, st.pos.z)
        };
        if sq < (self.target_distance * self.target_distance) as f64 {
            self.stop(st);
            if self.callbacks.goal_reached {
                self.events
                    .push((self.callbacks.owner, TraverserEvent::GoalReached));
            }
            return;
        }
        let stuck = (st.collided_vertically && st.controls.is_climbing)
            || st
                .pos
                .square_distance_to(self.prev_pos.x, self.prev_pos.y, self.prev_pos.z)
                < 2.5e-5
            || (st.collided_horizontally && st.motion.y <= 0.0);
        self.prev_pos = st.pos;
        self.stuck_counter = if stuck { self.stuck_counter + 1 } else { 0 };
        if OVERALL_SPEED_MULTIPLIER > 0.0
            && self.stuck_counter as f32 > 20.0 / OVERALL_SPEED_MULTIPLIER
        {
            self.stop(st);
            if self.callbacks.stuck {
                self.events
                    .push((self.callbacks.owner, TraverserEvent::Stuck));
            }
            return;
        }
        let tv = Vec3d::new(
            (t.x - st.pos.x) as f32 as f64,
            (t.y - st.pos.y) as f32 as f64,
            (t.z - st.pos.z) as f32 as f64,
        );
        let mut desired_yaw = 0.0f32;
        if sq >= 0.01 {
            desired_yaw = (tv.x as f32).atan2(tv.z as f32);
        }
        let mut now_move_speed = self.moving_speed;
        if sq < 1.0 {
            now_move_speed = 0.005f32.max(self.moving_speed * (sq as f32).max(0.2));
        }
        let yaw_dist = angle_rad_distance(st.yaw, desired_yaw);
        let turn_speed =
            self.cur_turn_rad_per_sec * dt * OVERALL_SPEED_MULTIPLIER * self.moving_speed;
        st.yaw += yaw_dist.clamp(-turn_speed, turn_speed);
        st.yaw %= std::f32::consts::PI * 2.0;
        let cos_yaw = (st.yaw as f64).cos();
        let sin_yaw = (st.yaw as f64).sin();
        let mut walk = Vec3d::new(sin_yaw, (tv.y as f32).clamp(-1.0, 1.0) as f64, cos_yaw);
        // Note: vanilla uses the signed `yawDist * 3` here (not `Abs`).
        walk.scale((now_move_speed * OVERALL_SPEED_MULTIPLIER / 1.0f32.max(yaw_dist * 3.0)) as f64);
        if ent.rotate_model_on_climb && st.controls.is_climbing && ent.alive {
            if let Some(face) = st.climbing_on_face {
                let n = super::geom::FACE_NORMALS[[0usize, 1, 2, 3][face.min(3)]];
                if sign_i(n.0) == sign_f(walk.x) {
                    walk.x = 0.0;
                }
                if sign_i(n.2) == sign_f(walk.z) {
                    walk.z = 0.0;
                }
            }
        }
        st.controls.walk_vector = walk;
        if st.swimming {
            st.controls.fly_vector = walk;
            let p = st.pos;
            let inblock = ba.block(p.x as i32, p.y as i32, p.z as i32, Layer::Fluid);
            let above = ba.block(p.x as i32, (p.y + 1.0) as i32, p.z as i32, Layer::Fluid);
            let mut sub = ((p.y as i32) as f32
                + inblock.liquid_level as f32 / 8.0
                + if above.is_liquid { 1.125 } else { 0.0 }
                - p.y as f32
                - ent.cfg.swimming_offset_y() as f32)
                .clamp(0.0, 1.0);
            sub = (sub + 0.075).min(1.0);
            st.controls.fly_vector.y = st
                .controls
                .fly_vector
                .y
                .clamp(0.0020000000949949026, 0.004000000189989805)
                * sub as f64;
            if st.collided_horizontally {
                st.controls.fly_vector.y = 0.05000000074505806;
            }
        }
    }
}
