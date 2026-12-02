//! Direct3D 11 pipeline state and draws: shader, input layout, state and view objects, the
//! immediate context's bindings, and the hand-over of a draw to the Vulkan renderer
//! (`backend/vk/dxrender.rs`). docs/dxgi-d3d11.md.

use super::com::*;
use super::d3d11::*;
use super::names::*;
use super::show;
use crate::backend::vk::dxrender::{
    self as dr, Bind, BlendKey, BlendRt, BufSrc, Call, DepthKey, Dispatch, Draw, PipeKey,
    RasterKey, Spv, TexSrc, VAttr, View,
};
use crate::dxbc::{container, decode, dump, translate};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

// ----------------------------------------------------------------------------- objects

pub struct Shader {
    _child: Child,
    hash: u64,
    spv: Option<Arc<Spv>>,
    /// Input signature: (semantic, index, register, system value).
    inputs: Vec<(String, u32, u32, u32)>,
}

#[derive(Clone)]
struct LElem {
    name: String,
    index: u32,
    fmt: u32,
    slot: u32,
    offset: u32,
    instance: bool,
}

pub struct Layout {
    _child: Child,
    elems: Vec<LElem>,
}

pub struct Srv {
    _child: Child,
    /// A texture of ours (reference held), or 0.
    tex: usize,
    /// A buffer of ours (reference held), or 0.
    buf: usize,
    fmt: u32,
    dim: u32,
    mip: u32,
    mips: u32,
    layer: u32,
    layers: u32,
    /// Buffer views: first element and element count (count 0: the whole buffer).
    first: u32,
    count: u32,
}
impl Drop for Srv {
    fn drop(&mut self) {
        // SAFETY: the references `create_srv` took.
        unsafe {
            release_ref(self.tex);
            release_ref(self.buf);
        }
    }
}

pub struct Dsv {
    _child: Child,
    tex: usize,
    fmt: u32,
    dim: u32,
    mip: u32,
    layer: u32,
    layers: u32,
}
impl Drop for Dsv {
    fn drop(&mut self) {
        // SAFETY: the reference `create_dsv` took.
        unsafe { release_ref(self.tex) };
    }
}

pub struct Uav {
    _child: Child,
    tex: usize,
    buf: usize,
    fmt: u32,
    dim: u32,
    mip: u32,
    layer: u32,
    layers: u32,
    /// Buffer views: first element and element count (count 0: the whole buffer).
    first: u32,
    count: u32,
    /// The hidden counter of append, consume and counter views (`IncrementCounter`): its host
    /// copy (a little-endian u32, padded) and version; the GPU keeps its own between batches.
    counter: Mutex<Vec<u8>>,
    counter_ver: std::sync::atomic::AtomicU64,
}
impl Uav {
    fn counter_id(&self) -> usize {
        &self.counter as *const _ as usize
    }

    /// The counter as a storage buffer binding.
    fn counter_bind(&self) -> Bind {
        let c = self.counter.lock().unwrap_or_else(|e| e.into_inner());
        Bind::Buf(BufSrc {
            id: self.counter_id(),
            ver: self.counter_ver.load(Ordering::Acquire),
            data: c.as_ptr(),
            len: c.len(),
            fmt: 0,
            view: (0, 0),
            stable: false,
        })
    }

    /// Sets the counter (`CSSetUnorderedAccessViews` / `OMSetRenderTargetsAndUnorderedAccessViews`
    /// initial counts).
    fn set_counter(&self, value: u32) {
        let mut c = self.counter.lock().unwrap_or_else(|e| e.into_inner());
        c[..4].copy_from_slice(&value.to_le_bytes());
        super::d3d11::bump_ver(&self.counter_ver);
    }

    /// The counter's current value (what the GPU counted, brought back first).
    fn read_counter(&self) -> u32 {
        let mut c = self.counter.lock().unwrap_or_else(|e| e.into_inner());
        let ver = self.counter_ver.load(Ordering::Acquire);
        let id = self.counter_id();
        dr::existing(|r| r.buffer_to_host(id, ver, &mut c[..], "UAV counter"));
        u32::from_le_bytes(c[..4].try_into().unwrap())
    }
}

/// Initial counts for the UAVs `views[..n]`: `u32::MAX` keeps a counter as it is.
pub unsafe fn set_uav_counts(views: *const Pv, n: u32, counts: *const u32) {
    set_counts(views, n, counts);
}

unsafe fn set_counts(views: *const Pv, n: u32, counts: *const u32) {
    if views.is_null() || counts.is_null() || n == u32::MAX {
        return;
    }
    for i in 0..n as usize {
        let c = *counts.add(i);
        if c == u32::MAX {
            continue;
        }
        if let Some(u) = data_of::<Uav>(*views.add(i), D3D11_UNORDEREDACCESSVIEW) {
            u.set_counter(c);
        }
    }
}

/// `CopyStructureCount(dst, offset, uav)`: the view's counter into 4 bytes of a buffer.
pub unsafe extern "win64" fn c_copy_structure_count(_t: Pv, dst: Pv, offset: u32, view: Pv) {
    let Some(u) = data_of::<Uav>(view, D3D11_UNORDEREDACCESSVIEW) else {
        return;
    };
    let Some(b) = data_of::<Buf>(dst, D3D11_BUFFER) else {
        return;
    };
    // A counter the GPU moved is copied there: reading it here would wait for the batch.
    if let Bind::Buf(c) = u.counter_bind() {
        let d = b.data.lock().unwrap_or_else(|e| e.into_inner());
        let ds = BufSrc {
            id: buf_id(b),
            ver: b.ver.load(Ordering::Acquire),
            data: d.as_ptr(),
            len: d.len(),
            fmt: 0,
            view: (0, 0),
            stable: false,
        };
        if dr::existing(|r| r.copy_buffer(&c, &ds, 0, offset as u64, 4)).unwrap_or(false) {
            return;
        }
    }
    let value = u.read_counter();
    sync_buffer(b, "CopyStructureCount");
    let mut d = b.data.lock().unwrap_or_else(|e| e.into_inner());
    let o = offset as usize;
    if let Some(w) = d.get_mut(o..o + 4) {
        w.copy_from_slice(&value.to_le_bytes());
        super::d3d11::bump_ver(&b.ver);
    }
}

impl Drop for Uav {
    fn drop(&mut self) {
        let id = self.counter_id();
        dr::existing(|r| r.forget_buffer(id));
        // SAFETY: the references `create_uav` took.
        unsafe {
            release_ref(self.tex);
            release_ref(self.buf);
        }
    }
}

pub struct SamplerS {
    _child: Child,
    words: [u32; 13],
}
pub struct BlendS {
    _child: Child,
    key: BlendKey,
}
pub struct DepthS {
    _child: Child,
    key: DepthKey,
}
pub struct RastS {
    _child: Child,
    key: RasterKey,
    scissor: bool,
}

unsafe fn release_ref(p: usize) {
    if p != 0 {
        release(p as Pv);
    }
}

unsafe fn new_obj<T>(dev: Pv, kind: usize, make: impl FnOnce(Child) -> T) -> *mut Obj<T> {
    let o = Obj::new(kind, dummy_vt(kind), &[], make(Child::new(dev)));
    (*o).hdr.answer_any();
    o
}

// ----------------------------------------------------------------------------- shaders

type Translated = (Option<Arc<Spv>>, Vec<(String, u32, u32, u32)>);

fn translated(bytes: &[u8], what: &str) -> (u64, Translated) {
    static CACHE: OnceLock<Mutex<HashMap<u64, Translated>>> = OnceLock::new();
    let h = dump::hash(bytes);
    let cache = CACHE.get_or_init(Default::default);
    if let Some(t) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&h) {
        return (h, t.clone());
    }
    let out = (|| -> Result<Translated, String> {
        let c = container::parse(bytes).map_err(|e| format!("container {e:?}"))?;
        let chunk = c.program().ok_or("no program chunk")?;
        let p = decode::decode(chunk).map_err(|e| format!("decode {e:?}"))?;
        let words = translate::translate(&c, &p).map_err(|e| e.to_string())?;
        let uses = dr::scan_bindings(&words);
        let inputs = c
            .signature(b"ISGN")
            .or_else(|| c.signature(b"ISG1"))
            .unwrap_or_default()
            .into_iter()
            .map(|e| (e.name, e.semantic_index, e.register, e.system_value))
            .collect();
        Ok((Some(Arc::new(Spv { id: h, words, uses })), inputs))
    })();
    let t = match out {
        Ok(t) => t,
        Err(e) => {
            eprintln!("nativ64-gpu: D3D11 {what} {h:016x} not translated: {e}");
            (None, Vec::new())
        }
    };
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(h, t.clone());
    (h, t)
}

macro_rules! real_shader {
    ($name:ident, $kind:ident, $what:expr) => {
        pub unsafe extern "win64" fn $name(
            t: Pv,
            b: *const u8,
            l: usize,
            _c: usize,
            out: *mut Pv,
        ) -> HRESULT {
            if b.is_null() || l == 0 {
                return E_INVALIDARG;
            }
            let bytes = std::slice::from_raw_parts(b, l);
            dump::dump(bytes);
            if out.is_null() {
                return S_FALSE;
            }
            let (hash, (spv, inputs)) = translated(bytes, $what);
            *out = new_obj(t, $kind, |child| Shader {
                _child: child,
                hash,
                spv,
                inputs,
            }) as Pv;
            S_OK
        }
    };
}
real_shader!(create_vertex_shader, D3D11_VERTEXSHADER, "vertex shader");
real_shader!(create_pixel_shader, D3D11_PIXELSHADER, "pixel shader");
real_shader!(create_compute_shader, D3D11_COMPUTESHADER, "compute shader");
real_shader!(create_hull_shader, D3D11_HULLSHADER, "hull shader");
real_shader!(create_domain_shader, D3D11_DOMAINSHADER, "domain shader");

// ----------------------------------------------------------------------------- creators

unsafe fn rd(p: *const u8, o: usize) -> u32 {
    (p.add(o) as *const u32).read_unaligned()
}

/// `CreateInputLayout(elements, count, bytecode, length, out)`
pub unsafe extern "win64" fn create_input_layout(
    t: Pv,
    d: *const u8,
    n: u32,
    _b: *const u8,
    _l: usize,
    out: *mut Pv,
) -> HRESULT {
    if d.is_null() || n == 0 || n > 32 {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let mut elems = Vec::new();
    let mut next = [0u32; 16];
    for i in 0..n as usize {
        let e = d.add(i * 32);
        let name_ptr = (e as *const usize).read_unaligned() as *const u8;
        let name = if name_ptr.is_null() {
            String::new()
        } else {
            std::ffi::CStr::from_ptr(name_ptr as *const std::ffi::c_char)
                .to_string_lossy()
                .into_owned()
        };
        let (index, fmt, slot, mut offset, class) =
            (rd(e, 8), rd(e, 12), rd(e, 16).min(15), rd(e, 20), rd(e, 24));
        if offset == 0xffff_ffff {
            offset = next[slot as usize];
        }
        next[slot as usize] = offset + bytes_of(fmt);
        elems.push(LElem {
            name,
            index,
            fmt,
            slot,
            offset,
            instance: class == 1,
        });
    }
    *out = new_obj(t, D3D11_INPUTLAYOUT, |child| Layout {
        _child: child,
        elems,
    }) as Pv;
    S_OK
}

fn bytes_of(fmt: u32) -> u32 {
    bytes_per_pixel(fmt) as u32
}

/// `CreateShaderResourceView(resource, desc, out)`
pub unsafe extern "win64" fn create_srv(t: Pv, res: Pv, desc: *const u8, out: *mut Pv) -> HRESULT {
    if res.is_null() {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let tex = data_of::<Tex>(res, D3D11_TEXTURE2D);
    let mut s = Srv {
        _child: Child::new(t),
        tex: 0,
        buf: 0,
        fmt: 0,
        dim: 0,
        mip: 0,
        mips: u32::MAX,
        layer: 0,
        layers: u32::MAX,
        first: 0,
        count: 0,
    };
    if let Some(tx) = tex {
        add_ref(res);
        s.tex = res as usize;
        let d = *tx.desc.lock().unwrap_or_else(|e| e.into_inner());
        s.fmt = d.format;
        s.dim = match d.dim {
            3 => 5,
            1 if d.array > 1 => 7,
            1 => 6,
            _ if d.misc & 4 != 0 => 3,
            _ if d.array > 1 => 2,
            _ => 1,
        };
        if !desc.is_null() {
            let (f, vd) = (rd(desc, 0), rd(desc, 4));
            if f != 0 {
                s.fmt = f;
            }
            match vd {
                // TEXTURE1D, TEXTURE1DARRAY, TEXTURE3D
                2 => {
                    s.dim = 6;
                    s.mip = rd(desc, 8);
                    s.mips = rd(desc, 12);
                    s.layers = 1;
                }
                3 => {
                    s.dim = 7;
                    s.mip = rd(desc, 8);
                    s.mips = rd(desc, 12);
                    s.layer = rd(desc, 16);
                    s.layers = rd(desc, 20);
                }
                8 => {
                    s.dim = 5;
                    s.mip = rd(desc, 8);
                    s.mips = rd(desc, 12);
                    s.layers = 1;
                }
                4 => {
                    s.dim = 1;
                    s.mip = rd(desc, 8);
                    s.mips = rd(desc, 12);
                    s.layers = 1;
                }
                5 => {
                    s.dim = 2;
                    s.mip = rd(desc, 8);
                    s.mips = rd(desc, 12);
                    s.layer = rd(desc, 16);
                    s.layers = rd(desc, 20);
                }
                9 => {
                    s.dim = 3;
                    s.mip = rd(desc, 8);
                    s.mips = rd(desc, 12);
                    s.layers = 6;
                }
                10 => {
                    s.dim = 4;
                    s.mip = rd(desc, 8);
                    s.mips = rd(desc, 12);
                    s.layer = rd(desc, 16);
                    s.layers = rd(desc, 20).saturating_mul(6);
                }
                _ => s.tex = 0, // multisampled and others: read as null
            }
            if s.tex == 0 {
                release(res);
            }
        }
    }
    if tex.is_none() && data_of::<Buf>(res, D3D11_BUFFER).is_some() {
        add_ref(res);
        s.buf = res as usize;
        if !desc.is_null() {
            s.fmt = rd(desc, 0);
            // D3D11_SRV_DIMENSION_BUFFER / BUFFEREX: FirstElement, NumElements.
            if matches!(rd(desc, 4), 1 | 11) {
                (s.first, s.count) = (rd(desc, 8), rd(desc, 12));
            }
        }
    }
    let o = Obj::new(D3D11_SHADERRESOURCEVIEW, srv_vt(), &[], s);
    (*o).hdr.answer_any();
    *out = o as Pv;
    S_OK
}

fn srv_vt() -> &'static [usize] {
    static T: Table = Table::new();
    T.get(|| {
        let mut o = super::d3d11::child_methods();
        o.push(("GetResource", srv_get_resource as *const () as usize));
        o.push(("GetDesc", srv_get_desc as *const () as usize));
        vtable_n(D3D11_SHADERRESOURCEVIEW, 16, &o)
    })
}

unsafe extern "win64" fn srv_get_resource(t: Pv, out: *mut Pv) {
    if out.is_null() {
        return;
    }
    *out = std::ptr::null_mut();
    if let Some(v) = data_of::<Srv>(t, D3D11_SHADERRESOURCEVIEW) {
        let r = if v.tex != 0 { v.tex } else { v.buf };
        if r != 0 {
            add_ref(r as Pv);
            *out = r as Pv;
        }
    }
}

/// `D3D11_SHADER_RESOURCE_VIEW_DESC`: format, dimension, then the dimension's fields.
unsafe extern "win64" fn srv_get_desc(t: Pv, out: *mut u8) {
    if out.is_null() {
        return;
    }
    std::ptr::write_bytes(out, 0, 24);
    let Some(v) = data_of::<Srv>(t, D3D11_SHADERRESOURCEVIEW) else {
        return;
    };
    let w = |o: usize, x: u32| (out.add(o) as *mut u32).write_unaligned(x);
    w(0, v.fmt);
    if v.buf != 0 {
        w(4, 1); // D3D11_SRV_DIMENSION_BUFFER
        w(8, v.first);
        w(12, v.count);
        return;
    }
    let (dim, array) = match v.dim {
        2 => (5, true),
        3 => (9, false),
        4 => (10, true),
        5 => (8, false),
        6 => (2, false),
        7 => (3, true),
        _ => (4, false),
    };
    w(4, dim);
    w(8, v.mip);
    w(12, v.mips);
    if array {
        w(16, v.layer);
        w(20, if v.dim == 4 { v.layers / 6 } else { v.layers });
    }
}

/// `CreateUnorderedAccessView(resource, desc, out)`
pub unsafe extern "win64" fn create_uav(t: Pv, res: Pv, desc: *const u8, out: *mut Pv) -> HRESULT {
    if res.is_null() {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let mut u = Uav {
        _child: Child::new(t),
        tex: 0,
        buf: 0,
        fmt: 0,
        dim: 1,
        mip: 0,
        layer: 0,
        layers: 1,
        first: 0,
        count: 0,
        counter: Mutex::new(vec![0; 16]),
        counter_ver: std::sync::atomic::AtomicU64::new(super::d3d11::next_ver()),
    };
    if let Some(tx) = data_of::<Tex>(res, D3D11_TEXTURE2D) {
        add_ref(res);
        u.tex = res as usize;
        let d = *tx.desc.lock().unwrap_or_else(|e| e.into_inner());
        u.fmt = d.format;
        // Without a description: the whole resource (a 3D one with all its slices).
        match d.dim {
            3 => u.dim = 5,
            1 => u.dim = 6,
            _ => {}
        }
        if !desc.is_null() {
            let f = rd(desc, 0);
            if f != 0 {
                u.fmt = f;
            }
            // D3D11_UAV_DIMENSION: 2 1D, 3 1D array, 4 2D, 5 2D array, 8 3D (mip, first W, W size)
            match rd(desc, 4) {
                2 => {
                    u.dim = 6;
                    u.mip = rd(desc, 8);
                }
                3 => {
                    u.dim = 7;
                    u.mip = rd(desc, 8);
                    u.layer = rd(desc, 12);
                    u.layers = rd(desc, 16);
                }
                4 => u.mip = rd(desc, 8),
                5 => {
                    u.dim = 2;
                    u.mip = rd(desc, 8);
                    u.layer = rd(desc, 12);
                    u.layers = rd(desc, 16);
                }
                8 => {
                    u.dim = 5;
                    u.mip = rd(desc, 8);
                }
                _ => {}
            }
        }
    } else if data_of::<Buf>(res, D3D11_BUFFER).is_some() {
        add_ref(res);
        u.buf = res as usize;
        if !desc.is_null() {
            u.fmt = rd(desc, 0);
            // D3D11_UAV_DIMENSION_BUFFER: FirstElement, NumElements, Flags.
            if rd(desc, 4) == 1 {
                (u.first, u.count) = (rd(desc, 8), rd(desc, 12));
            }
        }
    }
    *out = new_obj(t, D3D11_UNORDEREDACCESSVIEW, |_| u) as Pv;
    S_OK
}

/// `CreateDepthStencilView(resource, desc, out)`
pub unsafe extern "win64" fn create_dsv(t: Pv, res: Pv, desc: *const u8, out: *mut Pv) -> HRESULT {
    if res.is_null() {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let mut s = Dsv {
        _child: Child::new(t),
        tex: 0,
        fmt: 0,
        dim: 1,
        mip: 0,
        layer: 0,
        layers: 1,
    };
    if let Some(tx) = data_of::<Tex>(res, D3D11_TEXTURE2D) {
        add_ref(res);
        s.tex = res as usize;
        s.fmt = tx.desc.lock().unwrap_or_else(|e| e.into_inner()).format;
        if !desc.is_null() {
            let f = rd(desc, 0);
            if f != 0 {
                s.fmt = f;
            }
            match rd(desc, 4) {
                3 => s.mip = rd(desc, 12),
                4 => {
                    s.dim = 2;
                    s.mip = rd(desc, 12);
                    s.layer = rd(desc, 16);
                    s.layers = rd(desc, 20);
                }
                _ => {}
            }
        }
    }
    *out = new_obj(t, D3D11_DEPTHSTENCILVIEW, |_| s) as Pv;
    S_OK
}

pub unsafe extern "win64" fn create_sampler(t: Pv, desc: *const u8, out: *mut Pv) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let mut words = [0u32; 13];
    for (i, w) in words.iter_mut().enumerate() {
        *w = rd(desc, i * 4);
    }
    *out = new_obj(t, D3D11_SAMPLERSTATE, |child| SamplerS {
        _child: child,
        words,
    }) as Pv;
    S_OK
}

unsafe fn blend_key(desc: *const u8, rt_size: usize) -> BlendKey {
    let indep = rd(desc, 4) != 0;
    let mut key = BlendKey::default();
    for (i, rt) in key.rts.iter_mut().enumerate() {
        let o = 8 + if indep { i * rt_size } else { 0 };
        *rt = BlendRt {
            enable: rd(desc, o) != 0,
            src: rd(desc, o + 4),
            dst: rd(desc, o + 8),
            op: rd(desc, o + 12),
            src_a: rd(desc, o + 16),
            dst_a: rd(desc, o + 20),
            op_a: rd(desc, o + 24),
            mask: *desc.add(o + rt_size - 4),
        };
    }
    key
}

/// `D3D11_BLEND_DESC`: 8 bytes, then eight 32-byte target descriptions.
pub unsafe extern "win64" fn create_blend(t: Pv, desc: *const u8, out: *mut Pv) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let key = blend_key(desc, 32);
    *out = new_obj(t, D3D11_BLENDSTATE, |child| BlendS { _child: child, key }) as Pv;
    S_OK
}

/// `D3D11_BLEND_DESC1`: 8 bytes, then eight 40-byte target descriptions (logic ops).
pub unsafe extern "win64" fn create_blend1(t: Pv, desc: *const u8, out: *mut Pv) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let mut key = BlendKey::default();
    let indep = rd(desc, 4) != 0;
    for (i, rt) in key.rts.iter_mut().enumerate() {
        let o = 8 + (if indep { i } else { 0 }) * 40;
        *rt = BlendRt {
            enable: rd(desc, o) != 0,
            src: rd(desc, o + 8),
            dst: rd(desc, o + 12),
            op: rd(desc, o + 16),
            src_a: rd(desc, o + 20),
            dst_a: rd(desc, o + 24),
            op_a: rd(desc, o + 28),
            mask: *desc.add(o + 36),
        };
    }
    *out = new_obj(t, D3D11_BLENDSTATE, |child| BlendS { _child: child, key }) as Pv;
    S_OK
}

pub unsafe extern "win64" fn create_depth_stencil(t: Pv, desc: *const u8, out: *mut Pv) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let face = |o: usize| {
        [
            rd(desc, o),
            rd(desc, o + 4),
            rd(desc, o + 8),
            rd(desc, o + 12),
        ]
    };
    let key = DepthKey {
        enable: rd(desc, 0) != 0,
        write: rd(desc, 4) != 0,
        func: rd(desc, 8),
        stencil: rd(desc, 12) != 0,
        read_mask: *desc.add(16),
        write_mask: *desc.add(17),
        front: face(20),
        back: face(36),
    };
    *out = new_obj(t, D3D11_DEPTHSTENCILSTATE, |child| DepthS {
        _child: child,
        key,
    }) as Pv;
    S_OK
}

pub unsafe extern "win64" fn create_rasterizer(t: Pv, desc: *const u8, out: *mut Pv) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let key = RasterKey {
        fill: rd(desc, 0),
        cull: rd(desc, 4),
        ccw: rd(desc, 8) != 0,
        bias: rd(desc, 12) as i32,
        bias_clamp: rd(desc, 16),
        slope: rd(desc, 20),
        clip: rd(desc, 24) != 0,
    };
    let scissor = rd(desc, 28) != 0;
    *out = new_obj(t, D3D11_RASTERIZERSTATE, |child| RastS {
        _child: child,
        key,
        scissor,
    }) as Pv;
    S_OK
}

// ----------------------------------------------------------------------------- context state

pub struct State {
    vs: usize,
    ps: usize,
    /// Hull and domain shaders.
    hs: usize,
    ds_shader: usize,
    layout: usize,
    vb: [(usize, u32, u32); 16],
    ib: (usize, u32, u32),
    topo: u32,
    /// By stage: vertex, pixel, hull, domain.
    cb: [[usize; 14]; 4],
    srv: [[usize; 128]; 4],
    smp: [[usize; 16]; 4],
    pub dsv: usize,
    om_uav: [usize; 8],
    cs: usize,
    cs_cb: [usize; 14],
    cs_srv: [usize; 128],
    cs_smp: [usize; 16],
    cs_uav: [usize; 8],
    blend: usize,
    blend_factor: [f32; 4],
    ds: usize,
    stencil_ref: u32,
    rs: usize,
    viewport: Option<[f32; 6]>,
    scissor: Option<[i32; 4]>,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> State {
        State {
            vs: 0,
            ps: 0,
            hs: 0,
            ds_shader: 0,
            layout: 0,
            vb: [(0, 0, 0); 16],
            ib: (0, 0, 0),
            topo: 0,
            cb: [[0; 14]; 4],
            srv: [[0; 128]; 4],
            smp: [[0; 16]; 4],
            dsv: 0,
            om_uav: [0; 8],
            cs: 0,
            cs_cb: [0; 14],
            cs_srv: [0; 128],
            cs_smp: [0; 16],
            cs_uav: [0; 8],
            blend: 0,
            blend_factor: [1.0; 4],
            ds: 0,
            stencil_ref: 0,
            rs: 0,
            viewport: None,
            scissor: None,
        }
    }
    /// Releases every held reference and zeroes the slots, without reassigning `self`
    /// (reassigning would run `Drop`, which calls this again).
    unsafe fn release_all(&mut self) {
        let mut all: Vec<*mut usize> = vec![
            &mut self.vs,
            &mut self.ps,
            &mut self.hs,
            &mut self.ds_shader,
            &mut self.layout,
            &mut self.ib.0,
            &mut self.dsv,
            &mut self.blend,
            &mut self.ds,
            &mut self.rs,
            &mut self.cs,
        ];
        for s in self
            .cs_cb
            .iter_mut()
            .chain(self.cs_srv.iter_mut())
            .chain(self.cs_smp.iter_mut())
            .chain(self.cs_uav.iter_mut())
            .chain(self.om_uav.iter_mut())
        {
            all.push(s);
        }
        for s in self.vb.iter_mut() {
            all.push(&mut s.0);
        }
        for st in 0..4 {
            for s in self.cb[st].iter_mut() {
                all.push(s);
            }
            for s in self.srv[st].iter_mut() {
                all.push(s);
            }
            for s in self.smp[st].iter_mut() {
                all.push(s);
            }
        }
        for p in all {
            release_ref(*p);
            *p = 0;
        }
    }
    unsafe fn clear(&mut self) {
        self.release_all();
        *self = State::new();
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // SAFETY: releases the references the setters took.
        unsafe { self.release_all() };
    }
}

/// Replaces `*slot` by `p`, holding a reference on the new one.
unsafe fn put(slot: &mut usize, p: Pv) {
    if !p.is_null() {
        add_ref(p);
    }
    release_ref(*slot);
    *slot = p as usize;
}

unsafe fn st<'a>(t: Pv) -> Option<std::sync::MutexGuard<'a, State>> {
    Some(
        data_of::<Ctx>(t, D3D11_CONTEXT)?
            .st
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    )
}

pub unsafe fn clear_state(t: Pv) {
    if let Some(mut s) = st(t) {
        s.clear();
    }
}

/// A run of `n` object pointers from slot `start` into `dst`.
unsafe fn put_run(dst: &mut [usize], start: u32, n: u32, src: *const Pv) {
    if src.is_null() {
        return;
    }
    for i in 0..n as usize {
        if let Some(d) = dst.get_mut(start as usize + i) {
            put(d, *src.add(i));
        }
    }
}

macro_rules! setters {
    ( $( $name:ident => |$s:ident, $start:ident, $n:ident, $p:ident| $body:expr ; )* ) => { $(
        pub unsafe extern "win64" fn $name(t: Pv, $start: u32, $n: u32, $p: *const Pv) {
            if let Some(mut $s) = st(t) { $body }
        }
    )* };
}
setters! {
    cs_set_cb => |s, a, n, p| put_run(&mut s.cs_cb, a, n, p);
    cs_set_srv => |s, a, n, p| put_run(&mut s.cs_srv, a, n, p);
    cs_set_smp => |s, a, n, p| put_run(&mut s.cs_smp, a, n, p);
    vs_set_cb => |s, a, n, p| put_run(&mut s.cb[0], a, n, p);
    ps_set_cb => |s, a, n, p| put_run(&mut s.cb[1], a, n, p);
    vs_set_srv => |s, a, n, p| put_run(&mut s.srv[0], a, n, p);
    ps_set_srv => |s, a, n, p| put_run(&mut s.srv[1], a, n, p);
    vs_set_smp => |s, a, n, p| put_run(&mut s.smp[0], a, n, p);
    ps_set_smp => |s, a, n, p| put_run(&mut s.smp[1], a, n, p);
    hs_set_cb => |s, a, n, p| put_run(&mut s.cb[2], a, n, p);
    ds_set_cb => |s, a, n, p| put_run(&mut s.cb[3], a, n, p);
    hs_set_srv => |s, a, n, p| put_run(&mut s.srv[2], a, n, p);
    ds_set_srv => |s, a, n, p| put_run(&mut s.srv[3], a, n, p);
    hs_set_smp => |s, a, n, p| put_run(&mut s.smp[2], a, n, p);
    ds_set_smp => |s, a, n, p| put_run(&mut s.smp[3], a, n, p);
}

/// `HSSetConstantBuffers1` and `DSSetConstantBuffers1`.
pub unsafe extern "win64" fn hs_set_cb1(
    t: Pv,
    a: u32,
    n: u32,
    p: *const Pv,
    _f: *const u32,
    _c: *const u32,
) {
    hs_set_cb(t, a, n, p)
}
pub unsafe extern "win64" fn ds_set_cb1(
    t: Pv,
    a: u32,
    n: u32,
    p: *const Pv,
    _f: *const u32,
    _c: *const u32,
) {
    ds_set_cb(t, a, n, p)
}
pub unsafe extern "win64" fn hs_set_shader(t: Pv, sh: Pv, _i: *const Pv, _n: u32) {
    if let Some(mut s) = st(t) {
        put(&mut s.hs, sh);
    }
}
pub unsafe extern "win64" fn ds_set_shader(t: Pv, sh: Pv, _i: *const Pv, _n: u32) {
    if let Some(mut s) = st(t) {
        put(&mut s.ds_shader, sh);
    }
}

/// `VSSetConstantBuffers1(start, n, buffers, firstConstant, numConstants)`
pub unsafe extern "win64" fn vs_set_cb1(
    t: Pv,
    a: u32,
    n: u32,
    p: *const Pv,
    _f: *const u32,
    _c: *const u32,
) {
    vs_set_cb(t, a, n, p)
}
pub unsafe extern "win64" fn ps_set_cb1(
    t: Pv,
    a: u32,
    n: u32,
    p: *const Pv,
    _f: *const u32,
    _c: *const u32,
) {
    ps_set_cb(t, a, n, p)
}

pub unsafe extern "win64" fn cs_set_cb1(
    t: Pv,
    a: u32,
    n: u32,
    p: *const Pv,
    _f: *const u32,
    _c: *const u32,
) {
    cs_set_cb(t, a, n, p)
}
pub unsafe extern "win64" fn cs_set_shader(t: Pv, sh: Pv, _i: *const Pv, _n: u32) {
    if let Some(mut s) = st(t) {
        put(&mut s.cs, sh);
    }
}
/// `CSSetUnorderedAccessViews(start, n, views, initialCounts)`
pub unsafe extern "win64" fn cs_set_uavs(t: Pv, a: u32, n: u32, p: *const Pv, counts: *const u32) {
    if let Some(mut s) = st(t) {
        put_run(&mut s.cs_uav, a, n, p);
    }
    set_counts(p, n, counts);
}

pub unsafe extern "win64" fn vs_set_shader(t: Pv, sh: Pv, _i: *const Pv, _n: u32) {
    if let Some(mut s) = st(t) {
        put(&mut s.vs, sh);
    }
}
pub unsafe extern "win64" fn ps_set_shader(t: Pv, sh: Pv, _i: *const Pv, _n: u32) {
    if let Some(mut s) = st(t) {
        put(&mut s.ps, sh);
    }
}
pub unsafe extern "win64" fn ia_set_layout(t: Pv, l: Pv) {
    if let Some(mut s) = st(t) {
        put(&mut s.layout, l);
    }
}
pub unsafe extern "win64" fn ia_set_topology(t: Pv, topo: u32) {
    if let Some(mut s) = st(t) {
        s.topo = topo;
    }
}
/// `IASetVertexBuffers(start, n, buffers, strides, offsets)`
pub unsafe extern "win64" fn ia_set_vb(
    t: Pv,
    a: u32,
    n: u32,
    b: *const Pv,
    strides: *const u32,
    offs: *const u32,
) {
    let Some(mut s) = st(t) else { return };
    for i in 0..n as usize {
        let Some(slot) = s.vb.get_mut(a as usize + i) else {
            break;
        };
        if b.is_null() {
            put(&mut slot.0, std::ptr::null_mut());
        } else {
            put(&mut slot.0, *b.add(i));
        }
        slot.1 = if strides.is_null() {
            0
        } else {
            *strides.add(i)
        };
        slot.2 = if offs.is_null() { 0 } else { *offs.add(i) };
    }
}
pub unsafe extern "win64" fn ia_set_ib(t: Pv, b: Pv, fmt: u32, off: u32) {
    if let Some(mut s) = st(t) {
        put(&mut s.ib.0, b);
        s.ib.1 = fmt;
        s.ib.2 = off;
    }
}
/// `OMSetBlendState(state, blendFactor[4], sampleMask)`
pub unsafe extern "win64" fn om_set_blend(t: Pv, b: Pv, factor: *const f32, _mask: u32) {
    if let Some(mut s) = st(t) {
        put(&mut s.blend, b);
        s.blend_factor = if factor.is_null() {
            [1.0; 4]
        } else {
            *(factor as *const [f32; 4])
        };
    }
}
pub unsafe extern "win64" fn om_set_depth(t: Pv, d: Pv, r: u32) {
    if let Some(mut s) = st(t) {
        put(&mut s.ds, d);
        s.stencil_ref = r;
    }
}
pub unsafe extern "win64" fn rs_set_state(t: Pv, r: Pv) {
    if let Some(mut s) = st(t) {
        put(&mut s.rs, r);
    }
}
/// `RSSetViewports(n, D3D11_VIEWPORT *)`: x, y, w, h, min depth, max depth (floats).
pub unsafe extern "win64" fn rs_set_viewports(t: Pv, n: u32, v: *const f32) {
    if let Some(mut s) = st(t) {
        s.viewport = if n == 0 || v.is_null() {
            None
        } else {
            Some(*(v as *const [f32; 6]))
        };
    }
}
/// `RSSetScissorRects(n, D3D11_RECT *)`: left, top, right, bottom.
pub unsafe extern "win64" fn rs_set_scissors(t: Pv, n: u32, r: *const i32) {
    if let Some(mut s) = st(t) {
        s.scissor = if n == 0 || r.is_null() {
            None
        } else {
            Some(*(r as *const [i32; 4]))
        };
    }
}
/// `OMSetRenderTargetsAndUnorderedAccessViews`'s UAV half.
pub unsafe fn set_om_uavs(t: Pv, start: u32, n: u32, p: *const Pv) {
    if n == u32::MAX {
        return;
    }
    if let Some(mut s) = st(t) {
        put_run(&mut s.om_uav, start, n, p);
    }
}

/// Recorded by `OMSetRenderTargets`.
pub unsafe fn set_dsv(t: Pv, dsv: Pv) {
    if let Some(mut s) = st(t) {
        put(&mut s.dsv, dsv);
    }
}

// ----------------------------------------------------------------------------- texture glue

fn tex_id(t: &Tex) -> usize {
    t as *const Tex as usize
}

/// The title's texture as the renderer sees it.
pub fn tex_src(t: &Tex, px: &[u8]) -> TexSrc {
    let d = *t.desc.lock().unwrap_or_else(|e| e.into_inner());
    TexSrc {
        id: tex_id(t),
        ver: t.ver.load(Ordering::Acquire),
        w: d.width,
        h: d.height,
        depth: d.depth.max(1),
        dim: if d.dim == 0 { 2 } else { d.dim },
        mips: d.mips,
        layers: d.array.max(1),
        format: d.format,
        bind: d.bind,
        misc: d.misc,
        data: px.as_ptr(),
        len: px.len(),
        subs: t.layouts(&d),
    }
}

/// Brings the host copy of `t` up to date with what the GPU drew (before any host access).
pub fn sync_texture(t: &Tex, site: &str) {
    let id = tex_id(t);
    let dirty = dr::existing(|r| r.has_gpu_content(id)).unwrap_or(false);
    if !dirty {
        return;
    }
    let mut px = t.pixels.lock().unwrap_or_else(|e| e.into_inner());
    let src = tex_src(t, &px);
    dr::existing(|r| r.sync_to_host(&src, &mut px[..], site));
}

/// Copies texture `src` into `dst` on the GPU (see `DxRender::copy_texture`); false when the
/// host copies must do it (the source has no device image, or no GPU is open).
pub fn copy_texture_gpu(
    dst: &Tex,
    src: &Tex,
    region: Option<(u32, u32, [u32; 3], [u32; 6])>,
) -> bool {
    if std::ptr::eq(dst, src) {
        return false;
    }
    let sp = src.pixels.lock().unwrap_or_else(|e| e.into_inner());
    let dp = dst.pixels.lock().unwrap_or_else(|e| e.into_inner());
    let (s, d) = (tex_src(src, &sp), tex_src(dst, &dp));
    // D3D11_CPU_ACCESS_READ: the title will map it; the GPU starts on it now.
    let read = dst.desc.lock().unwrap_or_else(|e| e.into_inner()).cpu & 0x2_0000 != 0;
    dr::existing(|r| {
        let ok = r.copy_texture(&s, &d, region);
        if ok && read {
            r.flush();
        }
        ok
    })
    .unwrap_or(false)
}

/// The textures the last draws rendered into, most recent last (for `NATIV64_DUMP_FRAMES`).
static LAST_TARGETS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Writes the recently drawn targets next to the presented frame (`target_NNNNN_K.png`, K = 0 for
/// the most recent), so a pass that does not end in the swap chain can still be looked at.
pub fn dump_last_target(dir: &std::path::Path, frame: u64) {
    let ids = LAST_TARGETS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for (k, p) in ids.iter().rev().enumerate() {
        // SAFETY: `forget_texture` removes the pointer before a texture goes away.
        let t = unsafe { &*(*p as *const Tex) };
        sync_texture(t, "frame dump");
        let d = *t.desc.lock().unwrap_or_else(|e| e.into_inner());
        let px = t.pixels.lock().unwrap_or_else(|e| e.into_inner());
        if px.is_empty() {
            continue;
        }
        let rgba = to_rgba8(d.format, &px);
        let _ = std::fs::create_dir_all(dir);
        let _ = crate::backend::vk::write_png(
            &dir.join(format!("target_{frame:05}_{k}.png")),
            d.width,
            d.height,
            &rgba,
        );
    }
}

pub fn forget_texture(t: &Tex) {
    let id = tex_id(t);
    LAST_TARGETS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|&x| x != id);
    dr::existing(|r| r.forget_texture(id));
}

fn view_of(
    tex: usize,
    fmt: u32,
    dim: u32,
    mip: u32,
    mips: u32,
    layer: u32,
    layers: u32,
) -> Option<View> {
    // SAFETY: `tex` is a texture object the state holds a reference on.
    let t = unsafe { data_of::<Tex>(tex as Pv, D3D11_TEXTURE2D)? };
    let px = t.pixels.lock().unwrap_or_else(|e| e.into_inner());
    Some(View {
        tex: tex_src(t, &px),
        fmt,
        dim,
        mip,
        mips,
        layer,
        layers,
    })
}

fn buf_id(b: &Buf) -> usize {
    b as *const Buf as usize
}

/// Brings the host copy of `b` up to date with what shaders wrote into it (before any host access).
pub fn sync_buffer(b: &Buf, site: &str) {
    let id = buf_id(b);
    if !dr::existing(|r| r.buffer_dirty(id)).unwrap_or(false) {
        return;
    }
    let mut d = b.data.lock().unwrap_or_else(|e| e.into_inner());
    let ver = b.ver.load(Ordering::Acquire);
    dr::existing(|r| r.buffer_to_host(id, ver, &mut d[..], site));
}

/// Copies bytes of buffer `src` into `dst` on the GPU when shaders wrote `src` (see
/// `DxRender::copy_buffer`); false when the host copies must do it.
pub fn copy_buffer_gpu(dst: &Buf, src: &Buf, src_off: u64, dst_off: u64, len: u64) -> bool {
    if std::ptr::eq(dst, src) {
        return false;
    }
    let sd = src.data.lock().unwrap_or_else(|e| e.into_inner());
    let dd = dst.data.lock().unwrap_or_else(|e| e.into_inner());
    let bs = |b: &Buf, d: &[u8]| BufSrc {
        id: buf_id(b),
        ver: b.ver.load(Ordering::Acquire),
        data: d.as_ptr(),
        len: d.len(),
        fmt: 0,
        view: (0, 0),
        stable: false,
    };
    let (s, d) = (bs(src, &sd), bs(dst, &dd));
    // D3D11_CPU_ACCESS_READ: the title will map it; the GPU starts on it now.
    let read = dst.desc[3] & 0x2_0000 != 0;
    dr::existing(|r| {
        let ok = r.copy_buffer(&s, &d, src_off, dst_off, len);
        if ok && read {
            r.flush();
        }
        ok
    })
    .unwrap_or(false)
}

/// The GPU batch that holds every command issued so far (None: nothing was issued).
pub fn work_point() -> Option<u64> {
    dr::existing(|r| r.work_point()).flatten()
}

/// Whether the GPU finished batch `n`; `submit`: send it if it is still being recorded.
pub fn work_done(n: u64, submit: bool) -> bool {
    dr::existing(|r| r.point_done(n, submit)).unwrap_or(true)
}

/// Whether a `Map` of `t` can read it now (no GPU copy into it still running).
pub fn texture_ready(t: &Tex) -> bool {
    let id = tex_id(t);
    dr::existing(|r| r.texture_ready(id)).unwrap_or(true)
}

/// Whether a `Map` of `b` can read it now (no GPU write to it still running).
pub fn buffer_ready(b: &Buf) -> bool {
    let id = buf_id(b);
    dr::existing(|r| r.buffer_ready(id)).unwrap_or(true)
}

pub fn forget_buffer(b: &Buf) {
    let id = buf_id(b);
    dr::existing(|r| r.forget_buffer(id));
}

fn buf_src(p: usize) -> Option<BufSrc> {
    // SAFETY: a buffer object the state holds a reference on.
    let b = unsafe { data_of::<Buf>(p as Pv, D3D11_BUFFER)? };
    let d = b.data.lock().unwrap_or_else(|e| e.into_inner());
    // DEFAULT (0) or IMMUTABLE (1), not a constant (4), stream-output (0x10) or
    // unordered-access (0x80) buffer.
    let stable = b.desc[1] <= 1 && b.desc[2] & (0x4 | 0x10 | 0x80) == 0;
    Some(BufSrc {
        id: buf_id(b),
        ver: b.ver.load(Ordering::Acquire),
        data: d.as_ptr(),
        len: d.len(),
        fmt: 0,
        view: (0, 0),
        stable,
    })
}

/// A buffer seen through a view of format `fmt` (typed buffers; 0 for raw and structured ones)
/// over elements `first..first + count` (count 0: all of it). Elements are texels of `fmt`,
/// else structures of the buffer's stride, else (raw views) 4 bytes.
fn view_buf(p: usize, fmt: u32, first: u32, count: u32) -> Bind {
    buf_src(p).map_or(Bind::None, |mut s| {
        s.fmt = fmt;
        if count != 0 {
            // SAFETY: as in `buf_src`.
            let stride = unsafe { data_of::<Buf>(p as Pv, D3D11_BUFFER) }.map_or(0, |b| b.desc[5]);
            let elem = if fmt != 0 {
                crate::backend::vk::dxrender::texel_bytes(fmt)
            } else if stride != 0 {
                stride as u64
            } else {
                4
            };
            s.view = (first as u64 * elem, count as u64 * elem);
        }
        Bind::Buf(s)
    })
}

/// Clears a render target view on the GPU (false when there is no GPU to do it).
pub unsafe fn clear_rtv(view: Pv, color: [f32; 4]) -> bool {
    let Some(v) = data_of::<Rtv>(view, D3D11_RTV) else {
        return false;
    };
    let Some(gpu) = show::gpu() else {
        return false;
    };
    let fmt = if v.format != 0 {
        v.format
    } else {
        match data_of::<Tex>(v.tex as Pv, D3D11_TEXTURE2D) {
            Some(t) => t.desc.lock().unwrap_or_else(|e| e.into_inner()).format,
            None => return false,
        }
    };
    let Some(view) = view_of(
        v.tex,
        fmt,
        if v.layers > 1 { 2 } else { 1 },
        v.mip,
        1,
        v.layer,
        v.layers,
    ) else {
        return false;
    };
    dr::with(Some(gpu), |r| r.clear_color(&view, color)).is_some()
}

/// `ClearDepthStencilView(dsv, flags, depth, stencil)`
pub unsafe extern "win64" fn c_clear_dsv(_t: Pv, view: Pv, flags: u32, depth: f32, stencil: u8) {
    let Some(v) = data_of::<Dsv>(view, D3D11_DEPTHSTENCILVIEW) else {
        return;
    };
    let Some(gpu) = show::gpu() else { return };
    let Some(vw) = view_of(v.tex, v.fmt, v.dim, v.mip, 1, v.layer, v.layers) else {
        return;
    };
    dr::with(Some(gpu), |r| r.clear_depth(&vw, flags, depth, stencil));
}

/// `GenerateMips(srv)`: the view's mips after its first are filled from it on the GPU.
pub unsafe extern "win64" fn c_generate_mips(_t: Pv, view: Pv) {
    let Some(v) = data_of::<Srv>(view, D3D11_SHADERRESOURCEVIEW) else {
        return;
    };
    let Some(gpu) = show::gpu() else { return };
    if v.tex == 0 {
        return;
    }
    let Some(vw) = view_of(v.tex, v.fmt, v.dim, v.mip, v.mips, v.layer, v.layers) else {
        return;
    };
    if dr::with(Some(gpu), |r| r.generate_mips(&vw)) != Some(true) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            eprintln!(
                "nativ64-gpu: D3D11 GenerateMips on a texture without a colour image: skipped"
            )
        });
    }
}

// ----------------------------------------------------------------------------- draws

/// Whether `NATIV64_D3D11_LOG` is set (read once: draws ask for every call).
pub(super) fn d3d11_log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_D3D11_LOG").is_some())
}

fn log_draw(what: &str) {
    if !d3d11_log() {
        return;
    }
    // One line per distinct (shaders, target) pair, then only the first of each.
    static SEEN: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    let key: String = what.split(" call ").next().unwrap_or(what).into();
    let all = std::env::var("NATIV64_D3D11_LOG").is_ok_and(|v| v == "all");
    let new = all
        || SEEN
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key);
    if new {
        eprintln!("nativ64-gpu: D3D11 draw {what}");
    }
}

fn warn_once(msg: String) {
    static SEEN: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    if seen
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(msg.clone())
    {
        eprintln!("nativ64-gpu: D3D11 draw dropped: {msg}");
    }
}

/// The shaders, viewport and first pixel texture bound now (for the `OMSetRenderTargets` log).
pub unsafe fn state_summary(t: Pv) -> String {
    let Some(ctx) = data_of::<Ctx>(t, D3D11_CONTEXT) else {
        return String::new();
    };
    let s = ctx.st.lock().unwrap_or_else(|e| e.into_inner());
    let h = |p: usize, k| data_of::<Shader>(p as Pv, k).map_or(0, |x| x.hash);
    format!(
        "vs {:016x} ps {:016x} vp {:?} srv0 {:#x}",
        h(s.vs, D3D11_VERTEXSHADER),
        h(s.ps, D3D11_PIXELSHADER),
        s.viewport,
        s.srv[1][0]
    )
}

unsafe fn issue(t: Pv, call: Call) {
    let Some(ctx) = data_of::<Ctx>(t, D3D11_CONTEXT) else {
        return;
    };
    let Some(gpu) = show::gpu() else { return };
    let s = ctx.st.lock().unwrap_or_else(|e| e.into_inner());
    let rtvs = *ctx.rtvs.lock().unwrap_or_else(|e| e.into_inner());
    // For messages only: built when one is printed.
    let target = || {
        let t = data_of::<Rtv>(rtvs[0] as Pv, D3D11_RTV)
            .and_then(|v| view_of(v.tex, 0, 1, 0, 1, 0, 1))
            .map_or(String::from("none"), |v| {
                format!(
                    "{}x{} fmt {} bind {:#x}",
                    v.tex.w, v.tex.h, v.tex.format, v.tex.bind
                )
            });
        format!(
            "{t} rtvs {:?}",
            rtvs.iter()
                .map(|&r| data_of::<Rtv>(r as Pv, D3D11_RTV).map_or(0, |v| v.tex))
                .collect::<Vec<_>>()
        )
    };
    let Some(vs) = data_of::<Shader>(s.vs as Pv, D3D11_VERTEXSHADER) else {
        return warn_once("no vertex shader".into());
    };
    let Some(vspv) = vs.spv.as_deref() else {
        return warn_once(format!(
            "vertex shader {:016x} not translated (target {})",
            vs.hash,
            target()
        ));
    };
    let ps = data_of::<Shader>(s.ps as Pv, D3D11_PIXELSHADER);
    let pspv = match ps {
        Some(p) => match p.spv.as_deref() {
            Some(x) => Some(x),
            None => {
                return warn_once(format!(
                    "pixel shader {:016x} not translated (target {})",
                    p.hash,
                    target()
                ))
            }
        },
        None => None,
    };
    // Hull and domain shaders go together with a patch-list topology.
    let patch = (33..=64).contains(&s.topo);
    let (hs, ds_sh) = if patch {
        (
            data_of::<Shader>(s.hs as Pv, D3D11_HULLSHADER),
            data_of::<Shader>(s.ds_shader as Pv, D3D11_DOMAINSHADER),
        )
    } else {
        (None, None)
    };
    if patch && (hs.is_none() || ds_sh.is_none()) {
        return warn_once(format!(
            "patch list topology {} without a hull and a domain shader (target {})",
            s.topo,
            target()
        ));
    }
    let (hspv, dspv) = match (hs, ds_sh) {
        (Some(h), Some(d)) => match (h.spv.as_deref(), d.spv.as_deref()) {
            (Some(a), Some(b)) => (Some(a), Some(b)),
            _ => {
                return warn_once(format!(
                    "hull {:016x} or domain shader {:016x} not translated (target {})",
                    h.hash,
                    d.hash,
                    target()
                ))
            }
        },
        _ => (None, None),
    };
    // Attachments.
    let mut views: Vec<Option<View>> = Vec::new();
    let mut colors: Vec<i32> = Vec::new();
    for &r in rtvs.iter() {
        let Some(v) = data_of::<Rtv>(r as Pv, D3D11_RTV) else {
            views.push(None);
            colors.push(0);
            continue;
        };
        let fmt = if v.format != 0 {
            v.format
        } else {
            match data_of::<Tex>(v.tex as Pv, D3D11_TEXTURE2D) {
                Some(t) => t.desc.lock().unwrap_or_else(|e| e.into_inner()).format,
                None => 0,
            }
        };
        let view = view_of(
            v.tex,
            fmt,
            if v.layers > 1 { 2 } else { 1 },
            v.mip,
            1,
            v.layer,
            v.layers,
        );
        colors
            .push(crate::backend::vk::dxrender::vk_format(fmt).map_or(0, ash::vk::Format::as_raw));
        views.push(view);
    }
    while views.last().is_some_and(|v| v.is_none()) {
        views.pop();
        colors.pop();
    }
    let mut dsv = None;
    let mut depth_fmt = 0;
    if let Some(d) = data_of::<Dsv>(s.dsv as Pv, D3D11_DEPTHSTENCILVIEW) {
        dsv = view_of(d.tex, d.fmt, d.dim, d.mip, 1, d.layer, d.layers);
        if let Some(v) = &dsv {
            depth_fmt = dr::with(Some(gpu), |r| r.depth_vk_format(v.tex.format)).unwrap_or(0);
        }
    }
    let rt_dims = views
        .iter()
        .flatten()
        .next()
        .map(|v| ((v.tex.w >> v.mip).max(1), (v.tex.h >> v.mip).max(1)))
        .or_else(|| {
            dsv.as_ref()
                .map(|v| ((v.tex.w >> v.mip).max(1), (v.tex.h >> v.mip).max(1)))
        });
    let vp_dims = s
        .viewport
        .map(|v| (v[2].max(1.0) as u32, v[3].max(1.0) as u32));
    let Some((rw, rh)) = rt_dims.or(vp_dims) else {
        return warn_once("no render target bound".into());
    };
    // Vertex input.
    let layout = data_of::<Layout>(s.layout as Pv, D3D11_INPUTLAYOUT);
    let mut attrs = Vec::new();
    for (name, index, reg, sv) in &vs.inputs {
        if *sv != 0 {
            continue;
        }
        let Some(l) = layout else { continue };
        if let Some(e) = l
            .elems
            .iter()
            .find(|e| e.index == *index && e.name.eq_ignore_ascii_case(name))
        {
            attrs.push(VAttr {
                loc: *reg,
                fmt: e.fmt,
                offset: e.offset,
                slot: e.slot,
                instance: e.instance,
            });
        } else {
            warn_once(format!(
                "vertex input {name}{index} not in the input layout"
            ));
        }
    }
    let mut strides: Vec<(u32, u32)> = Vec::new();
    let mut vbs = Vec::new();
    for a in &attrs {
        if strides.iter().any(|x| x.0 == a.slot) {
            continue;
        }
        let (b, stride, off) = s.vb[a.slot as usize];
        let Some(src) = buf_src(b).filter(|x| x.len > 0) else {
            return warn_once(format!("vertex buffer slot {} empty", a.slot));
        };
        strides.push((a.slot, stride));
        vbs.push((a.slot, src, off));
    }
    let ib = match &call {
        Call::Indexed { .. } | Call::IndexedIndirect { .. } => {
            let Some(src) = buf_src(s.ib.0).filter(|x| x.len > 0) else {
                return warn_once("no index buffer".into());
            };
            Some((src, s.ib.2, s.ib.1 == 42))
        }
        _ => None,
    };
    // Resources by Vulkan binding.
    let mut uses: Vec<(u32, u32, u32, bool)> = vspv.uses.clone();
    if let Some(p) = pspv {
        uses.extend(p.uses.iter().copied());
    }
    for p in [hspv, dspv].into_iter().flatten() {
        uses.extend(p.uses.iter().copied());
    }
    if let Some(u) = uses.iter().find(|u| u.0 > 3) {
        return warn_once(format!(
            "shaders {:016x}/{:016x} use set {} binding {} (not a D3D11 resource set)",
            vs.hash,
            ps.map_or(0, |p| p.hash),
            u.0,
            u.1
        ));
    }
    uses.sort_unstable();
    uses.dedup_by_key(|u| (u.0, u.1));
    let (mut cbs, mut srvs, mut smps, mut uavs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for &(set, b, _, _) in &uses {
        match set {
            0 => {
                // vertex 0..14, pixel 14..28, hull 28..42, domain 42..56
                let (stage, slot) = if b < 14 {
                    (0, b)
                } else {
                    (((b / 14) as usize).min(3), b % 14)
                };
                cbs.push((b, buf_src(s.cb[stage][slot as usize])));
            }
            1 => {
                let (stage, slot) = (((b / 128) as usize).min(3), b % 128);
                let bind = match data_of::<Srv>(
                    s.srv[stage][slot as usize] as Pv,
                    D3D11_SHADERRESOURCEVIEW,
                ) {
                    Some(v) if v.tex != 0 => {
                        view_of(v.tex, v.fmt, v.dim, v.mip, v.mips, v.layer, v.layers)
                            .map_or(Bind::None, Bind::Tex)
                    }
                    Some(v) if v.buf != 0 => view_buf(v.buf, v.fmt, v.first, v.count),
                    _ => Bind::None,
                };
                srvs.push((b, bind));
            }
            3 => {
                let slot = (if b >= 64 { b - 64 } else { b } as usize).min(7);
                let bind = match data_of::<Uav>(s.om_uav[slot] as Pv, D3D11_UNORDEREDACCESSVIEW) {
                    Some(u) if u.tex != 0 && b < 64 => {
                        view_of(u.tex, u.fmt, u.dim, u.mip, 1, u.layer, u.layers)
                            .map_or(Bind::None, Bind::Tex)
                    }
                    Some(u) if u.buf != 0 && b < 64 => view_buf(u.buf, u.fmt, u.first, u.count),
                    Some(u) if b >= 64 => u.counter_bind(),
                    _ => Bind::None,
                };
                uavs.push((b, bind));
            }
            2 => {
                let (stage, slot) = (((b / 16) as usize).min(3), b % 16);
                let w = data_of::<SamplerS>(s.smp[stage][slot as usize] as Pv, D3D11_SAMPLERSTATE)
                    .map(|x| x.words);
                smps.push((b, w));
            }
            _ => {}
        }
    }
    let rast = data_of::<RastS>(s.rs as Pv, D3D11_RASTERIZERSTATE);
    let raster = rast.map(|r| r.key.clone()).unwrap_or(RasterKey {
        fill: 3,
        cull: 3,
        ccw: false,
        bias: 0,
        bias_clamp: 0,
        slope: 0,
        clip: true,
    });
    let blend = data_of::<BlendS>(s.blend as Pv, D3D11_BLENDSTATE)
        .map(|b| b.key.clone())
        .unwrap_or_else(|| BlendKey {
            rts: [BlendRt {
                mask: 15,
                ..Default::default()
            }; 8],
        });
    let depth = data_of::<DepthS>(s.ds as Pv, D3D11_DEPTHSTENCILSTATE)
        .map(|d| d.key.clone())
        .unwrap_or(DepthKey {
            enable: true,
            write: true,
            func: 2,
            stencil: false,
            read_mask: 0xff,
            write_mask: 0xff,
            front: [1, 1, 1, 8],
            back: [1, 1, 1, 8],
        });
    let depth = if dsv.is_none() {
        DepthKey {
            enable: false,
            write: false,
            stencil: false,
            ..depth
        }
    } else {
        depth
    };
    let scissor = rast.filter(|r| r.scissor).and_then(|_| s.scissor);
    let key = PipeKey {
        vs: vs.hash,
        ps: ps.map_or(0, |p| p.hash),
        hs: hs.map_or(0, |p| p.hash),
        ds: ds_sh.map_or(0, |p| p.hash),
        attrs,
        strides,
        topo: s.topo,
        raster,
        blend,
        depth,
        colors,
        depth_fmt,
    };
    let vp = s
        .viewport
        .unwrap_or([0.0, 0.0, rw as f32, rh as f32, 0.0, 1.0]);
    if d3d11_log() {
        log_draw(&format!(
        "vs {:016x} ps {:016x} topo {} target {} (view {rw}x{rh}) fmt {:?} depth {} call {} vp {:?} sc {:?} vbs {:?} cbs {:?} srvs {:?} blend0 {:?} ds {:?} raster {:?} uavs {:?}",
        key.vs,
        key.ps,
        key.topo,
        target(),
        key.colors,
        key.depth_fmt,
        match &call {
            Call::Draw { vertices, instances, .. } => format!("draw {vertices}x{instances}"),
            Call::Indexed { indices, instances, .. } => format!("indexed {indices}x{instances}"),
            Call::Indirect { offset, .. } => format!("indirect at {offset}"),
            Call::IndexedIndirect { offset, .. } => format!("indexed indirect at {offset}"),
        },
        vp,
        scissor,
        vbs.iter().map(|v| (v.0, v.1.len)).collect::<Vec<_>>(),
        cbs.iter().map(|c| (c.0, c.1.map(|x| x.len))).collect::<Vec<_>>(),
        srvs.iter().map(|c| (c.0, match &c.1 { Bind::Tex(v) => Some((v.tex.w, v.tex.h, v.tex.format)), _ => None })).collect::<Vec<_>>(),
        key.blend.rts[0],
        key.depth,
        key.raster,
        uavs.iter().map(|u| (u.0, match &u.1 { Bind::Tex(v) => Some((v.tex.id, v.tex.w, v.tex.h, v.tex.format)), _ => None })).collect::<Vec<_>>()
    ));
    }
    if d3d11_log() {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if N.fetch_add(1, Ordering::Relaxed) < 6 {
            let hex = |p: *const u8, n: usize| -> String {
                (0..n)
                    .map(|i| format!("{:02x}", unsafe { *p.add(i) }))
                    .collect()
            };
            for c in cbs.iter().flat_map(|c| c.1) {
                eprintln!(
                    "nativ64-gpu: D3D11   cbuffer {:#x}: {}",
                    c.id,
                    hex(c.data, c.len.min(48))
                );
            }
            for v in &vbs {
                eprintln!(
                    "nativ64-gpu: D3D11   vb slot {}: {}",
                    v.0,
                    hex(v.1.data, v.1.len.min(48))
                );
            }
            if let Some(i) = &ib {
                eprintln!(
                    "nativ64-gpu: D3D11   ib: {}",
                    hex(i.0.data, i.0.len.min(24))
                );
            }
            for (b, v) in &srvs {
                if let Bind::Tex(v) = v {
                    let n = v.tex.len;
                    let mid = if n > 64 { n / 2 } else { 0 };
                    eprintln!(
                        "nativ64-gpu: D3D11   srv {b}: {}x{} fmt {} len {} head {} mid {}",
                        v.tex.w,
                        v.tex.h,
                        v.tex.format,
                        n,
                        hex(v.tex.data, n.min(16)),
                        if n > 0 {
                            hex(
                                unsafe { v.tex.data.add(mid) },
                                n.saturating_sub(mid).min(16),
                            )
                        } else {
                            String::new()
                        }
                    );
                }
            }
        }
    }
    let d = Draw {
        key,
        vs: vspv,
        ps: pspv,
        hs: hspv,
        ds: dspv,
        vbs,
        ib,
        cbs,
        srvs,
        smps,
        uavs,
        rtvs: views,
        dsv,
        viewport: vp,
        scissor,
        blend_factor: s.blend_factor,
        stencil_ref: s.stencil_ref,
        call,
    };
    drop(s);
    let first = d.rtvs.iter().flatten().next().map(|v| v.tex.id);
    if dr::with(Some(gpu), |r| r.draw(&d)) == Some(true) {
        if let Some(id) = first {
            let mut l = LAST_TARGETS.lock().unwrap_or_else(|e| e.into_inner());
            l.retain(|&x| x != id);
            l.push(id);
            if l.len() > 6 {
                l.remove(0);
            }
        }
    }
}

pub unsafe extern "win64" fn c_draw(t: Pv, n: u32, first: u32) {
    issue(
        t,
        Call::Draw {
            vertices: n,
            instances: 1,
            first_vertex: first,
            first_instance: 0,
        },
    )
}
pub unsafe extern "win64" fn c_draw_indexed(t: Pv, n: u32, first: u32, base: i32) {
    issue(
        t,
        Call::Indexed {
            indices: n,
            instances: 1,
            first_index: first,
            base_vertex: base,
            first_instance: 0,
        },
    )
}
pub unsafe extern "win64" fn c_draw_instanced(
    t: Pv,
    n: u32,
    inst: u32,
    first: u32,
    first_inst: u32,
) {
    issue(
        t,
        Call::Draw {
            vertices: n,
            instances: inst,
            first_vertex: first,
            first_instance: first_inst,
        },
    )
}
pub unsafe extern "win64" fn c_draw_indexed_instanced(
    t: Pv,
    n: u32,
    inst: u32,
    first: u32,
    base: i32,
    first_inst: u32,
) {
    issue(
        t,
        Call::Indexed {
            indices: n,
            instances: inst,
            first_index: first,
            base_vertex: base,
            first_instance: first_inst,
        },
    )
}

/// `DrawIndexedInstancedIndirect(args, offset)`
pub unsafe extern "win64" fn c_draw_indexed_indirect(t: Pv, args: Pv, offset: u32) {
    if let Some(a) = buf_src(args as usize) {
        issue(t, Call::IndexedIndirect { args: a, offset });
    }
}
/// `DrawInstancedIndirect(args, offset)`
pub unsafe extern "win64" fn c_draw_indirect(t: Pv, args: Pv, offset: u32) {
    if let Some(a) = buf_src(args as usize) {
        issue(t, Call::Indirect { args: a, offset });
    }
}
/// `DispatchIndirect(args, offset)`
pub unsafe extern "win64" fn c_dispatch_indirect(t: Pv, args: Pv, offset: u32) {
    if let Some(a) = buf_src(args as usize) {
        dispatch(t, [0; 3], Some((a, offset)));
    }
}

pub unsafe extern "win64" fn c_dispatch(t: Pv, x: u32, y: u32, z: u32) {
    dispatch(t, [x, y, z], None);
}

unsafe fn dispatch(t: Pv, groups: [u32; 3], indirect: Option<(BufSrc, u32)>) {
    let [x, y, z] = groups;
    let Some(ctx) = data_of::<Ctx>(t, D3D11_CONTEXT) else {
        return;
    };
    let Some(gpu) = show::gpu() else { return };
    let s = ctx.st.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cs) = data_of::<Shader>(s.cs as Pv, D3D11_COMPUTESHADER) else {
        return warn_once("no compute shader".into());
    };
    let Some(spv) = cs.spv.as_deref() else {
        return warn_once(format!("compute shader {:016x} not translated", cs.hash));
    };
    let (mut cbs, mut srvs, mut smps, mut uavs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for &(set, b, _, _) in &spv.uses {
        match set {
            0 => cbs.push((b, buf_src(s.cs_cb[(b as usize).min(13)]))),
            1 => {
                let bind = match data_of::<Srv>(
                    s.cs_srv[(b as usize).min(127)] as Pv,
                    D3D11_SHADERRESOURCEVIEW,
                ) {
                    Some(v) if v.tex != 0 => {
                        view_of(v.tex, v.fmt, v.dim, v.mip, v.mips, v.layer, v.layers)
                            .map_or(Bind::None, Bind::Tex)
                    }
                    Some(v) if v.buf != 0 => view_buf(v.buf, v.fmt, v.first, v.count),
                    _ => Bind::None,
                };
                srvs.push((b, bind));
            }
            2 => {
                let w =
                    data_of::<SamplerS>(s.cs_smp[(b as usize).min(15)] as Pv, D3D11_SAMPLERSTATE)
                        .map(|x| x.words);
                smps.push((b, w));
            }
            _ => {
                let slot = (if b >= 64 { b - 64 } else { b } as usize).min(7);
                let bind = match data_of::<Uav>(s.cs_uav[slot] as Pv, D3D11_UNORDEREDACCESSVIEW) {
                    Some(u) if u.tex != 0 && b < 64 => {
                        view_of(u.tex, u.fmt, u.dim, u.mip, 1, u.layer, u.layers)
                            .map_or(Bind::None, Bind::Tex)
                    }
                    Some(u) if u.buf != 0 && b < 64 => view_buf(u.buf, u.fmt, u.first, u.count),
                    Some(u) if b >= 64 => u.counter_bind(),
                    _ => Bind::None,
                };
                uavs.push((b, bind));
            }
        }
    }
    log_draw(&format!(
        "compute {:016x} groups {x}x{y}x{z} uses {:?} uavs {:?} srvs {:?}",
        cs.hash,
        spv.uses,
        uavs.iter()
            .map(|u: &(u32, Bind)| match &u.1 {
                Bind::Tex(v) => (u.0, v.tex.id, v.tex.w, v.tex.h, v.tex.format, v.dim),
                _ => (u.0, 0, 0, 0, 0, 0),
            })
            .collect::<Vec<_>>(),
        srvs.iter()
            .map(|u: &(u32, Bind)| match &u.1 {
                Bind::Tex(v) => (u.0, v.tex.id, v.tex.w, v.tex.h, v.tex.format, v.dim),
                _ => (u.0, 0, 0, 0, 0, 0),
            })
            .collect::<Vec<_>>()
    ));
    drop(s);
    let d = Dispatch {
        cs: spv,
        cbs,
        srvs,
        smps,
        uavs,
        groups,
        indirect,
    };
    dr::with(Some(gpu), |r| r.dispatch(&d));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_and_drop_terminate_and_release_once() {
        static T: Table = Table::new();
        let vt = T.get(|| vtable_n(DXGI_ADAPTER, 8, &[]));
        let o = Obj::new(DXGI_ADAPTER, vt, &[], 0u32);
        let p = o as Pv;
        // SAFETY: `p` is a live object; the state owns the one reference taken by `put`.
        unsafe {
            let mut s = State::new();
            put(&mut s.vs, p);
            put(&mut s.cb[1][3], p);
            assert_eq!((*o).hdr.ref_count(), 3);
            s.clear();
            assert_eq!((*o).hdr.ref_count(), 1);
            assert_eq!(s.vs, 0);
            put(&mut s.ps, p);
            assert_eq!((*o).hdr.ref_count(), 2);
            drop(s);
            assert_eq!((*o).hdr.ref_count(), 1);
            assert_eq!(release(p), 0);
        }
    }
}
