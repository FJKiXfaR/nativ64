//! `d3d11.dll`: the device and its immediate context.
//!
//! Real here: render-target textures (host memory), render-target views, `OMSetRenderTargets`,
//! `ClearRenderTargetView`, and presenting a swapchain's back buffer (see `dxgi`). Every other
//! resource, view, state and shader is a placeholder object that answers every interface and
//! does nothing; every other method logs once and returns `E_NOTIMPL` (see `com`), so the log
//! says which method a title needs next. Shaders (DXBC) are not translated yet.
//!
//! The device and its immediate context hold each other: they live as long as the process.

use super::com::*;
use super::names::*;
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

pub type Pv = *mut c_void;

const fn g(a: u32, b: u16, c: u16, d: [u8; 8]) -> Guid {
    Guid::new(a, b, c, d)
}

pub const IID_DEVICE: Guid = g(
    0xdb6f6ddb,
    0xac77,
    0x4e88,
    [0x82, 0x53, 0x81, 0x9d, 0xf9, 0xbb, 0xf1, 0x40],
);

/// `ID3D11Device` .. `ID3D11Device5`.
static DEVICE_IIDS: [Guid; 6] = [
    IID_DEVICE,
    g(
        0xa04bfb29,
        0x08ef,
        0x43d6,
        [0xa4, 0x9c, 0xa9, 0xbd, 0xbd, 0xcb, 0xe6, 0x86],
    ),
    g(
        0x9d06dffa,
        0xd1e5,
        0x4d07,
        [0x83, 0xa8, 0x1b, 0xb1, 0x23, 0xf2, 0xf8, 0x41],
    ),
    g(
        0xa05c8c37,
        0xd2c6,
        0x4732,
        [0xb3, 0xa0, 0x9c, 0xe0, 0xb0, 0xdc, 0x9a, 0xe6],
    ),
    g(
        0x8992ab71,
        0x02e6,
        0x4b8d,
        [0xba, 0x48, 0xb0, 0x56, 0xdc, 0xda, 0x42, 0xc4],
    ),
    g(
        0x8ffde202,
        0xa0e7,
        0x45df,
        [0x9e, 0x01, 0xe8, 0x37, 0x80, 0x1b, 0x5e, 0xa0],
    ),
];
const IID_CHILD: Guid = g(
    0x1841e5c8,
    0x16b0,
    0x489b,
    [0xbc, 0xc8, 0x44, 0xcf, 0xb0, 0xd5, 0xde, 0xae],
);
/// `ID3D11DeviceChild`, then `ID3D11DeviceContext` .. `ID3D11DeviceContext4`.
static CONTEXT_IIDS: [Guid; 6] = [
    IID_CHILD,
    g(
        0xc0bfa96c,
        0xe089,
        0x44fb,
        [0x8e, 0xaf, 0x26, 0xf8, 0x79, 0x61, 0x90, 0xda],
    ),
    g(
        0xbb2c6faa,
        0xb5fb,
        0x4082,
        [0x8e, 0x6b, 0x38, 0x8b, 0x8c, 0xfa, 0x90, 0xe1],
    ),
    g(
        0x420d5b32,
        0xb90c,
        0x4da4,
        [0xbe, 0xf0, 0x35, 0x9f, 0x6a, 0x24, 0xa8, 0x3a],
    ),
    g(
        0xb4e3c01d,
        0xe79e,
        0x4637,
        [0x91, 0xb2, 0x51, 0x0e, 0x9f, 0x4c, 0x9b, 0x8f],
    ),
    g(
        0x917600da,
        0xf58c,
        0x4c33,
        [0x98, 0xd8, 0x3e, 0x15, 0xb3, 0x90, 0xfa, 0x24],
    ),
];
/// `ID3D11DeviceChild`, `ID3D11Resource`, `ID3D11Texture2D`, `ID3D11Texture2D1`.
static TEXTURE_IIDS: [Guid; 4] = [
    IID_CHILD,
    g(
        0xdc8e63f3,
        0xd12b,
        0x4952,
        [0xb4, 0x7b, 0x5e, 0x45, 0x02, 0x6a, 0x86, 0x2d],
    ),
    g(
        0x6f15aaf2,
        0xd208,
        0x4e89,
        [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
    ),
    g(
        0x51218251,
        0x1e33,
        0x4617,
        [0x9c, 0xcb, 0x4d, 0x3a, 0x43, 0x67, 0xe7, 0xbb],
    ),
];
/// `ID3D11DeviceChild`, `ID3D11Resource`, `ID3D11Texture1D`.
static TEXTURE1D_IIDS: [Guid; 3] = [
    IID_CHILD,
    TEXTURE_IIDS[1],
    g(
        0xf8fb5c27,
        0xc6b3,
        0x4f75,
        [0xa4, 0xc8, 0x43, 0x9a, 0xf2, 0xef, 0x56, 0x4c],
    ),
];
/// `ID3D11DeviceChild`, `ID3D11Resource`, `ID3D11Texture3D`, `ID3D11Texture3D1`.
static TEXTURE3D_IIDS: [Guid; 4] = [
    IID_CHILD,
    TEXTURE_IIDS[1],
    g(
        0x037e866e,
        0xf56d,
        0x4357,
        [0xa8, 0xaf, 0x9d, 0xab, 0xbe, 0x6e, 0x25, 0x0e],
    ),
    g(
        0x0c711683,
        0x2853,
        0x4846,
        [0x9b, 0xb0, 0xf3, 0xe6, 0x06, 0x39, 0xe4, 0x6a],
    ),
];
/// `ID3D11DeviceChild`, `ID3D11View`, `ID3D11RenderTargetView`, `ID3D11RenderTargetView1`.
static RTV_IIDS: [Guid; 4] = [
    IID_CHILD,
    g(
        0x839d1216,
        0xbb2e,
        0x412b,
        [0xb7, 0xf4, 0xa9, 0xdb, 0xeb, 0xe0, 0x8e, 0xd1],
    ),
    g(
        0xdfdba067,
        0x0b8d,
        0x4865,
        [0x87, 0x5b, 0xd7, 0xb4, 0x51, 0x6c, 0xc1, 0x64],
    ),
    g(
        0xffbe2e23,
        0xf011,
        0x418a,
        [0xac, 0x56, 0x5c, 0xee, 0xd7, 0xc5, 0xb9, 0x4b],
    ),
];

// ----------------------------------------------------------------------------- objects

/// The start of the data of every device child: a reference to the device.
#[repr(C)]
pub struct Child {
    dev: usize,
}
impl Child {
    /// A new child of `dev` (a reference is added).
    pub unsafe fn new(dev: Pv) -> Child {
        add_ref(dev);
        Child { dev: dev as usize }
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        // SAFETY: the reference `new` took.
        unsafe { release(self.dev as Pv) };
    }
}

pub struct Dev {
    level: u32,
    flags: u32,
    ctx: AtomicUsize,
}

#[repr(C)]
pub struct Ctx {
    child: Child,
    pub(super) rtvs: Mutex<[usize; 8]>,
    pub(super) st: Mutex<super::render::State>,
}
impl Drop for Ctx {
    fn drop(&mut self) {
        for p in self
            .rtvs
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            // SAFETY: the references `OMSetRenderTargets` took.
            unsafe { release_nonnull(*p) };
        }
    }
}

unsafe fn release_nonnull(p: usize) {
    if p != 0 {
        release(p as Pv);
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct TexDesc {
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture (0 or 1 otherwise).
    pub depth: u32,
    /// Resource dimension: 1, 2 or 3 (0 reads as 2).
    pub dim: u32,
    pub mips: u32,
    pub array: u32,
    pub format: u32,
    pub samples: u32,
    pub usage: u32,
    pub bind: u32,
    pub cpu: u32,
    pub misc: u32,
}

#[repr(C)]
pub struct Tex {
    child: Child,
    pub(super) desc: Mutex<TexDesc>,
    /// Every subresource's bytes (render targets, mappable and initialised textures have any).
    pub(super) pixels: Mutex<Vec<u8>>,
    /// Bumped whenever the host bytes change (the GPU copy is stale when it lags).
    pub(super) ver: AtomicU64,
    /// `sub_layouts` of the description it was computed for (every draw asks for it).
    layouts: Mutex<Option<(TexDesc, Layouts)>>,
}

/// Offset, row pitch and row count of each subresource (`sub_layouts`).
pub(super) type Layouts = std::sync::Arc<[(usize, u32, u32)]>;
impl Tex {
    /// The subresource layouts of `d` (this texture's description), computed once.
    pub(super) fn layouts(&self, d: &TexDesc) -> Layouts {
        let mut c = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        match &*c {
            Some((k, l)) if k == d => l.clone(),
            _ => {
                let l: Layouts = sub_layouts(d).into();
                *c = Some((*d, l.clone()));
                l
            }
        }
    }
}
impl Drop for Tex {
    fn drop(&mut self) {
        super::render::forget_texture(self);
    }
}

#[repr(C)]
pub struct Buf {
    child: Child,
    /// ByteWidth, Usage, BindFlags, CPUAccessFlags, MiscFlags, StructureByteStride.
    pub(super) desc: [u32; 6],
    pub(super) data: Mutex<Vec<u8>>,
    pub(super) ver: AtomicU64,
}
impl Drop for Buf {
    fn drop(&mut self) {
        super::render::forget_buffer(self);
    }
}

#[repr(C)]
pub struct Rtv {
    child: Child,
    pub(super) tex: usize,
    pub(super) format: u32,
    pub(super) mip: u32,
    pub(super) layer: u32,
    pub(super) layers: u32,
}
impl Drop for Rtv {
    fn drop(&mut self) {
        // SAFETY: the reference `create_rtv` took.
        unsafe { release_nonnull(self.tex) };
    }
}

// ----------------------------------------------------------------------------- pixels

/// A content version never handed out before, process-wide. Caches key buffer copies by
/// (address, version); a released resource's address can come back for a new one, so a
/// per-resource count restarting at 1 would let the new one hit the old one's entries.
pub(super) fn next_ver() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Marks a resource's host bytes as changed (a fresh, never-reused version).
pub(super) fn bump_ver(v: &AtomicU64) {
    v.store(next_ver(), Ordering::Release);
}

pub(super) fn bytes_per_pixel(format: u32) -> usize {
    match format {
        1..=4 => 16,
        5..=8 => 12,
        9..=22 => 8,
        48..=52 | 53..=58 | 85 | 86 => 2,
        61..=65 => 1,
        _ => 4,
    }
}

fn f16_to_f32(h: u16) -> f32 {
    let s = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = ((h >> 10) & 0x1f) as i32;
    let m = (h & 0x3ff) as f32;
    match e {
        0 => s * m * 2f32.powi(-24),
        31 => {
            if m == 0.0 {
                s * f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => s * (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    }
}

fn f32_to_f16(v: f32) -> u16 {
    let b = v.to_bits();
    let s = ((b >> 16) & 0x8000) as u16;
    let e = ((b >> 23) & 0xff) as i32 - 127 + 15;
    let m = b & 0x7f_ffff;
    if v.is_nan() {
        return s | 0x7e00;
    }
    if e >= 31 {
        return s | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return s;
        }
        let m = (m | 0x80_0000) >> (1 - e);
        return s | ((m + 0x1000) >> 13) as u16;
    }
    s | ((e as u16) << 10) | ((m + 0x1000) >> 13) as u16
}

fn srgb_encode(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn unorm8(c: f32) -> u8 {
    (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// The bytes of one pixel of `format` holding `c` (R, G, B, A), when the format is one we know.
fn clear_pixel(format: u32, c: [f32; 4]) -> Option<Vec<u8>> {
    let enc = |v: f32, srgb: bool| unorm8(if srgb { srgb_encode(v) } else { v });
    Some(match format {
        28..=29 => {
            let s = format == 29;
            vec![enc(c[0], s), enc(c[1], s), enc(c[2], s), unorm8(c[3])]
        }
        87 | 88 | 91 | 93 => {
            let s = format >= 91;
            vec![enc(c[2], s), enc(c[1], s), enc(c[0], s), unorm8(c[3])]
        }
        24 => {
            let q = |v: f32, max: f32| (v.clamp(0.0, 1.0) * max + 0.5) as u32;
            let p = q(c[0], 1023.0)
                | q(c[1], 1023.0) << 10
                | q(c[2], 1023.0) << 20
                | q(c[3], 3.0) << 30;
            p.to_le_bytes().to_vec()
        }
        10 => c
            .iter()
            .flat_map(|&v| f32_to_f16(v).to_le_bytes())
            .collect(),
        _ => return None,
    })
}

/// `src` (`format`, tightly packed) as R, G, B, A bytes with alpha forced opaque.
pub(super) fn to_rgba8(format: u32, src: &[u8]) -> Vec<u8> {
    let n = src.len() / bytes_per_pixel(format).max(1);
    let mut out = vec![0u8; n * 4];
    for i in 0..n {
        let o = &mut out[i * 4..i * 4 + 4];
        match format {
            27..=29 => o.copy_from_slice(&src[i * 4..i * 4 + 4]),
            87 | 88 | 91 | 93 => {
                o.copy_from_slice(&[src[i * 4 + 2], src[i * 4 + 1], src[i * 4], 255])
            }
            23 | 24 => {
                let p = u32::from_le_bytes(src[i * 4..i * 4 + 4].try_into().unwrap());
                o.copy_from_slice(&[
                    (((p & 0x3ff) * 255 + 511) / 1023) as u8,
                    ((((p >> 10) & 0x3ff) * 255 + 511) / 1023) as u8,
                    ((((p >> 20) & 0x3ff) * 255 + 511) / 1023) as u8,
                    255,
                ]);
            }
            9 | 10 => {
                let h = |k: usize| {
                    let b = &src[i * 8 + k * 2..i * 8 + k * 2 + 2];
                    unorm8(srgb_encode(f16_to_f32(u16::from_le_bytes([b[0], b[1]]))))
                };
                o.copy_from_slice(&[h(0), h(1), h(2), 255]);
            }
            _ => {}
        }
        o[3] = 255;
    }
    out
}

// ----------------------------------------------------------------------------- textures

const MAX_PIXELS: usize = 256 << 20;

/// Texels per block edge and bytes per block (or per texel for an uncompressed format).
fn block_info(format: u32) -> (u32, usize) {
    match format {
        70..=72 | 79..=81 => (4, 8),
        73..=78 | 82..=84 | 94..=99 => (4, 16),
        f => (1, bytes_per_pixel(f)),
    }
}

/// The mip count of a texture (a 0 in the description means the full chain).
pub(super) fn mip_count(d: &TexDesc) -> u32 {
    if d.mips == 0 {
        32 - d.width.max(d.height).max(d.depth).max(1).leading_zeros()
    } else {
        d.mips
    }
}

/// Depth slices of mip `m` (1 unless the texture is 3D).
pub(super) fn slices(d: &TexDesc, m: u32) -> u32 {
    if d.dim == 3 {
        (d.depth >> m).max(1)
    } else {
        1
    }
}

/// Offset, row pitch and row count of each subresource (mip within array slice), in memory order.
/// A 3D subresource holds its depth slices one after the other: its rows are the rows of every
/// slice (`slices` gives how many).
pub(super) fn sub_layouts(d: &TexDesc) -> Vec<(usize, u32, u32)> {
    let mips = mip_count(d);
    let (bw, bytes) = block_info(d.format);
    let mut out = Vec::new();
    let mut off = 0usize;
    let layers = if d.dim == 3 { 1 } else { d.array.max(1) };
    for _ in 0..layers {
        for m in 0..mips {
            let w = (d.width >> m).max(1).div_ceil(bw) as usize;
            let h = (d.height >> m).max(1).div_ceil(bw) as usize * slices(d, m) as usize;
            let pitch = w.saturating_mul(bytes);
            // `checked_size` refuses at creation what does not fit; saturate the rest
            let narrow = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
            out.push((off, narrow(pitch), narrow(h)));
            off = off.saturating_add(pitch.saturating_mul(h));
        }
    }
    out
}

/// Whether `d`'s extents fit the Direct3D 11 limits (`D3D11_REQ_TEXTURE*_DIMENSION`):
/// 1D/2D edges up to 16384 and arrays up to 2048 slices, 3D edges up to 2048.
fn within_limits(d: &TexDesc) -> bool {
    const EDGE: u32 = 16384;
    const ARRAY: u32 = 2048;
    const EDGE_3D: u32 = 2048;
    match d.dim {
        3 => d.width <= EDGE_3D && d.height <= EDGE_3D && d.depth <= EDGE_3D,
        _ => d.width <= EDGE && d.height <= EDGE && d.array <= ARRAY,
    }
}

/// The bytes `d` takes, or `None` when an extent is over the Direct3D 11 limits, its mip count
/// exceeds the full chain or a row pitch or the total overflows (descriptions Windows refuses
/// with `E_INVALIDARG`).
fn checked_size(d: &TexDesc) -> Option<usize> {
    if !within_limits(d) {
        return None;
    }
    let full = 32 - d.width.max(d.height).max(d.depth).max(1).leading_zeros();
    if mip_count(d) > full {
        return None;
    }
    let (bw, bytes) = block_info(d.format);
    let layers = if d.dim == 3 { 1 } else { d.array.max(1) };
    let mut size = 0usize;
    for m in 0..mip_count(d) {
        let w = (d.width >> m).max(1).div_ceil(bw);
        let h = (d.height >> m).max(1).div_ceil(bw) as usize * slices(d, m) as usize;
        let pitch = u32::try_from(w as u64 * bytes as u64).ok()?;
        size = size.checked_add((pitch as usize).checked_mul(h)?)?;
    }
    size.checked_mul(layers as usize)
}

fn total_size(d: &TexDesc) -> usize {
    sub_layouts(d)
        .last()
        .map_or(0, |&(o, p, r)| o + p as usize * r as usize)
}

fn new_pixels(d: &TexDesc, keep: bool) -> Vec<u8> {
    let len = total_size(d);
    if keep && len <= MAX_PIXELS {
        vec![0u8; len]
    } else {
        Vec::new()
    }
}

static TEXTURE_VT: Table = Table::new();

fn texture_vt() -> &'static [usize] {
    TEXTURE_VT.get(|| {
        let mut o = child_methods();
        o.extend_from_slice(&[
            ("GetType", t_get_type as *const () as usize),
            ("SetEvictionPriority", t_set_prio as *const () as usize),
            ("GetEvictionPriority", t_get_prio as *const () as usize),
            ("GetDesc", t_get_desc as *const () as usize),
        ]);
        vtable(D3D11_TEXTURE2D, &o)
    })
}

/// Every texture is a `D3D11_TEXTURE2D` object here (one storage, one vtable); the description's
/// `dim` picks the interfaces it answers and what `GetType`/`GetDesc` report.
unsafe fn make_texture(dev: Pv, d: TexDesc, render: bool) -> *mut Obj<Tex> {
    let iids: &'static [Guid] = match d.dim {
        1 => &TEXTURE1D_IIDS,
        3 => &TEXTURE3D_IIDS,
        _ => &TEXTURE_IIDS,
    };
    Obj::new(
        D3D11_TEXTURE2D,
        texture_vt(),
        iids,
        Tex {
            child: Child::new(dev),
            pixels: Mutex::new(new_pixels(&d, render)),
            desc: Mutex::new(d),
            ver: AtomicU64::new(next_ver()),
            layouts: Mutex::new(None),
        },
    )
}

/// The back buffer of a swapchain of `dev`.
pub unsafe fn new_backbuffer(
    dev: Pv,
    width: u32,
    height: u32,
    format: u32,
    _usage: u32,
) -> Option<Pv> {
    let d = TexDesc {
        width,
        height,
        depth: 1,
        dim: 2,
        mips: 1,
        array: 1,
        format,
        samples: 1,
        usage: 0,
        bind: 0xa8, // render target, also readable and writable by shaders
        cpu: 0,
        misc: 0,
    };
    let tex = make_texture(dev, d, true);
    if super::render::d3d11_log() {
        eprintln!(
            "nativ64-gpu: D3D11 back buffer texture {:#x} {width}x{height} fmt {format}",
            tex as usize
        );
    }
    Some(tex as Pv)
}

/// The back buffer as R, G, B, A bytes.
pub unsafe fn backbuffer_rgba(tex: Pv) -> Option<(u32, u32, Vec<u8>)> {
    let t = data_of::<Tex>(tex, D3D11_TEXTURE2D)?;
    super::render::sync_texture(t, "back buffer");
    if super::render::d3d11_log() {
        eprintln!(
            "nativ64-gpu: D3D11 back buffer {:#x} synced, version {}",
            t as *const Tex as usize,
            t.ver.load(Ordering::Relaxed)
        );
    }
    let d = *t.desc.lock().ok()?;
    let px = t.pixels.lock().ok()?;
    if px.is_empty() {
        return None;
    }
    Some((d.width, d.height, to_rgba8(d.format, &px)))
}

/// The back buffer's device image when the GPU holds its picture (`w`, `h`, image, its Vulkan
/// format), for a present without a trip through host memory; None for pictures only the host
/// has.
pub unsafe fn backbuffer_image(tex: Pv) -> Option<(u32, u32, ash::vk::Image, ash::vk::Format)> {
    let t = data_of::<Tex>(tex, D3D11_TEXTURE2D)?;
    let px = t.pixels.lock().ok()?;
    if px.is_empty() {
        return None;
    }
    let src = super::render::tex_src(t, &px);
    let (image, format) = crate::backend::vk::dxrender::existing(|r| r.present_source(&src))??;
    Some((src.w, src.h, image, format))
}

pub unsafe fn resize_backbuffer(tex: Pv, w: u32, h: u32, format: u32) -> bool {
    let Some(t) = data_of::<Tex>(tex, D3D11_TEXTURE2D) else {
        return false;
    };
    let mut d = t.desc.lock().unwrap_or_else(|e| e.into_inner());
    d.width = w;
    d.height = h;
    d.format = format;
    *t.pixels.lock().unwrap_or_else(|e| e.into_inner()) = new_pixels(&d, true);
    true
}

unsafe extern "win64" fn t_get_type(t: Pv, out: *mut u32) {
    if out.is_null() {
        return;
    }
    let dim = data_of::<Tex>(t, D3D11_TEXTURE2D)
        .map_or(2, |x| x.desc.lock().unwrap_or_else(|e| e.into_inner()).dim);
    // D3D11_RESOURCE_DIMENSION_TEXTURE1D / 2D / 3D
    *out = match dim {
        1 => 2,
        3 => 4,
        _ => 3,
    };
}
unsafe extern "win64" fn t_set_prio(_t: Pv, _p: u32) {}
unsafe extern "win64" fn t_get_prio(_t: Pv) -> u32 {
    0x7800_0000 // DXGI_RESOURCE_PRIORITY_NORMAL
}
unsafe extern "win64" fn t_get_desc(t: Pv, out: *mut u8) {
    let Some(tex) = data_of::<Tex>(t, D3D11_TEXTURE2D) else {
        return;
    };
    if out.is_null() {
        return;
    }
    let d = *tex.desc.lock().unwrap_or_else(|e| e.into_inner());
    let f: &[u32] = match d.dim {
        // D3D11_TEXTURE1D_DESC, D3D11_TEXTURE3D_DESC
        1 => &[
            d.width, d.mips, d.array, d.format, d.usage, d.bind, d.cpu, d.misc,
        ],
        3 => &[
            d.width, d.height, d.depth, d.mips, d.format, d.usage, d.bind, d.cpu, d.misc,
        ],
        _ => &[
            d.width, d.height, d.mips, d.array, d.format, d.samples, 0, d.usage, d.bind, d.cpu,
            d.misc,
        ],
    };
    for (i, v) in f.iter().enumerate() {
        (out.add(i * 4) as *mut u32).write_unaligned(*v);
    }
}

// ----------------------------------------------------------------------------- children

unsafe extern "win64" fn get_device(t: Pv, out: *mut Pv) {
    if out.is_null() {
        return;
    }
    // Every child's data starts with a `Child`.
    let c = &(*(t as *mut Obj<Child>)).data;
    add_ref(c.dev as Pv);
    *out = c.dev as Pv;
}
unsafe extern "win64" fn get_private(
    _t: Pv,
    _g: *const Guid,
    n: *mut u32,
    _d: *mut c_void,
) -> HRESULT {
    if !n.is_null() {
        *n = 0;
    }
    DXGI_ERROR_NOT_FOUND
}
unsafe extern "win64" fn set_private(t: Pv, g: *const Guid, n: u32, d: *const c_void) -> HRESULT {
    // `NATIV64_D3D11_LOG=names`: the debug names the title gives its objects (WKPDID_D3DDebugObjectName).
    if !d.is_null()
        && n > 0
        && n < 256
        && std::env::var("NATIV64_D3D11_LOG").is_ok_and(|v| v == "names" || v == "all")
    {
        let b = std::slice::from_raw_parts(d as *const u8, n as usize);
        if b.iter().all(|c| (0x20..0x7f).contains(c)) {
            eprintln!(
                "nativ64-gpu: D3D11 name {:#x}: {}",
                t as usize,
                String::from_utf8_lossy(b)
            );
        }
    }
    let _ = g;
    S_OK
}
unsafe extern "win64" fn set_private_if(_t: Pv, _g: *const Guid, _o: Pv) -> HRESULT {
    S_OK
}

pub(super) fn child_methods() -> Vec<(&'static str, usize)> {
    vec![
        ("GetDevice", get_device as *const () as usize),
        ("GetPrivateData", get_private as *const () as usize),
        ("SetPrivateData", set_private as *const () as usize),
        (
            "SetPrivateDataInterface",
            set_private_if as *const () as usize,
        ),
    ]
}

/// Placeholders: answer every interface, do nothing. Tables are longer than the names list so
/// a method of the real interface beyond it still lands on a thunk.
pub(super) fn dummy_vt(kind: usize) -> &'static [usize] {
    static TABLES: Mutex<Vec<(usize, &'static [usize])>> = Mutex::new(Vec::new());
    let mut t = TABLES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, v)) = t.iter().find(|(k, _)| *k == kind) {
        return v;
    }
    let v = vtable_n(kind, 16, &child_methods());
    t.push((kind, v));
    v
}

fn note_once(what: &'static str) {
    static SEEN: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
    if SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashSet::new)
        .insert(what)
    {
        eprintln!("nativ64: D3D11 {what}: placeholder object (not implemented yet)");
    }
}

unsafe fn dummy(dev: Pv, kind: usize, what: &'static str, out: *mut Pv) -> HRESULT {
    note_once(what);
    if out.is_null() {
        return S_FALSE; // a validation-only call
    }
    let o = Obj::new(kind, dummy_vt(kind), &[], Child::new(dev));
    (*o).hdr.answer_any();
    *out = o as Pv;
    S_OK
}

#[allow(non_snake_case)]
macro_rules! dummies {
    ( $( $name:ident ( $($a:ident),* ) => $kind:ident ; )* ) => { $(
        #[allow(clippy::too_many_arguments, non_snake_case)]
        unsafe extern "win64" fn $name(t: Pv, $($a: usize,)* out: *mut Pv) -> HRESULT {
            $( let _ = $a; )*
            dummy(t, $kind, stringify!($name), out)
        }
    )* };
}

dummies! {
    CreateClassLinkage() => D3D11_CLASSLINKAGE;
    CreatePredicate(d) => D3D11_PREDICATE;
    CreateCounter(d) => D3D11_COUNTER;
}

/// `Create*Shader(bytecode, length, class linkage, out)`: like the other placeholders, but the
/// bytecode goes to `NATIV64_DXBC_DUMP` first (docs/dxgi-d3d11.md).
macro_rules! shader_creators {
    ( $( $name:ident => $kind:ident ; )* ) => { $(
        #[allow(non_snake_case)]
        unsafe extern "win64" fn $name(t: Pv, b: *const u8, l: usize, _c: usize, out: *mut Pv) -> HRESULT {
            if !b.is_null() && l != 0 {
                crate::dxbc::dump::dump(std::slice::from_raw_parts(b, l));
            }
            dummy(t, $kind, stringify!($name), out)
        }
    )* };
}

shader_creators! {
    CreateGeometryShader => D3D11_GEOMETRYSHADER;
}

// ----------------------------------------------------------------------------- device

static DEVICE_VT: Table = Table::new();

fn device_vt() -> &'static [usize] {
    DEVICE_VT.get(|| {
        let o = [
            ("CreateBuffer", d_create_buffer as *const () as usize),
            ("CreateTexture1D", d_create_texture1d as *const () as usize),
            ("CreateTexture2D", d_create_texture2d as *const () as usize),
            ("CreateTexture3D", d_create_texture3d as *const () as usize),
            (
                "CreateShaderResourceView",
                super::render::create_srv as *const () as usize,
            ),
            (
                "CreateUnorderedAccessView",
                super::render::create_uav as *const () as usize,
            ),
            ("CreateRenderTargetView", d_create_rtv as *const () as usize),
            (
                "CreateDepthStencilView",
                super::render::create_dsv as *const () as usize,
            ),
            (
                "CreateInputLayout",
                super::render::create_input_layout as *const () as usize,
            ),
            (
                "CreateVertexShader",
                super::render::create_vertex_shader as *const () as usize,
            ),
            (
                "CreateGeometryShader",
                CreateGeometryShader as *const () as usize,
            ),
            (
                "CreatePixelShader",
                super::render::create_pixel_shader as *const () as usize,
            ),
            (
                "CreateHullShader",
                super::render::create_hull_shader as *const () as usize,
            ),
            (
                "CreateDomainShader",
                super::render::create_domain_shader as *const () as usize,
            ),
            (
                "CreateComputeShader",
                super::render::create_compute_shader as *const () as usize,
            ),
            (
                "CreateClassLinkage",
                CreateClassLinkage as *const () as usize,
            ),
            (
                "CreateBlendState",
                super::render::create_blend as *const () as usize,
            ),
            (
                "CreateDepthStencilState",
                super::render::create_depth_stencil as *const () as usize,
            ),
            (
                "CreateRasterizerState",
                super::render::create_rasterizer as *const () as usize,
            ),
            (
                "CreateSamplerState",
                super::render::create_sampler as *const () as usize,
            ),
            ("CreateQuery", d_create_query as *const () as usize),
            ("CreatePredicate", CreatePredicate as *const () as usize),
            ("CreateCounter", CreateCounter as *const () as usize),
            ("CheckFormatSupport", d_check_format as *const () as usize),
            (
                "CheckMultisampleQualityLevels",
                d_check_msaa as *const () as usize,
            ),
            ("CheckFeatureSupport", d_check_feature as *const () as usize),
            ("GetPrivateData", get_private as *const () as usize),
            ("SetPrivateData", set_private as *const () as usize),
            (
                "SetPrivateDataInterface",
                set_private_if as *const () as usize,
            ),
            ("GetFeatureLevel", d_feature_level as *const () as usize),
            ("GetCreationFlags", d_flags as *const () as usize),
            ("GetDeviceRemovedReason", d_removed as *const () as usize),
            ("GetImmediateContext", d_immediate as *const () as usize),
            ("SetExceptionMode", d_set_exc as *const () as usize),
            ("GetExceptionMode", d_get_exc as *const () as usize),
            ("GetImmediateContext1", d_immediate as *const () as usize),
            (
                "CreateBlendState1",
                super::render::create_blend1 as *const () as usize,
            ),
            (
                "CreateRasterizerState1",
                super::render::create_rasterizer as *const () as usize,
            ),
            ("GetImmediateContext2", d_immediate as *const () as usize),
            ("CreateTexture2D1", d_create_texture2d as *const () as usize),
            ("CreateTexture3D1", d_create_texture3d as *const () as usize),
            (
                "CreateRasterizerState2",
                super::render::create_rasterizer as *const () as usize,
            ),
            (
                "CreateShaderResourceView1",
                super::render::create_srv as *const () as usize,
            ),
            (
                "CreateUnorderedAccessView1",
                super::render::create_uav as *const () as usize,
            ),
            (
                "CreateRenderTargetView1",
                d_create_rtv as *const () as usize,
            ),
            ("CreateQuery1", d_create_query as *const () as usize),
            ("GetImmediateContext3", d_immediate as *const () as usize),
            ("CreateFence", d_create_fence as *const () as usize),
        ];
        vtable(D3D11_DEVICE, &o)
    })
}

use super::render as R;

static CONTEXT_VT: Table = Table::new();

fn context_vt() -> &'static [usize] {
    CONTEXT_VT.get(|| {
        let o = [
            ("GetDevice", get_device as *const () as usize),
            ("GetPrivateData", get_private as *const () as usize),
            ("SetPrivateData", set_private as *const () as usize),
            (
                "SetPrivateDataInterface",
                set_private_if as *const () as usize,
            ),
            ("OMSetRenderTargets", c_set_rtvs as *const () as usize),
            ("OMGetRenderTargets", c_get_rtvs as *const () as usize),
            ("ClearRenderTargetView", c_clear_rtv as *const () as usize),
            ("Map", c_map as *const () as usize),
            ("Unmap", c_unmap as *const () as usize),
            ("UpdateSubresource", c_update as *const () as usize),
            ("CopyResource", c_copy_resource as *const () as usize),
            ("CopySubresourceRegion", c_copy_region as *const () as usize),
            ("Signal", c_signal as *const () as usize),
            ("Wait", c_wait as *const () as usize),
            ("ClearState", c_clear_state as *const () as usize),
            ("Flush", c_flush as *const () as usize),
            ("GetType", c_get_type as *const () as usize),
            ("GetContextFlags", c_flags as *const () as usize),
            ("VSSetConstantBuffers", R::vs_set_cb as *const () as usize),
            ("PSSetConstantBuffers", R::ps_set_cb as *const () as usize),
            ("VSSetConstantBuffers1", R::vs_set_cb1 as *const () as usize),
            ("PSSetConstantBuffers1", R::ps_set_cb1 as *const () as usize),
            ("VSSetShaderResources", R::vs_set_srv as *const () as usize),
            ("PSSetShaderResources", R::ps_set_srv as *const () as usize),
            ("VSSetSamplers", R::vs_set_smp as *const () as usize),
            ("PSSetSamplers", R::ps_set_smp as *const () as usize),
            ("HSSetConstantBuffers", R::hs_set_cb as *const () as usize),
            ("DSSetConstantBuffers", R::ds_set_cb as *const () as usize),
            ("HSSetConstantBuffers1", R::hs_set_cb1 as *const () as usize),
            ("DSSetConstantBuffers1", R::ds_set_cb1 as *const () as usize),
            ("HSSetShaderResources", R::hs_set_srv as *const () as usize),
            ("DSSetShaderResources", R::ds_set_srv as *const () as usize),
            ("HSSetSamplers", R::hs_set_smp as *const () as usize),
            ("DSSetSamplers", R::ds_set_smp as *const () as usize),
            ("HSSetShader", R::hs_set_shader as *const () as usize),
            ("DSSetShader", R::ds_set_shader as *const () as usize),
            ("VSSetShader", R::vs_set_shader as *const () as usize),
            ("PSSetShader", R::ps_set_shader as *const () as usize),
            ("IASetInputLayout", R::ia_set_layout as *const () as usize),
            (
                "IASetPrimitiveTopology",
                R::ia_set_topology as *const () as usize,
            ),
            ("IASetVertexBuffers", R::ia_set_vb as *const () as usize),
            ("IASetIndexBuffer", R::ia_set_ib as *const () as usize),
            ("OMSetBlendState", R::om_set_blend as *const () as usize),
            (
                "OMSetDepthStencilState",
                R::om_set_depth as *const () as usize,
            ),
            ("RSSetState", R::rs_set_state as *const () as usize),
            ("RSSetViewports", R::rs_set_viewports as *const () as usize),
            (
                "RSSetScissorRects",
                R::rs_set_scissors as *const () as usize,
            ),
            (
                "ClearDepthStencilView",
                R::c_clear_dsv as *const () as usize,
            ),
            ("GenerateMips", R::c_generate_mips as *const () as usize),
            ("ResolveSubresource", c_resolve as *const () as usize),
            (
                "CopyStructureCount",
                R::c_copy_structure_count as *const () as usize,
            ),
            ("CSSetConstantBuffers", R::cs_set_cb as *const () as usize),
            ("CSSetConstantBuffers1", R::cs_set_cb1 as *const () as usize),
            ("CSSetShaderResources", R::cs_set_srv as *const () as usize),
            ("CSSetSamplers", R::cs_set_smp as *const () as usize),
            ("CSSetShader", R::cs_set_shader as *const () as usize),
            (
                "CSSetUnorderedAccessViews",
                R::cs_set_uavs as *const () as usize,
            ),
            ("Dispatch", R::c_dispatch as *const () as usize),
            ("UpdateSubresource1", c_update1 as *const () as usize),
            (
                "CopySubresourceRegion1",
                c_copy_region1 as *const () as usize,
            ),
            ("Draw", R::c_draw as *const () as usize),
            ("DrawIndexed", R::c_draw_indexed as *const () as usize),
            ("DrawInstanced", R::c_draw_instanced as *const () as usize),
            (
                "DrawIndexedInstanced",
                R::c_draw_indexed_instanced as *const () as usize,
            ),
            (
                "DrawIndexedInstancedIndirect",
                R::c_draw_indexed_indirect as *const () as usize,
            ),
            (
                "DrawInstancedIndirect",
                R::c_draw_indirect as *const () as usize,
            ),
            (
                "DispatchIndirect",
                R::c_dispatch_indirect as *const () as usize,
            ),
        ];
        let mut o = o.to_vec();
        // Pipeline state, draws, dispatches and clears the placeholders cannot honour yet (no
        // shader is translated): accepted and dropped, so a title runs its frame loop.
        for name in super::names::IFACES[D3D11_CONTEXT]
            .slots
            .split_ascii_whitespace()
        {
            // `NATIV64_D3D11_TRACE=1`: the dropped calls log once each instead of being silent.
            if o.iter().all(|&(n, _)| n != name)
                && is_dropped_call(name)
                && std::env::var_os("NATIV64_D3D11_TRACE").is_none()
            {
                o.push((name, c_noop as *const () as usize));
            }
        }
        o.push(("GetData", c_get_data as *const () as usize));
        o.push(("End", c_end as *const () as usize));
        o.push((
            "OMSetRenderTargetsAndUnorderedAccessViews",
            c_set_rtvs_uavs as *const () as usize,
        ));
        vtable(D3D11_CONTEXT, &o)
    })
}

/// The context methods that only record state or queue work for a pipeline we do not run.
fn is_dropped_call(name: &str) -> bool {
    const STAGES: [&str; 6] = ["VS", "PS", "GS", "HS", "DS", "CS"];
    STAGES
        .iter()
        .any(|s| name.strip_prefix(s).is_some_and(|r| r.starts_with("Set")))
        || [
            "IASet", "RSSet", "OMSet", "SOSet", "Draw", "Dispatch", "Discard", "Clear",
        ]
        .iter()
        .any(|p| name.starts_with(p))
            && name != "ClearState"
            && name != "ClearRenderTargetView"
        || matches!(
            name,
            "Begin"
                | "End"
                | "SetPredication"
                | "SetResourceMinLOD"
                | "ResolveSubresource"
                | "ResolveSubresource1"
        )
}

/// Any void method whose arguments are not used (the caller owns the stack in the win64 ABI).
unsafe extern "win64" fn c_noop(_t: Pv) {}

/// `OMSetRenderTargetsAndUnorderedAccessViews(n, rtvs, dsv, ...)`: `n == D3D11_KEEP_RENDER_TARGETS_AND_DEPTH_STENCIL`
/// (`u32::MAX`) leaves the targets alone; the UAV slots are not kept.
unsafe extern "win64" fn c_set_rtvs_uavs(
    t: Pv,
    n: u32,
    views: *const Pv,
    dsv: Pv,
    uav_start: u32,
    n_uavs: u32,
    uavs: *const Pv,
    counts: *const u32,
) {
    if n != u32::MAX {
        c_set_rtvs(t, n, views, dsv);
    }
    super::render::set_om_uavs(t, uav_start, n_uavs, uavs);
    super::render::set_uav_counts(uavs, n_uavs, counts);
}

/// `ID3D11DeviceChild`, `ID3D11Asynchronous`, `ID3D11Query`, `ID3D11Query1`.
static QUERY_IIDS: [Guid; 4] = [
    IID_CHILD,
    g(
        0x4b35d0cd,
        0x1e15,
        0x4258,
        [0x9c, 0x98, 0x1b, 0x13, 0x33, 0xf6, 0xdd, 0x3b],
    ),
    g(
        0xd6c00747,
        0x87b7,
        0x425e,
        [0xb8, 0x4d, 0x44, 0xd1, 0x08, 0x56, 0x0a, 0xfd],
    ),
    g(
        0x631b4766,
        0x36dc,
        0x461d,
        [0x8d, 0xb6, 0xc4, 0x7e, 0x13, 0xe6, 0x09, 0x16],
    ),
];

/// A query: its `D3D11_QUERY_DESC` and, once `End` was called, the GPU batch that holds the
/// work before it (`u64::MAX`: none, the query is complete).
pub struct Query {
    _child: Child,
    desc: [u32; 2],
    batch: AtomicU64,
}

/// `GetDataSize` of each `D3D11_QUERY` type.
fn query_size(kind: u32) -> u32 {
    match kind {
        0 | 5 | 7..=15 => 4, // event, occlusion predicate, stream-output overflow predicates
        1 | 2 => 8,          // occlusion, timestamp
        3 => 16,             // timestamp disjoint
        4 => 88,             // pipeline statistics
        _ => 16,             // stream-output statistics
    }
}

unsafe extern "win64" fn q_data_size(t: Pv) -> u32 {
    data_of::<Query>(t, D3D11_QUERY).map_or(0, |q| query_size(q.desc[0]))
}
unsafe extern "win64" fn q_get_desc(t: Pv, out: *mut u32) {
    if let (Some(q), false) = (data_of::<Query>(t, D3D11_QUERY), out.is_null()) {
        out.write_unaligned(q.desc[0]);
        out.add(1).write_unaligned(q.desc[1]);
    }
}

/// `CreateQuery(const D3D11_QUERY_DESC *, ID3D11Query **)` (also `CreateQuery1`, whose
/// description starts the same way).
unsafe extern "win64" fn d_create_query(t: Pv, desc: *const u32, out: *mut Pv) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let o = Obj::new(
        D3D11_QUERY,
        {
            static T: Table = Table::new();
            T.get(|| {
                let mut o = child_methods();
                o.extend_from_slice(&[
                    ("GetDataSize", q_data_size as *const () as usize),
                    ("GetDesc", q_get_desc as *const () as usize),
                    ("GetDesc1", q_get_desc as *const () as usize),
                ]);
                vtable(D3D11_QUERY, &o)
            })
        },
        &QUERY_IIDS,
        Query {
            _child: Child::new(t),
            desc: [desc.read_unaligned(), desc.add(1).read_unaligned()],
            batch: AtomicU64::new(u64::MAX),
        },
    );
    *out = o as Pv;
    S_OK
}

/// `End(ID3D11Asynchronous *)`: the query completes when the GPU finished what was issued so far.
unsafe extern "win64" fn c_end(_t: Pv, q: Pv) {
    if let Some(q) = data_of::<Query>(q, D3D11_QUERY) {
        let at = super::render::work_point().unwrap_or(u64::MAX);
        q.batch.store(at, Ordering::Release);
    }
}

/// `GetData(query, data, size, flags)`. A query whose work the GPU has not finished answers
/// S_FALSE and submits that work (even with `D3D11_ASYNC_GETDATA_DONOTFLUSH`: a title spinning
/// on it would never see it complete, drivers flush on their own too). Then an event reads
/// TRUE, a timestamp the host clock in ns, a disjoint query 1 GHz and not disjoint; the rest
/// read zero.
unsafe extern "win64" fn c_get_data(
    _t: Pv,
    q: Pv,
    data: *mut u8,
    size: u32,
    _flags: u32,
) -> HRESULT {
    if let Some(q) = data_of::<Query>(q, D3D11_QUERY) {
        let at = q.batch.load(Ordering::Acquire);
        if at != u64::MAX {
            if !super::render::work_done(at, true) {
                return S_FALSE;
            }
            q.batch.store(u64::MAX, Ordering::Release);
        }
    }
    if data.is_null() {
        return S_OK;
    }
    std::ptr::write_bytes(data, 0, size as usize);
    match size {
        4 => (data as *mut u32).write_unaligned(1),
        8 => {
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
            (data as *mut u64)
                .write_unaligned(ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64);
        }
        16 => (data as *mut u64).write_unaligned(1_000_000_000),
        _ => {}
    }
    S_OK
}

unsafe fn device_hook(h: *mut Hdr, iid: &Guid) -> Option<*mut Hdr> {
    // The DXGI view of the device.
    if super::dxgi::DEVICE_IIDS.contains(iid) {
        return Some(super::dxgi::new_device(h as Pv));
    }
    multithread_hook(h, iid)
}

unsafe fn multithread_hook(_h: *mut Hdr, iid: &Guid) -> Option<*mut Hdr> {
    (*iid == IID_MULTITHREAD).then(|| multithread() as *mut Hdr)
}

/// A device of feature level `level` and its immediate context (the device is returned with
/// the reference for the title; the context is held by the device).
unsafe fn make_device(level: u32, flags: u32) -> Pv {
    let dev = Obj::new(
        D3D11_DEVICE,
        device_vt(),
        &DEVICE_IIDS,
        Dev {
            level,
            flags,
            ctx: AtomicUsize::new(0),
        },
    );
    (*dev).hdr.set_hook(device_hook);
    let ctx = Obj::new(
        D3D11_CONTEXT,
        context_vt(),
        &CONTEXT_IIDS,
        Ctx {
            child: Child::new(dev as Pv),
            rtvs: Mutex::new([0; 8]),
            st: Mutex::new(super::render::State::new()),
        },
    );
    (*ctx).hdr.set_hook(multithread_hook);
    (*dev).data.ctx.store(ctx as usize, Ordering::Release);
    dev as Pv
}

unsafe fn dev<'a>(t: Pv) -> Option<&'a Dev> {
    data_of::<Dev>(t, D3D11_DEVICE)
}

/// `CreateTexture2D(const D3D11_TEXTURE2D_DESC *, const D3D11_SUBRESOURCE_DATA *, ID3D11Texture2D **)`
unsafe extern "win64" fn d_create_texture2d(
    t: Pv,
    desc: *const u8,
    init: *const u8,
    out: *mut Pv,
) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    let r = |o: usize| (desc.add(o) as *const u32).read_unaligned();
    let d = TexDesc {
        width: r(0),
        height: r(4),
        depth: 1,
        dim: 2,
        mips: r(8),
        array: r(12),
        format: r(16),
        samples: r(20),
        usage: r(28),
        bind: r(32),
        cpu: r(36),
        misc: r(40),
    };
    create_texture(t, d, init, out)
}

/// `CreateTexture1D(const D3D11_TEXTURE1D_DESC *, const D3D11_SUBRESOURCE_DATA *, ID3D11Texture1D **)`
unsafe extern "win64" fn d_create_texture1d(
    t: Pv,
    desc: *const u8,
    init: *const u8,
    out: *mut Pv,
) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    let r = |o: usize| (desc.add(o) as *const u32).read_unaligned();
    let d = TexDesc {
        width: r(0),
        height: 1,
        depth: 1,
        dim: 1,
        mips: r(4),
        array: r(8),
        format: r(12),
        samples: 1,
        usage: r(16),
        bind: r(20),
        cpu: r(24),
        misc: r(28),
    };
    create_texture(t, d, init, out)
}

/// `CreateTexture3D(const D3D11_TEXTURE3D_DESC *, const D3D11_SUBRESOURCE_DATA *, ID3D11Texture3D **)`
/// (also `CreateTexture3D1`: its description only adds a layout field after these).
unsafe extern "win64" fn d_create_texture3d(
    t: Pv,
    desc: *const u8,
    init: *const u8,
    out: *mut Pv,
) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    let r = |o: usize| (desc.add(o) as *const u32).read_unaligned();
    let d = TexDesc {
        width: r(0),
        height: r(4),
        depth: r(8),
        dim: 3,
        mips: r(12),
        array: 1,
        format: r(16),
        samples: 1,
        usage: r(20),
        bind: r(24),
        cpu: r(28),
        misc: r(32),
    };
    if d.depth == 0 {
        return E_INVALIDARG;
    }
    create_texture(t, d, init, out)
}

unsafe fn create_texture(t: Pv, d: TexDesc, init: *const u8, out: *mut Pv) -> HRESULT {
    if d.width == 0 || d.height == 0 || d.format == 0 || checked_size(&d).is_none() {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    // Pixels are kept for what is drawn into, read back, or given data.
    let keep = d.bind & 0x20 != 0 || d.cpu != 0 || !init.is_null();
    if !keep {
        note_once("CreateTexture (no pixels kept until written)");
    }
    let tex = make_texture(t, d, keep);
    if (d.width >= 1280 || d.dim != 2) && super::render::d3d11_log() {
        eprintln!(
            "nativ64-gpu: D3D11 CreateTexture{}D {:#x} {}x{}x{} fmt {} usage {} bind {:#x} misc {:#x} samples {}",
            d.dim, tex as usize, d.width, d.height, d.depth, d.format, d.usage, d.bind, d.misc, d.samples
        );
    }
    if !init.is_null() {
        let lay = sub_layouts(&d);
        let mips = mip_count(&d);
        let mut px = (*tex).data.pixels.lock().unwrap_or_else(|e| e.into_inner());
        for (i, &(off, pitch, rows)) in lay.iter().enumerate() {
            // D3D11_SUBRESOURCE_DATA: pSysMem, SysMemPitch, SysMemSlicePitch (16 bytes)
            let sd = init.add(i * 16);
            let src = (sd as *const usize).read_unaligned() as *const u8;
            let sp = (sd.add(8) as *const u32).read_unaligned();
            let zp = (sd.add(12) as *const u32).read_unaligned();
            if src.is_null() || off + pitch as usize * rows as usize > px.len() {
                continue;
            }
            let n = slices(&d, i as u32 % mips);
            let per = rows / n;
            let sp = if sp == 0 { pitch } else { sp } as usize;
            let zp = if zp == 0 {
                sp * per as usize
            } else {
                zp as usize
            };
            for z in 0..n as usize {
                for r in 0..per as usize {
                    let row = std::slice::from_raw_parts(src.add(z * zp + r * sp), pitch as usize);
                    let at = off + (z * per as usize + r) * pitch as usize;
                    px[at..][..pitch as usize].copy_from_slice(row);
                }
            }
        }
    }
    *out = tex as Pv;
    S_OK
}

/// `CreateRenderTargetView(ID3D11Resource *, const D3D11_RENDER_TARGET_VIEW_DESC *, ID3D11RenderTargetView **)`
unsafe extern "win64" fn d_create_rtv(t: Pv, res: Pv, desc: *const u8, out: *mut Pv) -> HRESULT {
    if res.is_null() {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let tex = match data_of::<Tex>(res, D3D11_TEXTURE2D) {
        Some(_) => {
            add_ref(res);
            res as usize
        }
        None => 0,
    };
    let view_format = if desc.is_null() {
        0
    } else {
        (desc as *const u32).read_unaligned()
    };
    // No description: every slice of an array or a 3D texture (`u32::MAX`, as `-1` in a
    // description).
    let whole = data_of::<Tex>(res, D3D11_TEXTURE2D).is_some_and(|t| {
        let d = *t.desc.lock().unwrap_or_else(|e| e.into_inner());
        d.array > 1 || d.dim == 3 && d.depth > 1
    });
    let (mut mip, mut layer, mut layers) = (0, 0, if whole { u32::MAX } else { 1 });
    if !desc.is_null() {
        let r = |o: usize| (desc.add(o) as *const u32).read_unaligned();
        match r(4) {
            4 => mip = r(8),
            // TEXTURE2DARRAY (mip, first slice, size), TEXTURE3D (mip, first W slice, W size)
            5 | 8 => {
                mip = r(8);
                layer = r(12);
                layers = r(16);
            }
            _ => {}
        }
    }
    let o = Obj::new(
        D3D11_RTV,
        {
            static T: Table = Table::new();
            T.get(|| {
                let mut o = child_methods();
                o.extend_from_slice(&[
                    ("GetResource", v_get_resource as *const () as usize),
                    ("GetDesc", v_get_desc as *const () as usize),
                ]);
                vtable(D3D11_RTV, &o)
            })
        },
        &RTV_IIDS,
        Rtv {
            child: Child::new(t),
            tex,
            format: view_format,
            mip,
            layer,
            layers,
        },
    );
    *out = o as Pv;
    S_OK
}

unsafe extern "win64" fn v_get_resource(t: Pv, out: *mut Pv) {
    if out.is_null() {
        return;
    }
    *out = std::ptr::null_mut();
    if let Some(v) = data_of::<Rtv>(t, D3D11_RTV) {
        if v.tex != 0 {
            add_ref(v.tex as Pv);
            *out = v.tex as Pv;
        }
    }
}
unsafe extern "win64" fn v_get_desc(t: Pv, out: *mut u8) {
    if out.is_null() {
        return;
    }
    std::ptr::write_bytes(out, 0, 24);
    if let Some(v) = data_of::<Rtv>(t, D3D11_RTV) {
        (out as *mut u32).write_unaligned(v.format);
        (out.add(4) as *mut u32).write_unaligned(4); // D3D11_RTV_DIMENSION_TEXTURE2D
    }
}

unsafe extern "win64" fn d_check_format(_t: Pv, format: u32, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = if format == 0 { 0 } else { 0x07FF_FFFF };
    if format == 0 {
        E_FAIL
    } else {
        S_OK
    }
}
unsafe extern "win64" fn d_check_msaa(
    _t: Pv,
    _format: u32,
    samples: u32,
    levels: *mut u32,
) -> HRESULT {
    if levels.is_null() {
        return E_INVALIDARG;
    }
    // no multisampling yet
    *levels = (samples == 1) as u32;
    S_OK
}
unsafe extern "win64" fn d_check_feature(
    _t: Pv,
    feature: u32,
    data: *mut u8,
    size: u32,
) -> HRESULT {
    if data.is_null() {
        return E_INVALIDARG;
    }
    // FORMAT_SUPPORT and FORMAT_SUPPORT2 carry the format in their first field: keep it.
    let keep = if feature == 2 || feature == 3 {
        4.min(size as usize)
    } else {
        0
    };
    std::ptr::write_bytes(data.add(keep), 0, size as usize - keep);
    let put = |o: usize, v: u32| {
        if o + 4 <= size as usize {
            (data.add(o) as *mut u32).write_unaligned(v);
        }
    };
    match feature {
        0 | 4 => put(0, 1), // THREADING (concurrent creates), D3D10_X_HARDWARE_OPTIONS
        2 => put(4, 0x07FF_FFFF),
        // FORMAT_SUPPORT2: atomics and typed UAV load/store (an engine refuses random-write targets
        // without the store bit).
        3 => put(4, 0xFF),
        // D3D11_OPTIONS3: VPAndRTArrayIndexFromAnyShaderFeedingRasterizer, as the device can.
        15 => put(
            0,
            super::show::gpu().is_some_and(|g| g.layer_from_vertex()) as u32,
        ),
        _ => {}
    }
    S_OK
}
unsafe extern "win64" fn d_feature_level(t: Pv) -> u32 {
    dev(t).map_or(0xb000, |d| d.level)
}
unsafe extern "win64" fn d_flags(t: Pv) -> u32 {
    dev(t).map_or(0, |d| d.flags)
}
unsafe extern "win64" fn d_removed(_t: Pv) -> HRESULT {
    S_OK
}
unsafe extern "win64" fn d_set_exc(_t: Pv, _f: u32) -> HRESULT {
    S_OK
}
unsafe extern "win64" fn d_get_exc(_t: Pv) -> u32 {
    0
}
unsafe extern "win64" fn d_immediate(t: Pv, out: *mut Pv) {
    if out.is_null() {
        return;
    }
    let c = dev(t).map_or(0, |d| d.ctx.load(Ordering::Acquire));
    if c != 0 {
        add_ref(c as Pv);
    }
    *out = c as Pv;
}

// ----------------------------------------------------------------------------- context

unsafe extern "win64" fn c_set_rtvs(t: Pv, n: u32, views: *const Pv, dsv: Pv) {
    let Some(c) = data_of::<Ctx>(t, D3D11_CONTEXT) else {
        return;
    };
    super::render::set_dsv(t, dsv);
    if super::render::d3d11_log() && n > 0 && !views.is_null() {
        if let Some(v) = data_of::<Rtv>(*views, D3D11_RTV) {
            if let Some(tx) = data_of::<Tex>(v.tex as Pv, D3D11_TEXTURE2D) {
                let d = *tx.desc.lock().unwrap_or_else(|e| e.into_inner());
                static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
                let line =
                    format!(
                    "OMSetRenderTargets n {n} tex {:#x} {}x{} fmt {} bind {:#x} view fmt {} dsv {} [{}]",
                    v.tex, d.width, d.height, d.format, d.bind, v.format, !dsv.is_null(),
                    super::render::state_summary(t)
                );
                if std::env::var("NATIV64_D3D11_LOG").is_ok_and(|v| v == "all")
                    || SEEN
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_or_insert_with(HashSet::new)
                        .insert(line.clone())
                {
                    eprintln!("nativ64-gpu: D3D11 {line}");
                }
            }
        }
    }
    let mut slots = c.rtvs.lock().unwrap_or_else(|e| e.into_inner());
    let n = (n as usize).min(8);
    let mut next = [0usize; 8];
    for (i, s) in next.iter_mut().enumerate().take(n) {
        if !views.is_null() {
            let v = *views.add(i);
            if !v.is_null() {
                add_ref(v);
                *s = v as usize;
            }
        }
    }
    for old in slots.iter() {
        release_nonnull(*old);
    }
    *slots = next;
}
unsafe extern "win64" fn c_get_rtvs(t: Pv, n: u32, views: *mut Pv, dsv: *mut Pv) {
    let Some(c) = data_of::<Ctx>(t, D3D11_CONTEXT) else {
        return;
    };
    let slots = c.rtvs.lock().unwrap_or_else(|e| e.into_inner());
    if !views.is_null() {
        for i in 0..(n as usize).min(8) {
            if slots[i] != 0 {
                add_ref(slots[i] as Pv);
            }
            *views.add(i) = slots[i] as Pv;
        }
    }
    if !dsv.is_null() {
        *dsv = std::ptr::null_mut();
    }
}
unsafe extern "win64" fn c_clear_rtv(_t: Pv, view: Pv, color: *const f32) {
    if color.is_null() {
        return;
    }
    if super::render::d3d11_log() {
        if let Some(v) = data_of::<Rtv>(view, D3D11_RTV) {
            if let Some(tx) = data_of::<Tex>(v.tex as Pv, D3D11_TEXTURE2D) {
                let d = *tx.desc.lock().unwrap_or_else(|e| e.into_inner());
                if d.width >= 1280 {
                    eprintln!(
                        "nativ64-gpu: D3D11 ClearRenderTargetView tex {:#x} {}x{} fmt {} bind {:#x} color {:?}",
                        v.tex, d.width, d.height, d.format, d.bind, *(color as *const [f32; 4])
                    );
                }
            }
        }
    }
    if super::render::clear_rtv(view, *(color as *const [f32; 4])) {
        return;
    }
    let (Some(v), c) = (data_of::<Rtv>(view, D3D11_RTV), *(color as *const [f32; 4])) else {
        return;
    };
    let Some(tex) = data_of::<Tex>(v.tex as Pv, D3D11_TEXTURE2D) else {
        return;
    };
    let format = match v.format {
        0 => tex.desc.lock().unwrap_or_else(|e| e.into_inner()).format,
        f => f,
    };
    let Some(p) = clear_pixel(format, c) else {
        note_once("ClearRenderTargetView (format not handled)");
        return;
    };
    let mut px = tex.pixels.lock().unwrap_or_else(|e| e.into_inner());
    for chunk in px.chunks_exact_mut(p.len()) {
        chunk.copy_from_slice(&p);
    }
    bump_ver(&tex.ver);
}
unsafe extern "win64" fn c_clear_state(t: Pv) {
    c_set_rtvs(t, 0, std::ptr::null(), std::ptr::null_mut());
    super::render::clear_state(t);
}
unsafe extern "win64" fn c_flush(_t: Pv) {}
unsafe extern "win64" fn c_get_type(_t: Pv) -> u32 {
    0 // D3D11_DEVICE_CONTEXT_IMMEDIATE
}
unsafe extern "win64" fn c_flags(_t: Pv) -> u32 {
    0
}

// ----------------------------------------------------------------------------- buffers

static BUFFER_VT: Table = Table::new();
const IID_BUFFER: Guid = g(
    0x48570b85,
    0xd1ee,
    0x4fcd,
    [0xa2, 0x50, 0xeb, 0x35, 0x07, 0x22, 0xb0, 0x37],
);
static BUFFER_IIDS: [Guid; 3] = [IID_CHILD, TEXTURE_IIDS[1], IID_BUFFER];

fn buffer_vt() -> &'static [usize] {
    BUFFER_VT.get(|| {
        let mut o = child_methods();
        o.extend_from_slice(&[
            ("GetType", b_get_type as *const () as usize),
            ("SetEvictionPriority", t_set_prio as *const () as usize),
            ("GetEvictionPriority", t_get_prio as *const () as usize),
            ("GetDesc", b_get_desc as *const () as usize),
        ]);
        vtable_n(D3D11_BUFFER, 12, &o)
    })
}

unsafe extern "win64" fn b_get_type(_t: Pv, out: *mut u32) {
    if !out.is_null() {
        *out = 1; // D3D11_RESOURCE_DIMENSION_BUFFER
    }
}
unsafe extern "win64" fn b_get_desc(t: Pv, out: *mut u32) {
    if let Some(b) = data_of::<Buf>(t, D3D11_BUFFER) {
        if !out.is_null() {
            std::ptr::copy_nonoverlapping(b.desc.as_ptr(), out, 6);
        }
    }
}

/// `CreateBuffer(const D3D11_BUFFER_DESC *, const D3D11_SUBRESOURCE_DATA *, ID3D11Buffer **)`
unsafe extern "win64" fn d_create_buffer(
    t: Pv,
    desc: *const u32,
    init: *const usize,
    out: *mut Pv,
) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    let mut d = [0u32; 6];
    std::ptr::copy_nonoverlapping(desc, d.as_mut_ptr(), 6);
    if d[0] == 0 {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    let mut data = if d[0] as usize <= MAX_PIXELS {
        vec![0u8; d[0] as usize]
    } else {
        note_once("CreateBuffer (too large to keep)");
        Vec::new()
    };
    if !init.is_null() && !data.is_empty() {
        let src = *init as *const u8;
        if !src.is_null() {
            let n = data.len();
            data.copy_from_slice(std::slice::from_raw_parts(src, n));
        }
    }
    *out = Obj::new(
        D3D11_BUFFER,
        buffer_vt(),
        &BUFFER_IIDS,
        Buf {
            child: Child::new(t),
            desc: d,
            data: Mutex::new(data),
            ver: AtomicU64::new(next_ver()),
        },
    ) as Pv;
    S_OK
}

// ----------------------------------------------------------------------------- map and copy

enum Res<'a> {
    Tex(&'a Tex),
    Buf(&'a Buf),
}

unsafe fn res<'a>(p: Pv) -> Option<Res<'a>> {
    data_of::<Tex>(p, D3D11_TEXTURE2D)
        .map(Res::Tex)
        .or_else(|| data_of::<Buf>(p, D3D11_BUFFER).map(Res::Buf))
}

/// The storage of subresource `sub`: guard on the bytes, offset, row pitch, rows.
fn locate<'a>(
    r: &'a Res,
    sub: u32,
    site: &str,
) -> Option<(std::sync::MutexGuard<'a, Vec<u8>>, usize, u32, u32)> {
    match r {
        Res::Tex(t) => {
            super::render::sync_texture(t, site);
            bump_ver(&t.ver);
            let d = *t.desc.lock().unwrap_or_else(|e| e.into_inner());
            let &(off, pitch, rows) = sub_layouts(&d).get(sub as usize)?;
            let mut px = t.pixels.lock().unwrap_or_else(|e| e.into_inner());
            if px.is_empty() {
                let len = total_size(&d);
                if len > MAX_PIXELS {
                    return None;
                }
                px.resize(len, 0);
            }
            Some((px, off, pitch, rows))
        }
        Res::Buf(b) if sub == 0 => {
            super::render::sync_buffer(b, site);
            bump_ver(&b.ver);
            let px = b.data.lock().unwrap_or_else(|e| e.into_inner());
            let n = px.len() as u32;
            Some((px, 0, n, 1))
        }
        Res::Buf(_) => None,
    }
}

/// Depth slices of subresource `sub` (1 but for a 3D texture).
fn slices_of(r: &Res, sub: u32) -> u32 {
    match r {
        Res::Tex(t) => {
            let d = *t.desc.lock().unwrap_or_else(|e| e.into_inner());
            slices(&d, sub % mip_count(&d))
        }
        Res::Buf(_) => 1,
    }
}

fn format_of(r: &Res) -> u32 {
    match r {
        Res::Tex(t) => t.desc.lock().unwrap_or_else(|e| e.into_inner()).format,
        Res::Buf(_) => 0,
    }
}

/// `Map(ID3D11Resource *, UINT subresource, D3D11_MAP, UINT flags, D3D11_MAPPED_SUBRESOURCE *)`
unsafe extern "win64" fn c_map(
    _t: Pv,
    resource: Pv,
    sub: u32,
    kind: u32,
    flags: u32,
    out: *mut u8,
) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let Some(r) = res(resource) else {
        note_once("Map (resource kind not stored)");
        return E_FAIL;
    };
    // D3D11_MAP_FLAG_DO_NOT_WAIT on a read: a resource the GPU is still writing answers
    // DXGI_ERROR_WAS_STILL_DRAWING, so the title polls instead of stalling the pipeline.
    if flags & 0x10_0000 != 0 && matches!(kind, 1 | 3) {
        let ready = match &r {
            Res::Buf(b) => super::render::buffer_ready(b),
            Res::Tex(t) => super::render::texture_ready(t),
        };
        if !ready {
            return 0x887A_000A_u32 as HRESULT;
        }
    }
    if super::render::d3d11_log() {
        if let Res::Tex(t) = &r {
            let d = *t.desc.lock().unwrap_or_else(|e| e.into_inner());
            if d.width > 512 {
                eprintln!("nativ64-gpu: D3D11 Map tex {:#x} {}x{} fmt {} usage {} bind {:#x} cpu {:#x} kind {kind}", *t as *const Tex as usize, d.width, d.height, d.format, d.usage, d.bind, d.cpu);
            }
        }
    }
    let n = slices_of(&r, sub);
    let site = format!("Map(type {kind}, flags {flags:#x})");
    let Some((mut px, off, pitch, rows)) = locate(&r, sub, &site) else {
        return E_FAIL;
    };
    if off > px.len() {
        return E_FAIL;
    }
    // The storage never moves while the resource lives and is not resized.
    (out as *mut usize).write_unaligned(px.as_mut_ptr().add(off) as usize);
    (out.add(8) as *mut u32).write_unaligned(pitch);
    (out.add(12) as *mut u32).write_unaligned(pitch.saturating_mul(rows / n));
    S_OK
}
unsafe extern "win64" fn c_unmap(_t: Pv, resource: Pv, _sub: u32) {
    // The title wrote through the pointer `Map` gave: the bytes changed again.
    match res(resource) {
        Some(Res::Tex(t)) => {
            bump_ver(&t.ver);
        }
        Some(Res::Buf(b)) => {
            bump_ver(&b.ver);
        }
        None => {}
    }
}

/// Copies `rows` rows of `bytes` bytes between two strided memories.
unsafe fn copy_rows(
    dst: *mut u8,
    dst_pitch: usize,
    src: *const u8,
    src_pitch: usize,
    bytes: usize,
    rows: usize,
) {
    for r in 0..rows {
        std::ptr::copy(src.add(r * src_pitch), dst.add(r * dst_pitch), bytes);
    }
}

/// `UpdateSubresource(ID3D11Resource *, UINT sub, const D3D11_BOX *, const void *, UINT, UINT)`
unsafe extern "win64" fn c_update(
    _t: Pv,
    resource: Pv,
    sub: u32,
    bx: *const u32,
    src: *const u8,
    row_pitch: u32,
    depth_pitch: u32,
) {
    let Some(r) = res(resource) else { return };
    if src.is_null() {
        return;
    }
    let fmt = format_of(&r);
    let n_slices = slices_of(&r, sub);
    let Some((mut px, off, pitch, rows)) = locate(&r, sub, "UpdateSubresource") else {
        return;
    };
    let (bw, bytes) = block_info(fmt);
    let is_buf = matches!(r, Res::Buf(_));
    // box: left, top, front, right, bottom, back (texels, or bytes for a buffer)
    let (l, t, front, rgt, bot, back) = if bx.is_null() {
        (0, 0, 0, u32::MAX, u32::MAX, u32::MAX)
    } else {
        (
            *bx,
            *bx.add(1),
            *bx.add(2),
            *bx.add(3),
            *bx.add(4),
            *bx.add(5),
        )
    };
    if is_buf {
        let end = (rgt as usize).min(px.len());
        let start = (l as usize).min(end);
        std::ptr::copy_nonoverlapping(src, px.as_mut_ptr().add(start), end - start);
        return;
    }
    let per = rows / n_slices;
    let (x0, y0) = (l / bw, t / bw);
    let x1 = rgt.div_ceil(bw).min(pitch / bytes as u32);
    let y1 = bot.div_ceil(bw).min(per);
    let (z0, z1) = (front.min(n_slices), back.min(n_slices));
    if x1 <= x0 || y1 <= y0 || z1 <= z0 {
        return;
    }
    let n = ((x1 - x0) as usize) * bytes;
    let sp = if row_pitch == 0 {
        n
    } else {
        row_pitch as usize
    };
    let zp = if depth_pitch == 0 {
        sp * (y1 - y0) as usize
    } else {
        depth_pitch as usize
    };
    for z in z0..z1 {
        let dst = off + (z * per + y0) as usize * pitch as usize + x0 as usize * bytes;
        if dst + (y1 - y0 - 1) as usize * pitch as usize + n <= px.len() {
            copy_rows(
                px.as_mut_ptr().add(dst),
                pitch as usize,
                src.add((z - z0) as usize * zp),
                sp,
                n,
                (y1 - y0) as usize,
            );
        }
    }
}

/// `NATIV64_D3D11_LOG`: one line per distinct kind of copy.
fn log_copy(what: &str, d: &Res, s: &Res) {
    if std::env::var_os("NATIV64_D3D11_LOG").is_none() {
        return;
    }
    let desc = |r: &Res| match r {
        Res::Tex(t) => {
            let d = *t.desc.lock().unwrap_or_else(|e| e.into_inner());
            format!(
                "tex {}x{} fmt {} bind {:#x}",
                d.width, d.height, d.format, d.bind
            )
        }
        Res::Buf(b) => format!("buf {}", b.desc[0]),
    };
    static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    let line = format!("{what} {} <- {}", desc(d), desc(s));
    if SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashSet::new)
        .insert(line.clone())
    {
        eprintln!("nativ64-gpu: D3D11 {line}");
    }
}

unsafe extern "win64" fn c_copy_resource(_t: Pv, dst: Pv, src: Pv) {
    let (Some(d), Some(s)) = (res(dst), res(src)) else {
        return;
    };
    log_copy("CopyResource", &d, &s);
    if std::ptr::eq(dst, src) {
        return;
    }
    if let (Res::Tex(dt), Res::Tex(st)) = (&d, &s) {
        if super::render::copy_texture_gpu(dt, st, None) {
            return;
        }
    }
    if let (Res::Buf(db), Res::Buf(sb)) = (&d, &s) {
        if super::render::copy_buffer_gpu(db, sb, 0, 0, u64::MAX) {
            return;
        }
    }
    match &s {
        Res::Tex(t) => super::render::sync_texture(t, "CopyResource on the host"),
        Res::Buf(b) => super::render::sync_buffer(b, "CopyResource on the host"),
    }
    let bytes: Vec<u8> = match &s {
        Res::Tex(t) => t.pixels.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        Res::Buf(b) => b.data.lock().unwrap_or_else(|e| e.into_inner()).clone(),
    };
    if bytes.is_empty() {
        return;
    }
    let mut px = match &d {
        Res::Tex(t) => t.pixels.lock().unwrap_or_else(|e| e.into_inner()),
        Res::Buf(b) => b.data.lock().unwrap_or_else(|e| e.into_inner()),
    };
    if px.len() != bytes.len() && matches!(d, Res::Tex(_)) {
        px.resize(bytes.len(), 0);
    }
    let n = px.len().min(bytes.len());
    px[..n].copy_from_slice(&bytes[..n]);
    match &d {
        Res::Tex(t) => bump_ver(&t.ver),
        Res::Buf(b) => bump_ver(&b.ver),
    };
}

/// `CopySubresourceRegion(dst, dstSub, x, y, z, src, srcSub, const D3D11_BOX *)`
unsafe extern "win64" fn c_copy_region(
    _t: Pv,
    dst: Pv,
    dst_sub: u32,
    x: u32,
    y: u32,
    z: u32,
    src: Pv,
    src_sub: u32,
    bx: *const u32,
) {
    let (Some(d), Some(s)) = (res(dst), res(src)) else {
        return;
    };
    log_copy("CopySubresourceRegion", &d, &s);
    if std::ptr::eq(dst, src) {
        return;
    }
    if let (Res::Tex(dt), Res::Tex(st)) = (&d, &s) {
        let b = if bx.is_null() {
            [0, 0, 0, u32::MAX, u32::MAX, u32::MAX]
        } else {
            std::array::from_fn(|i| *bx.add(i))
        };
        if super::render::copy_texture_gpu(dt, st, Some((src_sub, dst_sub, [x, y, z], b))) {
            return;
        }
    }
    if let (Res::Buf(db), Res::Buf(sb)) = (&d, &s) {
        let (l, r) = if bx.is_null() {
            (0, u64::MAX)
        } else {
            (*bx as u64, *bx.add(3) as u64)
        };
        if super::render::copy_buffer_gpu(db, sb, l, x as u64, r.saturating_sub(l)) {
            return;
        }
    }
    let fmt = format_of(&s);
    let (bw, bytes) = block_info(fmt);
    let Some((spx, soff, spitch, srows)) =
        locate(&s, src_sub, "CopySubresourceRegion source on the host")
    else {
        return;
    };
    let (l, t, rgt, bot) = if bx.is_null() {
        (0, 0, u32::MAX, u32::MAX)
    } else {
        (*bx, *bx.add(1), *bx.add(3), *bx.add(4))
    };
    let Some((mut dpx, doff, dpitch, drows)) =
        locate(&d, dst_sub, "CopySubresourceRegion target on the host")
    else {
        return;
    };
    if matches!(s, Res::Buf(_)) {
        let end = (rgt as usize).min(spx.len());
        let start = (l as usize).min(end);
        let at = (x as usize).min(dpx.len());
        let n = (end - start).min(dpx.len() - at);
        dpx[at..at + n].copy_from_slice(&spx[start..start + n]);
        return;
    }
    let (x0, y0) = (l / bw, t / bw);
    let x1 = rgt.div_ceil(bw).min(spitch / bytes as u32);
    let y1 = bot.div_ceil(bw).min(srows);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let (dx, dy) = (x / bw, y / bw);
    let n =
        (((x1 - x0) as usize) * bytes).min((dpitch as usize).saturating_sub(dx as usize * bytes));
    let rows = ((y1 - y0) as usize).min(drows.saturating_sub(dy) as usize);
    for r in 0..rows {
        let so = soff + (y0 as usize + r) * spitch as usize + x0 as usize * bytes;
        let dof = doff + (dy as usize + r) * dpitch as usize + dx as usize * bytes;
        if so + n <= spx.len() && dof + n <= dpx.len() {
            dpx[dof..dof + n].copy_from_slice(&spx[so..so + n]);
        }
    }
}

/// `UpdateSubresource1(..., copyFlags)`: the flags only say how the driver may overwrite.
unsafe extern "win64" fn c_update1(
    t: Pv,
    resource: Pv,
    sub: u32,
    bx: *const u32,
    src: *const u8,
    row_pitch: u32,
    depth_pitch: u32,
    _flags: u32,
) {
    c_update(t, resource, sub, bx, src, row_pitch, depth_pitch);
}

/// `CopySubresourceRegion1(dst, dstSub, x, y, z, src, srcSub, box, copyFlags)`
unsafe extern "win64" fn c_copy_region1(
    t: Pv,
    dst: Pv,
    dst_sub: u32,
    x: u32,
    y: u32,
    z: u32,
    src: Pv,
    src_sub: u32,
    bx: *const u32,
    _flags: u32,
) {
    c_copy_region(t, dst, dst_sub, x, y, z, src, src_sub, bx);
}

/// `ResolveSubresource(dst, dstSub, src, srcSub, format)`: textures are single-sampled here, so
/// a resolve is a copy of the subresource.
unsafe extern "win64" fn c_resolve(t: Pv, dst: Pv, dst_sub: u32, src: Pv, src_sub: u32, _fmt: u32) {
    c_copy_region(t, dst, dst_sub, 0, 0, 0, src, src_sub, std::ptr::null());
}

// ----------------------------------------------------------------------------- multithread, fences

const IID_MULTITHREAD: Guid = g(
    0x9b7e4e00,
    0x342c,
    0x4106,
    [0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0],
);
static MULTITHREAD_IIDS: [Guid; 1] = [IID_MULTITHREAD];

/// `ID3D11Multithread`: calls are serialized by the title's own locking; Enter and Leave do
/// nothing and the protection flag only reads back.
unsafe fn multithread() -> Pv {
    static T: Table = Table::new();
    let vt = T.get(|| {
        vtable(
            D3D11_MULTITHREAD,
            &[
                ("Enter", mt_nop as *const () as usize),
                ("Leave", mt_nop as *const () as usize),
                ("SetMultithreadProtected", mt_set as *const () as usize),
                ("GetMultithreadProtected", mt_get as *const () as usize),
            ],
        )
    });
    Obj::new(
        D3D11_MULTITHREAD,
        vt,
        &MULTITHREAD_IIDS,
        AtomicUsize::new(0),
    ) as Pv
}
unsafe extern "win64" fn mt_nop(_t: Pv) {}
/// Returns the previous setting.
unsafe extern "win64" fn mt_set(t: Pv, on: u32) -> u32 {
    data_of::<AtomicUsize>(t, D3D11_MULTITHREAD)
        .map_or(0, |a| a.swap(on as usize, Ordering::AcqRel) as u32)
}
unsafe extern "win64" fn mt_get(t: Pv) -> u32 {
    data_of::<AtomicUsize>(t, D3D11_MULTITHREAD).map_or(0, |a| a.load(Ordering::Acquire) as u32)
}

const IID_FENCE: Guid = g(
    0xaffde9d1,
    0x1df7,
    0x4bb7,
    [0x8a, 0x34, 0x0f, 0x46, 0x25, 0x1d, 0xab, 0x80],
);
static FENCE_IIDS: [Guid; 2] = [IID_CHILD, IID_FENCE];

/// `ID3D11Fence`: work completes as it is submitted, so a fence is signalled the moment the
/// context's `Signal` runs.
#[repr(C)]
pub struct Fence {
    child: Child,
    value: AtomicU64,
    /// (value, event) pairs `SetEventOnCompletion` is waiting on.
    waiters: Mutex<Vec<(u64, usize)>>,
}

unsafe extern "win64" fn d_create_fence(
    t: Pv,
    initial: u64,
    _flags: u32,
    iid: *const Guid,
    out: *mut Pv,
) -> HRESULT {
    if out.is_null() || iid.is_null() {
        return E_POINTER;
    }
    static T: Table = Table::new();
    let vt = T.get(|| {
        let mut o = child_methods();
        o.extend_from_slice(&[
            ("GetCompletedValue", f_completed as *const () as usize),
            ("SetEventOnCompletion", f_set_event as *const () as usize),
        ]);
        vtable(D3D11_FENCE, &o)
    });
    let f = Obj::new(
        D3D11_FENCE,
        vt,
        &FENCE_IIDS,
        Fence {
            child: Child::new(t),
            value: AtomicU64::new(initial),
            waiters: Mutex::new(Vec::new()),
        },
    ) as Pv;
    let hr = query_into(f, iid, out);
    release(f);
    hr
}

unsafe extern "win64" fn f_completed(t: Pv) -> u64 {
    data_of::<Fence>(t, D3D11_FENCE).map_or(0, |f| f.value.load(Ordering::Acquire))
}

unsafe extern "win64" fn f_set_event(t: Pv, value: u64, event: usize) -> HRESULT {
    let Some(f) = data_of::<Fence>(t, D3D11_FENCE) else {
        return E_INVALIDARG;
    };
    if event == 0 {
        return S_OK;
    }
    let mut w = f.waiters.lock().unwrap_or_else(|e| e.into_inner());
    if f.value.load(Ordering::Acquire) >= value {
        nativ64::handles::set_event(event);
    } else {
        w.push((value, event));
    }
    S_OK
}

unsafe extern "win64" fn c_signal(_t: Pv, fence: Pv, value: u64) -> HRESULT {
    let Some(f) = data_of::<Fence>(fence, D3D11_FENCE) else {
        return E_INVALIDARG;
    };
    let mut w = f.waiters.lock().unwrap_or_else(|e| e.into_inner());
    f.value.fetch_max(value, Ordering::AcqRel);
    let now = f.value.load(Ordering::Acquire);
    w.retain(|&(v, ev)| {
        if v <= now {
            nativ64::handles::set_event(ev);
            false
        } else {
            true
        }
    });
    S_OK
}

/// Nothing is ever pending, so waiting on a fence returns at once.
unsafe extern "win64" fn c_wait(_t: Pv, _fence: Pv, _value: u64) -> HRESULT {
    S_OK
}

// ----------------------------------------------------------------------------- exports

/// The feature level to create: the first of `levels` that is 11_1 or lower and at least 10_0
/// (11_1 when no list).
unsafe fn pick_level(levels: *const u32, n: u32) -> Option<u32> {
    if levels.is_null() || n == 0 {
        return Some(0xb100);
    }
    (0..n as usize)
        .map(|i| *levels.add(i))
        .find(|&l| (0xa000..=0xb100).contains(&l))
}

#[allow(clippy::too_many_arguments)]
unsafe fn create(
    flags: u32,
    levels: *const u32,
    n: u32,
    desc: *const u8,
    out_chain: *mut Pv,
    out_dev: *mut Pv,
    out_level: *mut u32,
    out_ctx: *mut Pv,
) -> HRESULT {
    let Some(level) = pick_level(levels, n) else {
        return E_INVALIDARG;
    };
    super::show::gpu();
    let d = make_device(level, flags);
    if !out_level.is_null() {
        *out_level = level;
    }
    if !desc.is_null() && !out_chain.is_null() {
        let r = |o: usize| (desc.add(o) as *const u32).read_unaligned();
        let sd = super::dxgi::SwapDesc {
            width: r(0),
            height: r(4),
            format: r(16),
            usage: r(36),
            buffers: r(40),
            hwnd: (desc.add(48) as *const u64).read_unaligned() as usize,
            effect: r(60),
            flags: r(64),
            windowed: r(56) != 0,
        };
        let hr = super::dxgi::create_swapchain(d, sd, out_chain);
        if hr < 0 {
            release(d);
            return hr;
        }
    }
    if !out_ctx.is_null() {
        d_immediate(d, out_ctx);
    }
    if out_dev.is_null() {
        release(d);
    } else {
        *out_dev = d;
    }
    eprintln!("nativ64-gpu: D3D11 device created, feature level {level:#x}");
    S_OK
}

nativ64::win32! {
    module "d3d11";
    Native fn D3D11CreateDevice(
        _adapter: Pv, _driver: u32, _software: usize, flags: u32, levels: *const u32, n: u32,
        _sdk: u32, out_dev: *mut Pv, out_level: *mut u32, out_ctx: *mut Pv
    ) -> HRESULT {
        create(flags, levels, n, std::ptr::null(), std::ptr::null_mut(), out_dev, out_level, out_ctx)
    }
    Native fn D3D11CreateDeviceAndSwapChain(
        _adapter: Pv, _driver: u32, _software: usize, flags: u32, levels: *const u32, n: u32,
        _sdk: u32, desc: *const u8, out_chain: *mut Pv, out_dev: *mut Pv, out_level: *mut u32,
        out_ctx: *mut Pv
    ) -> HRESULT {
        create(flags, levels, n, desc, out_chain, out_dev, out_level, out_ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn slot(obj: Pv, i: usize) -> usize {
        *(*(obj as *const *const usize)).add(i)
    }

    #[test]
    fn an_overflowing_texture_size_is_refused() {
        let d = |width, mips, format| TexDesc {
            width,
            height: 2,
            depth: 1,
            dim: 2,
            mips,
            array: 1,
            format,
            samples: 1,
            usage: 0,
            bind: 0,
            cpu: 0,
            misc: 0,
        };
        assert_eq!(checked_size(&d(4, 1, 28)), Some(32));
        // RGBA32F: the row pitch would wrap a u32 (and the width is over the limit).
        assert_eq!(checked_size(&d(0x1000_0000, 1, 2)), None);
        // More mips than the chain has.
        assert_eq!(checked_size(&d(4, 40, 28)), None);
        // The Direct3D 11 limits: 2D edges 16384, arrays 2048, 3D edges 2048.
        assert_eq!(checked_size(&d(16384, 1, 28)), Some(16384 * 2 * 4));
        assert_eq!(checked_size(&d(16385, 1, 28)), None);
        assert_eq!(
            checked_size(&TexDesc {
                height: 16385,
                ..d(4, 1, 28)
            }),
            None
        );
        assert!(checked_size(&TexDesc {
            array: 2048,
            ..d(4, 1, 28)
        })
        .is_some());
        assert_eq!(
            checked_size(&TexDesc {
                array: 2049,
                ..d(4, 1, 28)
            }),
            None
        );
        let vol = |edge| TexDesc {
            dim: 3,
            height: edge,
            depth: edge,
            ..d(edge, 1, 61)
        };
        assert_eq!(checked_size(&vol(2048)), Some(2048 * 2048 * 2048));
        assert_eq!(checked_size(&vol(2049)), None);
        assert_eq!(
            checked_size(&TexDesc {
                dim: 1,
                height: 1,
                array: 2049,
                ..d(4, 1, 28)
            }),
            None
        );
    }

    #[test]
    fn sub_layouts_does_not_wrap_a_u32() {
        // A 3D R32G32B32A32 texture at the limit: 2048 * 16 bytes per row, 2048 * 2048 rows,
        // 128 GiB in all, far past a u32 once multiplied.
        let d = TexDesc {
            width: 2048,
            height: 2048,
            depth: 2048,
            dim: 3,
            mips: 2,
            array: 1,
            format: 2,
            samples: 1,
            usage: 0,
            bind: 0,
            cpu: 0,
            misc: 0,
        };
        let l = sub_layouts(&d);
        assert_eq!(l[0], (0, 2048 * 16, 2048 * 2048));
        assert_eq!(l[1], (2048 * 16 * 2048 * 2048, 1024 * 16, 1024 * 1024));
        assert_eq!(total_size(&d), checked_size(&d).unwrap());
    }

    #[test]
    fn device_context_clear_and_read_back() {
        unsafe {
            let level = [0xb100u32, 0xb000];
            let (mut dev, mut ctx, mut fl) = (std::ptr::null_mut(), std::ptr::null_mut(), 0u32);
            assert_eq!(
                D3D11CreateDevice(
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    level.as_ptr(),
                    2,
                    7,
                    &mut dev,
                    &mut fl,
                    &mut ctx
                ),
                S_OK
            );
            assert_eq!(fl, 0xb100);
            // slot 37 GetFeatureLevel
            let gfl: unsafe extern "win64" fn(Pv) -> u32 = std::mem::transmute(slot(dev, 37));
            assert_eq!(gfl(dev), 0xb100);
            // a render-target texture 4x2 RGBA8
            let mut desc = [0u32; 11];
            desc[0] = 4;
            desc[1] = 2;
            desc[2] = 1;
            desc[3] = 1;
            desc[4] = 28;
            desc[5] = 1;
            desc[8] = 0x20;
            let mut tex = std::ptr::null_mut();
            let ct2: unsafe extern "win64" fn(Pv, *const u32, Pv, *mut Pv) -> HRESULT =
                std::mem::transmute(slot(dev, 5));
            assert_eq!(
                ct2(dev, desc.as_ptr(), std::ptr::null_mut(), &mut tex),
                S_OK
            );
            let mut rtv = std::ptr::null_mut();
            let crtv: unsafe extern "win64" fn(Pv, Pv, *const u32, *mut Pv) -> HRESULT =
                std::mem::transmute(slot(dev, 9));
            assert_eq!(crtv(dev, tex, std::ptr::null(), &mut rtv), S_OK);
            // OMSetRenderTargets (33) then ClearRenderTargetView (50)
            let set: unsafe extern "win64" fn(Pv, u32, *const Pv, Pv) =
                std::mem::transmute(slot(ctx, 33));
            set(ctx, 1, &rtv, std::ptr::null_mut());
            let clear: unsafe extern "win64" fn(Pv, Pv, *const f32) =
                std::mem::transmute(slot(ctx, 50));
            clear(ctx, rtv, [1.0f32, 0.5, 0.0, 1.0].as_ptr());
            let (w, h, px) = backbuffer_rgba(tex).unwrap();
            assert_eq!((w, h), (4, 2));
            assert!(
                px[..4] == [255, 128, 0, 255] || px[..4] == [255, 127, 0, 255],
                "{:?}",
                &px[..4]
            );
            assert_eq!(px.len(), 4 * 2 * 4);
            // An sRGB target the GPU drew is presented from its device image, with its format
            // (the swap chain follows the encoding; no trip through host memory).
            desc[4] = 29;
            let mut stex = std::ptr::null_mut();
            assert_eq!(
                ct2(dev, desc.as_ptr(), std::ptr::null_mut(), &mut stex),
                S_OK
            );
            let mut srtv = std::ptr::null_mut();
            assert_eq!(crtv(dev, stex, std::ptr::null(), &mut srtv), S_OK);
            set(ctx, 1, &srtv, std::ptr::null_mut());
            clear(ctx, srtv, [1.0f32, 0.5, 0.0, 1.0].as_ptr());
            if crate::backend::vk::dxrender::existing(|_| ()).is_some() {
                let (w, h, _, f) = backbuffer_image(stex).expect("device image");
                assert_eq!((w, h, f), (4, 2, ash::vk::Format::R8G8B8A8_SRGB));
            }
            // an empty bytecode is refused
            let mut vs = std::ptr::null_mut();
            let cvs: unsafe extern "win64" fn(Pv, usize, usize, usize, *mut Pv) -> HRESULT =
                std::mem::transmute(slot(dev, 12));
            assert_ne!(cvs(dev, 0, 0, 0, &mut vs), S_OK);
            // the DXGI view of the device
            let mut dxgi = std::ptr::null_mut();
            assert_eq!(
                query_interface(dev, &super::super::dxgi::IID_DXGI_DEVICE, &mut dxgi),
                S_OK
            );
            assert_eq!(release(dxgi), 0);
            release(rtv);
            release(tex);
            release(ctx);
        }
    }

    #[test]
    fn format_support2_reports_typed_uav_store() {
        unsafe {
            let mut data = [28u32, 0xdead];
            assert_eq!(
                d_check_feature(std::ptr::null_mut(), 3, data.as_mut_ptr().cast(), 8),
                S_OK
            );
            assert_eq!(data[0], 28);
            assert_eq!(data[1] & 0xc0, 0xc0);
        }
    }

    #[test]
    fn pipeline_state_calls_are_accepted_and_queries_finish() {
        unsafe {
            let (mut dev, mut ctx) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(
                D3D11CreateDevice(
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    std::ptr::null(),
                    0,
                    7,
                    &mut dev,
                    std::ptr::null_mut(),
                    &mut ctx
                ),
                S_OK
            );
            let pos = |n: &str| {
                super::super::names::IFACES[D3D11_CONTEXT]
                    .slots
                    .split_ascii_whitespace()
                    .position(|m| m == n)
                    .unwrap()
            };
            // Dropped calls share one no-op (compared with each other: the address of a function
            // taken in two places may differ once identical functions are merged).
            let noop = slot(ctx, pos("Begin"));
            assert_eq!(slot(ctx, pos("SetPredication")), noop);
            assert_ne!(slot(ctx, pos("End")), noop);
            assert_ne!(slot(ctx, pos("GenerateMips")), noop);
            assert_ne!(slot(ctx, pos("ClearRenderTargetView")), noop);
            assert_ne!(slot(ctx, pos("DrawIndexedInstancedIndirect")), noop);
            let get: unsafe extern "win64" fn(Pv, Pv, *mut u8, u32, u32) -> HRESULT =
                std::mem::transmute(slot(ctx, pos("GetData")));
            let mut event = [0u8; 4];
            assert_eq!(
                get(ctx, std::ptr::null_mut(), event.as_mut_ptr(), 4, 0),
                S_OK
            );
            assert_eq!(u32::from_le_bytes(event), 1);
            let mut disjoint = [0u8; 16];
            assert_eq!(
                get(ctx, std::ptr::null_mut(), disjoint.as_mut_ptr(), 16, 0),
                S_OK
            );
            assert_eq!(
                u64::from_le_bytes(disjoint[..8].try_into().unwrap()),
                1_000_000_000
            );
            assert_eq!(disjoint[8], 0);
        }
    }

    #[test]
    fn recreated_buffer_never_reuses_a_version() {
        // Backend caches key copies by (address, version): a buffer created where a released
        // one lived must not share any of its versions.
        unsafe {
            let (mut dev, mut ctx) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(
                D3D11CreateDevice(
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    std::ptr::null(),
                    0,
                    7,
                    &mut dev,
                    std::ptr::null_mut(),
                    &mut ctx
                ),
                S_OK
            );
            let bdesc = [16u32, 0, 1, 0, 0, 0];
            let cb: unsafe extern "win64" fn(Pv, *const u32, *const usize, *mut Pv) -> HRESULT =
                std::mem::transmute(slot(dev, 3));
            let mut seen = HashSet::new();
            for _ in 0..8 {
                let mut buf = std::ptr::null_mut();
                assert_eq!(cb(dev, bdesc.as_ptr(), std::ptr::null(), &mut buf), S_OK);
                let b = data_of::<Buf>(buf, D3D11_BUFFER).unwrap();
                assert!(seen.insert(b.ver.load(Ordering::Acquire)));
                bump_ver(&b.ver);
                assert!(seen.insert(b.ver.load(Ordering::Acquire)));
                let release: unsafe extern "win64" fn(Pv) -> u32 =
                    std::mem::transmute(slot(buf, 2));
                release(buf);
            }
        }
    }

    #[test]
    fn buffers_textures_map_update_and_copy() {
        unsafe {
            let (mut dev, mut ctx) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(
                D3D11CreateDevice(
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    std::ptr::null(),
                    0,
                    7,
                    &mut dev,
                    std::ptr::null_mut(),
                    &mut ctx
                ),
                S_OK
            );
            // buffer of 8 bytes with initial data
            let init = [1u8, 2, 3, 4, 5, 6, 7, 8];
            let sd = [init.as_ptr() as usize, 0, 0];
            let bdesc = [8u32, 0, 1, 0, 0, 0];
            let cb: unsafe extern "win64" fn(Pv, *const u32, *const usize, *mut Pv) -> HRESULT =
                std::mem::transmute(slot(dev, 3));
            let mut buf = std::ptr::null_mut();
            assert_eq!(cb(dev, bdesc.as_ptr(), sd.as_ptr(), &mut buf), S_OK);
            let map: unsafe extern "win64" fn(Pv, Pv, u32, u32, u32, *mut u8) -> HRESULT =
                std::mem::transmute(slot(ctx, 14));
            let mut m = [0u8; 16];
            assert_eq!(map(ctx, buf, 0, 2, 0, m.as_mut_ptr()), S_OK);
            let p = (m.as_ptr() as *const usize).read_unaligned() as *const u8;
            assert_eq!(std::slice::from_raw_parts(p, 8), &init);
            // UpdateSubresource of bytes 2..4
            let upd: unsafe extern "win64" fn(Pv, Pv, u32, *const u32, *const u8, u32, u32) =
                std::mem::transmute(slot(ctx, 48));
            let bx = [2u32, 0, 0, 4, 1, 1];
            upd(ctx, buf, 0, bx.as_ptr(), [9u8, 9].as_ptr(), 0, 0);
            assert_eq!(std::slice::from_raw_parts(p, 8), &[1, 2, 9, 9, 5, 6, 7, 8]);
            // 2x2 RGBA8 staging texture: update, copy to another, map the copy
            let mut desc = [0u32; 11];
            desc[..6].copy_from_slice(&[2, 2, 1, 1, 28, 1]);
            desc[7] = 3; // staging
            desc[9] = 0x30000;
            let ct2: unsafe extern "win64" fn(Pv, *const u32, *const u8, *mut Pv) -> HRESULT =
                std::mem::transmute(slot(dev, 5));
            let (mut a, mut b) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(ct2(dev, desc.as_ptr(), std::ptr::null(), &mut a), S_OK);
            assert_eq!(ct2(dev, desc.as_ptr(), std::ptr::null(), &mut b), S_OK);
            let px: Vec<u8> = (1..=16).collect();
            upd(ctx, a, 0, std::ptr::null(), px.as_ptr(), 8, 0);
            let copy: unsafe extern "win64" fn(Pv, Pv, Pv) = std::mem::transmute(slot(ctx, 47));
            copy(ctx, b, a);
            assert_eq!(map(ctx, b, 0, 1, 0, m.as_mut_ptr()), S_OK);
            assert_eq!((m.as_ptr().add(8) as *const u32).read_unaligned(), 8);
            let p = (m.as_ptr() as *const usize).read_unaligned() as *const u8;
            assert_eq!(std::slice::from_raw_parts(p, 16), &px[..]);
            // a sub-rectangle copy: texel (1,1) of a into texel (0,0) of b
            let region: unsafe extern "win64" fn(Pv, Pv, u32, u32, u32, u32, Pv, u32, *const u32) =
                std::mem::transmute(slot(ctx, 46));
            region(ctx, b, 0, 0, 0, 0, a, 0, [1u32, 1, 0, 2, 2, 1].as_ptr());
            assert_eq!(std::slice::from_raw_parts(p, 4), &px[12..16]);
            // An append view's counter: set by CSSetUnorderedAccessViews, read by
            // CopyStructureCount into bytes 4..8 of the first buffer.
            let ctx_pos = |n: &str| {
                super::super::names::IFACES[D3D11_CONTEXT]
                    .slots
                    .split_ascii_whitespace()
                    .position(|m| m == n)
                    .unwrap()
            };
            let sdesc = [64u32, 0, 0x88, 0, 0x40, 16];
            let mut sb = std::ptr::null_mut();
            assert_eq!(cb(dev, sdesc.as_ptr(), std::ptr::null(), &mut sb), S_OK);
            let cu: unsafe extern "win64" fn(Pv, Pv, *const u32, *mut Pv) -> HRESULT =
                std::mem::transmute(slot(dev, 8));
            let udesc = [0u32, 1, 0, 4, 2];
            let mut uav = std::ptr::null_mut();
            assert_eq!(cu(dev, sb, udesc.as_ptr(), &mut uav), S_OK);
            let set_uavs: unsafe extern "win64" fn(Pv, u32, u32, *const Pv, *const u32) =
                std::mem::transmute(slot(ctx, ctx_pos("CSSetUnorderedAccessViews")));
            set_uavs(ctx, 0, 1, &uav, [7u32].as_ptr());
            let csc: unsafe extern "win64" fn(Pv, Pv, u32, Pv) =
                std::mem::transmute(slot(ctx, ctx_pos("CopyStructureCount")));
            csc(ctx, buf, 4, uav);
            assert_eq!(map(ctx, buf, 0, 1, 0, m.as_mut_ptr()), S_OK);
            let p = (m.as_ptr() as *const usize).read_unaligned() as *const u8;
            assert_eq!(std::slice::from_raw_parts(p.add(4), 4), &7u32.to_le_bytes());
            // u32::MAX keeps the count.
            set_uavs(ctx, 0, 1, &uav, [u32::MAX].as_ptr());
            csc(ctx, buf, 0, uav);
            assert_eq!(std::slice::from_raw_parts(p, 4), &7u32.to_le_bytes());
            release(uav);
            release(sb);
            release(buf);
            release(a);
            release(b);
        }
    }

    #[test]
    fn textures_1d_and_3d() {
        unsafe {
            let (mut dev, mut ctx) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(
                D3D11CreateDevice(
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    std::ptr::null(),
                    0,
                    7,
                    &mut dev,
                    std::ptr::null_mut(),
                    &mut ctx
                ),
                S_OK
            );
            type Create = unsafe extern "win64" fn(Pv, *const u32, *const u8, *mut Pv) -> HRESULT;
            let (ct1, ct3) = (
                std::mem::transmute::<usize, Create>(slot(dev, 4)),
                std::mem::transmute::<usize, Create>(slot(dev, 6)),
            );
            // 2x2x3 R8_UNORM (61), two mips; initial data for mip 0 with padded rows and slices.
            let src: Vec<u8> = (0..3 * 2 * 4).map(|i| i as u8).collect(); // pitch 4, slice 8
            let mip1 = [77u8];
            let sd = [
                src.as_ptr() as usize,
                4 | (8 << 32),
                mip1.as_ptr() as usize,
                1 | (1 << 32),
            ];
            let desc3 = [2u32, 2, 3, 2, 61, 0, 0x8, 0, 0];
            let mut t3 = std::ptr::null_mut();
            assert_eq!(
                ct3(dev, desc3.as_ptr(), sd.as_ptr() as *const u8, &mut t3),
                S_OK
            );
            let get_type: unsafe extern "win64" fn(Pv, *mut u32) = std::mem::transmute(slot(t3, 7));
            let mut ty = 0;
            get_type(t3, &mut ty);
            assert_eq!(ty, 4); // D3D11_RESOURCE_DIMENSION_TEXTURE3D
            let get_desc: unsafe extern "win64" fn(Pv, *mut u8) = std::mem::transmute(slot(t3, 10));
            let mut back = [0u32; 9];
            get_desc(t3, back.as_mut_ptr() as *mut u8);
            assert_eq!(back, desc3);
            // Map: rows of 2 bytes, slices of 4, the padding dropped.
            let map: unsafe extern "win64" fn(Pv, Pv, u32, u32, u32, *mut u8) -> HRESULT =
                std::mem::transmute(slot(ctx, 14));
            let mut m = [0u8; 16];
            assert_eq!(map(ctx, t3, 0, 1, 0, m.as_mut_ptr()), S_OK);
            let r = |m: &[u8; 16], o: usize| (m.as_ptr().add(o) as *const u32).read_unaligned();
            assert_eq!((r(&m, 8), r(&m, 12)), (2, 4));
            let p = (m.as_ptr() as *const usize).read_unaligned() as *const u8;
            assert_eq!(
                std::slice::from_raw_parts(p, 12),
                &[0, 1, 4, 5, 8, 9, 12, 13, 16, 17, 20, 21]
            );
            // Mip 1 is 1x1x1 and follows mip 0.
            assert_eq!(map(ctx, t3, 1, 1, 0, m.as_mut_ptr()), S_OK);
            let p1 = (m.as_ptr() as *const usize).read_unaligned() as *const u8;
            assert_eq!(*p1, 77);
            // UpdateSubresource of texel (1, 0) in slices 1..3 (box front 1, back 3).
            let upd: unsafe extern "win64" fn(Pv, Pv, u32, *const u32, *const u8, u32, u32) =
                std::mem::transmute(slot(ctx, 48));
            upd(
                ctx,
                t3,
                0,
                [1u32, 0, 1, 2, 1, 3].as_ptr(),
                [90u8, 0, 91].as_ptr(),
                1,
                2,
            );
            assert_eq!(
                std::slice::from_raw_parts(p, 12),
                &[0, 1, 4, 5, 8, 90, 12, 13, 16, 91, 20, 21]
            );
            // A 1D array texture: 4 texels, 2 slices, RGBA8.
            let desc1 = [4u32, 1, 2, 28, 0, 0x8, 0, 0];
            let mut t1 = std::ptr::null_mut();
            assert_eq!(ct1(dev, desc1.as_ptr(), std::ptr::null(), &mut t1), S_OK);
            get_type(t1, &mut ty);
            assert_eq!(ty, 2); // D3D11_RESOURCE_DIMENSION_TEXTURE1D
            let mut back1 = [0u32; 8];
            get_desc(t1, back1.as_mut_ptr() as *mut u8);
            assert_eq!(back1, desc1);
            assert_eq!(map(ctx, t1, 1, 1, 0, m.as_mut_ptr()), S_OK);
            assert_eq!(r(&m, 8), 16);
            // The interfaces answered follow the dimension.
            let mut o = std::ptr::null_mut();
            assert_eq!(query_interface(t3, &TEXTURE3D_IIDS[2], &mut o), S_OK);
            release(o);
            assert_ne!(query_interface(t3, &TEXTURE_IIDS[2], &mut o), S_OK);
            assert_eq!(query_interface(t1, &TEXTURE1D_IIDS[2], &mut o), S_OK);
            release(o);
            release(t1);
            release(t3);
        }
    }

    #[test]
    fn multithread_and_fences() {
        unsafe {
            let (mut dev, mut ctx) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(
                D3D11CreateDevice(
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    std::ptr::null(),
                    0,
                    7,
                    &mut dev,
                    std::ptr::null_mut(),
                    &mut ctx
                ),
                S_OK
            );
            // ID3D11DeviceContext4 and ID3D11Multithread answer on both objects
            for o in [dev, ctx] {
                let mut mt = std::ptr::null_mut();
                assert_eq!(query_interface(o, &IID_MULTITHREAD, &mut mt), S_OK);
                let set: unsafe extern "win64" fn(Pv, u32) -> u32 =
                    std::mem::transmute(slot(mt, 5));
                let get: unsafe extern "win64" fn(Pv) -> u32 = std::mem::transmute(slot(mt, 6));
                assert_eq!(set(mt, 1), 0);
                assert_eq!(get(mt), 1);
                release(mt);
            }
            let mut c4 = std::ptr::null_mut();
            assert_eq!(query_interface(ctx, &CONTEXT_IIDS[5], &mut c4), S_OK);
            release(c4);
            // a fence signalled by the context wakes a waiting event
            let create: unsafe extern "win64" fn(Pv, u64, u32, *const Guid, *mut Pv) -> HRESULT =
                std::mem::transmute(slot(dev, 68));
            let mut fence = std::ptr::null_mut();
            assert_eq!(create(dev, 5, 0, &IID_FENCE, &mut fence), S_OK);
            let completed: unsafe extern "win64" fn(Pv) -> u64 =
                std::mem::transmute(slot(fence, 8));
            assert_eq!(completed(fence), 5);
            let ev = nativ64::handles::create_event(None, false, false);
            let on: unsafe extern "win64" fn(Pv, u64, usize) -> HRESULT =
                std::mem::transmute(slot(fence, 9));
            assert_eq!(on(fence, 7, ev as usize), S_OK);
            assert_eq!(nativ64::handles::wait(&[ev], false, 0), 0x102);
            let signal: unsafe extern "win64" fn(Pv, Pv, u64) -> HRESULT =
                std::mem::transmute(slot(ctx, 147));
            assert_eq!(signal(ctx, fence, 7), S_OK);
            assert_eq!(completed(fence), 7);
            assert_eq!(nativ64::handles::wait(&[ev], false, 100), 0);
            release(fence);
            release(ctx);
        }
    }

    #[test]
    fn pixel_formats() {
        assert_eq!(
            clear_pixel(87, [1.0, 0.0, 0.0, 1.0]).unwrap(),
            vec![0, 0, 255, 255]
        );
        assert_eq!(to_rgba8(87, &[0, 0, 255, 255]), vec![255, 0, 0, 255]);
        let h = clear_pixel(10, [1.0, 0.0, 0.5, 1.0]).unwrap();
        assert_eq!(u16::from_le_bytes([h[0], h[1]]), 0x3c00);
        assert!((f16_to_f32(f32_to_f16(0.25)) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn event_queries_complete_with_the_work_before_them() {
        let at = |i: usize, n: &str| {
            IFACES[i]
                .slots
                .split_ascii_whitespace()
                .position(|s| s == n)
                .unwrap()
        };
        unsafe {
            let (mut dev, mut ctx) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(
                D3D11CreateDevice(
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    std::ptr::null(),
                    0,
                    7,
                    &mut dev,
                    std::ptr::null_mut(),
                    &mut ctx
                ),
                S_OK
            );
            let create: unsafe extern "win64" fn(Pv, *const u32, *mut Pv) -> HRESULT =
                std::mem::transmute(slot(dev, at(D3D11_DEVICE, "CreateQuery")));
            let mut q = std::ptr::null_mut();
            assert_eq!(create(dev, [0u32, 0].as_ptr(), &mut q), S_OK);
            let size: unsafe extern "win64" fn(Pv) -> u32 =
                std::mem::transmute(slot(q, at(D3D11_QUERY, "GetDataSize")));
            assert_eq!(size(q), 4);
            let end: unsafe extern "win64" fn(Pv, Pv) =
                std::mem::transmute(slot(ctx, at(D3D11_CONTEXT, "End")));
            let get: unsafe extern "win64" fn(Pv, Pv, *mut u8, u32, u32) -> HRESULT =
                std::mem::transmute(slot(ctx, at(D3D11_CONTEXT, "GetData")));
            end(ctx, q);
            // Nothing was recorded since: the GPU has nothing left to do before it.
            let mut done = 0u32;
            let mut r = S_FALSE;
            for _ in 0..1000 {
                r = get(ctx, q, &mut done as *mut u32 as *mut u8, 4, 0);
                if r == S_OK {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert_eq!((r, done), (S_OK, 1));
        }
    }

    #[test]
    fn slots_follow_the_published_order() {
        let pos = |i: usize, n: &str| {
            IFACES[i]
                .slots
                .split_ascii_whitespace()
                .position(|s| s == n)
        };
        assert_eq!(pos(D3D11_DEVICE, "CreateTexture2D"), Some(5));
        assert_eq!(pos(D3D11_DEVICE, "GetImmediateContext"), Some(40));
        assert_eq!(pos(D3D11_CONTEXT, "OMSetRenderTargets"), Some(33));
        assert_eq!(pos(D3D11_CONTEXT, "ClearRenderTargetView"), Some(50));
    }
}
