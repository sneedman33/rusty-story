//! Port of `ServerSystemEntitySpawner` (runtime natural spawning),
//! `EntitySpawnerResult`, `SpawnState`, `RuntimeSpawnConditions` and the
//! `SystemTemporalStability.CanSpawnNearby` player check.

use std::collections::HashMap;

use super::blocks::{BlockAccess, BlockProps, Layer};
use super::geom::{Cuboidf, Vec3d};
use super::physics::CollisionTester;
use super::task::{json_get, LightKind};
use super::{NatFloat, Rng};

/// `RuntimeSpawnConditions` (+ `BaseSpawnConditions`, `ClimateSpawnCondition`).
#[derive(Debug, Clone)]
pub struct RuntimeSpawnConditions {
    pub group: String,
    pub min_light: i32,
    pub max_light: i32,
    pub light_type: LightKind,
    pub herd_size: NatFloat,
    pub companions: Vec<String>,
    inside_exact: Vec<String>,
    inside_begins: Vec<String>,
    inside_first_letters: String,
    pub require_solid_ground: bool,
    pub try_only_surface: bool,
    pub worldgen_climate: bool,
    pub min_temp: f32,
    pub max_temp: f32,
    pub min_rain: f32,
    pub max_rain: f32,
    pub min_forest: f32,
    pub max_forest: f32,
    pub min_shrubs: f32,
    pub max_shrubs: f32,
    pub min_forest_or_shrubs: f32,
    pub min_y: f32,
    pub max_y: f32,
    pub chance: f64,
    pub max_quantity: i32,
    pub max_quantity_by_group: Option<(String, i32)>,
    pub spawn_cap_player_scaling: f32,
    pub min_distance_to_player: i32,
    pub habitat_size: i32,
}

impl RuntimeSpawnConditions {
    /// Parse `server.spawnconditions.runtime` (with `climate` merged).
    pub fn from_json(runtime: &serde_json::Value, climate: Option<&serde_json::Value>) -> Self {
        let g = |k: &str| json_get(runtime, k).or_else(|| climate.and_then(|c| json_get(c, k)));
        let f = |k: &str, d: f32| g(k).and_then(|v| v.as_f64()).map(|v| v as f32).unwrap_or(d);
        let codes: Vec<String> = g("insideBlockCodes")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str())
                    .map(|s| s.strip_prefix("game:").unwrap_or(s).to_string())
                    .collect()
            })
            .unwrap_or_else(|| vec!["air".into()]);
        let (mut exact, mut begins) = (Vec::new(), Vec::new());
        for c in codes {
            match c.strip_suffix('*') {
                Some(p) => begins.push(p.to_string()),
                None => exact.push(c),
            }
        }
        let mut first = String::new();
        for ch in exact
            .iter()
            .chain(begins.iter())
            .filter_map(|s| s.chars().next())
        {
            if !first.contains(ch) {
                first.push(ch);
            }
        }
        Self {
            group: g("group")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            min_light: f("minLightLevel", 0.0) as i32,
            max_light: f("maxLightLevel", 32.0) as i32,
            light_type: g("lightLevelType")
                .and_then(|v| v.as_str())
                .map(LightKind::parse)
                .unwrap_or(LightKind::MaxLight),
            herd_size: NatFloat::from_json(g("herdSize").or_else(|| g("groupSize")), 1.0, 0.0),
            companions: g("companions")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str())
                        .map(|s| s.strip_prefix("game:").unwrap_or(s).to_string())
                        .collect()
                })
                .unwrap_or_default(),
            inside_exact: exact,
            inside_begins: begins,
            inside_first_letters: first,
            require_solid_ground: g("requireSolidGround")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            try_only_surface: g("tryOnlySurface")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            worldgen_climate: g("climateValueMode")
                .and_then(|v| v.as_str())
                .map_or(true, |s| s.eq_ignore_ascii_case("WorldGenValues")),
            min_temp: f("minTemp", -40.0),
            max_temp: f("maxTemp", 40.0),
            min_rain: f("minRain", 0.0),
            max_rain: f("maxRain", 1.0),
            min_forest: f("minForest", 0.0),
            max_forest: f("maxForest", 1.0),
            min_shrubs: f("minShrubs", 0.0),
            max_shrubs: f("maxShrubs", 1.0),
            min_forest_or_shrubs: f("minForestOrShrubs", 0.0),
            min_y: f("minY", -0.05),
            max_y: f("maxY", 2.0),
            chance: g("chance").and_then(|v| v.as_f64()).unwrap_or(1.0),
            max_quantity: f("maxQuantity", 20.0) as i32,
            max_quantity_by_group: g("maxQuantityByGroup").and_then(|v| {
                Some((
                    json_get(v, "code")?
                        .as_str()?
                        .strip_prefix("game:")
                        .unwrap_or(json_get(v, "code")?.as_str()?)
                        .to_string(),
                    json_get(v, "maxQuantity")?.as_i64()? as i32,
                ))
            }),
            spawn_cap_player_scaling: f("spawnCapPlayerScaling", 1.0),
            min_distance_to_player: f("minDistanceToPlayer", 18.0) as i32,
            habitat_size: f("habitatSize", 2.0) as i32,
        }
    }

    /// `CanSpawnInside(block)`.
    pub fn can_spawn_inside(&self, block: &BlockProps) -> bool {
        let path = &block.code;
        let Some(c0) = path.chars().next() else {
            return false;
        };
        if !self.inside_first_letters.contains(c0) {
            return false;
        }
        self.inside_exact.iter().any(|c| c == path)
            || self
                .inside_begins
                .iter()
                .any(|p| path.starts_with(p.as_str()))
    }

    /// `ClimateSpawnCondition.MatchesClimate`.
    pub fn matches_climate(&self, c: &SpawnClimate) -> bool {
        !(self.min_temp > c.temperature
            || self.max_temp < c.temperature
            || self.min_rain > c.rainfall
            || self.max_rain < c.rainfall)
    }

    /// `ClimateSpawnCondition.MatchesForestation`.
    pub fn matches_forestation(&self, c: &SpawnClimate) -> bool {
        !(self.min_forest > c.forest
            || self.max_forest < c.forest
            || self.min_shrubs > c.shrubs
            || self.max_shrubs < c.shrubs
            || self.min_forest_or_shrubs > c.forest.max(c.shrubs))
    }
}

/// `ClimateCondition` subset used for spawning.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpawnClimate {
    pub temperature: f32,
    pub rainfall: f32,
    pub forest: f32,
    pub shrubs: f32,
}

/// One spawnable creature type.
#[derive(Debug, Clone)]
pub struct SpawnType {
    pub code: String,
    pub sc: std::sync::Arc<RuntimeSpawnConditions>,
    pub collision_box: Cuboidf,
    pub habitat_water: bool,
    pub spawn_closer_low_stability: bool,
}

/// `SpawnState`.
#[derive(Debug, Clone)]
struct SpawnState {
    for_type: usize,
    self_and_companions: Vec<usize>,
    spawnable_amount_global: i32,
    spawn_cap_scaled_per_player: i32,
    next_group_size: i32,
    surface_map: Option<Vec<i32>>,
}

/// `SpawnArea`.
struct SpawnArea {
    chunk_y: i32,
    columns: Vec<(i32, i32)>,
    spawn_counts: HashMap<String, i32>,
}

/// A group ready to spawn (`EntitySpawnerResult`).
#[derive(Debug, Clone)]
pub struct SpawnGroup {
    pub positions: Vec<(String, Vec3d)>,
    state_index: usize,
    quantity: i32,
}

/// World queries the spawner needs.
pub trait SpawnWorld {
    /// Positions of playing clients (dimension 0).
    fn players(&self) -> Vec<Vec3d>;
    /// `WorldMap.GetChunk(x, y, z) != null`.
    fn chunk_loaded(&self, cx: i32, cy: i32, cz: i32) -> bool;
    /// Entity codes grouped by chunk (`chunk.Entities` for every chunk).
    fn entities_by_chunk(&self) -> HashMap<(i32, i32, i32), Vec<String>>;
    /// All loaded entity codes (`LoadedEntities`), with `originaltype` applied.
    fn loaded_entity_codes(&self) -> Vec<String>;
    /// `MapChunk.WorldGenTerrainHeightMap`.
    fn terrain_height(&self, x: i32, z: i32) -> Option<i32>;
    /// Worldgen climate at the column (`getWorldGenClimateAt` at seaLevel*1.09),
    /// with forest/shrub (`AddWorldGenForestShrub`).
    fn climate(&self, x: i32, y: i32, z: i32, worldgen: bool) -> Option<SpawnClimate>;
    fn light(&self, x: i32, y: i32, z: i32, kind: LightKind) -> i32;
    /// Player temporal stability (`temporalStability` watched attribute).
    fn player_stability(&self, player: Vec3d) -> f64;
    fn total_days(&self) -> f64;
}

/// `ServerSystemEntitySpawner`.
pub struct EntitySpawner {
    pub types: Vec<SpawnType>,
    by_code: HashMap<String, usize>,
    spawn_areas: Vec<SpawnArea>,
    spawn_states: Vec<SpawnState>,
    pub ready_to_spawn: Vec<SpawnGroup>,
    slow_accum: f32,
    first: bool,
    shuffled_y: [i32; 7],
    surface_map_try_id: i32,
    pub grace_until_total_days: f64,
    pub spawn_cap_player_scaling: f32,
    rng: Rng,
}

impl EntitySpawner {
    pub fn new(
        types: Vec<SpawnType>,
        grace_until_total_days: f64,
        spawn_cap_player_scaling: f32,
        seed: u64,
    ) -> Self {
        let by_code = types
            .iter()
            .enumerate()
            .map(|(i, t)| (t.code.clone(), i))
            .collect();
        Self {
            types,
            by_code,
            spawn_areas: Vec::new(),
            spawn_states: Vec::new(),
            ready_to_spawn: Vec::new(),
            slow_accum: 0.0,
            first: true,
            shuffled_y: [-3, -2, -1, 0, 1, 2, 3],
            surface_map_try_id: 0,
            grace_until_total_days,
            spawn_cap_player_scaling,
            rng: Rng::new(seed),
        }
    }

    fn shuffle<T>(rng: &mut Rng, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = rng.next_int(i as i32 + 1) as usize;
            v.swap(i, j);
        }
    }

    /// `PrepareForSpawning` + `FindMobSpawnPositions_offthread`, run every
    /// 250 ms (`SpawnReadyMobs` listener). Returns groups to spawn now.
    pub fn tick(
        &mut self,
        dt: f32,
        world: &dyn SpawnWorld,
        ba: &BlockAccess<'_>,
        sea_level: i32,
    ) -> Vec<SpawnGroup> {
        let ready = std::mem::take(&mut self.ready_to_spawn);
        self.slow_accum += dt;
        if self.first || self.slow_accum > 10.0 {
            self.load_viable_spawn_areas(world);
            self.slow_accum = 0.0;
            self.first = false;
        }
        let players = world.players();
        if !players.is_empty() {
            self.reload_spawn_states(world, players.len() as i32);
            let sky_height = ba.map_height - sea_level;
            let areas = std::mem::take(&mut self.spawn_areas);
            for area in &areas {
                for &(x, z) in &area.columns {
                    self.try_spawn_something_at(
                        x,
                        area.chunk_y,
                        z,
                        &area.spawn_counts,
                        world,
                        ba,
                        &players,
                        sea_level,
                        sky_height,
                    );
                }
            }
            self.spawn_areas = areas;
        }
        ready
    }

    fn load_viable_spawn_areas(&mut self, world: &dyn SpawnWorld) {
        let mut areas = Vec::new();
        let players = world.players();
        // Group entities by chunk once instead of scanning every entity for
        // each of the 7x7x7 chunks around every player.
        let by_chunk = if players.is_empty() {
            HashMap::new()
        } else {
            world.entities_by_chunk()
        };
        for p in players {
            let cx = p.x as i32 / 32;
            let cy = p.y as i32 / 32;
            let cz = p.z as i32 / 32;
            let mut counts: HashMap<String, i32> = HashMap::new();
            let mut cols = Vec::new();
            for dx in -3..=3 {
                for dz in -3..=3 {
                    let (x, z) = (cx + dx, cz + dz);
                    let mut loaded = false;
                    for dy in (-3).max(-cy)..=3 {
                        if !world.chunk_loaded(x, cy + dy, z) {
                            continue;
                        }
                        loaded = true;
                        for code in by_chunk.get(&(x, cy + dy, z)).into_iter().flatten() {
                            if let Some(count) = counts.get_mut(code) {
                                *count += 1;
                            } else {
                                counts.insert(code.clone(), 1);
                            }
                        }
                    }
                    if loaded && !cols.contains(&(x, z)) {
                        cols.push((x, z));
                    }
                }
            }
            if !cols.is_empty() {
                Self::shuffle(&mut self.rng, &mut cols);
                areas.push(SpawnArea {
                    chunk_y: cy,
                    columns: cols,
                    spawn_counts: counts,
                });
            }
        }
        self.spawn_areas = areas;
    }

    /// `ReloadSpawnStates_offthread`.
    fn reload_spawn_states(&mut self, world: &dyn SpawnWorld, online_players: i32) {
        let days_left = self.grace_until_total_days - world.total_days();
        let mut loaded: HashMap<String, i32> = HashMap::new();
        for code in world.loaded_entity_codes() {
            *loaded.entry(code.clone()).or_insert(0) += 1;
            if let Some(&ti) = self.by_code.get(&code) {
                if let Some((g, _)) = &self.types[ti].sc.max_quantity_by_group {
                    if super::wildcard(g, &code) {
                        *loaded.entry(g.clone()).or_insert(0) += 1;
                    }
                }
            }
        }
        let mut states = Vec::new();
        for (ti, ty) in self.types.iter().enumerate() {
            let c = &ty.sc;
            if c.max_quantity == 0
                || (days_left > 0.0 && c.group == "hostile")
                || self.rng.next_double() >= c.chance
            {
                continue;
            }
            let q_now = loaded.get(&ty.code).copied().unwrap_or(0);
            let cap_mul = 1.0
                + ((online_players - 1) as f32
                    * self.spawn_cap_player_scaling
                    * c.spawn_cap_player_scaling)
                    .max(0.0);
            let mut amount = (c.max_quantity as f32 * cap_mul - q_now as f32) as i32;
            if let Some((g, gmax)) = &c.max_quantity_by_group {
                let qg = loaded.get(g).copied().unwrap_or(0);
                amount = amount.min((*gmax as f32 * cap_mul) as i32 - qg);
            }
            if amount <= 0 {
                continue;
            }
            let mut sac = vec![ti];
            for comp in &c.companions {
                if let Some(&ci) = self.by_code.get(comp) {
                    sac.push(ci);
                }
            }
            states.push(SpawnState {
                for_type: ti,
                self_and_companions: sac,
                spawnable_amount_global: amount,
                spawn_cap_scaled_per_player: (c.max_quantity as f32 * cap_mul
                    / online_players as f32) as i32,
                next_group_size: -1,
                surface_map: None,
            });
        }
        self.spawn_states = states;
    }

    fn random_within_same_chunk(&mut self, x: i32) -> i32 {
        (x & -32) + (x + self.rng.next_int(11) - 5 + 32) % 32
    }

    #[allow(clippy::too_many_arguments)]
    fn try_spawn_something_at(
        &mut self,
        base_x: i32,
        base_y: i32,
        base_z: i32,
        spawn_counts: &HashMap<String, i32>,
        world: &dyn SpawnWorld,
        ba: &BlockAccess<'_>,
        players: &[Vec3d],
        sea_level: i32,
        sky_height: i32,
    ) {
        let map_y = ba.map_height;
        let try_id = self.surface_map_try_id;
        self.surface_map_try_id += 1;
        let mut shuffled = self.shuffled_y;
        Self::shuffle(&mut self.rng, &mut shuffled);
        self.shuffled_y = shuffled;
        // Every spawn type samples positions inside this one chunk column,
        // so look each column's terrain height up at most once per call.
        const HEIGHT_UNSET: i32 = i32::MIN;
        const HEIGHT_NONE: i32 = i32::MIN + 1;
        let mut heights = [HEIGHT_UNSET; 1024];
        let y_rel = |y: f64| {
            if y > sea_level as f64 {
                1.0 + (y - sea_level as f64) / sky_height as f64
            } else {
                y / sea_level as f64
            }
        };
        for &sy in &shuffled {
            let start_y = (base_y + sy) * 32 + self.rng.next_int(32);
            if start_y <= -3 || start_y >= map_y + 3 {
                continue;
            }
            let start_x = base_x * 32 + self.rng.next_int(32);
            let start_z = base_z * 32 + self.rng.next_int(32);
            for si in 0..self.spawn_states.len() {
                let ti = self.spawn_states[si].for_type;
                if self.spawn_states[si].spawnable_amount_global <= 0 {
                    continue;
                }
                let area_spawned = spawn_counts.get(&self.types[ti].code).copied().unwrap_or(0);
                if area_spawned > self.spawn_states[si].spawn_cap_scaled_per_player {
                    continue;
                }
                let sc = self.types[ti].sc.clone();
                if !sc.try_only_surface {
                    let y = (start_y + 3) as f64;
                    if sc.min_y as f64 > y_rel(y) {
                        continue;
                    }
                    if (sc.max_y as f64) < y_rel(y - 6.0) {
                        continue;
                    }
                }
                let mut tries = 10;
                while self.spawn_states[si].next_group_size <= 0 && tries > 0 {
                    tries -= 1;
                    let mut hs = sc.herd_size;
                    let val = hs.next_float(1.0, &mut self.rng);
                    let extra =
                        ((val - (val as i32) as f32) as f64 > self.rng.next_double()) as i32;
                    self.spawn_states[si].next_group_size = val as i32 + extra;
                }
                if self.spawn_states[si].next_group_size <= 0 {
                    self.spawn_states[si].next_group_size = -1;
                    continue;
                }
                let group = self.spawn_states[si].next_group_size;
                let sac = self.spawn_states[si].self_and_companions.clone();
                let mut type_to_spawn = sac[0];
                let mut positions: Vec<(String, Vec3d)> = Vec::new();
                let tries = group * 4 + 5;
                let mut i = 0;
                while i < tries && (positions.len() as i32) < group {
                    let px = self.random_within_same_chunk(start_x);
                    let pz = self.random_within_same_chunk(start_z);
                    let mut py;
                    if sc.try_only_surface {
                        let idx = ((pz.rem_euclid(32)) * 32 + px.rem_euclid(32)) as usize;
                        let st = &mut self.spawn_states[si];
                        let map = st.surface_map.get_or_insert_with(|| vec![-1; 1024]);
                        if map[idx] == try_id {
                            i += 1;
                            continue;
                        }
                        map[idx] = try_id;
                        // Negative coordinates can leave the chunk; skip the
                        // cache there so two columns never share an entry.
                        let in_chunk = px.div_euclid(32) == base_x && pz.div_euclid(32) == base_z;
                        let mut h = if in_chunk { heights[idx] } else { HEIGHT_UNSET };
                        if h == HEIGHT_UNSET {
                            h = world.terrain_height(px, pz).unwrap_or(HEIGHT_NONE);
                            if in_chunk {
                                heights[idx] = h;
                            }
                        }
                        if h == HEIGHT_NONE {
                            i += 1;
                            continue;
                        }
                        py = h + 1;
                    } else {
                        py = (start_y + self.rng.next_int(7) - 3).max(1);
                    }
                    if py < 1 || py >= map_y {
                        i += 2;
                        continue;
                    }
                    let yr = y_rel(py as f64);
                    if (sc.min_y as f64) > yr || (sc.max_y as f64) < yr {
                        i += 2;
                        continue;
                    }
                    if !positions.is_empty() && sac.len() > 1 {
                        type_to_spawn = sac[1 + self.rng.next_int(sac.len() as i32 - 1) as usize];
                    }
                    if let Some(p) =
                        self.can_spawn_at(type_to_spawn, (px, &mut py, pz), &sc, world, ba, players)
                    {
                        positions.push((self.types[type_to_spawn].code.clone(), p));
                    }
                    if positions.is_empty() {
                        i += 1;
                    }
                    i += 1;
                }
                if positions.len() as i32 >= group {
                    self.ready_to_spawn.push(SpawnGroup {
                        positions,
                        state_index: si,
                        quantity: group,
                    });
                    self.spawn_states[si].spawnable_amount_global -= group;
                    self.spawn_states[si].next_group_size = -1;
                }
            }
        }
    }

    /// `CanSpawnAt_offthread`.
    fn can_spawn_at(
        &mut self,
        ti: usize,
        pos: (i32, &mut i32, i32),
        sc: &RuntimeSpawnConditions,
        world: &dyn SpawnWorld,
        ba: &BlockAccess<'_>,
        players: &[Vec3d],
    ) -> Option<Vec3d> {
        let (x, y, z) = pos;
        if *y <= 0 || *y >= ba.map_height {
            return None;
        }
        let ty = &self.types[ti];
        let mut ty_y = *y;
        let climate;
        let mut block;
        if sc.try_only_surface {
            climate = world
                .climate(x, ty_y, z, sc.worldgen_climate)
                .filter(|c| sc.matches_climate(c))?;
            block = ba.block(x, ty_y, z, Layer::Default);
            if !sc.can_spawn_inside(&block) {
                return None;
            }
            ty_y -= 1;
            let below = ba.block(x, ty_y, z, Layer::Solid);
            if !can_creature_spawn_on(&below, sc) {
                return None;
            }
        } else {
            block = ba.block(x, ty_y, z, Layer::Default);
            let mut ok = false;
            for _ in 0..5 {
                ty_y -= 1;
                if ty_y < 0 {
                    break;
                }
                let below = ba.block(x, ty_y, z, Layer::Default);
                if sc.can_spawn_inside(&block) && can_creature_spawn_on(&below, sc) {
                    ok = true;
                    break;
                }
                *y -= 1;
                block = below;
            }
            if !ok {
                return None;
            }
            climate = world
                .climate(x, ty_y, z, sc.worldgen_climate)
                .filter(|c| sc.matches_climate(c))?;
        }
        ty_y += 1;
        if !sc.matches_forestation(&climate) {
            return None;
        }
        let mut y_off = 1e-7;
        let boxes = ba.collision_boxes(x, ty_y, z, block.id);
        if let Some(b) = boxes.first() {
            y_off += (b.y2.max(b.y1) % 1.0) as f64;
        }
        let p = Vec3d::new(x as f64 + 0.5, *y as f64 + y_off, z as f64 + 0.5);
        let cbox = ty.collision_box.omni_not_down_grow_by(0.1);
        if CollisionTester::is_colliding(ba, &cbox, p, false) {
            return None;
        }
        if let Some(plr) = players.iter().min_by(|a, b| {
            a.square_distance_to(p.x, p.y, p.z)
                .total_cmp(&b.square_distance_to(p.x, p.y, p.z))
        }) {
            if !can_spawn_nearby(ty, *plr, p, sc, world, &mut self.rng) {
                return None;
            }
        }
        if sc.habitat_size > 0 && ty.habitat_water {
            let hb = sc.habitat_size;
            let bp = p.as_block_pos();
            for (dx, dz) in [(0, -hb), (hb, 0), (-hb, 0), (0, hb)] {
                if !sc.can_spawn_inside(&ba.block(bp.0 + dx, bp.1, bp.2 + dz, Layer::Default)) {
                    return None;
                }
            }
        }
        Some(p)
    }

    /// `EntitySpawnerResult.Spawn`: re-check and return the entities to create
    /// (code, position, yaw) and the shared herd id.
    pub fn finalize(
        &mut self,
        group: SpawnGroup,
        ba: &BlockAccess<'_>,
        try_spawn: &dyn Fn(&str, Vec3d) -> bool,
    ) -> Vec<(String, Vec3d, f32)> {
        let mut out = Vec::new();
        let state_index = group.state_index;
        let Some(state) = self.spawn_states.get(state_index).cloned() else {
            return out;
        };
        let sc = self.types[state.for_type].sc.clone();
        let mut quantity = group.quantity;
        let mut total = 0;
        for (code, pos) in group.positions {
            if quantity <= 0 {
                break;
            }
            quantity -= 1;
            let bp = pos.as_block_pos();
            if bp.1 <= 0 || bp.1 >= ba.map_height {
                continue;
            }
            if !sc.can_spawn_inside(&ba.block(bp.0, bp.1, bp.2, Layer::Default)) {
                continue;
            }
            if !can_creature_spawn_on(&ba.block(bp.0, bp.1 - 1, bp.2, Layer::Solid), &sc) {
                continue;
            }
            // `EventManager.TriggerTrySpawnEntity`.
            if !try_spawn(&code, pos) {
                continue;
            }
            let yaw = self.rng.next_f32() * std::f32::consts::TAU;
            out.push((code, pos, yaw));
            total += 1;
        }
        if total < quantity {
            if let Some(st) = self.spawn_states.get_mut(state_index) {
                st.spawnable_amount_global += quantity - total;
            }
        }
        out
    }
}

/// `Block.CanCreatureSpawnOn` (no block behaviors override it in vanilla
/// creature spawning paths; `AllowSpawnCreatureGroups` defaults to `*`).
fn can_creature_spawn_on(block: &BlockProps, sc: &RuntimeSpawnConditions) -> bool {
    let groups = block
        .attributes
        .as_ref()
        .and_then(|a| json_get(a, "allowSpawnCreatureGroups"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        });
    let allowed = match groups {
        None => true,
        Some(g) => {
            !g.is_empty() && (g.iter().any(|x| x == "*") || g.iter().any(|x| *x == sc.group))
        }
    };
    if !allowed {
        return false;
    }
    !sc.require_solid_ground || block.side_solid[4]
}

/// `SystemTemporalStability.CanSpawnNearby` (no rifts or storms simulated).
fn can_spawn_nearby(
    ty: &SpawnType,
    player: Vec3d,
    p: Vec3d,
    sc: &RuntimeSpawnConditions,
    world: &dyn SpawnWorld,
    rng: &mut Rng,
) -> bool {
    let bp = p.as_block_pos();
    let here = world.light(bp.0, bp.1, bp.2, sc.light_type);
    let sq = player.square_distance_to(p.x, p.y, p.z);
    if ty.spawn_closer_low_stability {
        let m = (4.0 * world.player_stability(player)).min(1.0);
        if here as f64 * m > sc.max_light as f64 || (here as f64 * m) < sc.min_light as f64 {
            return false;
        }
        if world.light(bp.0, bp.1, bp.2, LightKind::OnlySunLight) >= 16 {
            // No rifts: `NearestRiftDistance` is 9999.
            let _ = rng;
            return false;
        }
        if m < 0.5 {
            return sq < 100.0;
        }
        return sq > (sc.min_distance_to_player * sc.min_distance_to_player) as f64 * m;
    }
    if sc.min_light > here || sc.max_light < here {
        return false;
    }
    sq > (sc.min_distance_to_player * sc.min_distance_to_player) as f64
}
