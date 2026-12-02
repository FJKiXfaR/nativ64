//! Device-local copies of the D3D11 buffers a title fills once and draws from many times
//! (vertex, index and read-only structured buffers of `DEFAULT` or `IMMUTABLE` usage), for
//! `dxrender`: such a buffer is uploaded when its host version changes instead of being copied
//! into every batch's host-visible arena, and draws read it from video memory.
//!
//! Space comes from `BLOCK`-sized device buffers handed out first-fit (a buffer bigger than a
//! block gets a block of its own), so thousands of meshes cost a few allocations. A range is
//! given back to its block only once no submitted batch can still read it (`dxrender` keeps the
//! freed ranges with the batch slot and returns them when the slot is recycled).

use super::{vk_try, Gpu, Result, VkError};
use ash::vk;
use std::collections::HashMap;

/// Size of a block of device memory.
pub const BLOCK: u64 = 64 << 20;
/// Alignment of every range: covers vertex, index, uniform, storage and texel views.
const ALIGN: u64 = 256;

struct Block {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
    /// Free ranges `(offset, len)`, sorted by offset, never touching each other.
    free: Vec<(u64, u64)>,
}

/// A range of a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub block: usize,
    pub offset: u64,
    pub len: u64,
}

/// What the cache holds for one title buffer.
#[derive(Clone, Copy)]
pub struct Entry {
    pub range: Range,
    /// Host version last uploaded (`u64::MAX`: not yet).
    pub ver: u64,
}

pub struct Statics {
    blocks: Vec<Option<Block>>,
    pub entries: HashMap<usize, Entry>,
    /// Bytes handed out (for the profile).
    pub used: u64,
}

/// First-fit in a sorted free list: the offset taken, the list updated.
fn take(free: &mut Vec<(u64, u64)>, len: u64) -> Option<u64> {
    let i = free.iter().position(|&(_, l)| l >= len)?;
    let (off, l) = free[i];
    if l == len {
        free.remove(i);
    } else {
        free[i] = (off + len, l - len);
    }
    Some(off)
}

/// Gives `(off, len)` back to a sorted free list, merged with its neighbours.
fn give(free: &mut Vec<(u64, u64)>, off: u64, len: u64) {
    let i = free.partition_point(|&(o, _)| o < off);
    free.insert(i, (off, len));
    if i + 1 < free.len() && free[i].0 + free[i].1 == free[i + 1].0 {
        free[i].1 += free[i + 1].1;
        free.remove(i + 1);
    }
    if i > 0 && free[i - 1].0 + free[i - 1].1 == free[i].0 {
        free[i - 1].1 += free[i].1;
        free.remove(i);
    }
}

impl Statics {
    pub fn new() -> Statics {
        Statics {
            blocks: Vec::new(),
            entries: HashMap::new(),
            used: 0,
        }
    }

    /// The device buffer of a block.
    pub fn buffer(&self, block: usize) -> vk::Buffer {
        self.blocks[block]
            .as_ref()
            .map_or(vk::Buffer::null(), |b| b.buffer)
    }

    /// A range of `len` bytes (rounded up to the alignment).
    pub fn alloc(&mut self, gpu: &Gpu, len: u64) -> Result<Range> {
        let len = len.max(16).next_multiple_of(ALIGN);
        for (i, b) in self.blocks.iter_mut().enumerate() {
            if let Some(b) = b {
                if let Some(offset) = take(&mut b.free, len) {
                    self.used += len;
                    return Ok(Range {
                        block: i,
                        offset,
                        len,
                    });
                }
            }
        }
        let size = len.max(BLOCK);
        // SAFETY: the block is owned by the cache, which lives as long as the renderer.
        let (buffer, memory) = unsafe { Self::device_buffer(gpu, size)? };
        let mut free = Vec::new();
        if size > len {
            free.push((len, size - len));
        }
        let block = Block {
            buffer,
            memory,
            size,
            free,
        };
        let i = match self.blocks.iter().position(Option::is_none) {
            Some(i) => {
                self.blocks[i] = Some(block);
                i
            }
            None => {
                self.blocks.push(Some(block));
                self.blocks.len() - 1
            }
        };
        self.used += len;
        Ok(Range {
            block: i,
            offset: 0,
            len,
        })
    }

    /// Gives a range back (no batch may still use it). A block left empty is released when it
    /// is a dedicated one (bigger than `BLOCK`).
    pub fn release(&mut self, gpu: &Gpu, r: Range) {
        self.used = self.used.saturating_sub(r.len);
        let Some(b) = self.blocks.get_mut(r.block).and_then(Option::as_mut) else {
            return;
        };
        give(&mut b.free, r.offset, r.len);
        if b.size > BLOCK && b.free == [(0, b.size)] {
            let b = self.blocks[r.block].take().unwrap();
            // SAFETY: nothing uses the block any more (its only range was released).
            unsafe {
                gpu.device.destroy_buffer(b.buffer, None);
                gpu.device.free_memory(b.memory, None);
            }
        }
    }

    unsafe fn device_buffer(gpu: &Gpu, size: u64) -> Result<(vk::Buffer, vk::DeviceMemory)> {
        let d = &gpu.device;
        let usage = vk::BufferUsageFlags::VERTEX_BUFFER
            | vk::BufferUsageFlags::INDEX_BUFFER
            | vk::BufferUsageFlags::UNIFORM_BUFFER
            | vk::BufferUsageFlags::STORAGE_BUFFER
            | vk::BufferUsageFlags::UNIFORM_TEXEL_BUFFER
            | vk::BufferUsageFlags::STORAGE_TEXEL_BUFFER
            | vk::BufferUsageFlags::INDIRECT_BUFFER
            | vk::BufferUsageFlags::TRANSFER_DST
            | vk::BufferUsageFlags::TRANSFER_SRC;
        let buf = vk_try(
            "vkCreateBuffer",
            d.create_buffer(
                &vk::BufferCreateInfo::default().size(size).usage(usage),
                None,
            ),
        )?;
        let req = d.get_buffer_memory_requirements(buf);
        let Some(ty) = gpu.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        else {
            d.destroy_buffer(buf, None);
            return Err(VkError::NoMemoryType);
        };
        let mem = match d.allocate_memory(
            &vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(ty),
            None,
        ) {
            Ok(m) => m,
            Err(e) => {
                d.destroy_buffer(buf, None);
                return Err(VkError::Vk("vkAllocateMemory", e));
            }
        };
        if let Err(e) = d.bind_buffer_memory(buf, mem, 0) {
            d.destroy_buffer(buf, None);
            d.free_memory(mem, None);
            return Err(VkError::Vk("vkBindBufferMemory", e));
        }
        Ok((buf, mem))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_list_takes_first_fit_and_merges() {
        let mut f = vec![(0, 1024)];
        assert_eq!(take(&mut f, 256), Some(0));
        assert_eq!(take(&mut f, 256), Some(256));
        assert_eq!(take(&mut f, 512), Some(512));
        assert!(f.is_empty());
        assert_eq!(take(&mut f, 1), None);
        give(&mut f, 256, 256);
        give(&mut f, 768, 256);
        assert_eq!(f, vec![(256, 256), (768, 256)]);
        give(&mut f, 512, 256);
        assert_eq!(f, vec![(256, 768)]);
        give(&mut f, 0, 256);
        assert_eq!(f, vec![(0, 1024)]);
    }

    #[test]
    fn blocks_hand_out_aligned_ranges() {
        let Some(gpu) = crate::backend::vk::tests::gpu_or_skip() else {
            return;
        };
        let mut s = Statics::new();
        let a = s.alloc(&gpu, 100).unwrap();
        let b = s.alloc(&gpu, 300).unwrap();
        assert_eq!((a.block, a.offset, a.len), (0, 0, 256));
        assert_eq!((b.block, b.offset, b.len), (0, 256, 512));
        let big = s.alloc(&gpu, BLOCK + 1).unwrap();
        assert_eq!(big.block, 1);
        s.release(&gpu, big);
        assert!(s.blocks[1].is_none());
        s.release(&gpu, a);
        let c = s.alloc(&gpu, 200).unwrap();
        assert_eq!((c.block, c.offset), (0, 0));
        s.release(&gpu, b);
        s.release(&gpu, c);
        assert_eq!(s.used, 0);
        for b in s.blocks.into_iter().flatten() {
            // SAFETY: test teardown, nothing uses the blocks.
            unsafe {
                gpu.device.destroy_buffer(b.buffer, None);
                gpu.device.free_memory(b.memory, None);
            }
        }
    }
}
