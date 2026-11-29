//! Server-side view of the creative inventory.
//!
//! The client builds its creative tabs from `ServerAssets`; the server must
//! build the same tabs to resolve `ActivateInventorySlot`/`MoveItemstack`
//! clicks. We intentionally mirror `InventoryPlayerCreative.UpdateFromWorld`:
//!
//! 1. blocks sorted stably by `BlockMaterial`
//! 2. then items sorted stably by `Tool`
//! 3. each collectible adds `new ItemStack(collectible)` to each of its
//!    `CreativeInventoryTabs`
//! 4. `CreativeInventoryStacks` groups add extra stacks to their tabs
//! 5. tab indices are assigned in first-seen order

use anyhow::{bail, Result};
use vs_assets::AssetRegistry;
use vs_proto as proto;

#[derive(Debug, Clone)]
pub struct CreativeTab {
    #[allow(dead_code)]
    pub code: String,
    pub stacks: Vec<proto::ItemStack>,
}

#[derive(Debug, Clone, Default)]
pub struct CreativeInventory {
    tabs: Vec<CreativeTab>,
}

impl CreativeInventory {
    pub fn from_assets(registry: &AssetRegistry) -> Self {
        let mut tabs: Vec<CreativeTab> = Vec::new();
        let mut tab_indices: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();

        let mut blocks: Vec<&proto::BlockType> = registry.assets.blocks.iter().collect();
        blocks.sort_by_key(|block| block.block_material.unwrap_or(0));

        let mut items: Vec<&proto::ItemType> = registry.assets.items.iter().collect();
        // `Packet_ItemType.Tool` defaults to 0 when omitted (EnumTool.Knife);
        // only an explicit -1 means "no tool". Prost exposes the omitted
        // default as None, so it must sort as 0, not as -1.
        items.sort_by_key(|item| item.tool.unwrap_or(0));

        for block in blocks {
            let block_id = block.block_id.unwrap_or(0);
            if block_id == 0 {
                continue;
            }
            let stack = proto::ItemStack {
                item_class: Some(0), // EnumItemClass.Block
                item_id: Some(block_id),
                stack_size: Some(1),
                attributes: None,
            };
            if !block.creative_inventory_tabs.is_empty() {
                add_to_tabs(
                    &mut tabs,
                    &mut tab_indices,
                    &block.creative_inventory_tabs,
                    &stack,
                );
            }
            if let Some(data) = block.creative_inventory_stacks.as_deref() {
                add_creative_stacks(registry, &mut tabs, &mut tab_indices, data);
            }
        }

        for item in items {
            let item_id = item.item_id.unwrap_or(0);
            if item_id == 0 {
                continue;
            }
            let stack = proto::ItemStack {
                item_class: Some(1), // EnumItemClass.Item
                item_id: Some(item_id),
                stack_size: Some(1),
                attributes: None,
            };
            if !item.creative_inventory_tabs.is_empty() {
                add_to_tabs(
                    &mut tabs,
                    &mut tab_indices,
                    &item.creative_inventory_tabs,
                    &stack,
                );
            }
            if let Some(data) = item.creative_inventory_stacks.as_deref() {
                add_creative_stacks(registry, &mut tabs, &mut tab_indices, data);
            }
        }

        Self { tabs }
    }

    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    pub fn stack_count(&self) -> usize {
        self.tabs.iter().map(|tab| tab.stacks.len()).sum()
    }

    pub fn tab(&self, index: i32) -> Option<&CreativeTab> {
        if index < 0 {
            return None;
        }
        self.tabs.get(index as usize)
    }

    /// Resolve the item stack shown at `slot` in creative tab `tab_index`.
    pub fn stack_at(&self, tab_index: i32, slot: i32) -> Option<&proto::ItemStack> {
        if slot < 0 {
            return None;
        }
        self.tab(tab_index)?.stacks.get(slot as usize)
    }

    /// Find the first tab/slot containing a block id (used by tests).
    #[allow(dead_code)]
    pub fn find_block(&self, block_id: i32) -> Option<(usize, usize)> {
        self.tabs.iter().enumerate().find_map(|(tab_index, tab)| {
            tab.stacks
                .iter()
                .position(|stack| stack.item_class == Some(0) && stack.item_id == Some(block_id))
                .map(|slot| (tab_index, slot))
        })
    }
}

fn add_to_tabs(
    tabs: &mut Vec<CreativeTab>,
    indices: &mut std::collections::HashMap<String, usize>,
    codes: &[String],
    stack: &proto::ItemStack,
) {
    for code in codes {
        let index = tab_index(tabs, indices, code);
        tabs[index].stacks.push(stack.clone());
    }
}

fn tab_index(
    tabs: &mut Vec<CreativeTab>,
    indices: &mut std::collections::HashMap<String, usize>,
    code: &str,
) -> usize {
    match indices.get(code) {
        Some(index) => *index,
        None => {
            let index = tabs.len();
            tabs.push(CreativeTab {
                code: code.to_string(),
                stacks: Vec::new(),
            });
            indices.insert(code.to_string(), index);
            index
        }
    }
}

/// Decode `CreativeInventoryStacks` (a BinaryWriter blob) and add its stacks
/// to the matching tabs, mirroring `InventoryPlayerCreative.GatherTabStacks`.
fn add_creative_stacks(
    registry: &AssetRegistry,
    tabs: &mut Vec<CreativeTab>,
    indices: &mut std::collections::HashMap<String, usize>,
    data: &[u8],
) {
    match parse_creative_stacks(registry, data) {
        Ok(groups) => {
            for (codes, stacks) in groups {
                for code in codes {
                    let index = tab_index(tabs, indices, &code);
                    tabs[index].stacks.extend(stacks.iter().cloned());
                }
            }
        }
        Err(err) => {
            tracing::warn!("could not decode creative inventory stacks: {err:#}");
        }
    }
}

fn parse_creative_stacks(
    registry: &AssetRegistry,
    data: &[u8],
) -> Result<Vec<(Vec<String>, Vec<proto::ItemStack>)>> {
    let mut reader = BinaryReader::new(data);
    let count = reader.i32()?;
    if !(0..=10_000).contains(&count) {
        bail!("invalid creative stack group count {count}");
    }
    let mut out = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let tab_count = reader.i32()?;
        if !(0..=10_000).contains(&tab_count) {
            bail!("invalid creative tab count {tab_count}");
        }
        let mut tabs = Vec::with_capacity(tab_count as usize);
        for _ in 0..tab_count {
            tabs.push(reader.string()?);
        }
        let stack_count = reader.i32()?;
        if !(0..=10_000).contains(&stack_count) {
            bail!("invalid creative stack count {stack_count}");
        }
        let mut stacks = Vec::with_capacity(stack_count as usize);
        for _ in 0..stack_count {
            if let Some(stack) = reader.json_item_stack(registry)? {
                stacks.push(stack);
            }
        }
        out.push((tabs, stacks));
    }
    Ok(out)
}

struct BinaryReader<'a> {
    data: &'a [u8],
    off: usize,
}

impl<'a> BinaryReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, off: 0 }
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self
            .off
            .checked_add(length)
            .ok_or_else(|| anyhow::anyhow!("binary reader overflow"))?;
        let bytes = self
            .data
            .get(self.off..end)
            .ok_or_else(|| anyhow::anyhow!("unexpected end of creative stack data"))?;
        self.off = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(*self
            .take(1)?
            .first()
            .ok_or_else(|| anyhow::anyhow!("unexpected end of data"))?)
    }

    fn bool(&mut self) -> Result<bool> {
        Ok(self.u8()? != 0)
    }

    fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn string(&mut self) -> Result<String> {
        let mut length = 0usize;
        let mut shift = 0;
        loop {
            let byte = self.u8()?;
            length |= ((byte & 0x7f) as usize) << shift;
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
            if shift > 28 {
                bail!("creative stack string too long");
            }
        }
        Ok(String::from_utf8_lossy(self.take(length)?).to_string())
    }

    fn json_item_stack(&mut self, _registry: &AssetRegistry) -> Result<Option<proto::ItemStack>> {
        let _item_class = self.i16()?;
        let _code = self.string()?;
        let _stack_size = self.i32()?;
        let has_resolved = self.bool()?;
        // The client only adds resolved stacks to creative tabs; unresolved
        // entries are logged and skipped. Keep the resolved stack's own size
        // and attributes, exactly like `ResolvedItemstack.Clone()`.
        if !has_resolved {
            if self.bool()? {
                let _attributes = self.string()?;
            }
            return Ok(None);
        }
        let stack_class = self.i32()?;
        let id = self.i32()?;
        let resolved_size = self.i32()?;
        let attributes_start = self.off;
        crate::treeattr::skip_tree(self.data, &mut self.off)?;
        let attributes = self.data[attributes_start..self.off].to_vec();
        if self.bool()? {
            let _attributes = self.string()?;
        }
        if id == 0 {
            return Ok(None);
        }
        Ok(Some(proto::ItemStack {
            item_class: Some(stack_class),
            item_id: Some(id),
            stack_size: Some(resolved_size.max(1)),
            attributes: Some(attributes),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> AssetRegistry {
        AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
            .or_else(|_| AssetRegistry::load(std::path::Path::new("data/serverassets.frame")))
            .expect("load assets")
    }

    #[test]
    fn builds_nonempty_creative_tabs() {
        let creative = CreativeInventory::from_assets(&registry());
        assert!(creative.tab_count() > 10);
        assert!(creative.stack_count() > 1000);
        let (tab, slot) = creative.find_block(11045).expect("granite in a tab");
        assert_eq!(
            creative.stack_at(tab as i32, slot as i32).unwrap().item_id,
            Some(11045)
        );
        // Many creative entries are variants whose identity lives in stack
        // attributes (chiseled blocks, clothes and similar). Dropping them
        // makes the client add a different-looking item than the one clicked.
        let with_attributes = creative
            .tabs
            .iter()
            .flat_map(|tab| tab.stacks.iter())
            .filter(|stack| {
                stack
                    .attributes
                    .as_ref()
                    .is_some_and(|attributes| attributes.len() > 1)
            })
            .count();
        assert!(with_attributes > 1000, "creative attributes missing");
    }

    #[test]
    fn tool_sort_treats_omitted_field_as_knife() {
        let item = |id: i32, tool: Option<i32>| proto::ItemType {
            item_id: Some(id),
            code: Some(format!("item{id}")),
            tool,
            creative_inventory_tabs: vec!["tools".to_string()],
            ..Default::default()
        };
        let mut assets = proto::ServerAssets::default();
        assets.items = vec![
            // Explicit -1 is a genuinely tool-less item and sorts first.
            item(1, Some(-1)),
            // An omitted Tool field means EnumTool.Knife (0), not "no tool".
            item(2, None),
            item(3, Some(1)),
        ];
        let creative = CreativeInventory::from_assets(&AssetRegistry::from_assets(assets));
        let tab = creative.tab(0).unwrap();
        let ids: Vec<_> = tab
            .stacks
            .iter()
            .map(|stack| stack.item_id.unwrap())
            .collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }

    #[test]
    fn creative_stack_blobs_decode() {
        let registry = registry();
        let mut decoded = 0;
        let mut errors = Vec::new();
        for block in &registry.assets.blocks {
            if let Some(data) = block.creative_inventory_stacks.as_deref() {
                match parse_creative_stacks(&registry, data) {
                    Ok(groups) => decoded += groups.len(),
                    Err(err) => {
                        errors.push(format!("{}: {err:#}", block.code.as_deref().unwrap_or("?")))
                    }
                }
            }
        }
        for item in &registry.assets.items {
            if let Some(data) = item.creative_inventory_stacks.as_deref() {
                match parse_creative_stacks(&registry, data) {
                    Ok(groups) => decoded += groups.len(),
                    Err(err) => {
                        errors.push(format!("{}: {err:#}", item.code.as_deref().unwrap_or("?")))
                    }
                }
            }
        }
        assert!(
            errors.is_empty(),
            "creative stack decode errors: {errors:#?}"
        );
        assert!(decoded > 0, "expected at least one decoded creative group");
    }
}
