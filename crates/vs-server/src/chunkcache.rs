//! Shared chunk cache.
//!
//! Chunks are identical for every player, but the old join/movement path
//! regenerated and re-compressed the whole radius for every client and every
//! chunk crossing. This cache stores the encoded `ServerChunk` field bytes so
//! a chunk is generated once per process and only the small outer frame is
//! rebuilt per batch.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tracing::warn;
use vs_proto as proto;

use crate::flatworld;
use crate::packets;
use crate::worldgen::WorldGenHandle;

pub type ChunkKey = (i32, i32, i32);

const BATCH_CACHE_BYTES: usize = 32 * 1024 * 1024;

pub struct ChunkCache {
    chunks: Mutex<HashMap<ChunkKey, Arc<[u8]>>>,
    map_chunks: Mutex<HashMap<(i32, i32), Arc<[u8]>>>,
    map_regions: Mutex<HashMap<(i32, i32), Arc<[u8]>>>,
    /// Compressed frames for an identical ordered chunk batch. All clients
    /// joining at one spawn point request the same batches.
    batches: Mutex<(HashMap<Vec<ChunkKey>, Arc<[u8]>>, usize)>,
    /// Native worldgen fallback for chunks absent from the official save.
    worldgen: Mutex<Option<Arc<WorldGenHandle>>>,
    worldgen_map_chunks: Mutex<HashMap<(i32, i32), Arc<[u8]>>>,
    /// Worldgen tiles that already have a speculative request queued or done.
    /// Tiles are global 9-chunk squares, so the key is the tile index.
    prefetch_tiles: Mutex<HashSet<(i32, i32)>>,
    /// `GenMaps` output for flat-world map regions.
    flat_maps: Mutex<Option<Arc<crate::flatmaps::FlatRegionMaps>>>,
    /// Vanilla `AutoGenerateChunks`: generate missing columns on demand.
    auto_generate: AtomicBool,
    /// Vanilla `DoDecorationPass`: run the vegetation/decoration pass.
    decoration: AtomicBool,
    /// Vanilla `GenerateVegetation`: place trees and shrubs.
    vegetation: AtomicBool,
}

impl Default for ChunkCache {
    fn default() -> Self {
        Self {
            chunks: Mutex::new(HashMap::new()),
            map_chunks: Mutex::new(HashMap::new()),
            map_regions: Mutex::new(HashMap::new()),
            batches: Mutex::new((HashMap::new(), 0)),
            worldgen: Mutex::new(None),
            flat_maps: Mutex::new(None),
            worldgen_map_chunks: Mutex::new(HashMap::new()),
            prefetch_tiles: Mutex::new(HashSet::new()),
            auto_generate: AtomicBool::new(true),
            decoration: AtomicBool::new(true),
            vegetation: AtomicBool::new(true),
        }
    }
}

impl ChunkCache {
    #[allow(dead_code)]
    pub fn chunk_count(&self) -> usize {
        self.chunks.lock().expect("chunk cache poisoned").len()
    }

    /// A chunk field the server has already built (sent or prefetched).
    pub fn loaded_chunk_field(&self, key: ChunkKey) -> Option<Arc<[u8]>> {
        self.chunks
            .lock()
            .expect("chunk cache poisoned")
            .get(&key)
            .cloned()
    }

    /// The native worldgen worker, when one is running.
    pub fn worldgen_handle(&self) -> Option<Arc<WorldGenHandle>> {
        self.worldgen.lock().expect("worldgen handle lock").clone()
    }

    pub fn set_worldgen(&self, handle: Arc<WorldGenHandle>) {
        handle.set_decoration(self.decoration.load(Ordering::Relaxed));
        handle.set_vegetation(self.vegetation.load(Ordering::Relaxed));
        *self.worldgen.lock().expect("worldgen handle lock") = Some(handle);
    }

    /// Metadata for `/wgen structures list`.
    pub async fn structures_at(&self, pos: (i32, i32, i32)) -> Vec<String> {
        let handle = self
            .worldgen
            .lock()
            .expect("worldgen handle lock")
            .clone();
        match handle {
            Some(handle) => handle.structures_at(pos).await,
            None => Vec::new(),
        }
    }

    pub async fn spawn_structure(
        &self,
        index: usize,
        schematic: usize,
        rotation: usize,
        pos: (i32, i32, i32),
    ) -> Result<crate::worldgen::StructurePaste, String> {
        let handle = self
            .worldgen
            .lock()
            .expect("worldgen handle lock")
            .clone();
        match handle {
            Some(handle) => handle.spawn_structure(index, schematic, rotation, pos).await,
            None => Err("World generation is not available.".to_string()),
        }
    }

    pub async fn debug_map(
        &self,
        command: crate::worldgen::DebugMapCommand,
    ) -> Result<Vec<String>, String> {
        let handle = self
            .worldgen
            .lock()
            .expect("worldgen handle lock")
            .clone();
        match handle {
            Some(handle) => handle.debug_map(command).await,
            None => Err("World generation is not available.".to_string()),
        }
    }

    pub async fn test_tree(
        &self,
        code: String,
        size: f32,
        pos: (i32, i32, i32),
        lineup: bool,
    ) -> Result<crate::worldgen::StructurePaste, String> {
        let handle = self
            .worldgen
            .lock()
            .expect("worldgen handle lock")
            .clone();
        match handle {
            Some(handle) => handle.test_tree(code, size, pos, lineup).await,
            None => Err("World generation is not available.".to_string()),
        }
    }

    pub async fn test_village(
        &self,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Result<crate::worldgen::StructurePaste, String> {
        let handle = self
            .worldgen
            .lock()
            .expect("worldgen handle lock")
            .clone();
        match handle {
            Some(handle) => handle.test_village(chunk_x, chunk_z).await,
            None => Err("World generation is not available.".to_string()),
        }
    }

    pub async fn structures(&self) -> Vec<vs_worldgen::structuregen::StructureInfo> {
        let handle = self
            .worldgen
            .lock()
            .expect("worldgen handle lock")
            .clone();
        match handle {
            Some(handle) => handle.structures().await,
            None => Vec::new(),
        }
    }

    pub fn set_auto_generate(&self, enabled: bool) {
        self.auto_generate.store(enabled, Ordering::Relaxed);
    }

    pub fn auto_generate(&self) -> bool {
        self.auto_generate.load(Ordering::Relaxed)
    }

    pub fn set_decoration(&self, enabled: bool) {
        self.decoration.store(enabled, Ordering::Relaxed);
        if let Some(handle) = self
            .worldgen
            .lock()
            .expect("worldgen handle lock")
            .as_ref()
        {
            handle.set_decoration(enabled);
        }
    }

    pub fn decoration(&self) -> bool {
        self.decoration.load(Ordering::Relaxed)
    }

    pub fn set_vegetation(&self, enabled: bool) {
        self.vegetation.store(enabled, Ordering::Relaxed);
        if let Some(handle) = self
            .worldgen
            .lock()
            .expect("worldgen handle lock")
            .as_ref()
        {
            handle.set_vegetation(enabled);
        }
    }

    pub fn vegetation(&self) -> bool {
        self.vegetation.load(Ordering::Relaxed)
    }

    /// Drop encoded chunks, map chunks and worker caches for deleted columns.
    pub fn forget(&self, columns: &[(i32, i32)], regions: &[(i32, i32)]) {
        let deleted: HashSet<(i32, i32)> = columns.iter().copied().collect();
        self.chunks
            .lock()
            .expect("chunk cache poisoned")
            .retain(|(x, _, z), _| !deleted.contains(&(*x, *z)));
        self.map_chunks
            .lock()
            .expect("map chunk cache poisoned")
            .retain(|key, _| !deleted.contains(key));
        self.worldgen_map_chunks
            .lock()
            .expect("worldgen map chunk cache poisoned")
            .retain(|key, _| !deleted.contains(key));
        self.batches.lock().expect("batch cache poisoned").0.clear();
        self.prefetch_tiles
            .lock()
            .expect("prefetch tile lock")
            .clear();
        if let Some(handle) = self
            .worldgen
            .lock()
            .expect("worldgen handle lock")
            .as_ref()
        {
            handle.forget(columns.to_vec(), regions.to_vec());
        }
    }

    pub fn has_worldgen(&self) -> bool {
        self.worldgen
            .lock()
            .expect("worldgen handle lock")
            .is_some()
    }

    /// Generate chunks through the native worldgen worker. The worker owns
    /// the non-`Send` pass state, so the call runs on the blocking pool and
    /// only encoded field bytes cross back into async code.
    /// Schedule speculative generation around a player. The worker caches the
    /// encoded fields, so the next real request is a cache hit.
    pub fn worldgen_prefetch(&self, center: (i32, i32), keys: Vec<ChunkKey>) {
        if keys.is_empty() {
            return;
        }
        let Some(handle) = self.worldgen.lock().expect("worldgen handle lock").clone() else {
            return;
        };
        let mut prefetched = self.prefetch_tiles.lock().expect("prefetch tile lock");
        if !prefetched.insert(center) {
            return;
        }
        // Bound the bookkeeping for very long sessions. Clearing only forgets
        // which tiles were scheduled; the encoded chunk cache is separate.
        if prefetched.len() > 4096 {
            prefetched.clear();
            prefetched.insert(center);
        }
        drop(prefetched);
        handle.prefetch(&keys);
    }

    pub async fn worldgen_chunks(&self, keys: &[ChunkKey]) -> Vec<Option<Arc<[u8]>>> {
        if !self.auto_generate() {
            return vec![None; keys.len()];
        }
        let Some(handle) = self.worldgen.lock().expect("worldgen handle lock").clone() else {
            return vec![None; keys.len()];
        };
        let count = keys.len();
        let keys = keys.to_vec();
        match tokio::task::spawn_blocking(move || handle.chunks(&keys)).await {
            Ok(fields) => fields,
            Err(err) => {
                warn!("worldgen chunk task failed: {err}");
                vec![None; count]
            }
        }
    }

    pub async fn worldgen_map_region(
        &self,
        key: (i32, i32),
    ) -> Option<proto::MapRegion> {
        let handle = self
            .worldgen
            .lock()
            .expect("worldgen handle lock")
            .clone()?;
        tokio::task::spawn_blocking(move || handle.map_region(key.0, key.1))
            .await
            .ok()
            .flatten()
    }

    pub async fn worldgen_map_region_frame(
        &self,
        key: (i32, i32),
        compress: bool,
    ) -> Option<Arc<[u8]>> {
        let region = self.worldgen_map_region(key).await?;
        let frame: Arc<[u8]> = packets::frame(&packets::map_region(region), compress).into();
        Some(frame)
    }

    pub async fn worldgen_map_chunk_frame(
        &self,
        key: (i32, i32),
        compress: bool,
    ) -> Option<Arc<[u8]>> {
        if let Some(frame) = self
            .worldgen_map_chunks
            .lock()
            .expect("worldgen map chunk cache poisoned")
            .get(&key)
            .cloned()
        {
            return Some(frame);
        }
        let handle = self
            .worldgen
            .lock()
            .expect("worldgen handle lock")
            .clone()?;
        let map = tokio::task::spawn_blocking(move || handle.map_chunk(key.0, key.1))
            .await
            .ok()
            .flatten()?;
        let frame: Arc<[u8]> = packets::frame(&packets::map_chunk(map), compress).into();
        self.worldgen_map_chunks
            .lock()
            .expect("worldgen map chunk cache poisoned")
            .insert(key, Arc::clone(&frame));
        Some(frame)
    }

    /// Batch variant of `worldgen_map_chunk_frame`: resolve cached frames
    /// first, then ask the worldgen worker for all missing map chunks at once.
    pub async fn worldgen_map_chunk_frames(
        &self,
        keys: &[(i32, i32)],
        compress: bool,
    ) -> Vec<Option<Arc<[u8]>>> {
        let mut results: Vec<Option<Arc<[u8]>>> = vec![None; keys.len()];
        let mut missing: Vec<usize> = Vec::new();
        {
            let cache = self
                .worldgen_map_chunks
                .lock()
                .expect("worldgen map chunk cache poisoned");
            for (index, key) in keys.iter().enumerate() {
                if let Some(frame) = cache.get(key) {
                    results[index] = Some(Arc::clone(frame));
                } else {
                    missing.push(index);
                }
            }
        }
        if missing.is_empty() {
            return results;
        }
        let Some(handle) = self.worldgen.lock().expect("worldgen handle lock").clone() else {
            return results;
        };
        let missing_keys: Vec<(i32, i32)> = missing.iter().map(|index| keys[*index]).collect();
        let maps = match tokio::task::spawn_blocking(move || handle.map_chunks(&missing_keys)).await
        {
            Ok(maps) => maps,
            Err(err) => {
                warn!("worldgen map chunk task failed: {err}");
                return results;
            }
        };
        let mut cache = self
            .worldgen_map_chunks
            .lock()
            .expect("worldgen map chunk cache poisoned");
        for (index, map) in missing.into_iter().zip(maps) {
            let Some(map) = map else {
                continue;
            };
            let frame: Arc<[u8]> = packets::frame(&packets::map_chunk(map), compress).into();
            results[index] = Some(Arc::clone(&frame));
            cache.insert(keys[index], frame);
        }
        if cache.len() > 1024 {
            cache.clear();
        }
        results
    }

    /// Fetch or generate encoded `ServerChunk` fields in the same order as
    /// `keys`. Generation runs on the blocking pool.
    pub async fn flat_chunks(
        &self,
        keys: &[ChunkKey],
        ground_y: i32,
        block_id: i32,
    ) -> Vec<Option<Arc<[u8]>>> {
        let mut result: Vec<Option<Arc<[u8]>>> = Vec::with_capacity(keys.len());
        let mut missing: Vec<(usize, ChunkKey)> = Vec::new();
        {
            let cache = self.chunks.lock().expect("chunk cache poisoned");
            for (index, key) in keys.iter().enumerate() {
                match cache.get(key) {
                    Some(field) => result.push(Some(Arc::clone(field))),
                    None => {
                        result.push(None);
                        missing.push((index, *key));
                    }
                }
            }
        }
        if missing.is_empty() {
            return result;
        }

        let generated = tokio::task::spawn_blocking(move || {
            missing
                .into_iter()
                .map(|(index, key)| {
                    let chunk =
                        flatworld::build_flat_chunk(key.0, key.1, key.2, ground_y, block_id);
                    (index, key, Arc::<[u8]>::from(packets::chunk_field(&chunk)))
                })
                .collect::<Vec<_>>()
        })
        .await;

        match generated {
            Ok(generated) => {
                let mut cache = self.chunks.lock().expect("chunk cache poisoned");
                for (index, key, field) in generated {
                    cache.insert(key, Arc::clone(&field));
                    result[index] = Some(field);
                }
            }
            Err(err) => warn!("flat chunk generation task failed: {err}"),
        }
        result
    }

    pub fn map_chunk_frame(&self, key: (i32, i32), ground_y: i32, compress: bool) -> Arc<[u8]> {
        if let Some(frame) = self
            .map_chunks
            .lock()
            .expect("map chunk cache poisoned")
            .get(&key)
        {
            return Arc::clone(frame);
        }
        let chunk = flatworld::build_flat_map_chunk(key.0, key.1, ground_y);
        let frame: Arc<[u8]> = packets::frame(&packets::map_chunk(chunk), compress).into();
        self.map_chunks
            .lock()
            .expect("map chunk cache poisoned")
            .insert(key, Arc::clone(&frame));
        frame
    }

    pub fn set_flat_maps(&self, maps: Arc<crate::flatmaps::FlatRegionMaps>) {
        *self.flat_maps.lock().expect("flat maps") = Some(maps);
        self.map_regions.lock().expect("map region cache poisoned").clear();
    }

    pub fn map_region_frame(&self, key: (i32, i32), compress: bool) -> Arc<[u8]> {
        if let Some(frame) = self
            .map_regions
            .lock()
            .expect("map region cache poisoned")
            .get(&key)
        {
            return Arc::clone(frame);
        }
        let region = match self.flat_maps.lock().expect("flat maps").as_ref() {
            Some(maps) => maps.map_region(key.0, key.1),
            None => flatworld::build_flat_map_region(key.0, key.1),
        };
        let frame: Arc<[u8]> = packets::frame(&packets::map_region(region), compress).into();
        self.map_regions
            .lock()
            .expect("map region cache poisoned")
            .insert(key, Arc::clone(&frame));
        frame
    }

    /// Build (or reuse) the wire frame for an ordered chunk batch. `keys` and
    /// `fields` are parallel. The cache is intentionally capped; unusual
    /// batches are simply not cached.
    pub fn batch_frame(
        &self,
        keys: &[ChunkKey],
        fields: &[Arc<[u8]>],
        compress: bool,
    ) -> Arc<[u8]> {
        if let Some(frame) = self
            .batches
            .lock()
            .expect("chunk batch cache poisoned")
            .0
            .get(keys)
        {
            return Arc::clone(frame);
        }
        let frame: Arc<[u8]> = packets::chunks_frame(fields, compress).into();
        let mut batches = self.batches.lock().expect("chunk batch cache poisoned");
        if batches.1 + frame.len() <= BATCH_CACHE_BYTES {
            batches.1 += frame.len();
            batches.0.insert(keys.to_vec(), Arc::clone(&frame));
        }
        frame
    }
}
