//! `ID3D12RootSignatureDeserializer`: the object `d3d12_xs!D3D12CreateRootSignatureDeserializer`
//! hands back.
//!
//! The caller is the title's AMD upscaler middleware. Its call site (read from
//! `amd_fidelityfx_upscaler_xbox.dll`, `D3D12CreateRootSignatureDeserializer` at image offset
//! 0x4f88 and the object use right after it) fixes the contract:
//! `(const void *blob, SIZE_T size, REFIID, void **out)`, then `out->lpVtbl->slot3(out)` (slot 3,
//! after `QueryInterface`/`AddRef`/`Release`) returning a `const D3D12_ROOT_SIGNATURE_DESC *`.
//! It passed the interface id `{34ab647b-3cc8-46ac-841b-c0965645c046}` and reads the description
//! as a 1.0 one: `NumParameters` at +0, `pParameters` at +8, each parameter 32 bytes with the
//! union at +8 and `ShaderVisibility` at +0x18, and each descriptor range as 5 words. A
//! `D3D12_ROOT_SIGNATURE_DESC` is `{ u32 NumParameters; const PARAMETER *; u32 NumStaticSamplers;
//! const STATIC_SAMPLER *; u32 Flags }` = 40 bytes on this ABI.
//!
//! The blob is the serialized root signature our own `D3D12SerializeVersionedRootSignature`
//! produces: a DXBC container with one `RTS0` chunk (see [`super::rootsig`]). A bare `RTS0` chunk
//! is accepted too, so a caller that kept only the chunk still works.

use std::ffi::c_void;

use nativ64::com::{
    ComObject, Guid, IUnknownVtbl, E_INVALIDARG, E_NOINTERFACE, E_POINTER, HRESULT, S_OK,
};

use super::rootsig::{self, NativeDescription};

/// `{34ab647b-3cc8-46ac-841b-c0965645c046}`: the interface id the upscaler asks for.
pub const IID_ROOT_SIGNATURE_DESERIALIZER: Guid = Guid::new(
    0x34ab_647b,
    0x3cc8,
    0x46ac,
    [0x84, 0x1b, 0xc0, 0x96, 0x56, 0x45, 0xc0, 0x46],
);

static IIDS: [Guid; 1] = [IID_ROOT_SIGNATURE_DESERIALIZER];

type Obj = ComObject<Vtbl, NativeDescription>;

/// `ID3D12RootSignatureDeserializer`: `IUnknown`, then `GetRootSignatureDesc` at slot 3.
#[repr(C)]
pub struct Vtbl {
    unknown: IUnknownVtbl<Vtbl, NativeDescription>,
    get_root_signature_desc: unsafe extern "win64" fn(*mut Obj) -> *const c_void,
}

/// Slot 3: the description pointer, owned by the object (valid until its last release).
unsafe extern "win64" fn get_root_signature_desc(this: *mut Obj) -> *const c_void {
    (*this).data.as_ptr()
}

static VTBL: Vtbl = Vtbl {
    unknown: IUnknownVtbl::new(),
    get_root_signature_desc,
};

/// `D3D12CreateRootSignatureDeserializer(blob, size, iid, out)`.
///
/// # Safety
/// `blob` names `size` readable bytes; `iid` and `out` are NULL or valid.
pub unsafe fn create(
    blob: *const u8,
    size: usize,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    *out = std::ptr::null_mut();
    if blob.is_null() || size == 0 || iid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller promises `size` readable bytes at `blob`.
    let bytes = unsafe { std::slice::from_raw_parts(blob, size) };
    let Some(description) =
        rootsig::deserialize(bytes).or_else(|| rootsig::deserialize_chunk(bytes))
    else {
        return E_INVALIDARG;
    };
    if *iid != IID_ROOT_SIGNATURE_DESERIALIZER {
        return E_NOINTERFACE;
    }
    *out = Obj::create(&VTBL, &IIDS, description.native_description()).cast();
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d3d12::rootsig::{
        Binding, Parameter, Range, RootSignature, StaticSampler, VERSION_1_0, VERSION_1_1,
    };
    use nativ64::com::{add_ref, release, IID_IUNKNOWN};

    /// The description as the caller reads it: parameter union at +8, ranges at +16.
    #[repr(C)]
    struct RawDesc {
        parameters: u32,
        _pad0: u32,
        parameter_list: *const u8,
        samplers: u32,
        _pad1: u32,
        sampler_list: *const u8,
        flags: u32,
        _pad2: u32,
    }
    const _: () = assert!(std::mem::size_of::<RawDesc>() == 40);

    fn sample(version: u32) -> RootSignature {
        RootSignature {
            version,
            parameters: vec![
                Parameter {
                    visibility: 0,
                    binding: Binding::Table(vec![
                        Range {
                            kind: 0,
                            count: 4,
                            base_register: 1,
                            space: 0,
                            flags: 0,
                            offset: 0,
                        },
                        Range {
                            kind: 2,
                            count: 1,
                            base_register: 2,
                            space: 1,
                            flags: 0,
                            offset: 4,
                        },
                    ]),
                },
                Parameter {
                    visibility: 1,
                    binding: Binding::Constants {
                        register: 3,
                        space: 2,
                        count: 4,
                    },
                },
                Parameter {
                    visibility: 3,
                    binding: Binding::Descriptor {
                        kind: 2,
                        register: 4,
                        space: 5,
                        flags: 0,
                    },
                },
            ],
            samplers: vec![StaticSampler {
                words: [
                    0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                ],
                flags: 0,
            }],
            flags: 0x1c,
        }
    }

    unsafe fn desc_of(obj: *mut c_void) -> *const RawDesc {
        let vtbl = *(obj as *const *const usize);
        let get: unsafe extern "win64" fn(*mut c_void) -> *const c_void =
            std::mem::transmute(*vtbl.add(3));
        get(obj).cast()
    }

    #[test]
    fn the_description_is_the_versioned_one() {
        for version in [VERSION_1_0, VERSION_1_1] {
            let rs = sample(version);
            let blob = rs.serialize();
            unsafe {
                let mut out = std::ptr::null_mut();
                assert_eq!(
                    create(
                        blob.as_ptr(),
                        blob.len(),
                        &IID_ROOT_SIGNATURE_DESERIALIZER,
                        &mut out
                    ),
                    S_OK
                );
                assert!(!out.is_null());
                let d = &*desc_of(out);
                assert_eq!(d.parameters, 3);
                assert_eq!(d.samplers, 1);
                assert_eq!(d.flags, 0x1c);
                // table parameter: two 20-byte ranges, union at +8 and the pointer at +16
                let p = d.parameter_list;
                assert_eq!(p.cast::<u32>().read_unaligned(), 0);
                assert_eq!(p.add(8).cast::<u32>().read_unaligned(), 2);
                let ranges = p.add(16).cast::<*const u8>().read_unaligned();
                let range = |n: usize| ranges.add(n * 20);
                assert_eq!(range(0).cast::<u32>().read_unaligned(), 0);
                assert_eq!(range(0).add(4).cast::<u32>().read_unaligned(), 4);
                assert_eq!(range(0).add(8).cast::<u32>().read_unaligned(), 1);
                assert_eq!(range(0).add(16).cast::<u32>().read_unaligned(), 0);
                assert_eq!(range(1).cast::<u32>().read_unaligned(), 2);
                assert_eq!(range(1).add(16).cast::<u32>().read_unaligned(), 4);
                // constants parameter
                let c = p.add(32);
                assert_eq!(c.cast::<u32>().read_unaligned(), 1);
                assert_eq!(c.add(8).cast::<u32>().read_unaligned(), 3);
                assert_eq!(c.add(12).cast::<u32>().read_unaligned(), 2);
                assert_eq!(c.add(16).cast::<u32>().read_unaligned(), 4);
                assert_eq!(c.add(24).cast::<u32>().read_unaligned(), 1);
                // root descriptor parameter
                let r = p.add(64);
                assert_eq!(r.cast::<u32>().read_unaligned(), 2);
                assert_eq!(r.add(8).cast::<u32>().read_unaligned(), 4);
                assert_eq!(r.add(12).cast::<u32>().read_unaligned(), 5);
                assert_eq!(r.add(24).cast::<u32>().read_unaligned(), 3);
                // static sampler: 13 words, version-specific flags dropped
                let s = d.sampler_list;
                for (k, want) in [
                    0x11u32, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                ]
                .iter()
                .enumerate()
                {
                    assert_eq!(s.add(k * 4).cast::<u32>().read_unaligned(), *want);
                }
                // the object is a COM object: QI, refcount and release
                let vtbl = *(out as *const *const usize);
                let mut out2 = std::ptr::null_mut();
                let qi: unsafe extern "win64" fn(
                    *mut c_void,
                    *const Guid,
                    *mut *mut c_void,
                ) -> i32 = std::mem::transmute(*vtbl);
                assert_eq!(qi(out, &IID_IUNKNOWN, &mut out2), S_OK);
                assert_eq!(out2, out);
                let rel: unsafe extern "win64" fn(*mut c_void) -> u32 =
                    std::mem::transmute(*vtbl.add(2));
                assert_eq!(rel(out), 1);
                assert_eq!(rel(out), 0);
            }
        }
    }

    #[test]
    fn a_bare_rts0_chunk_is_accepted() {
        let rs = sample(VERSION_1_0);
        let chunk = rs.serialize_chunk();
        unsafe {
            let mut out = std::ptr::null_mut();
            assert_eq!(
                create(
                    chunk.as_ptr(),
                    chunk.len(),
                    &IID_ROOT_SIGNATURE_DESERIALIZER,
                    &mut out
                ),
                S_OK
            );
            let d = &*desc_of(out);
            assert_eq!(d.parameters, 3);
            release::<Vtbl, NativeDescription>(out as *mut Obj);
        }
    }

    #[test]
    fn bad_arguments_are_refused() {
        let rs = sample(VERSION_1_0);
        let blob = rs.serialize();
        let other = Guid::new(9, 9, 9, [9; 8]);
        unsafe {
            let mut out = std::ptr::dangling_mut::<c_void>();
            assert_eq!(
                create(
                    blob.as_ptr(),
                    blob.len(),
                    &IID_ROOT_SIGNATURE_DESERIALIZER,
                    std::ptr::null_mut()
                ),
                E_POINTER
            );
            assert_eq!(
                create(
                    std::ptr::null(),
                    10,
                    &IID_ROOT_SIGNATURE_DESERIALIZER,
                    &mut out
                ),
                E_INVALIDARG
            );
            assert!(out.is_null());
            assert_eq!(
                create(blob.as_ptr(), 0, &IID_ROOT_SIGNATURE_DESERIALIZER, &mut out),
                E_INVALIDARG
            );
            assert_eq!(
                create(blob.as_ptr(), blob.len(), std::ptr::null(), &mut out),
                E_INVALIDARG
            );
            assert_eq!(
                create(blob.as_ptr(), blob.len(), &other, &mut out),
                E_NOINTERFACE
            );
            assert!(out.is_null());
            let garbage = [0u8; 64];
            assert_eq!(
                create(
                    garbage.as_ptr(),
                    garbage.len(),
                    &IID_ROOT_SIGNATURE_DESERIALIZER,
                    &mut out
                ),
                E_INVALIDARG
            );
            assert!(out.is_null());
            // a refcount of the successful path to keep the test symmetric
            let mut good = std::ptr::null_mut();
            assert_eq!(
                create(
                    blob.as_ptr(),
                    blob.len(),
                    &IID_ROOT_SIGNATURE_DESERIALIZER,
                    &mut good
                ),
                S_OK
            );
            assert_eq!(add_ref::<Vtbl, NativeDescription>(good as *mut Obj), 2);
            assert_eq!(release::<Vtbl, NativeDescription>(good as *mut Obj), 1);
            assert_eq!(release::<Vtbl, NativeDescription>(good as *mut Obj), 0);
        }
    }
}
