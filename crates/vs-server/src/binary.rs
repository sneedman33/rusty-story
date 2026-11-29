//! Little-endian `BinaryReader` helpers for the game's non-protobuf blobs.

use anyhow::{bail, Result};
use vs_proto as proto;

pub struct BinaryReader<'a> {
    pub data: &'a [u8],
    pub off: usize,
}

impl<'a> BinaryReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, off: 0 }
    }

    pub fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self
            .off
            .checked_add(length)
            .ok_or_else(|| anyhow::anyhow!("binary reader overflow"))?;
        let bytes = self
            .data
            .get(self.off..end)
            .ok_or_else(|| anyhow::anyhow!("unexpected end of binary data"))?;
        self.off = end;
        Ok(bytes)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(*self
            .take(1)?
            .first()
            .ok_or_else(|| anyhow::anyhow!("unexpected end of data"))?)
    }

    pub fn bool(&mut self) -> Result<bool> {
        Ok(self.u8()? != 0)
    }

    pub fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    /// .NET BinaryWriter string: 7-bit byte length followed by UTF-8.
    pub fn string(&mut self) -> Result<String> {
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
                bail!("binary string too long");
            }
        }
        Ok(String::from_utf8_lossy(self.take(length)?).to_string())
    }

    /// Read `ItemStack.ToBytes` (class, id, size, TreeAttribute blob).
    pub fn item_stack(&mut self) -> Result<proto::ItemStack> {
        let item_class = self.i32()?;
        let item_id = self.i32()?;
        let stack_size = self.i32()?;
        let attribute_start = self.off;
        crate::treeattr::skip_tree(self.data, &mut self.off)?;
        let attributes = if self.off > attribute_start {
            Some(self.data[attribute_start..self.off].to_vec())
        } else {
            None
        };
        Ok(proto::ItemStack {
            item_class: Some(item_class),
            item_id: Some(item_id),
            stack_size: Some(stack_size),
            attributes,
        })
    }

    /// Skip a `JsonItemStack` blob, including its optional resolved ItemStack
    /// and JSON attributes.
    #[allow(dead_code)]
    pub fn skip_json_item_stack(&mut self) -> Result<()> {
        let _type = self.i16()?;
        let _code = self.string()?;
        let _stack_size = self.i32()?;
        if self.bool()? {
            let _resolved = self.item_stack()?;
        }
        if self.bool()? {
            let _attributes = self.string()?;
        }
        Ok(())
    }
}
