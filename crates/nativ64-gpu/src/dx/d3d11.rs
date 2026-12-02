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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

type Pv = *mut c_void;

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
/// `ID3D11DeviceChild`, then `ID3D11DeviceContext` .. `ID3D11DeviceContext3`.
static CONTEXT_IIDS: [Guid; 4] = [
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
];
/// `ID3D11DeviceChild`, `ID3D11Resource`, `ID3D11Texture2D`, `ID3D11Texture2D1`.
static TEXTURE_IIDS: [Guid; 4] = [
    IID_CHILD,
    g(
        0xdc8e63f3,
        0xd12b,
        0x4952,
        [0xb4, 0x7b, 0x5e, 0x45, 0x02, 0x6a, 0x86, 0x2b],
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
    unsafe fn new(dev: Pv) -> Child {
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
    rtvs: Mutex<[usize; 8]>,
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

#[derive(Clone, Copy, Default, Debug)]
pub struct TexDesc {
    pub width: u32,
    pub height: u32,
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
    desc: Mutex<TexDesc>,
    /// Pixels of mip 0, array slice 0 (only render targets and back buffers have any).
    pixels: Mutex<Vec<u8>>,
}

#[repr(C)]
pub struct Rtv {
    child: Child,
    tex: usize,
    format: u32,
}
impl Drop for Rtv {
    fn drop(&mut self) {
        // SAFETY: the reference `create_rtv` took.
        unsafe { release_nonnull(self.tex) };
    }
}

// ----------------------------------------------------------------------------- pixels

fn bytes_per_pixel(format: u32) -> usize {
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
fn to_rgba8(format: u32, src: &[u8]) -> Vec<u8> {
    let n = src.len() / bytes_per_pixel(format).max(1);
    let mut out = vec![0u8; n * 4];
    for i in 0..n {
        let o = &mut out[i * 4..i * 4 + 4];
        match format {
            28..=29 => o.copy_from_slice(&src[i * 4..i * 4 + 4]),
            87 | 88 | 91 | 93 => {
                o.copy_from_slice(&[src[i * 4 + 2], src[i * 4 + 1], src[i * 4], 255])
            }
            24 => {
                let p = u32::from_le_bytes(src[i * 4..i * 4 + 4].try_into().unwrap());
                o.copy_from_slice(&[
                    (((p & 0x3ff) * 255 + 511) / 1023) as u8,
                    ((((p >> 10) & 0x3ff) * 255 + 511) / 1023) as u8,
                    ((((p >> 20) & 0x3ff) * 255 + 511) / 1023) as u8,
                    255,
                ]);
            }
            10 => {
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

fn new_pixels(d: &TexDesc, render: bool) -> Vec<u8> {
    let len = d.width as usize * d.height as usize * bytes_per_pixel(d.format);
    if render && len <= MAX_PIXELS {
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

unsafe fn make_texture(dev: Pv, d: TexDesc, render: bool) -> *mut Obj<Tex> {
    Obj::new(
        D3D11_TEXTURE2D,
        texture_vt(),
        &TEXTURE_IIDS,
        Tex {
            child: Child::new(dev),
            pixels: Mutex::new(new_pixels(&d, render)),
            desc: Mutex::new(d),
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
        mips: 1,
        array: 1,
        format,
        samples: 1,
        usage: 0,
        bind: 0x20, // render target
        cpu: 0,
        misc: 0,
    };
    Some(make_texture(dev, d, true) as Pv)
}

/// The back buffer as R, G, B, A bytes.
pub unsafe fn backbuffer_rgba(tex: Pv) -> Option<(u32, u32, Vec<u8>)> {
    let t = data_of::<Tex>(tex, D3D11_TEXTURE2D)?;
    let d = *t.desc.lock().ok()?;
    let px = t.pixels.lock().ok()?;
    if px.is_empty() {
        return None;
    }
    Some((d.width, d.height, to_rgba8(d.format, &px)))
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

unsafe extern "win64" fn t_get_type(_t: Pv, out: *mut u32) {
    if !out.is_null() {
        *out = 3; // D3D11_RESOURCE_DIMENSION_TEXTURE2D
    }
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
    let f = [
        d.width, d.height, d.mips, d.array, d.format, d.samples, 0, d.usage, d.bind, d.cpu, d.misc,
    ];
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
unsafe extern "win64" fn set_private(
    _t: Pv,
    _g: *const Guid,
    _n: u32,
    _d: *const c_void,
) -> HRESULT {
    S_OK
}
unsafe extern "win64" fn set_private_if(_t: Pv, _g: *const Guid, _o: Pv) -> HRESULT {
    S_OK
}

fn child_methods() -> Vec<(&'static str, usize)> {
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
fn dummy_vt(kind: usize) -> &'static [usize] {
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
    CreateBuffer(d, i) => D3D11_BUFFER;
    CreateTexture1D(d, i) => D3D11_TEXTURE1D;
    CreateTexture3D(d, i) => D3D11_TEXTURE3D;
    CreateShaderResourceView(r, d) => D3D11_SHADERRESOURCEVIEW;
    CreateUnorderedAccessView(r, d) => D3D11_UNORDEREDACCESSVIEW;
    CreateDepthStencilView(r, d) => D3D11_DEPTHSTENCILVIEW;
    CreateInputLayout(d, n, b, l) => D3D11_INPUTLAYOUT;
    CreateVertexShader(b, l, c) => D3D11_VERTEXSHADER;
    CreateGeometryShader(b, l, c) => D3D11_GEOMETRYSHADER;
    CreatePixelShader(b, l, c) => D3D11_PIXELSHADER;
    CreateHullShader(b, l, c) => D3D11_HULLSHADER;
    CreateDomainShader(b, l, c) => D3D11_DOMAINSHADER;
    CreateComputeShader(b, l, c) => D3D11_COMPUTESHADER;
    CreateClassLinkage() => D3D11_CLASSLINKAGE;
    CreateBlendState(d) => D3D11_BLENDSTATE;
    CreateDepthStencilState(d) => D3D11_DEPTHSTENCILSTATE;
    CreateRasterizerState(d) => D3D11_RASTERIZERSTATE;
    CreateSamplerState(d) => D3D11_SAMPLERSTATE;
    CreateQuery(d) => D3D11_QUERY;
    CreatePredicate(d) => D3D11_PREDICATE;
    CreateCounter(d) => D3D11_COUNTER;
}

// ----------------------------------------------------------------------------- device

static DEVICE_VT: Table = Table::new();

fn device_vt() -> &'static [usize] {
    DEVICE_VT.get(|| {
        let o = [
            ("CreateBuffer", CreateBuffer as *const () as usize),
            ("CreateTexture1D", CreateTexture1D as *const () as usize),
            ("CreateTexture2D", d_create_texture2d as *const () as usize),
            ("CreateTexture3D", CreateTexture3D as *const () as usize),
            (
                "CreateShaderResourceView",
                CreateShaderResourceView as *const () as usize,
            ),
            (
                "CreateUnorderedAccessView",
                CreateUnorderedAccessView as *const () as usize,
            ),
            ("CreateRenderTargetView", d_create_rtv as *const () as usize),
            (
                "CreateDepthStencilView",
                CreateDepthStencilView as *const () as usize,
            ),
            ("CreateInputLayout", CreateInputLayout as *const () as usize),
            (
                "CreateVertexShader",
                CreateVertexShader as *const () as usize,
            ),
            (
                "CreateGeometryShader",
                CreateGeometryShader as *const () as usize,
            ),
            ("CreatePixelShader", CreatePixelShader as *const () as usize),
            ("CreateHullShader", CreateHullShader as *const () as usize),
            (
                "CreateDomainShader",
                CreateDomainShader as *const () as usize,
            ),
            (
                "CreateComputeShader",
                CreateComputeShader as *const () as usize,
            ),
            (
                "CreateClassLinkage",
                CreateClassLinkage as *const () as usize,
            ),
            ("CreateBlendState", CreateBlendState as *const () as usize),
            (
                "CreateDepthStencilState",
                CreateDepthStencilState as *const () as usize,
            ),
            (
                "CreateRasterizerState",
                CreateRasterizerState as *const () as usize,
            ),
            (
                "CreateSamplerState",
                CreateSamplerState as *const () as usize,
            ),
            ("CreateQuery", CreateQuery as *const () as usize),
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
            ("CreateBlendState1", CreateBlendState as *const () as usize),
            (
                "CreateRasterizerState1",
                CreateRasterizerState as *const () as usize,
            ),
            ("GetImmediateContext2", d_immediate as *const () as usize),
            ("CreateTexture2D1", d_create_texture2d as *const () as usize),
            (
                "CreateRasterizerState2",
                CreateRasterizerState as *const () as usize,
            ),
            (
                "CreateShaderResourceView1",
                CreateShaderResourceView as *const () as usize,
            ),
            (
                "CreateUnorderedAccessView1",
                CreateUnorderedAccessView as *const () as usize,
            ),
            (
                "CreateRenderTargetView1",
                d_create_rtv as *const () as usize,
            ),
            ("CreateQuery1", CreateQuery as *const () as usize),
            ("GetImmediateContext3", d_immediate as *const () as usize),
        ];
        vtable(D3D11_DEVICE, &o)
    })
}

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
            ("ClearState", c_clear_state as *const () as usize),
            ("Flush", c_flush as *const () as usize),
            ("GetType", c_get_type as *const () as usize),
            ("GetContextFlags", c_flags as *const () as usize),
        ];
        vtable(D3D11_CONTEXT, &o)
    })
}

unsafe fn device_hook(h: *mut Hdr, iid: &Guid) -> Option<*mut Hdr> {
    // The DXGI view of the device.
    if super::dxgi::DEVICE_IIDS.contains(iid) {
        return Some(super::dxgi::new_device(h as Pv));
    }
    None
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
        },
    );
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
    _init: Pv,
    out: *mut Pv,
) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    let r = |o: usize| (desc.add(o) as *const u32).read_unaligned();
    let d = TexDesc {
        width: r(0),
        height: r(4),
        mips: r(8),
        array: r(12),
        format: r(16),
        samples: r(20),
        usage: r(28),
        bind: r(32),
        cpu: r(36),
        misc: r(40),
    };
    if d.width == 0 || d.height == 0 || d.format == 0 {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return S_FALSE;
    }
    // Only render targets are drawn into (and shown); the rest keep no pixels yet.
    let render = d.bind & 0x20 != 0;
    if !render {
        note_once("CreateTexture2D (no pixels kept)");
    }
    *out = make_texture(t, d, render) as Pv;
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
    *out = if format == 0 { 0 } else { 0x000F_FFFF };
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
        2 => put(4, 0x000F_FFFF),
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

unsafe extern "win64" fn c_set_rtvs(t: Pv, n: u32, views: *const Pv, _dsv: Pv) {
    let Some(c) = data_of::<Ctx>(t, D3D11_CONTEXT) else {
        return;
    };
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
}
unsafe extern "win64" fn c_clear_state(t: Pv) {
    c_set_rtvs(t, 0, std::ptr::null(), std::ptr::null_mut());
}
unsafe extern "win64" fn c_flush(_t: Pv) {}
unsafe extern "win64" fn c_get_type(_t: Pv) -> u32 {
    0 // D3D11_DEVICE_CONTEXT_IMMEDIATE
}
unsafe extern "win64" fn c_flags(_t: Pv) -> u32 {
    0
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
            assert_eq!(&px[..4], &[255, 128, 0, 255]);
            assert_eq!(px.len(), 4 * 2 * 4);
            // a shader is a placeholder that can be released
            let mut vs = std::ptr::null_mut();
            let cvs: unsafe extern "win64" fn(Pv, usize, usize, usize, *mut Pv) -> HRESULT =
                std::mem::transmute(slot(dev, 12));
            assert_eq!(cvs(dev, 0, 0, 0, &mut vs), S_OK);
            assert_eq!(release(vs), 0);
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
