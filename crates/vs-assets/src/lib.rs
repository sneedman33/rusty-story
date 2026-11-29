//! Vintage Story 1.22.7 asset registry.
//!
//! This crate currently loads the `ServerAssets` message from a captured
//! official-server frame and exposes id/code lookups. The next step is to
//! build the same message from the vanilla JSON asset tree.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use prost::Message;
use serde_json::Value;
use vs_proto as proto;

/// A parsed `ServerAssets` registry with fast id/code lookups.
pub struct AssetRegistry {
    pub assets: proto::ServerAssets,
    blocks_by_id: HashMap<i32, usize>,
    blocks_by_code: HashMap<String, usize>,
    items_by_id: HashMap<i32, usize>,
    items_by_code: HashMap<String, usize>,
    entities_by_code: HashMap<String, usize>,
}

impl AssetRegistry {
    pub fn from_assets(assets: proto::ServerAssets) -> Self {
        let mut blocks_by_id = HashMap::with_capacity(assets.blocks.len());
        let mut blocks_by_code = HashMap::with_capacity(assets.blocks.len());
        for (index, block) in assets.blocks.iter().enumerate() {
            // The official serializer omits scalar zero values, so `air`
            // (block id 0) arrives as `None`.
            blocks_by_id.insert(block.block_id.unwrap_or(0), index);
            if let Some(code) = &block.code {
                blocks_by_code.insert(code.clone(), index);
            }
        }

        let mut items_by_id = HashMap::with_capacity(assets.items.len());
        let mut items_by_code = HashMap::with_capacity(assets.items.len());
        for (index, item) in assets.items.iter().enumerate() {
            items_by_id.insert(item.item_id.unwrap_or(0), index);
            if let Some(code) = &item.code {
                items_by_code.insert(code.clone(), index);
            }
        }

        let mut entities_by_code = HashMap::with_capacity(assets.entities.len());
        for (index, entity) in assets.entities.iter().enumerate() {
            if let Some(code) = &entity.code {
                entities_by_code.insert(code.clone(), index);
            }
        }

        Self {
            assets,
            blocks_by_id,
            blocks_by_code,
            items_by_id,
            items_by_code,
            entities_by_code,
        }
    }

    /// Load from a complete wire frame: 4-byte big-endian header + payload.
    pub fn from_frame(frame: &[u8]) -> Result<Self> {
        let assets = assets_from_frame(frame)?;
        Ok(Self::from_assets(assets))
    }

    /// Load from a file containing a complete wire frame.
    pub fn load(path: &Path) -> Result<Self> {
        let frame = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        Self::from_frame(&frame)
    }

    /// Load from a capture directory (`manifest.json` + `frames.bin`).
    pub fn from_capture(dir: &Path) -> Result<Self> {
        let frame = frame_from_capture(dir)?;
        Self::from_frame(&frame)
    }

    pub fn block(&self, id: i32) -> Option<&proto::BlockType> {
        self.blocks_by_id
            .get(&id)
            .and_then(|index| self.assets.blocks.get(*index))
    }

    pub fn block_by_code(&self, code: &str) -> Option<&proto::BlockType> {
        self.blocks_by_code
            .get(code)
            .and_then(|index| self.assets.blocks.get(*index))
    }

    pub fn item(&self, id: i32) -> Option<&proto::ItemType> {
        self.items_by_id
            .get(&id)
            .and_then(|index| self.assets.items.get(*index))
    }

    pub fn item_by_code(&self, code: &str) -> Option<&proto::ItemType> {
        self.items_by_code
            .get(code)
            .and_then(|index| self.assets.items.get(*index))
    }

    pub fn entity_by_code(&self, code: &str) -> Option<&proto::EntityType> {
        self.entities_by_code
            .get(code)
            .and_then(|index| self.assets.entities.get(*index))
    }

    /// All loaded block types in id order.
    pub fn blocks(&self) -> impl Iterator<Item = &proto::BlockType> {
        self.assets.blocks.iter()
    }

    pub fn block_count(&self) -> usize {
        self.assets.blocks.len()
    }

    pub fn max_block_id(&self) -> i32 {
        self.assets
            .blocks
            .iter()
            .map(|block| block.block_id.unwrap_or(0))
            .max()
            .unwrap_or(0)
    }

    pub fn item_count(&self) -> usize {
        self.assets.items.len()
    }

    pub fn entity_count(&self) -> usize {
        self.assets.entities.len()
    }

    pub fn recipe_registries(&self) -> impl Iterator<Item = &proto::Recipes> {
        self.assets.recipes.iter()
    }

    pub fn tag_registry(&self, name: &str) -> Option<&proto::TagRegistry> {
        self.assets
            .tag_registries
            .iter()
            .find(|registry| registry.registry_name.as_deref() == Some(name))
    }

    pub fn summary(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("blocks: {}\n", self.block_count()));
        out.push_str(&format!("items: {}\n", self.item_count()));
        out.push_str(&format!("entities: {}\n", self.entity_count()));
        out.push_str(&format!(
            "recipe registries: {}\n",
            self.assets.recipes.len()
        ));
        for registry in &self.assets.recipes {
            out.push_str(&format!(
                "  {}: {} recipes, {} data bytes\n",
                registry.code.as_deref().unwrap_or("?"),
                registry.quantity.unwrap_or(0),
                registry.data.as_ref().map(Vec::len).unwrap_or(0)
            ));
        }
        out.push_str(&format!(
            "tag registries: {}\n",
            self.assets.tag_registries.len()
        ));
        for registry in &self.assets.tag_registries {
            out.push_str(&format!(
                "  {}: {} tags\n",
                registry.registry_name.as_deref().unwrap_or("?"),
                registry.tag_names.len()
            ));
        }
        out
    }
}

/// Extract the `ServerAssets` payload from a complete wire frame.
pub fn assets_from_frame(frame: &[u8]) -> Result<proto::ServerAssets> {
    if frame.len() < 4 {
        anyhow::bail!("frame too short");
    }
    let signed = i32::from_be_bytes(frame[..4].try_into().unwrap());
    let compressed = signed < 0;
    let length = (signed & 0x7fff_ffff) as usize;
    let body = frame
        .get(4..4 + length)
        .context("frame payload out of range")?;
    let raw = if compressed {
        zstd::stream::decode_all(body)?
    } else {
        body.to_vec()
    };
    let server = proto::Server::decode(raw.as_slice())?;
    server.assets.context("frame is not a ServerAssets packet")
}

/// Build a complete wire frame for the `ServerAssets` packet in a capture.
pub fn frame_from_capture(dir: &Path) -> Result<Vec<u8>> {
    let manifest_path = dir.join("manifest.json");
    let frames_path = dir.join("frames.bin");
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path)?)
        .with_context(|| format!("parse {}", manifest_path.display()))?;
    let blob = fs::read(&frames_path)?;
    let frames = manifest
        .get("frames")
        .and_then(Value::as_array)
        .context("manifest.frames")?;
    let frame = frames
        .iter()
        .find(|frame| frame.get("dispatch_id").and_then(Value::as_i64) == Some(19))
        .context("ServerAssets frame not found")?;

    let offset = frame
        .get("offset")
        .and_then(Value::as_u64)
        .context("frame offset")? as usize;
    let length = frame
        .get("length")
        .and_then(Value::as_u64)
        .context("frame length")? as usize;
    let compressed = frame
        .get("compressed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let end = offset.checked_add(length).context("frame overflow")?;
    let payload = blob.get(offset..end).context("frame out of range")?;

    let signed = if compressed {
        (length as i32) | i32::MIN
    } else {
        length as i32
    };
    let mut wire = Vec::with_capacity(4 + payload.len());
    wire.extend_from_slice(&signed.to_be_bytes());
    wire.extend_from_slice(payload);
    Ok(wire)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small_assets() -> proto::ServerAssets {
        proto::ServerAssets {
            blocks: vec![proto::BlockType {
                block_id: Some(0),
                code: Some("air".to_string()),
                ..Default::default()
            }],
            items: vec![proto::ItemType {
                item_id: Some(0),
                code: Some("air".to_string()),
                ..Default::default()
            }],
            entities: vec![proto::EntityType {
                code: Some("player".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn registry_lookups() {
        let registry = AssetRegistry::from_assets(small_assets());
        assert_eq!(registry.block_count(), 1);
        assert_eq!(registry.block(0).unwrap().code.as_deref(), Some("air"));
        assert_eq!(registry.block_by_code("air").unwrap().block_id, Some(0));
        assert_eq!(registry.item(0).unwrap().code.as_deref(), Some("air"));
        assert!(registry.entity_by_code("player").is_some());
    }

    #[test]
    fn frame_round_trip() {
        let server = proto::Server {
            id: Some(proto::server_id::SERVER_ASSETS),
            assets: Some(small_assets()),
            ..Default::default()
        };
        let payload = server.encode_to_vec();
        let mut frame = (payload.len() as i32).to_be_bytes().to_vec();
        frame.extend_from_slice(&payload);
        let registry = AssetRegistry::from_frame(&frame).unwrap();
        assert_eq!(registry.block_count(), 1);
    }

    #[test]
    fn loads_minimal_snapshot() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/minimal-assets.frame");
        if !path.is_file() {
            return;
        }
        let registry = AssetRegistry::load(&path).unwrap();
        assert_eq!(registry.block_count(), 3);
        assert_eq!(registry.item_count(), 2);
        assert_eq!(registry.entity_count(), 2);
        assert_eq!(
            registry
                .block_by_code("rock-granite")
                .and_then(|block| block.block_id),
            Some(11045)
        );
        assert!(registry.entity_by_code("player").is_some());
    }

    #[test]
    fn loads_checked_in_snapshot() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/serverassets.frame");
        if !path.is_file() {
            return;
        }
        let registry = AssetRegistry::load(&path).unwrap();
        assert_eq!(registry.block_count(), 14_091);
        assert_eq!(registry.item_count(), 4_469);
        assert_eq!(registry.entity_count(), 820);
        assert_eq!(registry.block(0).unwrap().code.as_deref(), Some("air"));
    }
}
