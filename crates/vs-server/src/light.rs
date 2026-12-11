//! Propagated block-light map for server-side spawn/AI checks.
//!
//! The official client relights chunks itself, so this map is not used for
//! rendering. It only answers `EnumLightLevelType.OnlyBlockLight` and
//! `MaxLight` queries with vanilla's 0..31 brightness scale and absorption
//! rules.

use rustc_hash::FxHashMap as HashMap;
use std::sync::{Arc, Mutex, RwLock};

use vs_assets::AssetRegistry;

use crate::world::World;

const CHUNK_SIZE: i32 = 32;
const CHUNK_VOLUME: usize = 32 * 32 * 32;
const REGION_CHUNKS: i32 = 3;
const REGION_SIZE: i32 = CHUNK_SIZE * REGION_CHUNKS;
const REGION_VOLUME: usize = (REGION_SIZE * REGION_SIZE * REGION_SIZE) as usize;

#[derive(Clone, Copy, Default)]
struct LightProps {
    absorption: u8,
    value: u8,
}

pub struct BlockLightMap {
    world: Arc<World>,
    props: Vec<LightProps>,
    chunks: RwLock<HashMap<(i32, i32, i32), Arc<[u8; CHUNK_VOLUME]>>>,
    /// Background region builder for `prefetch` (keys queued or building).
    pending: Mutex<std::collections::HashSet<(i32, i32, i32)>>,
    builder: std::sync::OnceLock<Mutex<std::sync::mpsc::Sender<(i32, i32, i32)>>>,
}

impl BlockLightMap {
    pub fn new(world: Arc<World>, assets: &AssetRegistry) -> Self {
        let max_id = assets
            .assets
            .blocks
            .iter()
            .filter_map(|block| block.block_id)
            .max()
            .unwrap_or(0)
            .max(1) as usize;
        let mut props = vec![LightProps::default(); max_id + 1];
        for block in &assets.assets.blocks {
            let Some(id) = block.block_id else {
                continue;
            };
            if id < 0 {
                continue;
            }
            let value = block.light_hsv.get(2).copied().unwrap_or(0).clamp(0, 31) as u8;
            let absorption = block.light_absorption.unwrap_or(0).clamp(0, 255) as u8;
            if let Some(slot) = props.get_mut(id as usize) {
                *slot = LightProps { absorption, value };
            }
        }
        Self {
            world,
            props,
            chunks: RwLock::new(HashMap::default()),
            pending: Mutex::new(std::collections::HashSet::new()),
            builder: std::sync::OnceLock::new(),
        }
    }

    fn props(&self, id: i32) -> LightProps {
        if id <= 0 {
            return LightProps::default();
        }
        self.props.get(id as usize).copied().unwrap_or_default()
    }

    fn invalidate(&self, dirty: &[(i32, i32, i32)]) {
        if dirty.is_empty() {
            return;
        }
        let mut chunks = self.chunks.write().expect("light chunks lock");
        for (cx, cy, cz) in dirty {
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        chunks.remove(&(cx + dx, cy + dy, cz + dz));
                    }
                }
            }
        }
    }

    /// Cached light level without building: `None` when the chunk is not
    /// in the cache yet.
    pub fn cached_block_light(&self, pos: (i32, i32, i32)) -> Option<Option<u8>> {
        let dirty = self.world.take_light_dirty();
        self.invalidate(&dirty);
        let key = (
            pos.0.div_euclid(CHUNK_SIZE),
            pos.1.div_euclid(CHUNK_SIZE),
            pos.2.div_euclid(CHUNK_SIZE),
        );
        let levels = self
            .chunks
            .read()
            .expect("light chunks lock")
            .get(&key)
            .cloned()?;
        let local = ((pos.1.rem_euclid(CHUNK_SIZE) * CHUNK_SIZE + pos.2.rem_euclid(CHUNK_SIZE))
            * CHUNK_SIZE
            + pos.0.rem_euclid(CHUNK_SIZE)) as usize;
        Some(levels.get(local).copied())
    }

    /// Build the region around `pos` on a background thread.
    pub fn prefetch(self: &Arc<Self>, pos: (i32, i32, i32)) {
        let key = (
            pos.0.div_euclid(CHUNK_SIZE),
            pos.1.div_euclid(CHUNK_SIZE),
            pos.2.div_euclid(CHUNK_SIZE),
        );
        if !self.pending.lock().expect("light pending lock").insert(key) {
            return;
        }
        let tx = self.builder.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<(i32, i32, i32)>();
            let map = Arc::downgrade(self);
            std::thread::Builder::new()
                .name("light-prefetch".into())
                .spawn(move || {
                    while let Ok(key) = rx.recv() {
                        let Some(map) = map.upgrade() else { break };
                        map.block_light_at((
                            key.0 * CHUNK_SIZE,
                            key.1 * CHUNK_SIZE,
                            key.2 * CHUNK_SIZE,
                        ));
                        map.pending.lock().expect("light pending lock").remove(&key);
                    }
                })
                .expect("spawn light prefetch thread");
            Mutex::new(tx)
        });
        let _ = tx.lock().expect("light builder lock").send(key);
    }

    pub fn block_light_at(&self, pos: (i32, i32, i32)) -> Option<u8> {
        let dirty = self.world.take_light_dirty();
        self.invalidate(&dirty);
        let key = (
            pos.0.div_euclid(CHUNK_SIZE),
            pos.1.div_euclid(CHUNK_SIZE),
            pos.2.div_euclid(CHUNK_SIZE),
        );
        // Look up in its own statement: in an `if let` scrutinee the read guard
        // would live through the `else` branch, which takes the write lock on
        // the same `RwLock` and deadlocks.
        let cached = self
            .chunks
            .read()
            .expect("light chunks lock")
            .get(&key)
            .cloned();
        let levels = if let Some(levels) = cached {
            levels
        } else {
            let built = self.build_region(key)?;
            let mut chunks = self.chunks.write().expect("light chunks lock");
            for (offset_x, offset_y, offset_z) in
                (0..3).flat_map(|x| (0..3).flat_map(move |y| (0..3).map(move |z| (x, y, z))))
            {
                let chunk_key = (
                    key.0 + offset_x - 1,
                    key.1 + offset_y - 1,
                    key.2 + offset_z - 1,
                );
                if let Some(slice) = built.get(&(offset_x, offset_y, offset_z)) {
                    chunks.insert(chunk_key, Arc::clone(slice));
                }
            }
            // Bound the cache; the map is only a server-side spawn aid and
            // chunks are cheap to rebuild after eviction.
            if chunks.len() > 4096 {
                let remove: Vec<_> = chunks.keys().take(chunks.len() - 4096).copied().collect();
                for key in remove {
                    chunks.remove(&key);
                }
            }
            chunks.get(&key).cloned()?
        };
        let local = ((pos.1.rem_euclid(CHUNK_SIZE) * CHUNK_SIZE + pos.2.rem_euclid(CHUNK_SIZE))
            * CHUNK_SIZE
            + pos.0.rem_euclid(CHUNK_SIZE)) as usize;
        levels.get(local).copied()
    }

    fn build_region(
        &self,
        center: (i32, i32, i32),
    ) -> Option<HashMap<(i32, i32, i32), Arc<[u8; CHUNK_VOLUME]>>> {
        let mut solid = vec![0i32; REGION_VOLUME];
        let mut fluid = vec![0i32; REGION_VOLUME];
        let mut any = false;
        for ox in 0..REGION_CHUNKS {
            for oy in 0..REGION_CHUNKS {
                for oz in 0..REGION_CHUNKS {
                    let key = (center.0 + ox - 1, center.1 + oy - 1, center.2 + oz - 1);
                    // Chunks without saved or generated layers (flat and
                    // replay worlds) are empty apart from their edits; they
                    // still get cached so lookups stop missing.
                    let (solid_layer, fluid_layer) = self
                        .world
                        .chunk_block_layers(key)
                        .unwrap_or_else(|| (Arc::from(Vec::new()), Arc::from(Vec::new())));
                    any = true;
                    let solid_edits = self.world.block_edits_in_chunk(key);
                    let fluid_edits = self.world.liquid_edits_in_chunk(key);
                    // Copy layer rows (32 x-values each) straight into the
                    // region, then overlay the sparse edits: a per-cell edit
                    // lookup costs ~900k hash probes per region build.
                    let row = CHUNK_SIZE as usize;
                    for y in 0..CHUNK_SIZE {
                        for z in 0..CHUNK_SIZE {
                            let local = ((y * CHUNK_SIZE + z) * CHUNK_SIZE) as usize;
                            let region =
                                (((oy * CHUNK_SIZE + y) * REGION_SIZE + (oz * CHUNK_SIZE + z))
                                    * REGION_SIZE
                                    + ox * CHUNK_SIZE) as usize;
                            for (dst, layer) in
                                [(&mut solid, &solid_layer), (&mut fluid, &fluid_layer)]
                            {
                                match layer.get(local..local + row) {
                                    Some(src) => dst[region..region + row].copy_from_slice(src),
                                    None => {
                                        for x in 0..row {
                                            dst[region + x] =
                                                layer.get(local + x).copied().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    for (edits, dst) in [(&solid_edits, &mut solid), (&fluid_edits, &mut fluid)] {
                        for (&pos, &id) in edits.iter() {
                            let x = pos.0 - key.0 * CHUNK_SIZE;
                            let y = pos.1 - key.1 * CHUNK_SIZE;
                            let z = pos.2 - key.2 * CHUNK_SIZE;
                            if !(0..CHUNK_SIZE).contains(&x)
                                || !(0..CHUNK_SIZE).contains(&y)
                                || !(0..CHUNK_SIZE).contains(&z)
                            {
                                continue;
                            }
                            let region = (((oy * CHUNK_SIZE + y) * REGION_SIZE
                                + (oz * CHUNK_SIZE + z))
                                * REGION_SIZE
                                + (ox * CHUNK_SIZE + x))
                                as usize;
                            dst[region] = id;
                        }
                    }
                }
            }
        }
        if !any {
            return None;
        }

        let mut levels = vec![0u8; REGION_VOLUME];
        let mut buckets: Vec<Vec<u32>> = (0..32).map(|_| Vec::new()).collect();
        for index in 0..REGION_VOLUME {
            let solid_props = self.props(solid[index]);
            let fluid_props = self.props(fluid[index]);
            let source = if solid[index] != 0 {
                solid_props.value
            } else {
                fluid_props.value
            };
            if source > 0 {
                levels[index] = source;
                buckets[source as usize].push(index as u32);
            }
        }

        let stride_x = 1;
        let stride_y = (REGION_SIZE * REGION_SIZE) as isize;
        let stride_z = REGION_SIZE as isize;
        for level in (1..32usize).rev() {
            while let Some(index) = buckets[level].pop() {
                let current = index as isize;
                let x = (index as i32) % REGION_SIZE;
                let z = ((index as i32) / REGION_SIZE) % REGION_SIZE;
                let y = (index as i32) / (REGION_SIZE * REGION_SIZE);
                if levels[index as usize] != level as u8 {
                    continue;
                }
                let solid_props = self.props(solid[index as usize]);
                let fluid_props = self.props(fluid[index as usize]);
                let absorption = solid_props.absorption.max(fluid_props.absorption);
                let next = level as i32 - 1 - absorption as i32;
                if next <= 0 {
                    continue;
                }
                let next = next as u8;
                let neighbours = [
                    (x > 0).then_some(current - stride_x),
                    (x + 1 < REGION_SIZE).then_some(current + stride_x),
                    (y > 0).then_some(current - stride_y),
                    (y + 1 < REGION_SIZE).then_some(current + stride_y),
                    (z > 0).then_some(current - stride_z),
                    (z + 1 < REGION_SIZE).then_some(current + stride_z),
                ];
                for neighbour in neighbours.into_iter().flatten() {
                    let index = neighbour as usize;
                    if next > levels[index] {
                        levels[index] = next;
                        buckets[next as usize].push(index as u32);
                    }
                }
            }
        }

        let mut out = HashMap::default();
        for ox in 0..REGION_CHUNKS {
            for oy in 0..REGION_CHUNKS {
                for oz in 0..REGION_CHUNKS {
                    let mut slice = Box::new([0u8; CHUNK_VOLUME]);
                    for y in 0..CHUNK_SIZE {
                        for z in 0..CHUNK_SIZE {
                            for x in 0..CHUNK_SIZE {
                                let source = (((oy * CHUNK_SIZE + y) * REGION_SIZE
                                    + (oz * CHUNK_SIZE + z))
                                    * REGION_SIZE
                                    + (ox * CHUNK_SIZE + x))
                                    as usize;
                                let target = ((y * CHUNK_SIZE + z) * CHUNK_SIZE + x) as usize;
                                slice[target] = levels[source];
                            }
                        }
                    }
                    out.insert((ox, oy, oz), Arc::from(slice));
                }
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn torch_falloff_matches_vanilla_distance_rule() {
        // Pure propagation check over a synthetic air region.
        let props = LightProps {
            absorption: 0,
            value: 14,
        };
        let mut levels = vec![0u8; 32 * 32 * 32];
        let source = (16 * 32 + 16) * 32 + 16;
        levels[source] = props.value;
        let mut buckets: Vec<Vec<u32>> = (0..32).map(|_| Vec::new()).collect();
        buckets[props.value as usize].push(source as u32);
        for level in (1..32usize).rev() {
            while let Some(index) = buckets[level].pop() {
                let index = index as usize;
                if levels[index] != level as u8 {
                    continue;
                }
                let x = index % 32;
                let z = (index / 32) % 32;
                let y = index / 1024;
                let next = level as u8 - 1;
                if next == 0 {
                    continue;
                }
                let neighbours = [
                    (x > 0).then_some(index - 1),
                    (x < 31).then_some(index + 1),
                    (y > 0).then_some(index - 1024),
                    (y < 31).then_some(index + 1024),
                    (z > 0).then_some(index - 32),
                    (z < 31).then_some(index + 32),
                ];
                for neighbour in neighbours.into_iter().flatten() {
                    if next > levels[neighbour] {
                        levels[neighbour] = next;
                        buckets[next as usize].push(neighbour as u32);
                    }
                }
            }
        }
        assert_eq!(levels[source + 1], 13);
        assert_eq!(levels[source + 12], 2);
        assert_eq!(levels[source + 13], 1);
        assert_eq!(levels[source + 14], 0);
    }
}
