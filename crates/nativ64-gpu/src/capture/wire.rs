//! A hand-written little-endian binary encoding for everything a frame capture stores.
//!
//! No schema, no versioning of its own: the capture header carries the format version, and a
//! change to a type changes its encoding. Floats are stored by their bits, so a round trip is
//! exact (NaNs included). Every enum is a `u8` tag per variant; an unknown tag is a
//! [`WireError`], never a panic. Lengths are `u64`.

use std::fmt;
use std::sync::Arc;

use crate::d3d12::command::{
    Barrier, Command, CopyLocation, IndexView, RootView, StreamView, VertexView,
};
use crate::d3d12::descriptor::{HeapDesc, TargetRecord, View};
use crate::d3d12::pipeline::{GraphicsState, InputElement, Stage};
use crate::d3d12::query::QueryHeapDesc;
use crate::d3d12::resource::ResourceDesc;
use crate::d3d12::rootsig::{Binding, Parameter, Range, RootSignature, StaticSampler};

/// Why a decode failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireError {
    /// The input ended inside a value.
    Eof,
    /// A tag no variant of `ty` has.
    BadTag { ty: &'static str, tag: u64 },
    /// A value that cannot be: invalid UTF-8, a length past the address space.
    BadValue(&'static str),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WireError::Eof => write!(f, "capture data ends early"),
            WireError::BadTag { ty, tag } => write!(f, "unknown tag {tag} for {ty}"),
            WireError::BadValue(what) => write!(f, "bad value: {what}"),
        }
    }
}

impl std::error::Error for WireError {}

/// A cursor over encoded bytes.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }

    /// The next `n` bytes.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let end = self.pos.checked_add(n).ok_or(WireError::Eof)?;
        let s = self.buf.get(self.pos..end).ok_or(WireError::Eof)?;
        self.pos = end;
        Ok(s)
    }

    /// Bytes not read yet.
    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], WireError> {
        Ok(self.take(N)?.try_into().expect("N bytes"))
    }

    /// A length: a `u64` that must fit `usize`.
    pub fn len(&mut self) -> Result<usize, WireError> {
        usize::try_from(u64::get(self)?).map_err(|_| WireError::BadValue("length"))
    }
}

/// A type with a stable binary encoding.
pub trait Wire {
    fn put(&self, w: &mut Vec<u8>);
    fn get(r: &mut Reader) -> Result<Self, WireError>
    where
        Self: Sized;
}

/// `v` encoded alone.
pub fn to_bytes<T: Wire>(v: &T) -> Vec<u8> {
    let mut w = Vec::new();
    v.put(&mut w);
    w
}

/// A `T` decoded from all of `bytes` (trailing bytes are an error).
pub fn from_bytes<T: Wire>(bytes: &[u8]) -> Result<T, WireError> {
    let mut r = Reader::new(bytes);
    let v = T::get(&mut r)?;
    if r.is_empty() {
        Ok(v)
    } else {
        Err(WireError::BadValue("trailing bytes"))
    }
}

/// Writes a length-prefixed byte run.
pub fn put_bytes(w: &mut Vec<u8>, b: &[u8]) {
    (b.len() as u64).put(w);
    w.extend_from_slice(b);
}

/// Reads a length-prefixed byte run.
pub fn get_bytes<'a>(r: &mut Reader<'a>) -> Result<&'a [u8], WireError> {
    let n = r.len()?;
    r.take(n)
}

macro_rules! wire_int {
    ($($t:ty),*) => {$(
        impl Wire for $t {
            fn put(&self, w: &mut Vec<u8>) {
                w.extend_from_slice(&self.to_le_bytes());
            }
            fn get(r: &mut Reader) -> Result<Self, WireError> {
                Ok(<$t>::from_le_bytes(r.array()?))
            }
        }
    )*};
}
wire_int!(u8, u16, u32, u64, i32);

impl Wire for usize {
    fn put(&self, w: &mut Vec<u8>) {
        (*self as u64).put(w);
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        r.len()
    }
}

impl Wire for f32 {
    fn put(&self, w: &mut Vec<u8>) {
        self.to_bits().put(w);
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        Ok(f32::from_bits(u32::get(r)?))
    }
}

impl Wire for bool {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(u8::from(*self));
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        match u8::get(r)? {
            0 => Ok(false),
            1 => Ok(true),
            t => Err(bad("bool", t)),
        }
    }
}

fn bad(ty: &'static str, tag: u8) -> WireError {
    WireError::BadTag {
        ty,
        tag: u64::from(tag),
    }
}

impl<T: Wire, const N: usize> Wire for [T; N] {
    fn put(&self, w: &mut Vec<u8>) {
        for x in self {
            x.put(w);
        }
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        let mut v = Vec::with_capacity(N);
        for _ in 0..N {
            v.push(T::get(r)?);
        }
        Ok(v.try_into().unwrap_or_else(|_| unreachable!("N elements")))
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn put(&self, w: &mut Vec<u8>) {
        (self.len() as u64).put(w);
        for x in self {
            x.put(w);
        }
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        let n = r.len()?;
        // An element takes at least a byte except for unit-like ones (none here), so a hostile
        // length cannot reserve more than the input holds.
        let mut v = Vec::with_capacity(n.min(r.remaining()));
        for _ in 0..n {
            v.push(T::get(r)?);
        }
        Ok(v)
    }
}

impl<T: Wire> Wire for Option<T> {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            None => w.push(0),
            Some(x) => {
                w.push(1);
                x.put(w);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        match u8::get(r)? {
            0 => Ok(None),
            1 => Ok(Some(T::get(r)?)),
            t => Err(bad("Option", t)),
        }
    }
}

macro_rules! wire_tuple {
    ($($n:ident),*) => {
        impl<$($n: Wire),*> Wire for ($($n,)*) {
            #[allow(non_snake_case)]
            fn put(&self, w: &mut Vec<u8>) {
                let ($($n,)*) = self;
                $($n.put(w);)*
            }
            fn get(r: &mut Reader) -> Result<Self, WireError> {
                Ok(($($n::get(r)?,)*))
            }
        }
    };
}
wire_tuple!(A, B);
wire_tuple!(A, B, C);
wire_tuple!(A, B, C, D);

impl Wire for String {
    fn put(&self, w: &mut Vec<u8>) {
        put_bytes(w, self.as_bytes());
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        String::from_utf8(get_bytes(r)?.to_vec()).map_err(|_| WireError::BadValue("UTF-8"))
    }
}

impl Wire for Arc<[u8]> {
    fn put(&self, w: &mut Vec<u8>) {
        put_bytes(w, self);
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        Ok(get_bytes(r)?.into())
    }
}

/// `Wire` for a struct: its fields in order.
macro_rules! wire_struct {
    ($t:ident { $($f:ident),* $(,)? }) => {
        impl Wire for $t {
            fn put(&self, w: &mut Vec<u8>) {
                $(self.$f.put(w);)*
            }
            fn get(r: &mut Reader) -> Result<Self, WireError> {
                Ok($t { $($f: Wire::get(r)?),* })
            }
        }
    };
}
pub(crate) use wire_struct;

wire_struct!(IndexView {
    address,
    size,
    format
});
wire_struct!(VertexView {
    address,
    size,
    stride
});
wire_struct!(StreamView {
    address,
    size,
    filled_size_address
});
wire_struct!(TargetRecord {
    tag,
    described,
    resource,
    desc
});
wire_struct!(ResourceDesc {
    dimension,
    alignment,
    width,
    height,
    depth_or_array_size,
    mip_levels,
    format,
    sample_count,
    sample_quality,
    layout,
    flags
});
wire_struct!(HeapDesc {
    kind,
    count,
    flags,
    node_mask
});
wire_struct!(QueryHeapDesc {
    kind,
    count,
    node_mask
});
wire_struct!(Range {
    kind,
    count,
    base_register,
    space,
    flags,
    offset
});
wire_struct!(Parameter {
    visibility,
    binding
});
wire_struct!(StaticSampler { words, flags });
wire_struct!(RootSignature {
    version,
    parameters,
    samplers,
    flags
});
wire_struct!(InputElement {
    name,
    index,
    format,
    slot,
    offset,
    class,
    step_rate
});
wire_struct!(GraphicsState {
    target_formats,
    depth_format,
    topology_type,
    sample_count,
    sample_quality,
    input_layout,
    stream,
    raw
});

impl Wire for RootView {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(match self {
            RootView::Cbv => 0,
            RootView::Srv => 1,
            RootView::Uav => 2,
        });
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        match u8::get(r)? {
            0 => Ok(RootView::Cbv),
            1 => Ok(RootView::Srv),
            2 => Ok(RootView::Uav),
            t => Err(bad("RootView", t)),
        }
    }
}

impl Wire for Binding {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            Binding::Table(ranges) => {
                w.push(0);
                ranges.put(w);
            }
            Binding::Constants {
                register,
                space,
                count,
            } => {
                w.push(1);
                register.put(w);
                space.put(w);
                count.put(w);
            }
            Binding::Descriptor {
                kind,
                register,
                space,
                flags,
            } => {
                w.push(2);
                kind.put(w);
                register.put(w);
                space.put(w);
                flags.put(w);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match u8::get(r)? {
            0 => Binding::Table(Wire::get(r)?),
            1 => Binding::Constants {
                register: Wire::get(r)?,
                space: Wire::get(r)?,
                count: Wire::get(r)?,
            },
            2 => Binding::Descriptor {
                kind: Wire::get(r)?,
                register: Wire::get(r)?,
                space: Wire::get(r)?,
                flags: Wire::get(r)?,
            },
            t => return Err(bad("Binding", t)),
        })
    }
}

/// The stage names `pipeline.rs` gives, by the tag they are encoded as (the name itself is
/// encoded, so a capture reads on its own; a name outside this set is an error).
const STAGE_NAMES: [&str; 8] = [
    "vertex",
    "pixel",
    "domain",
    "hull",
    "geometry",
    "compute",
    "amplification",
    "mesh",
];

impl Wire for Stage {
    fn put(&self, w: &mut Vec<u8>) {
        put_bytes(w, self.name.as_bytes());
        self.bytes.put(w);
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        let name = get_bytes(r)?;
        let name = STAGE_NAMES
            .iter()
            .copied()
            .find(|n| n.as_bytes() == name)
            .ok_or(WireError::BadValue("stage name"))?;
        Ok(Stage {
            name,
            bytes: Wire::get(r)?,
        })
    }
}

impl Wire for View {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            View::Constant(a, s) => {
                w.push(0);
                a.put(w);
                s.put(w);
            }
            View::Shader(r, d) => {
                w.push(1);
                r.put(w);
                d.put(w);
            }
            View::Unordered(r, c, d) => {
                w.push(2);
                r.put(w);
                c.put(w);
                d.put(w);
            }
            View::Sampler(s) => {
                w.push(3);
                s.put(w);
            }
            View::ConsoleSampler(s) => {
                w.push(4);
                s.put(w);
            }
            View::Placed(u, a, b) => {
                w.push(5);
                u.put(w);
                a.put(w);
                b.put(w);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match u8::get(r)? {
            0 => View::Constant(Wire::get(r)?, Wire::get(r)?),
            1 => View::Shader(Wire::get(r)?, Wire::get(r)?),
            2 => View::Unordered(Wire::get(r)?, Wire::get(r)?, Wire::get(r)?),
            3 => View::Sampler(Wire::get(r)?),
            4 => View::ConsoleSampler(Wire::get(r)?),
            5 => View::Placed(Wire::get(r)?, Wire::get(r)?, Wire::get(r)?),
            t => return Err(bad("View", t)),
        })
    }
}

impl Wire for Barrier {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            Barrier::Transition {
                flags,
                resource,
                subresource,
                before,
                after,
            } => {
                w.push(0);
                flags.put(w);
                resource.put(w);
                subresource.put(w);
                before.put(w);
                after.put(w);
            }
            Barrier::Aliasing {
                flags,
                before,
                after,
            } => {
                w.push(1);
                flags.put(w);
                before.put(w);
                after.put(w);
            }
            Barrier::Uav { flags, resource } => {
                w.push(2);
                flags.put(w);
                resource.put(w);
            }
            Barrier::Other { kind, flags } => {
                w.push(3);
                kind.put(w);
                flags.put(w);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match u8::get(r)? {
            0 => Barrier::Transition {
                flags: Wire::get(r)?,
                resource: Wire::get(r)?,
                subresource: Wire::get(r)?,
                before: Wire::get(r)?,
                after: Wire::get(r)?,
            },
            1 => Barrier::Aliasing {
                flags: Wire::get(r)?,
                before: Wire::get(r)?,
                after: Wire::get(r)?,
            },
            2 => Barrier::Uav {
                flags: Wire::get(r)?,
                resource: Wire::get(r)?,
            },
            3 => Barrier::Other {
                kind: Wire::get(r)?,
                flags: Wire::get(r)?,
            },
            t => return Err(bad("Barrier", t)),
        })
    }
}

impl Wire for CopyLocation {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            CopyLocation::Subresource { resource, index } => {
                w.push(0);
                resource.put(w);
                index.put(w);
            }
            CopyLocation::Footprint {
                resource,
                offset,
                format,
                width,
                height,
                depth,
                row_pitch,
            } => {
                w.push(1);
                resource.put(w);
                offset.put(w);
                format.put(w);
                width.put(w);
                height.put(w);
                depth.put(w);
                row_pitch.put(w);
            }
            CopyLocation::Other { resource, kind } => {
                w.push(2);
                resource.put(w);
                kind.put(w);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match u8::get(r)? {
            0 => CopyLocation::Subresource {
                resource: Wire::get(r)?,
                index: Wire::get(r)?,
            },
            1 => CopyLocation::Footprint {
                resource: Wire::get(r)?,
                offset: Wire::get(r)?,
                format: Wire::get(r)?,
                width: Wire::get(r)?,
                height: Wire::get(r)?,
                depth: Wire::get(r)?,
                row_pitch: Wire::get(r)?,
            },
            2 => CopyLocation::Other {
                resource: Wire::get(r)?,
                kind: Wire::get(r)?,
            },
            t => return Err(bad("CopyLocation", t)),
        })
    }
}

impl Wire for Command {
    fn put(&self, w: &mut Vec<u8>) {
        use Command::*;
        match self {
            SetPipeline { pipeline } => {
                w.push(0);
                pipeline.put(w);
            }
            ClearState { pipeline } => {
                w.push(1);
                pipeline.put(w);
            }
            Sync {
                bottom,
                flags,
                control,
                address,
                size,
            } => {
                w.push(2);
                bottom.put(w);
                flags.put(w);
                control.put(w);
                address.put(w);
                size.put(w);
            }
            Draw {
                vertices,
                instances,
                first_vertex,
                first_instance,
            } => {
                w.push(3);
                vertices.put(w);
                instances.put(w);
                first_vertex.put(w);
                first_instance.put(w);
            }
            DrawIndexed {
                indices,
                instances,
                first_index,
                base_vertex,
                first_instance,
            } => {
                w.push(4);
                indices.put(w);
                instances.put(w);
                first_index.put(w);
                base_vertex.put(w);
                first_instance.put(w);
            }
            Dispatch { x, y, z, flags } => {
                w.push(5);
                x.put(w);
                y.put(w);
                z.put(w);
                flags.put(w);
            }
            DispatchMesh { x, y, z } => {
                w.push(6);
                x.put(w);
                y.put(w);
                z.put(w);
            }
            DispatchMeshX {
                x,
                flags,
                indirect,
                payload,
            } => {
                w.push(7);
                x.put(w);
                flags.put(w);
                indirect.put(w);
                payload.put(w);
            }
            ExecuteIndirect {
                signature,
                max,
                arguments,
                offset,
                count,
                count_offset,
            } => {
                w.push(8);
                signature.put(w);
                max.put(w);
                arguments.put(w);
                offset.put(w);
                count.put(w);
                count_offset.put(w);
            }
            CopyBufferRegion {
                dst,
                dst_offset,
                src,
                src_offset,
                len,
            } => {
                w.push(9);
                dst.put(w);
                dst_offset.put(w);
                src.put(w);
                src_offset.put(w);
                len.put(w);
            }
            CopyTextureRegion {
                dst,
                x,
                y,
                z,
                src,
                source_box,
                flags,
            } => {
                w.push(10);
                dst.put(w);
                x.put(w);
                y.put(w);
                z.put(w);
                src.put(w);
                source_box.put(w);
                flags.put(w);
            }
            CopyResource { dst, src, flags } => {
                w.push(11);
                dst.put(w);
                src.put(w);
                flags.put(w);
            }
            ResolveSubresource {
                dst,
                dst_sub,
                src,
                src_sub,
                format,
            } => {
                w.push(12);
                dst.put(w);
                dst_sub.put(w);
                src.put(w);
                src_sub.put(w);
                format.put(w);
            }
            CopyMemory {
                dst,
                src,
                len,
                flags,
            } => {
                w.push(13);
                dst.put(w);
                src.put(w);
                len.put(w);
                flags.put(w);
            }
            FillMemory {
                address,
                size,
                pattern,
                width,
            } => {
                w.push(14);
                address.put(w);
                size.put(w);
                pattern.put(w);
                width.put(w);
            }
            WriteBottom {
                address,
                value,
                wide,
                flush,
                flags,
            } => {
                w.push(15);
                address.put(w);
                value.put(w);
                wide.put(w);
                flush.put(w);
                flags.put(w);
            }
            WaitValue {
                address,
                comparison,
                reference,
                mask,
                wide,
            } => {
                w.push(16);
                address.put(w);
                comparison.put(w);
                reference.put(w);
                mask.put(w);
                wide.put(w);
            }
            Barriers(b) => {
                w.push(17);
                b.put(w);
            }
            BarrierGroups(g) => {
                w.push(18);
                g.put(w);
            }
            Discard {
                resource,
                rects,
                first_subresource,
                subresources,
            } => {
                w.push(19);
                resource.put(w);
                rects.put(w);
                first_subresource.put(w);
                subresources.put(w);
            }
            ClearRenderTarget {
                handle,
                view,
                color,
                rects,
            } => {
                w.push(20);
                handle.put(w);
                view.put(w);
                color.put(w);
                rects.put(w);
            }
            ClearDepthStencil {
                handle,
                view,
                flags,
                depth,
                stencil,
                rects,
            } => {
                w.push(21);
                handle.put(w);
                view.put(w);
                flags.put(w);
                depth.put(w);
                stencil.put(w);
                rects.put(w);
            }
            ClearUav {
                float,
                gpu_handle,
                cpu_handle,
                resource,
                values,
                rects,
            } => {
                w.push(22);
                float.put(w);
                gpu_handle.put(w);
                cpu_handle.put(w);
                resource.put(w);
                values.put(w);
                rects.put(w);
            }
            Topology(t) => {
                w.push(23);
                t.put(w);
            }
            Viewports(v) => {
                w.push(24);
                v.put(w);
            }
            Scissors(s) => {
                w.push(25);
                s.put(w);
            }
            BlendFactor(f) => {
                w.push(26);
                f.put(w);
            }
            StencilRef(s) => {
                w.push(27);
                s.put(w);
            }
            DepthBounds { min, max } => {
                w.push(28);
                min.put(w);
                max.put(w);
            }
            IndexBuffer(v) => {
                w.push(29);
                v.put(w);
            }
            VertexBuffers {
                start,
                count,
                views,
            } => {
                w.push(30);
                start.put(w);
                count.put(w);
                views.put(w);
            }
            StreamOutput {
                start,
                count,
                views,
            } => {
                w.push(31);
                start.put(w);
                count.put(w);
                views.put(w);
            }
            RenderTargets {
                count,
                handles,
                single_range,
                depth,
                views,
                depth_view,
            } => {
                w.push(32);
                count.put(w);
                handles.put(w);
                single_range.put(w);
                depth.put(w);
                views.put(w);
                depth_view.put(w);
            }
            Predication { buffer, offset, op } => {
                w.push(33);
                buffer.put(w);
                offset.put(w);
                op.put(w);
            }
            Heaps(h) => {
                w.push(34);
                h.put(w);
            }
            RootSignature { compute, signature } => {
                w.push(35);
                compute.put(w);
                signature.put(w);
            }
            RootTable {
                compute,
                slot,
                handle,
            } => {
                w.push(36);
                compute.put(w);
                slot.put(w);
                handle.put(w);
            }
            RootConstants {
                compute,
                slot,
                offset,
                values,
            } => {
                w.push(37);
                compute.put(w);
                slot.put(w);
                offset.put(w);
                values.put(w);
            }
            RootView {
                compute,
                slot,
                view,
                address,
            } => {
                w.push(38);
                compute.put(w);
                slot.put(w);
                view.put(w);
                address.put(w);
            }
            BeginQuery { heap, kind, index } => {
                w.push(39);
                heap.put(w);
                kind.put(w);
                index.put(w);
            }
            EndQuery { heap, kind, index } => {
                w.push(40);
                heap.put(w);
                kind.put(w);
                index.put(w);
            }
            ResolveQueries {
                heap,
                kind,
                first,
                count,
                buffer,
                offset,
            } => {
                w.push(41);
                heap.put(w);
                kind.put(w);
                first.put(w);
                count.put(w);
                buffer.put(w);
                offset.put(w);
            }
        }
    }

    fn get(r: &mut Reader) -> Result<Self, WireError> {
        use Command::*;
        Ok(match u8::get(r)? {
            0 => SetPipeline {
                pipeline: Wire::get(r)?,
            },
            1 => ClearState {
                pipeline: Wire::get(r)?,
            },
            2 => Sync {
                bottom: Wire::get(r)?,
                flags: Wire::get(r)?,
                control: Wire::get(r)?,
                address: Wire::get(r)?,
                size: Wire::get(r)?,
            },
            3 => Draw {
                vertices: Wire::get(r)?,
                instances: Wire::get(r)?,
                first_vertex: Wire::get(r)?,
                first_instance: Wire::get(r)?,
            },
            4 => DrawIndexed {
                indices: Wire::get(r)?,
                instances: Wire::get(r)?,
                first_index: Wire::get(r)?,
                base_vertex: Wire::get(r)?,
                first_instance: Wire::get(r)?,
            },
            5 => Dispatch {
                x: Wire::get(r)?,
                y: Wire::get(r)?,
                z: Wire::get(r)?,
                flags: Wire::get(r)?,
            },
            6 => DispatchMesh {
                x: Wire::get(r)?,
                y: Wire::get(r)?,
                z: Wire::get(r)?,
            },
            7 => DispatchMeshX {
                x: Wire::get(r)?,
                flags: Wire::get(r)?,
                indirect: Wire::get(r)?,
                payload: Wire::get(r)?,
            },
            8 => ExecuteIndirect {
                signature: Wire::get(r)?,
                max: Wire::get(r)?,
                arguments: Wire::get(r)?,
                offset: Wire::get(r)?,
                count: Wire::get(r)?,
                count_offset: Wire::get(r)?,
            },
            9 => CopyBufferRegion {
                dst: Wire::get(r)?,
                dst_offset: Wire::get(r)?,
                src: Wire::get(r)?,
                src_offset: Wire::get(r)?,
                len: Wire::get(r)?,
            },
            10 => CopyTextureRegion {
                dst: Wire::get(r)?,
                x: Wire::get(r)?,
                y: Wire::get(r)?,
                z: Wire::get(r)?,
                src: Wire::get(r)?,
                source_box: Wire::get(r)?,
                flags: Wire::get(r)?,
            },
            11 => CopyResource {
                dst: Wire::get(r)?,
                src: Wire::get(r)?,
                flags: Wire::get(r)?,
            },
            12 => ResolveSubresource {
                dst: Wire::get(r)?,
                dst_sub: Wire::get(r)?,
                src: Wire::get(r)?,
                src_sub: Wire::get(r)?,
                format: Wire::get(r)?,
            },
            13 => CopyMemory {
                dst: Wire::get(r)?,
                src: Wire::get(r)?,
                len: Wire::get(r)?,
                flags: Wire::get(r)?,
            },
            14 => FillMemory {
                address: Wire::get(r)?,
                size: Wire::get(r)?,
                pattern: Wire::get(r)?,
                width: Wire::get(r)?,
            },
            15 => WriteBottom {
                address: Wire::get(r)?,
                value: Wire::get(r)?,
                wide: Wire::get(r)?,
                flush: Wire::get(r)?,
                flags: Wire::get(r)?,
            },
            16 => WaitValue {
                address: Wire::get(r)?,
                comparison: Wire::get(r)?,
                reference: Wire::get(r)?,
                mask: Wire::get(r)?,
                wide: Wire::get(r)?,
            },
            17 => Barriers(Wire::get(r)?),
            18 => BarrierGroups(Wire::get(r)?),
            19 => Discard {
                resource: Wire::get(r)?,
                rects: Wire::get(r)?,
                first_subresource: Wire::get(r)?,
                subresources: Wire::get(r)?,
            },
            20 => ClearRenderTarget {
                handle: Wire::get(r)?,
                view: Wire::get(r)?,
                color: Wire::get(r)?,
                rects: Wire::get(r)?,
            },
            21 => ClearDepthStencil {
                handle: Wire::get(r)?,
                view: Wire::get(r)?,
                flags: Wire::get(r)?,
                depth: Wire::get(r)?,
                stencil: Wire::get(r)?,
                rects: Wire::get(r)?,
            },
            22 => ClearUav {
                float: Wire::get(r)?,
                gpu_handle: Wire::get(r)?,
                cpu_handle: Wire::get(r)?,
                resource: Wire::get(r)?,
                values: Wire::get(r)?,
                rects: Wire::get(r)?,
            },
            23 => Topology(Wire::get(r)?),
            24 => Viewports(Wire::get(r)?),
            25 => Scissors(Wire::get(r)?),
            26 => BlendFactor(Wire::get(r)?),
            27 => StencilRef(Wire::get(r)?),
            28 => DepthBounds {
                min: Wire::get(r)?,
                max: Wire::get(r)?,
            },
            29 => IndexBuffer(Wire::get(r)?),
            30 => VertexBuffers {
                start: Wire::get(r)?,
                count: Wire::get(r)?,
                views: Wire::get(r)?,
            },
            31 => StreamOutput {
                start: Wire::get(r)?,
                count: Wire::get(r)?,
                views: Wire::get(r)?,
            },
            32 => RenderTargets {
                count: Wire::get(r)?,
                handles: Wire::get(r)?,
                single_range: Wire::get(r)?,
                depth: Wire::get(r)?,
                views: Wire::get(r)?,
                depth_view: Wire::get(r)?,
            },
            33 => Predication {
                buffer: Wire::get(r)?,
                offset: Wire::get(r)?,
                op: Wire::get(r)?,
            },
            34 => Heaps(Wire::get(r)?),
            35 => RootSignature {
                compute: Wire::get(r)?,
                signature: Wire::get(r)?,
            },
            36 => RootTable {
                compute: Wire::get(r)?,
                slot: Wire::get(r)?,
                handle: Wire::get(r)?,
            },
            37 => RootConstants {
                compute: Wire::get(r)?,
                slot: Wire::get(r)?,
                offset: Wire::get(r)?,
                values: Wire::get(r)?,
            },
            38 => RootView {
                compute: Wire::get(r)?,
                slot: Wire::get(r)?,
                view: Wire::get(r)?,
                address: Wire::get(r)?,
            },
            39 => BeginQuery {
                heap: Wire::get(r)?,
                kind: Wire::get(r)?,
                index: Wire::get(r)?,
            },
            40 => EndQuery {
                heap: Wire::get(r)?,
                kind: Wire::get(r)?,
                index: Wire::get(r)?,
            },
            41 => ResolveQueries {
                heap: Wire::get(r)?,
                kind: Wire::get(r)?,
                first: Wire::get(r)?,
                count: Wire::get(r)?,
                buffer: Wire::get(r)?,
                offset: Wire::get(r)?,
            },
            t => return Err(bad("Command", t)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round<T: Wire + PartialEq + fmt::Debug>(v: T) {
        let b = to_bytes(&v);
        assert_eq!(from_bytes::<T>(&b).unwrap(), v);
        // every strict prefix is an error, never a panic
        for n in 0..b.len() {
            assert!(from_bytes::<T>(&b[..n]).is_err(), "prefix {n} of {v:?}");
        }
    }

    fn target(tag: u32) -> TargetRecord {
        TargetRecord {
            tag,
            described: 1,
            resource: 0x7f00_1000,
            desc: [1, 2, 3, 4, 5, 6],
        }
    }

    /// The position of a command's variant in `put`'s tags: no wildcard, so a new variant
    /// breaks this build until it is encoded and sampled.
    fn variant(c: &Command) -> usize {
        use Command::*;
        match c {
            SetPipeline { .. } => 0,
            ClearState { .. } => 1,
            Sync { .. } => 2,
            Draw { .. } => 3,
            DrawIndexed { .. } => 4,
            Dispatch { .. } => 5,
            DispatchMesh { .. } => 6,
            DispatchMeshX { .. } => 7,
            ExecuteIndirect { .. } => 8,
            CopyBufferRegion { .. } => 9,
            CopyTextureRegion { .. } => 10,
            CopyResource { .. } => 11,
            ResolveSubresource { .. } => 12,
            CopyMemory { .. } => 13,
            FillMemory { .. } => 14,
            WriteBottom { .. } => 15,
            WaitValue { .. } => 16,
            Barriers(_) => 17,
            BarrierGroups(_) => 18,
            Discard { .. } => 19,
            ClearRenderTarget { .. } => 20,
            ClearDepthStencil { .. } => 21,
            ClearUav { .. } => 22,
            Topology(_) => 23,
            Viewports(_) => 24,
            Scissors(_) => 25,
            BlendFactor(_) => 26,
            StencilRef(_) => 27,
            DepthBounds { .. } => 28,
            IndexBuffer(_) => 29,
            VertexBuffers { .. } => 30,
            StreamOutput { .. } => 31,
            RenderTargets { .. } => 32,
            Predication { .. } => 33,
            Heaps(_) => 34,
            RootSignature { .. } => 35,
            RootTable { .. } => 36,
            RootConstants { .. } => 37,
            RootView { .. } => 38,
            BeginQuery { .. } => 39,
            EndQuery { .. } => 40,
            ResolveQueries { .. } => 41,
        }
    }

    /// One command of every variant, with distinct field values.
    fn samples() -> Vec<Command> {
        use Command::*;
        vec![
            SetPipeline { pipeline: 0x1000 },
            ClearState { pipeline: 0x2000 },
            Sync {
                bottom: true,
                flags: 1,
                control: 2,
                address: 3,
                size: 4,
            },
            Draw {
                vertices: 3,
                instances: 2,
                first_vertex: 1,
                first_instance: 9,
            },
            DrawIndexed {
                indices: 6,
                instances: 1,
                first_index: 2,
                base_vertex: -5,
                first_instance: 0,
            },
            Dispatch {
                x: 8,
                y: 4,
                z: 1,
                flags: 3,
            },
            DispatchMesh { x: 1, y: 2, z: 3 },
            DispatchMeshX {
                x: 7,
                flags: u64::MAX,
                indirect: 0x10,
                payload: 0x20,
            },
            ExecuteIndirect {
                signature: 1,
                max: 2,
                arguments: 3,
                offset: 4,
                count: 5,
                count_offset: 6,
            },
            CopyBufferRegion {
                dst: 1,
                dst_offset: 2,
                src: 3,
                src_offset: 4,
                len: 5,
            },
            CopyTextureRegion {
                dst: CopyLocation::Subresource {
                    resource: 9,
                    index: 2,
                },
                x: 1,
                y: 2,
                z: 3,
                src: CopyLocation::Footprint {
                    resource: 8,
                    offset: 7,
                    format: 6,
                    width: 5,
                    height: 4,
                    depth: 3,
                    row_pitch: 2,
                },
                source_box: Some([1, 2, 3, 4, 5, 6]),
                flags: 1,
            },
            CopyTextureRegion {
                dst: CopyLocation::Other {
                    resource: 1,
                    kind: 2,
                },
                x: 0,
                y: 0,
                z: 0,
                src: CopyLocation::Subresource {
                    resource: 3,
                    index: 0,
                },
                source_box: None,
                flags: 0,
            },
            CopyResource {
                dst: 1,
                src: 2,
                flags: 3,
            },
            ResolveSubresource {
                dst: 1,
                dst_sub: 2,
                src: 3,
                src_sub: 4,
                format: 5,
            },
            CopyMemory {
                dst: 1,
                src: 2,
                len: 3,
                flags: 4,
            },
            FillMemory {
                address: 0x40,
                size: 64,
                pattern: [7; 16],
                width: 4,
            },
            WriteBottom {
                address: 1,
                value: 2,
                wide: true,
                flush: 3,
                flags: 4,
            },
            WaitValue {
                address: 1,
                comparison: 2,
                reference: 3,
                mask: 4,
                wide: false,
            },
            Barriers(vec![
                Barrier::Transition {
                    flags: 1,
                    resource: 2,
                    subresource: 3,
                    before: 4,
                    after: 5,
                },
                Barrier::Aliasing {
                    flags: 1,
                    before: 2,
                    after: 3,
                },
                Barrier::Uav {
                    flags: 1,
                    resource: 2,
                },
                Barrier::Other { kind: 9, flags: 8 },
            ]),
            BarrierGroups(vec![(1, 2), (3, 4)]),
            Discard {
                resource: 1,
                rects: vec![[1, 2, 3, 4]],
                first_subresource: 2,
                subresources: 3,
            },
            ClearRenderTarget {
                handle: 0x500,
                view: Some(target(0x5254_566e)),
                color: [0.25, -0.0, f32::NAN, f32::INFINITY],
                rects: vec![[0, 0, 8, 8], [-1, -2, 3, 4]],
            },
            ClearDepthStencil {
                handle: 0x600,
                view: None,
                flags: 3,
                depth: 0.5,
                stencil: 7,
                rects: vec![],
            },
            ClearUav {
                float: true,
                gpu_handle: 1,
                cpu_handle: 2,
                resource: 3,
                values: [4, 5, 6, 7],
                rects: vec![[1, 1, 2, 2]],
            },
            Topology(4),
            Viewports(vec![[0.0, 1.0, 1920.0, 1080.0, 0.0, 1.0]]),
            Scissors(vec![[0, 0, 1920, 1080]]),
            BlendFactor(Some([0.1, 0.2, 0.3, 0.4])),
            BlendFactor(None),
            StencilRef(0xff),
            DepthBounds { min: 0.0, max: 1.0 },
            IndexBuffer(Some(IndexView {
                address: 1,
                size: 2,
                format: 57,
            })),
            VertexBuffers {
                start: 1,
                count: 2,
                views: vec![
                    VertexView {
                        address: 1,
                        size: 2,
                        stride: 3,
                    },
                    VertexView {
                        address: 4,
                        size: 5,
                        stride: 6,
                    },
                ],
            },
            StreamOutput {
                start: 0,
                count: 1,
                views: vec![StreamView {
                    address: 1,
                    size: 2,
                    filled_size_address: 3,
                }],
            },
            RenderTargets {
                count: 2,
                handles: vec![0x10, 0x20],
                single_range: true,
                depth: Some(0x30),
                views: vec![Some(target(1)), None],
                depth_view: Some(target(2)),
            },
            Predication {
                buffer: 1,
                offset: 2,
                op: 3,
            },
            Heaps(vec![0x1000, 0x2000]),
            RootSignature {
                compute: true,
                signature: 0x3000,
            },
            RootTable {
                compute: false,
                slot: 2,
                handle: 0x4000,
            },
            RootConstants {
                compute: false,
                slot: 1,
                offset: 2,
                values: vec![1, 2, 3],
            },
            RootView {
                compute: true,
                slot: 3,
                view: crate::d3d12::command::RootView::Uav,
                address: 0x5000,
            },
            BeginQuery {
                heap: 1,
                kind: 2,
                index: 3,
            },
            EndQuery {
                heap: 1,
                kind: 2,
                index: 3,
            },
            ResolveQueries {
                heap: 1,
                kind: 2,
                first: 3,
                count: 4,
                buffer: 5,
                offset: 6,
            },
        ]
    }

    #[test]
    fn every_command_variant_round_trips() {
        let all = samples();
        let mut seen: Vec<usize> = all.iter().map(variant).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen, (0..=41).collect::<Vec<_>>());
        for c in all {
            // NaN compares unequal: compare the encodings instead
            let b = to_bytes(&c);
            let back = from_bytes::<Command>(&b).unwrap();
            assert_eq!(to_bytes(&back), b, "{c:?}");
            for n in 0..b.len() {
                assert!(from_bytes::<Command>(&b[..n]).is_err());
            }
        }
        // bit-exact floats, NaN payload and signed zero included
        let c = Command::DepthBounds {
            min: f32::from_bits(0x7fc0_1234),
            max: -0.0,
        };
        let Command::DepthBounds { min, max } = from_bytes(&to_bytes(&c)).unwrap() else {
            panic!()
        };
        assert_eq!((min.to_bits(), max.to_bits()), (0x7fc0_1234, 0x8000_0000));
    }

    /// The `Command` encoding is part of the capture file: when this fails, the encoding changed,
    /// so bump `file::FORMAT_VERSION` and set the new digest here.
    #[test]
    fn command_encoding_is_tied_to_the_format_version() {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for c in samples() {
            for b in to_bytes(&c) {
                h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
            }
        }
        assert_eq!(
            (super::super::file::FORMAT_VERSION, h),
            (1, 18_216_155_413_482_201_797),
            "Command encoding changed: bump FORMAT_VERSION and update this digest"
        );
    }

    #[test]
    fn unknown_tags_are_errors() {
        assert!(matches!(
            from_bytes::<Command>(&[200]),
            Err(WireError::BadTag { ty: "Command", .. })
        ));
        assert!(from_bytes::<View>(&[9]).is_err());
        assert!(from_bytes::<Binding>(&[3]).is_err());
        assert!(from_bytes::<Option<u32>>(&[2]).is_err());
        assert!(from_bytes::<bool>(&[2]).is_err());
        assert!(from_bytes::<RootView>(&[3]).is_err());
        assert!(from_bytes::<Barrier>(&[4]).is_err());
        assert!(from_bytes::<CopyLocation>(&[3]).is_err());
        // a huge length does not allocate or panic
        let mut b = Vec::new();
        u64::MAX.put(&mut b);
        assert!(from_bytes::<Vec<u32>>(&b).is_err());
        assert!(from_bytes::<String>(&b).is_err());
        // trailing bytes
        assert!(from_bytes::<u8>(&[1, 2]).is_err());
    }

    #[test]
    fn primitives_round_trip() {
        round(0xdead_beef_u32);
        round(-5i32);
        round(u64::MAX);
        round(0x1234u16);
        round(usize::MAX);
        round(String::from("POSITION"));
        round(Some(vec![(1u32, 2u32), (3, 4)]));
        round([1u8, 2, 3, 4]);
        round(Arc::<[u8]>::from(&[1u8, 2, 3][..]));
        assert!(from_bytes::<String>(&to_bytes(&vec![0xffu8, 0xfe])[..]).is_err());
    }

    #[test]
    fn views_round_trip() {
        let all = [
            View::Constant(0x1000, 256),
            View::Shader(0x2000, None),
            View::Shader(0x2000, Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 10])),
            View::Unordered(1, 2, Some([10; 10])),
            View::Sampler([13; 13]),
            View::ConsoleSampler([27; 27]),
            View::Placed(true, [14; 14], [16; 16]),
        ];
        for v in all {
            round(v);
        }
        round(target(7));
    }

    pub(crate) fn root_signature() -> RootSignature {
        RootSignature {
            version: 2,
            parameters: vec![
                Parameter {
                    visibility: 0,
                    binding: Binding::Table(vec![Range {
                        kind: 1,
                        count: 4,
                        base_register: 2,
                        space: 3,
                        flags: 4,
                        offset: 5,
                    }]),
                },
                Parameter {
                    visibility: 5,
                    binding: Binding::Constants {
                        register: 1,
                        space: 2,
                        count: 3,
                    },
                },
                Parameter {
                    visibility: 1,
                    binding: Binding::Descriptor {
                        kind: 3,
                        register: 4,
                        space: 5,
                        flags: 6,
                    },
                },
            ],
            samplers: vec![StaticSampler {
                words: [0x3f80_0000; 13],
                flags: 1,
            }],
            flags: 0x41,
        }
    }

    pub(crate) fn graphics_state() -> GraphicsState {
        GraphicsState {
            target_formats: vec![28, 87],
            depth_format: 40,
            topology_type: 3,
            sample_count: 1,
            sample_quality: 0,
            input_layout: vec![InputElement {
                name: "TEXCOORD".into(),
                index: 1,
                format: 16,
                slot: 0,
                offset: 12,
                class: 0,
                step_rate: 0,
            }],
            stream: true,
            raw: (0..=255).collect(),
        }
    }

    #[test]
    fn model_types_round_trip() {
        round(root_signature());
        round(graphics_state());
        round(ResourceDesc {
            dimension: 3,
            alignment: 1 << 16,
            width: 1920,
            height: 1080,
            depth_or_array_size: 1,
            mip_levels: 11,
            format: 28,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 8,
        });
        round(HeapDesc {
            kind: 2,
            count: 64,
            flags: 1,
            node_mask: 0,
        });
        round(QueryHeapDesc {
            kind: 1,
            count: 8,
            node_mask: 0,
        });
        for name in STAGE_NAMES {
            round(Stage {
                name,
                bytes: Arc::from(&b"DXBC"[..]),
            });
        }
        let mut b = Vec::new();
        put_bytes(&mut b, b"tessellation");
        Arc::<[u8]>::from(&[][..]).put(&mut b);
        assert!(matches!(
            from_bytes::<Stage>(&b),
            Err(WireError::BadValue("stage name"))
        ));
    }
}
