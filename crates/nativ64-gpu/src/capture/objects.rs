//! The plain data of each object a capture recreates, with the address the title knew it by.
//! Built by the `snapshot_*` functions, consumed by the `restore_*` ones (see the module doc).

use crate::capture::wire::{wire_struct, Reader, Wire, WireError};
use crate::d3d12::descriptor::HeapDesc;
use crate::d3d12::pipeline::{GraphicsState, Stage};
use crate::d3d12::query::QueryHeapDesc;
use crate::d3d12::resource::ResourceDesc;
use crate::d3d12::rootsig::RootSignature;

/// A resource: `ResourceData` without its ownership.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceCapture {
    /// The object's address (the pointer the title and the commands hold).
    pub obj: usize,
    /// The memory it covers, which is also its GPU address.
    pub address: u64,
    pub desc: ResourceDesc,
    pub layout: u32,
}
wire_struct!(ResourceCapture {
    obj,
    address,
    desc,
    layout
});

/// A descriptor heap of any kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeapCapture {
    pub obj: usize,
    pub desc: HeapDesc,
    /// The first descriptor.
    pub start: u64,
    /// The memory range of the heap, `(address, length)`: what the backend imports whole.
    pub memory: (u64, u64),
}
wire_struct!(HeapCapture {
    obj,
    desc,
    start,
    memory
});

/// A pipeline state object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipelineCapture {
    pub obj: usize,
    pub root: Option<RootSignature>,
    pub stages: Vec<Stage>,
    pub graphics: Option<GraphicsState>,
    /// Kept as captured: the backend caches by it.
    pub serial: u64,
}
wire_struct!(PipelineCapture {
    obj,
    root,
    stages,
    graphics,
    serial
});

/// A root signature object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootSignatureCapture {
    pub obj: usize,
    pub model: RootSignature,
}
wire_struct!(RootSignatureCapture { obj, model });

/// A command signature object: the record layout of indirect execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSignatureCapture {
    pub obj: usize,
    pub stride: u32,
    /// Each `D3D12_INDIRECT_ARGUMENT_DESC`: a type and up to three 32-bit fields.
    pub arguments: Vec<[u32; 4]>,
}
wire_struct!(CommandSignatureCapture {
    obj,
    stride,
    arguments
});

/// A query heap object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryHeapCapture {
    pub obj: usize,
    pub desc: QueryHeapDesc,
}
wire_struct!(QueryHeapCapture { obj, desc });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::wire::{from_bytes, to_bytes};

    #[test]
    fn captures_round_trip() {
        let r = ResourceCapture {
            obj: 0x7000_0040,
            address: 0x1_0000_0000,
            desc: ResourceDesc::default(),
            layout: u32::MAX,
        };
        assert_eq!(from_bytes::<ResourceCapture>(&to_bytes(&r)).unwrap(), r);
        let h = HeapCapture {
            obj: 8,
            desc: HeapDesc::default(),
            start: 0x4000,
            memory: (0x4000, 0x1000),
        };
        assert_eq!(from_bytes::<HeapCapture>(&to_bytes(&h)).unwrap(), h);
        let c = CommandSignatureCapture {
            obj: 8,
            stride: 32,
            arguments: vec![[1, 2, 3, 4]],
        };
        assert_eq!(
            from_bytes::<CommandSignatureCapture>(&to_bytes(&c)).unwrap(),
            c
        );
    }
}
