//! Execution tests: hand-assembled DXBC programs are translated, run on a Vulkan device
//! (`NATIV64_SPIRV_RUN=1`, `NATIV64_SPIRV_DEVICE=<name>`) and compared bit for bit with the
//! results the Direct3D 11 rules give, computed here on the host.

use super::container::{self, parse};
use super::decode::{self, build::*, opcode_name, ty};
use super::harness::{dev, Res};
use super::translate::{translate, translate_with};

// ------------------------------------------------------------------ a tiny assembler

const TEMP: u32 = ty::TEMP;

pub fn opc(name: &str) -> u32 {
    (0..218)
        .find(|&o| opcode_name(o) == Some(name))
        .unwrap_or_else(|| panic!("unknown opcode {name}"))
}

/// Whole-register source `rN.xyzw`.
pub fn r(n: u32) -> Vec<u32> {
    swz(TEMP, [0, 1, 2, 3], &[n])
}

/// Swizzled temp source.
pub fn rs(n: u32, s: [u32; 4]) -> Vec<u32> {
    swz(TEMP, s, &[n])
}

/// One-component source `rN.c` (select-1 mode).
pub fn rc(n: u32, c: u32) -> Vec<u32> {
    sc(TEMP, c, &[n])
}

pub fn sc(t: u32, c: u32, idx: &[u32]) -> Vec<u32> {
    let mut v = vec![2 | 2 << 2 | c << 4 | t << 12 | (idx.len() as u32) << 20];
    v.extend_from_slice(idx);
    v
}

/// Destination `rN.mask`.
pub fn rd(n: u32, m: u32) -> Vec<u32> {
    mask(TEMP, m, &[n])
}

pub fn null() -> Vec<u32> {
    vec![ty::NULL << 12]
}

/// Scalar immediate `l(x)`.
pub fn l1(x: u32) -> Vec<u32> {
    vec![1 | ty::IMMEDIATE32 << 12, x]
}

/// Four-component immediate.
pub fn l4(x: [u32; 4]) -> Vec<u32> {
    let mut v = vec![2 | ty::IMMEDIATE32 << 12];
    v.extend_from_slice(&x);
    v
}

pub fn fl(x: f32) -> Vec<u32> {
    l1(x.to_bits())
}

fn modif(mut o: Vec<u32>, m: u32) -> Vec<u32> {
    o[0] |= 1 << 31;
    o.insert(1, 1 | m << 6);
    o
}

pub fn neg(o: Vec<u32>) -> Vec<u32> {
    modif(o, 1)
}

pub fn abs(o: Vec<u32>) -> Vec<u32> {
    modif(o, 2)
}

/// `-|x|`.
pub fn absneg(o: Vec<u32>) -> Vec<u32> {
    modif(o, 3)
}

/// An instruction by name with its operands.
pub fn i(name: &str, ops: &[Vec<u32>]) -> Vec<u32> {
    ic(name, 0, ops)
}

/// With control bits (already shifted: bit 0 of `ctl` is token bit 11).
pub fn ic(name: &str, ctl: u32, ops: &[Vec<u32>]) -> Vec<u32> {
    let refs: Vec<&[u32]> = ops.iter().map(|o| &o[..]).collect();
    op(opc(name), ctl, &refs, &[])
}

/// Saturated instruction.
pub fn isat(name: &str, ops: &[Vec<u32>]) -> Vec<u32> {
    ic(name, 4, ops)
}

/// A register declaration operand: type and register number.
pub fn reg(t: u32, n: u32) -> Vec<u32> {
    vec![t << 12 | 1 << 20, n]
}

pub fn dcl(name: &str, ctl: u32, ops: &[Vec<u32>], imm: &[u32]) -> Vec<u32> {
    let refs: Vec<&[u32]> = ops.iter().map(|o| &o[..]).collect();
    op(opc(name), ctl, &refs, imm)
}

pub const X: u32 = 1;
pub const Y: u32 = 2;
pub const Z: u32 = 4;
pub const W: u32 = 8;
pub const XYZW: u32 = 15;

pub const THREAD_ID: u32 = ty::THREAD_ID;

/// The assembled container of a compute shader.
pub fn cs(insts: &[Vec<u32>]) -> Vec<u8> {
    container::build(&[(b"SHEX", shex(5, 5, insts))])
}

pub fn spirv_of(bytes: &[u8]) -> Vec<u32> {
    let c = parse(bytes).unwrap();
    let p = decode::decode(c.program().unwrap()).unwrap();
    translate(&c, &p).unwrap_or_else(|e| panic!("refused: {e}"))
}

/// The common prologue of the ALU tests: `r1` is the case's four dwords read from `t0`,
/// `r2` is stored to `u0` afterwards; `r0.x` is the byte offset of the case.
fn alu_program(body: Vec<Vec<u32>>) -> Vec<u8> {
    let mut v = vec![
        dcl("dcl_resource_raw", 0, &[reg(ty::RESOURCE, 0)], &[]),
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_input", 0, &[mask(THREAD_ID, X, &[])], &[]),
        dcl("dcl_temps", 0, &[], &[8]),
        dcl("dcl_thread_group", 0, &[], &[64, 1, 1]),
        i("ishl", &[rd(0, X), sc(THREAD_ID, 0, &[]), l1(4)]),
        i(
            "ld_raw",
            &[rd(1, XYZW), rc(0, 0), swz(ty::RESOURCE, [0, 1, 2, 3], &[0])],
        ),
    ];
    v.extend(body);
    v.push(i("store_raw", &[mask(ty::UAV, XYZW, &[0]), rc(0, 0), r(2)]));
    v.push(i("ret", &[]));
    cs(&v)
}

pub type Case = ([u32; 4], [u32; 4]);

/// Runs `body` (reads `r1`, writes `r2`) over every case's input and compares. Skipped when
/// the device tests are not enabled.
pub fn alu(name: &str, body: Vec<Vec<u32>>, cases: &[Case]) {
    alu_with(name, body, cases, false)
}

pub fn alu_with(name: &str, body: Vec<Vec<u32>>, cases: &[Case], ftz: bool) {
    let Some(g) = dev() else { return };
    let g = g.as_ref().unwrap_or_else(|e| panic!("{e}"));
    let bytes = alu_program(body);
    let words = if ftz {
        let c = parse(&bytes).unwrap();
        let p = decode::decode(c.program().unwrap()).unwrap();
        translate_with(&c, &p, true).unwrap()
    } else {
        spirv_of(&bytes)
    };
    let groups = cases.len().div_ceil(64).max(1);
    let mut input = vec![0u32; groups * 64 * 4];
    for (k, (a, _)) in cases.iter().enumerate() {
        input[4 * k..4 * k + 4].copy_from_slice(a);
    }
    let out = g
        .run(
            &words,
            [groups as u32, 1, 1],
            &[Res::Srv(0, input), Res::Uav(0, vec![0; groups * 64 * 4])],
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    let mut bad = Vec::new();
    for (k, (a, want)) in cases.iter().enumerate() {
        let got = &out[0][4 * k..4 * k + 4];
        // a NaN result matches any NaN: D3D11 does not fix the payload
        let same = |g: u32, w: u32| g == w || (is_nan(g) && is_nan(w));
        if !got.iter().zip(want).all(|(&g, &w)| same(g, w)) {
            bad.push(format!("in {a:08x?} want {want:08x?} got {got:08x?}"));
        }
    }
    assert!(
        bad.is_empty(),
        "{name}: {} mismatches\n{}",
        bad.len(),
        bad.join("\n")
    );
}

fn is_nan(x: u32) -> bool {
    x & 0x7fff_ffff > 0x7f80_0000
}

/// A case whose result is in `.x` only (the other lanes zero).
pub fn c1(a: [u32; 4], x: u32) -> Case {
    (a, [x, 0, 0, 0])
}

fn f(x: f32) -> u32 {
    x.to_bits()
}

const NAN: u32 = 0x7fc0_0000;
const INF: u32 = 0x7f80_0000;
const NINF: u32 = 0xff80_0000;
const DEN: u32 = 0x0000_0001; // smallest denormal
const T: u32 = 0xffff_ffff;

/// `r2.x = op(r1.x, r1.y)` style helpers.
fn bin(name: &str) -> Vec<Vec<u32>> {
    vec![i(name, &[rd(2, X), rc(1, 0), rc(1, 1)])]
}

fn un(name: &str) -> Vec<Vec<u32>> {
    vec![i(name, &[rd(2, X), rc(1, 0)])]
}

// ------------------------------------------------------------------ memory and moves

#[test]
fn raw_roundtrip_and_mov() {
    alu(
        "mov",
        vec![i("mov", &[rd(2, XYZW), rs(1, [3, 2, 1, 0])])],
        &[
            ([1, 2, 3, 4], [4, 3, 2, 1]),
            (
                [0xdead_beef, 0x7fc0_0001, 0x0000_0001, 0x8000_0000],
                [0x8000_0000, 1, 0x7fc0_0001, 0xdead_beef],
            ),
        ],
    );
}

#[test]
fn movc_swapc() {
    alu(
        "movc",
        vec![i("movc", &[rd(2, X), rc(1, 0), rc(1, 1), rc(1, 2)])],
        &[
            c1([0, 10, 20, 0], 20),
            c1([1, 10, 20, 0], 10),
            c1([0x8000_0000, 10, 20, 0], 10),
            c1([NAN, 10, 20, 0], 10),
        ],
    );
    alu(
        "swapc",
        vec![i(
            "swapc",
            &[rd(2, X), rd(2, Y), rc(1, 0), rc(1, 1), rc(1, 2)],
        )],
        &[
            ([0, 10, 20, 0], [10, 20, 0, 0]),
            ([5, 10, 20, 0], [20, 10, 0, 0]),
        ],
    );
}

// ------------------------------------------------------------------ float arithmetic

#[test]
fn float_basic() {
    let cases = |op: fn(f32, f32) -> f32| -> Vec<Case> {
        [
            (1.5f32, 2.25f32),
            (-3.0, 0.5),
            (1e30, 1e30),
            (0.0, -0.0),
            (-0.0, -0.0),
        ]
        .iter()
        .map(|&(a, b)| c1([f(a), f(b), 0, 0], f(op(a, b))))
        .collect()
    };
    alu("add", bin("add"), &cases(|a, b| a + b));
    alu("mul", bin("mul"), &cases(|a, b| a * b));
    alu("div", bin("div"), &cases(|a, b| a / b));
    alu(
        "mad",
        vec![i("mad", &[rd(2, X), rc(1, 0), rc(1, 1), rc(1, 2)])],
        &[
            c1([f(2.0), f(3.0), f(4.0), 0], f(10.0)),
            c1([f(-1.5), f(2.0), f(0.5), 0], f(-2.5)),
        ],
    );
    alu(
        "neg_abs",
        vec![
            i("mov", &[rd(2, X), neg(rc(1, 0))]),
            i("mov", &[rd(2, Y), abs(rc(1, 0))]),
            i("mov", &[rd(2, Z), absneg(rc(1, 0))]),
            i("add", &[rd(2, W), neg(rc(1, 0)), l1(0)]),
        ],
        &[
            ([f(-2.0), 0, 0, 0], [f(2.0), f(2.0), f(-2.0), f(2.0)]),
            ([f(3.0), 0, 0, 0], [f(-3.0), f(3.0), f(-3.0), f(-3.0)]),
            // data movement keeps NaN payloads and denormals
            ([NAN | 5, 0, 0, 0], [NAN, NAN, NAN, NAN]),
        ],
    );
}

#[test]
fn float_unary() {
    let one = |name: &str, g: fn(f32) -> f32, xs: &[f32]| {
        let cases: Vec<Case> = xs.iter().map(|&x| c1([f(x), 0, 0, 0], f(g(x)))).collect();
        alu(name, un(name), &cases);
    };
    one("frc", |x| x - x.floor(), &[1.25, -1.25, 0.0, 3.0, -0.5]);
    one("round_z", f32::trunc, &[1.7, -1.7, 0.5, -0.5, 2.0]);
    one("round_ni", f32::floor, &[1.7, -1.7, 0.5, -0.5, 2.0]);
    one("round_pi", f32::ceil, &[1.2, -1.2, 0.5, -0.5, 2.0]);
    one(
        "round_ne",
        f32::round_ties_even,
        &[0.5, 1.5, 2.5, -0.5, -1.5, 1.4, 1.6],
    );
    one("sqrt", f32::sqrt, &[4.0, 9.0, 0.0, 2.25]);
    one("rcp", |x| 1.0 / x, &[2.0, 4.0, 0.5, -8.0]);
    one("rsq", |x| 1.0 / x.sqrt(), &[4.0, 16.0, 0.25]);
    // sqrt/rcp/rsq of the special values
    alu(
        "special",
        vec![
            i("sqrt", &[rd(2, X), rc(1, 0)]),
            i("rcp", &[rd(2, Y), rc(1, 0)]),
            i("rsq", &[rd(2, Z), rc(1, 0)]),
        ],
        &[
            ([f(0.0), 0, 0, 0], [f(0.0), INF, INF, 0]),
            ([f(-0.0), 0, 0, 0], [f(-0.0), NINF, NINF, 0]),
            ([INF, 0, 0, 0], [INF, 0, 0, 0]),
            ([f(-1.0), 0, 0, 0], [NAN, f(-1.0), NAN, 0]),
        ],
    );
}

#[test]
fn float_minmax_nan() {
    // D3D11: when one operand is a NaN the other is returned
    alu(
        "minmax",
        vec![
            i("min", &[rd(2, X), rc(1, 0), rc(1, 1)]),
            i("max", &[rd(2, Y), rc(1, 0), rc(1, 1)]),
        ],
        &[
            ([f(1.0), f(2.0), 0, 0], [f(1.0), f(2.0), 0, 0]),
            ([NAN, f(2.0), 0, 0], [f(2.0), f(2.0), 0, 0]),
            ([f(1.0), NAN, 0, 0], [f(1.0), f(1.0), 0, 0]),
            ([NINF, INF, 0, 0], [NINF, INF, 0, 0]),
        ],
    );
}

#[test]
fn float_compare() {
    let all = ["eq", "ne", "lt", "ge"];
    let body: Vec<_> = all
        .iter()
        .enumerate()
        .map(|(k, n)| i(n, &[rd(2, 1 << k), rc(1, 0), rc(1, 1)]))
        .collect();
    let want = |a: f32, b: f32| {
        let m = |c: bool| if c { T } else { 0 };
        [m(a == b), m(a != b), m(a < b), m(a >= b)]
    };
    let cases: Vec<Case> = [
        (1.0f32, 2.0f32),
        (2.0, 1.0),
        (1.0, 1.0),
        (0.0, -0.0),
        (f32::NAN, 1.0),
        (f32::NAN, f32::NAN),
    ]
    .iter()
    .map(|&(a, b)| ([f(a), f(b), 0, 0], want(a, b)))
    .collect();
    alu("fcmp", body, &cases);
}

#[test]
fn saturate() {
    alu(
        "sat",
        vec![
            isat("mov", &[rd(2, X), rc(1, 0)]),
            isat("add", &[rd(2, Y), rc(1, 0), l1(0)]),
            isat("mul", &[rd(2, Z), rc(1, 0), fl(2.0)]),
        ],
        &[
            ([f(0.5), 0, 0, 0], [f(0.5), f(0.5), f(1.0), 0]),
            ([f(-3.0), 0, 0, 0], [0, 0, 0, 0]),
            ([f(7.0), 0, 0, 0], [f(1.0), f(1.0), f(1.0), 0]),
            // a NaN saturates to zero
            ([NAN, 0, 0, 0], [0, 0, 0, 0]),
            ([INF, 0, 0, 0], [f(1.0), f(1.0), f(1.0), 0]),
            ([NINF, 0, 0, 0], [0, 0, 0, 0]),
        ],
    );
}

#[test]
fn float_denormals() {
    // Data movement keeps denormals. A device with `shaderDenormFlushToZeroFloat32` runs the
    // module with the D3D11 flush of arithmetic operands and results; others compute exactly.
    let Some(g) = dev() else { return };
    let ftz = g.as_ref().map(|d| d.ftz32).unwrap_or(false);
    drop(g);
    let mut body = vec![
        i("mov", &[rd(2, X), rc(1, 0)]),
        i("add", &[rd(2, Y), rc(1, 0), l1(0)]),
        i("mul", &[rd(2, Z), rc(1, 0), fl(1.0)]),
    ];
    if ftz {
        // a denormal result
        body.push(i("mul", &[rd(2, W), rc(1, 1), fl(0.5)]));
    }
    let min_normal = 0x0080_0000;
    let (a, b) = if ftz { (0, 0) } else { (DEN, 0) };
    alu_with(
        "denorm",
        body,
        &[([DEN, min_normal, 0, 0], [DEN, a, a, b])],
        ftz,
    );
}

#[test]
fn dot_products() {
    alu(
        "dp",
        vec![
            i("dp2", &[rd(2, X), rs(1, [0, 1, 0, 0]), rs(1, [2, 3, 0, 0])]),
            i(
                "dp3",
                &[rd(2, Y), r(1), l4([f(1.0), f(2.0), f(3.0), f(0.0)])],
            ),
            i(
                "dp4",
                &[rd(2, Z), r(1), l4([f(1.0), f(1.0), f(1.0), f(1.0)])],
            ),
        ],
        &[(
            [f(1.0), f(2.0), f(3.0), f(4.0)],
            [f(1.0 * 3.0 + 2.0 * 4.0), f(1.0 + 4.0 + 9.0), f(10.0), 0],
        )],
    );
}

// ------------------------------------------------------------------ conversions

#[test]
fn float_to_int() {
    alu(
        "ftoi",
        un("ftoi"),
        &[
            c1([f(1.9), 0, 0, 0], 1),
            c1([f(-1.9), 0, 0, 0], (-1i32) as u32),
            c1([f(0.0), 0, 0, 0], 0),
            c1([NAN, 0, 0, 0], 0),
            c1([f(3e9), 0, 0, 0], i32::MAX as u32),
            c1([f(-3e9), 0, 0, 0], i32::MIN as u32),
            c1([INF, 0, 0, 0], i32::MAX as u32),
            c1([NINF, 0, 0, 0], i32::MIN as u32),
            c1([DEN, 0, 0, 0], 0),
        ],
    );
    alu(
        "ftou",
        un("ftou"),
        &[
            c1([f(1.9), 0, 0, 0], 1),
            c1([f(-1.9), 0, 0, 0], 0),
            c1([f(-1e10), 0, 0, 0], 0),
            c1([NAN, 0, 0, 0], 0),
            c1([f(3e9), 0, 0, 0], 3_000_000_000),
            c1([f(5e9), 0, 0, 0], u32::MAX),
            c1([INF, 0, 0, 0], u32::MAX),
            c1([NINF, 0, 0, 0], 0),
        ],
    );
    alu(
        "itof",
        un("itof"),
        &[
            c1([5, 0, 0, 0], f(5.0)),
            c1([(-7i32) as u32, 0, 0, 0], f(-7.0)),
            c1([i32::MIN as u32, 0, 0, 0], f(-2147483648.0)),
            c1([0x7fff_ffff, 0, 0, 0], f(2147483648.0)),
        ],
    );
    alu(
        "utof",
        un("utof"),
        &[
            c1([5, 0, 0, 0], f(5.0)),
            c1([0xffff_ffff, 0, 0, 0], f(4294967296.0)),
            c1([0x8000_0000, 0, 0, 0], f(2147483648.0)),
        ],
    );
}

#[test]
fn half_conversions() {
    alu(
        "f32tof16",
        un("f32tof16"),
        &[
            c1([f(1.0), 0, 0, 0], 0x3c00),
            c1([f(-2.0), 0, 0, 0], 0xc000),
            c1([f(0.0), 0, 0, 0], 0),
            c1([f(-0.0), 0, 0, 0], 0x8000),
            c1([f(65504.0), 0, 0, 0], 0x7bff),
            c1([f(1e10), 0, 0, 0], 0x7c00),
            c1([f(-1e10), 0, 0, 0], 0xfc00),
            c1([INF, 0, 0, 0], 0x7c00),
            c1([NINF, 0, 0, 0], 0xfc00),
            // the smallest f16 denormal and a value below it
            c1([f(5.9604645e-8), 0, 0, 0], 1),
            c1([f(1e-9), 0, 0, 0], 0),
            // 1 + 2^-11 is halfway between 1.0 and the next f16: ties to even
            c1([f(1.0 + 1.0 / 2048.0), 0, 0, 0], 0x3c00),
            c1([f(1.0 + 3.0 / 2048.0), 0, 0, 0], 0x3c02),
        ],
    );
    // NaN converts to a NaN half
    alu(
        "f32tof16_nan",
        vec![
            i("f32tof16", &[rd(2, X), rc(1, 0)]),
            i("and", &[rd(2, Y), rc(2, 0), l1(0x7c00)]),
            i("and", &[rd(2, Z), rc(2, 0), l1(0x03ff)]),
            i("ine", &[rd(2, Z), rc(2, 2), l1(0)]),
            i("mov", &[rd(2, X), l1(0)]),
        ],
        &[([NAN, 0, 0, 0], [0, 0x7c00, T, 0])],
    );
    alu(
        "f16tof32",
        un("f16tof32"),
        &[
            c1([0x3c00, 0, 0, 0], f(1.0)),
            c1([0xc000, 0, 0, 0], f(-2.0)),
            c1([0x7bff, 0, 0, 0], f(65504.0)),
            c1([0x7c00, 0, 0, 0], INF),
            c1([0xfc00, 0, 0, 0], NINF),
            c1([0x0001, 0, 0, 0], f(5.9604645e-8)),
            c1([0x8000, 0, 0, 0], f(-0.0)),
            // only the low 16 bits matter
            c1([0xffff_3c00, 0, 0, 0], f(1.0)),
        ],
    );
}

// ------------------------------------------------------------------ integer arithmetic

#[test]
fn int_basic() {
    let cases = |g: fn(u32, u32) -> u32| -> Vec<Case> {
        [
            (1u32, 2u32),
            (0xffff_ffff, 1),
            (0x8000_0000, 0x8000_0000),
            (123456, 7890),
            (5, 0),
        ]
        .iter()
        .map(|&(a, b)| c1([a, b, 0, 0], g(a, b)))
        .collect()
    };
    alu("iadd", bin("iadd"), &cases(|a, b| a.wrapping_add(b)));
    alu("and", bin("and"), &cases(|a, b| a & b));
    alu("or", bin("or"), &cases(|a, b| a | b));
    alu("xor", bin("xor"), &cases(|a, b| a ^ b));
    alu(
        "imin",
        bin("imin"),
        &cases(|a, b| (a as i32).min(b as i32) as u32),
    );
    alu(
        "imax",
        bin("imax"),
        &cases(|a, b| (a as i32).max(b as i32) as u32),
    );
    alu("umin", bin("umin"), &cases(|a, b| a.min(b)));
    alu("umax", bin("umax"), &cases(|a, b| a.max(b)));
    alu(
        "ilt",
        bin("ilt"),
        &cases(|a, b| if (a as i32) < b as i32 { T } else { 0 }),
    );
    alu(
        "ige",
        bin("ige"),
        &cases(|a, b| if (a as i32) >= b as i32 { T } else { 0 }),
    );
    alu("ult", bin("ult"), &cases(|a, b| if a < b { T } else { 0 }));
    alu("uge", bin("uge"), &cases(|a, b| if a >= b { T } else { 0 }));
    alu("ieq", bin("ieq"), &cases(|a, b| if a == b { T } else { 0 }));
    alu("ine", bin("ine"), &cases(|a, b| if a != b { T } else { 0 }));
    alu("not", un("not"), &cases(|a, _| !a));
    alu("ineg", un("ineg"), &cases(|a, _| a.wrapping_neg()));
    alu(
        "imad",
        vec![i("imad", &[rd(2, X), rc(1, 0), rc(1, 1), rc(1, 2)])],
        &[
            c1([3, 4, 5, 0], 17),
            c1([0xffff_ffff, 2, 1, 0], 0xffff_ffff),
            c1([0x10000, 0x10000, 7, 0], 7),
        ],
    );
    alu(
        "umad",
        vec![i("umad", &[rd(2, X), rc(1, 0), rc(1, 1), rc(1, 2)])],
        &[
            c1([3, 4, 5, 0], 17),
            c1([0xffff_ffff, 0xffff_ffff, 3, 0], 4),
        ],
    );
}

#[test]
fn int_multiply_wide() {
    // imul/umul write the high word then the low word
    alu(
        "umul",
        vec![i("umul", &[rd(2, X), rd(2, Y), rc(1, 0), rc(1, 1)])],
        &[
            ([0xffff_ffff, 0xffff_ffff, 0, 0], [0xffff_fffe, 1, 0, 0]),
            ([0x10000, 0x10000, 0, 0], [1, 0, 0, 0]),
            ([3, 5, 0, 0], [0, 15, 0, 0]),
        ],
    );
    alu(
        "imul",
        vec![i("imul", &[rd(2, X), rd(2, Y), rc(1, 0), rc(1, 1)])],
        &[
            ([(-1i32) as u32, (-1i32) as u32, 0, 0], [0, 1, 0, 0]),
            (
                [(-3i32) as u32, 5, 0, 0],
                [0xffff_ffff, (-15i32) as u32, 0, 0],
            ),
            ([0x4000_0000, 4, 0, 0], [1, 0, 0, 0]),
        ],
    );
    // a null high destination
    alu(
        "umul_null",
        vec![i("umul", &[null(), rd(2, X), rc(1, 0), rc(1, 1)])],
        &[c1([0xffff_ffff, 2, 0, 0], 0xffff_fffe)],
    );
}

#[test]
fn int_divide() {
    alu(
        "udiv",
        vec![i("udiv", &[rd(2, X), rd(2, Y), rc(1, 0), rc(1, 1)])],
        &[
            ([17, 5, 0, 0], [3, 2, 0, 0]),
            ([0xffff_ffff, 2, 0, 0], [0x7fff_ffff, 1, 0, 0]),
            // division by zero gives all ones for the quotient and the remainder
            ([17, 0, 0, 0], [T, T, 0, 0]),
            ([0, 0, 0, 0], [T, T, 0, 0]),
        ],
    );
    alu(
        "udiv_quot_only",
        vec![i("udiv", &[rd(2, X), null(), rc(1, 0), rc(1, 1)])],
        &[c1([100, 7, 0, 0], 14)],
    );
    alu(
        "udiv_rem_only",
        vec![i("udiv", &[null(), rd(2, X), rc(1, 0), rc(1, 1)])],
        &[c1([100, 7, 0, 0], 2)],
    );
}

#[test]
fn int_shifts() {
    // the shift count uses its low five bits
    let cases = |g: fn(u32, u32) -> u32| -> Vec<Case> {
        [
            (1u32, 0u32),
            (1, 31),
            (1, 32),
            (1, 33),
            (0x8000_0000, 31),
            (0x8000_0000, 32),
            (0xf0f0_f0f0, 36),
            (5, 0xffff_ffe3),
        ]
        .iter()
        .map(|&(a, b)| c1([a, b, 0, 0], g(a, b)))
        .collect()
    };
    alu("ishl", bin("ishl"), &cases(|a, b| a << (b & 31)));
    alu("ushr", bin("ushr"), &cases(|a, b| a >> (b & 31)));
    alu(
        "ishr",
        bin("ishr"),
        &cases(|a, b| ((a as i32) >> (b & 31)) as u32),
    );
}

#[test]
fn bit_fields() {
    // bfi dst, width, offset, insert, base
    let bfi = |w: u32, o: u32, ins: u32, base: u32| {
        let (w, o) = (w & 31, o & 31);
        let m = (((1u64 << w) - 1) as u32) << o;
        ((ins << o) & m) | (base & !m)
    };
    let mut cases = Vec::new();
    for &(w, o, ins, base) in &[
        (4u32, 8u32, 0xabcd_ef12u32, 0x1234_5678u32),
        (0, 5, 0xffff_ffff, 0x0f0f_0f0f),
        (32, 0, 0xffff_ffff, 0),
        (33, 1, 0xff, 0),
        (8, 28, 0xffff_ffff, 0),
        (31, 31, 0xffff_ffff, 0),
    ] {
        cases.push(c1([w, o, ins, base], bfi(w, o, ins, base)));
    }
    alu(
        "bfi",
        vec![i(
            "bfi",
            &[rd(2, X), rc(1, 0), rc(1, 1), rc(1, 2), rc(1, 3)],
        )],
        &cases,
    );
    let ubfe = |w: u32, o: u32, x: u32| {
        let (w, o) = (w & 31, o & 31);
        let m = ((1u64 << w) - 1) as u32;
        (x >> o) & m
    };
    let ibfe = |w: u32, o: u32, x: u32| -> u32 {
        let (w, o) = (w & 31, o & 31);
        if w == 0 {
            0
        } else if w + o < 32 {
            (((x << (32 - (w + o))) as i32) >> (32 - w)) as u32
        } else {
            ((x as i32) >> o) as u32
        }
    };
    let ins = [
        (8u32, 4u32, 0x1234_5678u32),
        (4, 28, 0xffff_ffff),
        (0, 7, 0xffff_ffff),
        (8, 28, 0xf000_0000),
        (4, 4, 0x0000_00f0),
        (4, 4, 0x0000_0070),
        (32, 0, 0x8000_0001),
        (31, 1, 0x8000_0000),
        (5, 29, 0x8000_0000),
    ];
    let cu: Vec<Case> = ins
        .iter()
        .map(|&(w, o, x)| c1([w, o, x, 0], ubfe(w, o, x)))
        .collect();
    let ci: Vec<Case> = ins
        .iter()
        .map(|&(w, o, x)| c1([w, o, x, 0], ibfe(w, o, x)))
        .collect();
    alu(
        "ubfe",
        vec![i("ubfe", &[rd(2, X), rc(1, 0), rc(1, 1), rc(1, 2)])],
        &cu,
    );
    alu(
        "ibfe",
        vec![i("ibfe", &[rd(2, X), rc(1, 0), rc(1, 1), rc(1, 2)])],
        &ci,
    );
}

#[test]
fn bit_scans() {
    let xs = [
        0u32,
        1,
        2,
        0x8000_0000,
        0xffff_ffff,
        0x0001_0000,
        0x7fff_ffff,
        0x0000_00f0,
        0xfffe_0000,
    ];
    let hi = |x: u32| if x == 0 { T } else { x.leading_zeros() };
    let lo = |x: u32| if x == 0 { T } else { x.trailing_zeros() };
    let shi = |x: u32| {
        let s = x as i32;
        if s == 0 || s == -1 {
            T
        } else if s > 0 {
            s.leading_zeros()
        } else {
            (!s).leading_zeros()
        }
    };
    let mk = |g: &dyn Fn(u32) -> u32| -> Vec<Case> {
        xs.iter().map(|&x| c1([x, 0, 0, 0], g(x))).collect()
    };
    alu("firstbit_hi", un("firstbit_hi"), &mk(&hi));
    alu("firstbit_lo", un("firstbit_lo"), &mk(&lo));
    alu("firstbit_shi", un("firstbit_shi"), &mk(&shi));
    alu("countbits", un("countbits"), &mk(&|x| x.count_ones()));
    alu("bfrev", un("bfrev"), &mk(&|x| x.reverse_bits()));
}

#[test]
fn write_masks_and_swizzles() {
    // only the masked components change; the others keep their value
    alu(
        "mask",
        vec![
            i("mov", &[rd(2, XYZW), l4([7, 7, 7, 7])]),
            i("mov", &[rd(2, Y | W), rs(1, [3, 2, 1, 0])]),
        ],
        &[([1, 2, 3, 4], [7, 3, 7, 1])],
    );
    alu(
        "swizzle_replicate",
        vec![i("mov", &[rd(2, XYZW), rs(1, [2, 2, 0, 1])])],
        &[([1, 2, 3, 4], [3, 3, 1, 2])],
    );
}

// ------------------------------------------------------------------ buffers

/// Runs a compute program over `groups` and returns the content of its `Uav`/`UavImage`
/// resources; `None` when the device tests are off.
pub fn exec(
    name: &str,
    insts: Vec<Vec<u32>>,
    groups: [u32; 3],
    res: &[Res],
) -> Option<Vec<Vec<u32>>> {
    let g = dev()?;
    let g = g.as_ref().unwrap_or_else(|e| panic!("{e}"));
    let words = spirv_of(&cs(&insts));
    Some(
        g.run(&words, groups, res)
            .unwrap_or_else(|e| panic!("{name}: {e}")),
    )
}

fn check(name: &str, got: &[u32], want: &[u32]) {
    let bad: Vec<String> = want
        .iter()
        .zip(got)
        .enumerate()
        .filter(|(_, (w, g))| w != g)
        .map(|(k, (w, g))| format!("[{k}] want {w:#x} got {g:#x}"))
        .collect();
    assert!(
        bad.is_empty() && got.len() >= want.len(),
        "{name}: {} mismatches\n{}",
        bad.len(),
        bad.join("\n")
    );
}

const SENT: u32 = 0xaaaa_aaaa;

#[test]
fn raw_buffer_access() {
    let data: Vec<u32> = (100..132).collect();
    let imm = |a, b, c, d| l4([a, b, c, d]);
    let mut p = vec![
        dcl("dcl_resource_raw", 0, &[reg(ty::RESOURCE, 0)], &[]),
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_temps", 0, &[], &[4]),
        dcl("dcl_thread_group", 0, &[], &[1, 1, 1]),
    ];
    let t0 = |s| swz(ty::RESOURCE, s, &[0]);
    let st = |m, at: u32, v: Vec<u32>| i("store_raw", &[mask(ty::UAV, m, &[0]), l1(at), v]);
    p.extend([
        i("ld_raw", &[rd(0, XYZW), l1(8), t0([0, 1, 2, 3])]),
        st(XYZW, 0, r(0)),
        i("ld_raw", &[rd(0, XYZW), l1(8), t0([3, 2, 1, 0])]),
        st(XYZW, 16, r(0)),
        // partial mask: the swizzle picks the dwords after the offset
        i("ld_raw", &[rd(0, X | Y), l1(4), t0([1, 0, 0, 0])]),
        st(XYZW, 32, r(0)),
        // a store takes a prefix mask
        st(X | Y, 48, imm(7, 8, 9, 10)),
        st(X, 60, imm(55, 0, 0, 0)),
        // out of range: reads give zero, writes are dropped
        i("ld_raw", &[rd(0, XYZW), l1(0x1000), t0([0, 1, 2, 3])]),
        st(XYZW, 64, r(0)),
        i("ld_raw", &[rd(0, XYZW), l1(116), t0([0, 1, 2, 3])]),
        st(XYZW, 80, r(0)),
        st(XYZW, 0x1000, imm(1, 2, 3, 4)),
        st(XYZW, 120, imm(11, 12, 13, 14)),
        i("ret", &[]),
    ]);
    let Some(out) = exec(
        "raw",
        p,
        [1, 1, 1],
        &[Res::Srv(0, data), Res::Uav(0, vec![SENT; 32])],
    ) else {
        return;
    };
    let mut want = vec![SENT; 32];
    want[0..4].copy_from_slice(&[102, 103, 104, 105]);
    want[4..8].copy_from_slice(&[105, 104, 103, 102]);
    // word 1 + swizzle (1, 0): x <- word 2, y <- word 1; z, w keep r0 = (105, 104, 103, 102)
    want[8..12].copy_from_slice(&[102, 101, 103, 102]);
    want[12..14].copy_from_slice(&[7, 8]);
    want[15] = 55;
    want[16..20].copy_from_slice(&[0, 0, 0, 0]);
    want[20..24].copy_from_slice(&[129, 130, 131, 0]);
    want[30..32].copy_from_slice(&[11, 12]);
    check("raw", &out[0], &want);
}

#[test]
fn structured_buffer_access() {
    let data: Vec<u32> = (1000..1020).collect();
    let mut p = vec![
        dcl("dcl_resource_structured", 0, &[reg(ty::RESOURCE, 1)], &[20]),
        dcl("dcl_uav_structured", 0, &[reg(ty::UAV, 1)], &[20]),
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_temps", 0, &[], &[4]),
        dcl("dcl_thread_group", 0, &[], &[1, 1, 1]),
    ];
    let t1 = |s| swz(ty::RESOURCE, s, &[1]);
    let u1 = |s| swz(ty::UAV, s, &[1]);
    let out = |m, at: u32, v: Vec<u32>| i("store_raw", &[mask(ty::UAV, m, &[0]), l1(at), v]);
    p.extend([
        i(
            "ld_structured",
            &[rd(0, XYZW), l1(2), l1(4), t1([0, 1, 2, 3])],
        ),
        out(XYZW, 0, r(0)),
        i(
            "ld_structured",
            &[rd(0, X | Y), l1(3), l1(12), t1([1, 0, 0, 0])],
        ),
        out(X | Y, 16, r(0)),
        i(
            "store_structured",
            &[
                mask(ty::UAV, X | Y | Z, &[1]),
                l1(1),
                l1(8),
                l4([7, 8, 9, 10]),
            ],
        ),
        i(
            "ld_structured",
            &[rd(0, XYZW), l1(1), l1(4), u1([0, 1, 2, 3])],
        ),
        out(XYZW, 32, r(0)),
        // element 4 does not exist
        i(
            "ld_structured",
            &[rd(0, XYZW), l1(4), l1(0), t1([0, 1, 2, 3])],
        ),
        out(XYZW, 48, r(0)),
        i(
            "store_structured",
            &[mask(ty::UAV, X, &[1]), l1(9), l1(0), l1(5)],
        ),
        i("ret", &[]),
    ]);
    let Some(res) = exec(
        "structured",
        p,
        [1, 1, 1],
        &[
            Res::Srv(1, data),
            Res::Uav(1, vec![SENT; 20]),
            Res::Uav(0, vec![SENT; 16]),
        ],
    ) else {
        return;
    };
    let mut want = vec![SENT; 20];
    want[7..10].copy_from_slice(&[7, 8, 9]);
    check("structured u1", &res[0], &want);
    let mut want = vec![SENT; 16];
    want[0..4].copy_from_slice(&[1011, 1012, 1013, 1014]);
    want[4..6].copy_from_slice(&[1019, 1018]);
    want[8..12].copy_from_slice(&[SENT, 7, 8, 9]);
    want[12..16].copy_from_slice(&[0; 4]);
    check("structured out", &res[1], &want);
}

#[test]
fn atomics_single_thread() {
    let u0 = |_: ()| reg(ty::UAV, 0);
    let mut p = vec![
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 1)], &[]),
        dcl("dcl_temps", 0, &[], &[4]),
        dcl("dcl_thread_group", 0, &[], &[1, 1, 1]),
    ];
    let mut k = 0u32;
    let mut step = |p: &mut Vec<Vec<u32>>, name: &str, args: &[u32]| {
        let mut ops = vec![rd(0, X), sc(ty::UAV, 0, &[0]), l1(0)];
        let _ = u0;
        ops[1] = swz(ty::UAV, [0, 0, 0, 0], &[0]);
        for a in args {
            ops.push(l1(*a));
        }
        p.push(i(name, &ops));
        p.push(i(
            "store_raw",
            &[mask(ty::UAV, X, &[1]), l1(4 * k), rc(0, 0)],
        ));
        k += 1;
    };
    step(&mut p, "imm_atomic_iadd", &[5]);
    step(&mut p, "imm_atomic_and", &[0x1c]);
    step(&mut p, "imm_atomic_or", &[0x100]);
    step(&mut p, "imm_atomic_xor", &[0xff]);
    step(&mut p, "imm_atomic_umax", &[0x2000]);
    step(&mut p, "imm_atomic_umin", &[5]);
    step(&mut p, "imm_atomic_imax", &[0xffff_fff0]);
    step(&mut p, "imm_atomic_imin", &[0xffff_fff0]);
    step(&mut p, "imm_atomic_exch", &[77]);
    step(&mut p, "imm_atomic_cmp_exch", &[77, 99]);
    step(&mut p, "imm_atomic_cmp_exch", &[1, 5]);
    p.push(i(
        "atomic_iadd",
        &[swz(ty::UAV, [0; 4], &[0]), l1(0), l1(1)],
    ));
    p.push(i("ret", &[]));
    let Some(res) = exec(
        "atomics",
        p,
        [1, 1, 1],
        &[
            Res::Uav(0, vec![0x0f, 0, 0, 0]),
            Res::Uav(1, vec![SENT; 16]),
        ],
    ) else {
        return;
    };
    check("atomic memory", &res[0], &[100]);
    check(
        "atomic returns",
        &res[1],
        &[
            0x0f,
            0x14,
            0x14,
            0x114,
            0x1eb,
            0x2000,
            5,
            5,
            0xffff_fff0,
            77,
            99,
        ],
    );
}

#[test]
fn atomics_many_threads() {
    let mut p = vec![
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 1)], &[]),
        dcl("dcl_input", 0, &[mask(THREAD_ID, X, &[])], &[]),
        dcl("dcl_temps", 0, &[], &[4]),
        dcl("dcl_thread_group", 0, &[], &[64, 1, 1]),
    ];
    p.extend([
        i(
            "imm_atomic_iadd",
            &[rd(0, X), swz(ty::UAV, [0; 4], &[0]), l1(0), l1(1)],
        ),
        i("ishl", &[rd(1, X), sc(THREAD_ID, 0, &[]), l1(2)]),
        i("store_raw", &[mask(ty::UAV, X, &[1]), rc(1, 0), rc(0, 0)]),
        i("ret", &[]),
    ]);
    let Some(res) = exec(
        "atomics_many",
        p,
        [2, 1, 1],
        &[Res::Uav(0, vec![0]), Res::Uav(1, vec![SENT; 128])],
    ) else {
        return;
    };
    assert_eq!(res[0][0], 128);
    let mut got = res[1].clone();
    got.sort();
    assert_eq!(got, (0..128).collect::<Vec<u32>>());
}

#[test]
fn group_shared_memory() {
    let mut p = vec![
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_tgsm_raw", 0, &[reg(ty::TGSM, 0)], &[64 * 4]),
        dcl("dcl_tgsm_structured", 0, &[reg(ty::TGSM, 1)], &[8, 64]),
        dcl("dcl_input", 0, &[mask(ty::ID_IN_GROUP_FLAT, X, &[])], &[]),
        dcl("dcl_temps", 0, &[], &[4]),
        dcl("dcl_thread_group", 0, &[], &[64, 1, 1]),
    ];
    let g0 = |s: [u32; 4]| swz(ty::TGSM, s, &[0]);
    let g1 = |s: [u32; 4]| swz(ty::TGSM, s, &[1]);
    let tid = || sc(ty::ID_IN_GROUP_FLAT, 0, &[]);
    p.extend([
        i("ishl", &[rd(0, X), tid(), l1(2)]),
        // g0[tid] = tid * 2; g1[tid] = { tid + 1000, tid + 2000 }
        i("imul", &[null(), rd(1, X), tid(), l1(2)]),
        i("store_raw", &[mask(ty::TGSM, X, &[0]), rc(0, 0), rc(1, 0)]),
        i("iadd", &[rd(1, Y), tid(), l1(1000)]),
        i("iadd", &[rd(1, Z), tid(), l1(2000)]),
        i(
            "store_structured",
            &[
                mask(ty::TGSM, X | Y, &[1]),
                tid(),
                l1(0),
                rs(1, [1, 2, 0, 0]),
            ],
        ),
        // sync_g_t: group barrier with group-shared memory
        ic("sync", 3, &[]),
        // read the mirrored thread's slots
        i("iadd", &[rd(2, X), l1(63), neg(tid())]),
        i("ishl", &[rd(2, Y), rc(2, 0), l1(2)]),
        i("ld_raw", &[rd(3, X), rc(2, 1), g0([0, 0, 0, 0])]),
        i(
            "ld_structured",
            &[rd(3, Y | Z), rc(2, 0), l1(0), g1([0, 0, 1, 1])],
        ),
        // out[tid] = (g0[63 - tid], g1[63 - tid].xy)
        i("ishl", &[rd(2, W), tid(), l1(4)]),
        i(
            "store_raw",
            &[
                mask(ty::UAV, X | Y | Z, &[0]),
                rc(2, 3),
                rs(3, [0, 1, 2, 2]),
            ],
        ),
        i("ret", &[]),
    ]);
    // `imul null, r1.x` is a pure low multiply
    let Some(res) = exec("tgsm", p, [1, 1, 1], &[Res::Uav(0, vec![SENT; 64 * 4])]) else {
        return;
    };
    let mut want = vec![SENT; 64 * 4];
    for t in 0..64u32 {
        let m = 63 - t;
        let k = 4 * t as usize;
        want[k] = m * 2;
        want[k + 1] = m + 1000;
        want[k + 2] = m + 2000;
    }
    check("tgsm", &res[0], &want);
}

#[test]
fn group_shared_atomics() {
    let mut p = vec![
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_tgsm_raw", 0, &[reg(ty::TGSM, 0)], &[16]),
        dcl("dcl_input", 0, &[mask(ty::ID_IN_GROUP_FLAT, X, &[])], &[]),
        dcl("dcl_temps", 0, &[], &[4]),
        dcl("dcl_thread_group", 0, &[], &[64, 1, 1]),
    ];
    let tid = || sc(ty::ID_IN_GROUP_FLAT, 0, &[]);
    let g0 = || swz(ty::TGSM, [0; 4], &[0]);
    p.extend([
        // thread 0 clears the counter, everybody adds its id, then thread 0 stores the sum
        i("ieq", &[rd(0, X), tid(), l1(0)]),
        // `if_nz`: bit 18 of the token
        ic("if", 1 << 7, &[rc(0, 0)]),
        i("store_raw", &[mask(ty::TGSM, X, &[0]), l1(0), l1(0)]),
        i("endif", &[]),
        ic("sync", 3, &[]),
        i("atomic_iadd", &[g0(), l1(0), tid()]),
        ic("sync", 3, &[]),
        i("ld_raw", &[rd(1, X), l1(0), g0()]),
        i("ishl", &[rd(1, Y), tid(), l1(2)]),
        i("store_raw", &[mask(ty::UAV, X, &[0]), rc(1, 1), rc(1, 0)]),
        i("ret", &[]),
    ]);
    let Some(res) = exec("tgsm_atomic", p, [1, 1, 1], &[Res::Uav(0, vec![0; 64])]) else {
        return;
    };
    assert!(res[0].iter().all(|&x| x == 63 * 64 / 2), "{:?}", res[0]);
}

#[test]
fn typed_uav_load_store() {
    let mut p = vec![
        dcl("dcl_uav_typed", 3, &[reg(ty::UAV, 1)], &[0x4444]),
        dcl("dcl_uav_typed", 3, &[reg(ty::UAV, 2)], &[0x4444]),
        dcl("dcl_input", 0, &[mask(THREAD_ID, X | Y, &[])], &[]),
        dcl("dcl_temps", 0, &[], &[4]),
        dcl("dcl_thread_group", 0, &[], &[4, 4, 1]),
    ];
    p.extend([
        i("mov", &[rd(1, X), sc(THREAD_ID, 0, &[])]),
        i("mov", &[rd(1, Y), sc(THREAD_ID, 1, &[])]),
        i(
            "ld_uav_typed",
            &[
                rd(0, XYZW),
                rs(1, [0, 1, 0, 0]),
                swz(ty::UAV, [0, 1, 2, 3], &[1]),
            ],
        ),
        // the transposed texel gets the loaded value
        i(
            "store_uav_typed",
            &[mask(ty::UAV, XYZW, &[2]), rs(1, [1, 0, 0, 0]), r(0)],
        ),
        i("ret", &[]),
    ]);
    let src: Vec<u32> = (500..516).collect();
    let Some(res) = exec(
        "typed_uav",
        p,
        [1, 1, 1],
        &[
            Res::UavImage {
                slot: 1,
                format: ash::vk::Format::R32_UINT,
                size: [4, 4],
                texels: src,
            },
            Res::UavImage {
                slot: 2,
                format: ash::vk::Format::R32_UINT,
                size: [4, 4],
                texels: vec![0; 16],
            },
        ],
    ) else {
        return;
    };
    let mut want = vec![0u32; 16];
    for y in 0..4 {
        for x in 0..4 {
            want[x * 4 + y] = 500 + (y * 4 + x) as u32;
        }
    }
    check("typed uav", &res[1], &want);
}

#[test]
fn typed_uav_atomics() {
    let mut p = vec![
        dcl("dcl_uav_typed", 3, &[reg(ty::UAV, 1)], &[0x4444]),
        dcl("dcl_input", 0, &[mask(THREAD_ID, X | Y, &[])], &[]),
        dcl("dcl_temps", 0, &[], &[4]),
        dcl("dcl_thread_group", 0, &[], &[4, 4, 1]),
    ];
    p.extend([
        i("and", &[rd(1, X), sc(THREAD_ID, 0, &[]), l1(1)]),
        i("mov", &[rd(1, Y), l1(0)]),
        i(
            "atomic_iadd",
            &[swz(ty::UAV, [0, 1, 2, 3], &[1]), rs(1, [0, 1, 0, 0]), l1(1)],
        ),
        i("ret", &[]),
    ]);
    let Some(res) = exec(
        "typed_atomics",
        p,
        [1, 1, 1],
        &[Res::UavImage {
            slot: 1,
            format: ash::vk::Format::R32_UINT,
            size: [4, 4],
            texels: vec![0; 16],
        }],
    ) else {
        return;
    };
    let mut want = vec![0u32; 16];
    want[0] = 8;
    want[1] = 8;
    check("typed atomics", &res[0], &want);
}

// ------------------------------------------------------------------ textures

const RGBA32F: ash::vk::Format = ash::vk::Format::R32G32B32A32_SFLOAT;

/// A 4x4 float texture with three levels; every texel is distinct.
fn test_texture(slot: u32) -> Res {
    let mip0: Vec<[u32; 4]> = (0..16u32)
        .map(|k| {
            let (x, y) = ((k % 4) as f32, (k / 4) as f32);
            [
                f(x + 1.0),
                f(y + 1.0),
                f(10.0 * k as f32),
                f(100.0 + k as f32),
            ]
        })
        .collect();
    let mip1: Vec<[u32; 4]> = (0..4u32)
        .map(|k| {
            let (x, y) = ((k % 2) as f32, (k / 2) as f32);
            [
                f(50.0 + x),
                f(60.0 + y),
                f(70.0 + k as f32),
                f(80.0 + k as f32),
            ]
        })
        .collect();
    let mip2 = vec![[f(7.0), f(8.0), f(9.0), f(10.0)]];
    let flat = |l: Vec<[u32; 4]>| -> Vec<u32> { l.into_iter().flatten().collect() };
    Res::Tex2d {
        slot,
        format: RGBA32F,
        size: [4, 4],
        levels: vec![flat(mip0), flat(mip1), flat(mip2)],
    }
}

fn t0(s: [u32; 4]) -> Vec<u32> {
    swz(ty::RESOURCE, s, &[0])
}

fn s0() -> Vec<u32> {
    reg(ty::SAMPLER, 0)
}

/// Runs `ops` (each ends with its result in `r0`) and stores every `r0` to `u0` at 16 bytes a
/// step; returns the stored dwords.
fn texture_run(name: &str, ops: Vec<Vec<Vec<u32>>>, linear: bool) -> Option<Vec<u32>> {
    let mut p = vec![
        dcl("dcl_resource", 3, &[reg(ty::RESOURCE, 0)], &[0x5555]),
        dcl("dcl_sampler", 0, &[reg(ty::SAMPLER, 0)], &[]),
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_temps", 0, &[], &[4]),
        dcl("dcl_thread_group", 0, &[], &[1, 1, 1]),
    ];
    let n = ops.len();
    for (k, body) in ops.into_iter().enumerate() {
        p.extend(body);
        p.push(i(
            "store_raw",
            &[mask(ty::UAV, XYZW, &[0]), l1(16 * k as u32), r(0)],
        ));
    }
    p.push(i("ret", &[]));
    let res = exec(
        name,
        p,
        [1, 1, 1],
        &[
            test_texture(0),
            Res::Sampler {
                slot: 0,
                linear,
                compare: false,
            },
            Res::Uav(0, vec![SENT; 4 * n]),
        ],
    )?;
    Some(res[0].clone())
}

fn texel0(x: u32, y: u32) -> [u32; 4] {
    let k = (y * 4 + x) as f32;
    [
        f(x as f32 + 1.0),
        f(y as f32 + 1.0),
        f(10.0 * k),
        f(100.0 + k),
    ]
}

fn compare4(name: &str, got: &[u32], want: &[[u32; 4]]) {
    let flat: Vec<u32> = want.iter().flatten().copied().collect();
    check(name, got, &flat);
}

#[test]
fn texture_ld() {
    let ld = |c: [u32; 4], s: [u32; 4]| vec![i("ld", &[rd(0, XYZW), l4(c), t0(s)])];
    let Some(got) = texture_run(
        "ld",
        vec![
            ld([0, 0, 0, 0], [0, 1, 2, 3]),
            ld([3, 2, 0, 0], [0, 1, 2, 3]),
            ld([1, 3, 0, 0], [3, 2, 1, 0]),
            // level 1 and 2
            ld([1, 0, 1, 0], [0, 1, 2, 3]),
            ld([0, 0, 2, 0], [0, 1, 2, 3]),
            // out of range reads zero
            ld([4, 0, 0, 0], [0, 1, 2, 3]),
            ld([0, 7, 0, 0], [0, 1, 2, 3]),
        ],
        false,
    ) else {
        return;
    };
    let t = texel0(1, 3);
    compare4(
        "ld",
        &got,
        &[
            texel0(0, 0),
            texel0(3, 2),
            [t[3], t[2], t[1], t[0]],
            [f(51.0), f(60.0), f(71.0), f(81.0)],
            [f(7.0), f(8.0), f(9.0), f(10.0)],
            [0; 4],
            [0; 4],
        ],
    );
}

#[test]
fn texture_sample_explicit_lod() {
    let sl = |u: f32, v: f32, lod: f32| {
        vec![i(
            "sample_l",
            &[
                rd(0, XYZW),
                l4([f(u), f(v), 0, 0]),
                t0([0, 1, 2, 3]),
                s0(),
                fl(lod),
            ],
        )]
    };
    let c = |x: f32| (x + 0.5) / 4.0;
    // nearest filtering at texel centres, then the swizzle
    let Some(got) = texture_run(
        "sample_l nearest",
        vec![
            sl(c(0.0), c(0.0), 0.0),
            sl(c(2.0), c(3.0), 0.0),
            vec![i(
                "sample_l",
                &[
                    rd(0, XYZW),
                    l4([f(c(1.0)), f(c(1.0)), 0, 0]),
                    t0([3, 2, 1, 0]),
                    s0(),
                    fl(0.0),
                ],
            )],
            // level 1: texel centres are at 0.25 and 0.75
            sl(0.75, 0.25, 1.0),
            sl(0.5, 0.5, 2.0),
        ],
        false,
    ) else {
        return;
    };
    let t = texel0(1, 1);
    compare4(
        "sample_l nearest",
        &got,
        &[
            texel0(0, 0),
            texel0(2, 3),
            [t[3], t[2], t[1], t[0]],
            [f(51.0), f(60.0), f(71.0), f(81.0)],
            [f(7.0), f(8.0), f(9.0), f(10.0)],
        ],
    );
    // bilinear halfway between two texel centres is their mean
    let Some(got) = texture_run(
        "sample_l linear",
        vec![
            sl(0.25, c(0.0), 0.0),
            sl(c(0.0), 0.25, 0.0),
            sl(0.25, 0.25, 0.0),
        ],
        true,
    ) else {
        return;
    };
    let mean = |a: [u32; 4], b: [u32; 4]| -> [u32; 4] {
        std::array::from_fn(|k| f((f32::from_bits(a[k]) + f32::from_bits(b[k])) / 2.0))
    };
    let four = mean(
        mean(texel0(0, 0), texel0(1, 0)),
        mean(texel0(0, 1), texel0(1, 1)),
    );
    compare4(
        "sample_l linear",
        &got,
        &[
            mean(texel0(0, 0), texel0(1, 0)),
            mean(texel0(0, 0), texel0(0, 1)),
            four,
        ],
    );
}

#[test]
fn texture_gather4_order() {
    // the four texels of the 2x2 footprint, counter-clockwise from bottom-left: (0,1) (1,1) (1,0) (0,0)
    let u = 0.75 / 4.0;
    let g = |ch: u32| {
        vec![i(
            "gather4",
            &[
                rd(0, XYZW),
                l4([f(u), f(u), 0, 0]),
                t0([0, 1, 2, 3]),
                sc(ty::SAMPLER, ch, &[0]),
            ],
        )]
    };
    let Some(got) = texture_run("gather4", vec![g(0), g(1), g(2), g(3)], false) else {
        return;
    };
    let foot = [texel0(0, 1), texel0(1, 1), texel0(1, 0), texel0(0, 0)];
    let want: Vec<[u32; 4]> = (0..4)
        .map(|ch| std::array::from_fn(|k| foot[k][ch]))
        .collect();
    compare4("gather4", &got, &want);
}

#[test]
fn texture_resinfo() {
    // control: 0 float, 1 reciprocal float, 2 uint
    let ri = |ctl, mip: u32| {
        vec![ic(
            "resinfo",
            ctl,
            &[rd(0, XYZW), l1(mip), t0([0, 1, 2, 3])],
        )]
    };
    let Some(mut got) = texture_run(
        "resinfo",
        vec![ri(2, 0), ri(2, 1), ri(2, 2), ri(0, 0), ri(1, 1), ri(2, 7)],
        false,
    ) else {
        return;
    };
    // the third component of a 2D texture is not defined
    for k in 0..6 {
        got[4 * k + 2] = 0;
    }
    compare4(
        "resinfo",
        &got,
        &[
            [4, 4, 0, 3],
            [2, 2, 0, 3],
            [1, 1, 0, 3],
            [f(4.0), f(4.0), 0, f(3.0)],
            [f(0.5), f(0.5), 0, f(3.0)],
            // a level past the chain
            [0, 0, 0, 3],
        ],
    );
}

#[test]
fn carry_and_borrow() {
    alu(
        "uaddc",
        vec![i("uaddc", &[rd(2, X), rd(2, Y), rc(1, 0), rc(1, 1)])],
        &[
            ([1, 2, 0, 0], [3, 0, 0, 0]),
            ([0xffff_ffff, 1, 0, 0], [0, 1, 0, 0]),
            ([0xffff_ffff, 0xffff_ffff, 0, 0], [0xffff_fffe, 1, 0, 0]),
        ],
    );
    alu(
        "usubb",
        vec![i("usubb", &[rd(2, X), rd(2, Y), rc(1, 0), rc(1, 1)])],
        &[
            ([5, 3, 0, 0], [2, 0, 0, 0]),
            ([3, 5, 0, 0], [0xffff_fffe, 1, 0, 0]),
            ([0, 1, 0, 0], [0xffff_ffff, 1, 0, 0]),
            ([7, 7, 0, 0], [0, 0, 0, 0]),
        ],
    );
}

#[test]
fn buffer_info() {
    let mut p = vec![
        dcl("dcl_resource_raw", 0, &[reg(ty::RESOURCE, 0)], &[]),
        dcl("dcl_resource_structured", 0, &[reg(ty::RESOURCE, 1)], &[12]),
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_temps", 0, &[], &[2]),
        dcl("dcl_thread_group", 0, &[], &[1, 1, 1]),
    ];
    p.extend([
        i("bufinfo", &[rd(0, X), reg(ty::RESOURCE, 0)]),
        i("bufinfo", &[rd(1, X), reg(ty::RESOURCE, 1)]),
        i("mov", &[rd(0, Y), rc(1, 0)]),
        i("store_raw", &[mask(ty::UAV, X | Y, &[0]), l1(0), r(0)]),
        i("ret", &[]),
    ]);
    let Some(res) = exec(
        "bufinfo",
        p,
        [1, 1, 1],
        &[
            Res::Srv(0, vec![0; 64]),
            Res::Srv(1, vec![0; 30]),
            Res::Uav(0, vec![SENT; 4]),
        ],
    ) else {
        return;
    };
    // bytes of a raw buffer, elements of a structured one
    check("bufinfo", &res[0], &[256, 10]);
}

// ------------------------------------------------------------------ gathers with a depth map

fn depth_run(name: &str, ops: Vec<Vec<Vec<u32>>>) -> Option<Vec<u32>> {
    let mut p = vec![
        dcl("dcl_resource", 3, &[reg(ty::RESOURCE, 0)], &[0x5555]),
        dcl("dcl_sampler", 1, &[reg(ty::SAMPLER, 0)], &[]),
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_temps", 0, &[], &[4]),
        dcl("dcl_thread_group", 0, &[], &[1, 1, 1]),
    ];
    let n = ops.len();
    for (k, body) in ops.into_iter().enumerate() {
        p.extend(body);
        p.push(i(
            "store_raw",
            &[mask(ty::UAV, XYZW, &[0]), l1(16 * k as u32), r(0)],
        ));
    }
    p.push(i("ret", &[]));
    let depth: Vec<u32> = (0..16).map(|k| f(k as f32 / 16.0)).collect();
    let res = exec(
        name,
        p,
        [1, 1, 1],
        &[
            Res::Tex2d {
                slot: 0,
                format: ash::vk::Format::D32_SFLOAT,
                size: [4, 4],
                levels: vec![depth],
            },
            Res::Sampler {
                slot: 0,
                linear: false,
                compare: true,
            },
            Res::Uav(0, vec![SENT; 4 * n]),
        ],
    )?;
    Some(res[0].clone())
}

#[test]
fn gather4_compare_and_offsets() {
    let u = f(0.75 / 4.0);
    let (one, zero) = (f(1.0), 0);
    let gc = vec![i(
        "gather4_c",
        &[
            rd(0, XYZW),
            l4([u, u, 0, 0]),
            t0([0, 1, 2, 3]),
            sc(ty::SAMPLER, 0, &[0]),
            fl(0.2),
        ],
    )];
    let gpo = vec![i(
        "gather4_po",
        &[
            rd(0, XYZW),
            l4([u, u, 0, 0]),
            l4([1, 1, 0, 0]),
            t0([0, 1, 2, 3]),
            sc(ty::SAMPLER, 0, &[0]),
        ],
    )];
    let gpoc = vec![i(
        "gather4_po_c",
        &[
            rd(0, XYZW),
            l4([u, u, 0, 0]),
            l4([1, 0, 0, 0]),
            t0([0, 1, 2, 3]),
            sc(ty::SAMPLER, 0, &[0]),
            fl(0.34),
        ],
    )];
    let Some(got) = depth_run("gathers", vec![gc, gpo, gpoc]) else {
        return;
    };
    // footprints run (0,1) (1,1) (1,0) (0,0) from the base texel; depth of (x, y) is (4y + x) / 16
    let d = |x: u32, y: u32| f((4 * y + x) as f32 / 16.0);
    compare4(
        "gathers",
        &got,
        &[
            // 0.2 <= depth: .25 yes, .3125 yes, .0625 no, 0 no
            [one, one, zero, zero],
            // base (1,1)
            [d(1, 2), d(2, 2), d(2, 1), d(1, 1)],
            // base (1,0), reference .34: only .375 passes
            [zero, one, zero, zero],
        ],
    );
}

// ------------------------------------------------------------------ pixel shaders

fn vs_fullscreen() -> Vec<u8> {
    // vertex id operand: v0.xxxx
    let v0 = swz(ty::INPUT, [0, 0, 0, 0], &[0]);
    let insts = vec![
        dcl("dcl_input_sgv", 0, &[mask(ty::INPUT, X, &[0])], &[6]),
        dcl("dcl_output_siv", 0, &[mask(ty::OUTPUT, XYZW, &[0])], &[1]),
        dcl("dcl_temps", 0, &[], &[1]),
        i("ieq", &[rd(0, X | Y), v0, l4([1, 2, 0, 0])]),
        i("and", &[rd(0, X | Y), r(0), l1(f(4.0))]),
        i(
            "add",
            &[
                mask(ty::OUTPUT, X | Y, &[0]),
                r(0),
                l4([f(-1.0), f(-1.0), 0, 0]),
            ],
        ),
        i(
            "mov",
            &[mask(ty::OUTPUT, Z | W, &[0]), l4([0, 0, 0, f(1.0)])],
        ),
        i("ret", &[]),
    ];
    container::build(&[(b"SHEX", shex(1, 5, &insts))])
}

/// Draws the full-screen triangle with the pixel program `body` (which writes `o0`; `v0.xy` is
/// the pixel position) into a `size` target; the pixels' RGBA, row by row.
fn ps_run(name: &str, body: Vec<Vec<u32>>, size: [u32; 2], res: &[Res]) -> Option<Vec<u32>> {
    let g = dev()?;
    let g = g.as_ref().unwrap_or_else(|e| panic!("{e}"));
    let mut p = vec![
        dcl("dcl_input_ps_siv", 4, &[mask(ty::INPUT, X | Y, &[0])], &[1]),
        dcl("dcl_output", 0, &[mask(ty::OUTPUT, XYZW, &[0])], &[]),
        dcl("dcl_temps", 0, &[], &[4]),
    ];
    p.extend(body);
    p.push(i("ret", &[]));
    let ps = container::build(&[(b"SHEX", shex(0, 5, &p))]);
    let (vs, ps) = (spirv_of(&vs_fullscreen()), spirv_of(&ps));
    let (_, color) = g
        .draw(&vs, &ps, size, res)
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    Some(color)
}

/// A vertex shader that picks the target layer (SV_RenderTargetArrayIndex in o1.x) and a
/// pixel shader that reads it back both translate.
#[test]
fn render_target_array_index_in_and_out() {
    let vs = vec![
        dcl("dcl_input_sgv", 0, &[mask(ty::INPUT, X, &[0])], &[8]),
        dcl("dcl_output_siv", 0, &[mask(ty::OUTPUT, XYZW, &[0])], &[1]),
        dcl("dcl_output_siv", 0, &[mask(ty::OUTPUT, X, &[1])], &[4]),
        i(
            "mov",
            &[mask(ty::OUTPUT, XYZW, &[0]), l4([0, 0, 0, f(1.0)])],
        ),
        i(
            "mov",
            &[mask(ty::OUTPUT, X, &[1]), swz(ty::INPUT, [0; 4], &[0])],
        ),
        i("ret", &[]),
    ];
    spirv_of(&container::build(&[(b"SHEX", shex(1, 5, &vs))]));
    let ps = vec![
        dcl("dcl_input_ps_siv", 1, &[mask(ty::INPUT, X, &[1])], &[4]),
        dcl("dcl_output", 0, &[mask(ty::OUTPUT, XYZW, &[0])], &[]),
        i(
            "utof",
            &[mask(ty::OUTPUT, XYZW, &[0]), swz(ty::INPUT, [0; 4], &[1])],
        ),
        i("ret", &[]),
    ];
    spirv_of(&container::build(&[(b"SHEX", shex(0, 5, &ps))]));
}

fn pos(c: u32) -> Vec<u32> {
    sc(ty::INPUT, c, &[0])
}

#[test]
fn pixel_derivatives() {
    // f = x^2 + 16 y^2 at the pixel centres
    let func = |x: u32, y: u32| {
        let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
        x * x + 16.0 * y * y
    };
    let body = vec![
        i("mul", &[rd(0, X), pos(0), pos(0)]),
        i("mul", &[rd(0, Y), pos(1), pos(1)]),
        i("mad", &[rd(0, X), rc(0, 1), fl(16.0), rc(0, 0)]),
        i("deriv_rtx_coarse", &[mask(ty::OUTPUT, X, &[0]), rc(0, 0)]),
        i("deriv_rty_coarse", &[mask(ty::OUTPUT, Y, &[0]), rc(0, 0)]),
        i("deriv_rtx_fine", &[mask(ty::OUTPUT, Z, &[0]), rc(0, 0)]),
        i("deriv_rty_fine", &[mask(ty::OUTPUT, W, &[0]), rc(0, 0)]),
    ];
    let Some(got) = ps_run("derivatives", body, [4, 4], &[]) else {
        return;
    };
    let mut want = Vec::new();
    for py in 0..4u32 {
        for px in 0..4u32 {
            let (qx, qy) = (px & !1, py & !1);
            want.push([
                f(func(qx + 1, qy) - func(qx, qy)),
                f(func(qx, qy + 1) - func(qx, qy)),
                f(func(qx + 1, py) - func(qx, py)),
                f(func(px, qy + 1) - func(px, qy)),
            ]);
        }
    }
    compare4("derivatives", &got, &want);
}

#[test]
fn pixel_implicit_lod_sampling() {
    // uv = position / 2: one pixel is two texels, level 1
    let body = |name: &str, extra: Vec<Vec<u32>>| -> Option<Vec<u32>> {
        let mut p = vec![
            dcl("dcl_resource", 3, &[reg(ty::RESOURCE, 0)], &[0x5555]),
            dcl("dcl_sampler", 0, &[reg(ty::SAMPLER, 0)], &[]),
        ];
        p.push(i(
            "mul",
            &[rd(1, X | Y), swz(ty::INPUT, [0, 1, 0, 0], &[0]), l1(f(0.5))],
        ));
        p.extend(extra);
        ps_decl_run(name, p)
    };
    let Some(got) = body(
        "sample",
        vec![i(
            "sample",
            &[mask(ty::OUTPUT, XYZW, &[0]), r(1), t0([0, 1, 2, 3]), s0()],
        )],
    ) else {
        return;
    };
    let m1 = |x: u32, y: u32| {
        let k = (y.min(1) * 2 + x.min(1)) as f32;
        [
            f(50.0 + x.min(1) as f32),
            f(60.0 + y.min(1) as f32),
            f(70.0 + k),
            f(80.0 + k),
        ]
    };
    let want: Vec<[u32; 4]> = (0..16).map(|k| m1(k % 4, k / 4)).collect();
    compare4("sample", &got, &want);
    // a bias of -1 brings it back to level 0
    let Some(got) = body(
        "sample_b",
        vec![i(
            "sample_b",
            &[
                mask(ty::OUTPUT, XYZW, &[0]),
                r(1),
                t0([0, 1, 2, 3]),
                s0(),
                fl(-1.0),
            ],
        )],
    ) else {
        return;
    };
    let want: Vec<[u32; 4]> = (0..16)
        .map(|k| texel0((2 * (k % 4) + 1).min(3), (2 * (k / 4) + 1).min(3)))
        .collect();
    compare4("sample_b", &got, &want);
}

fn ps_decl_run(name: &str, insts: Vec<Vec<u32>>) -> Option<Vec<u32>> {
    ps_run(
        name,
        insts,
        [4, 4],
        &[
            test_texture(0),
            Res::Sampler {
                slot: 0,
                linear: false,
                compare: false,
            },
        ],
    )
}

#[test]
fn pixel_lod_and_sample_info() {
    let decls = vec![
        dcl("dcl_resource", 3, &[reg(ty::RESOURCE, 0)], &[0x5555]),
        dcl("dcl_sampler", 0, &[reg(ty::SAMPLER, 0)], &[]),
    ];
    let mut p = decls;
    p.extend([
        // uv = position * 8: 32 texels a pixel, level 5 before the clamp to the two levels
        i(
            "mul",
            &[rd(1, X | Y), swz(ty::INPUT, [0, 1, 0, 0], &[0]), l1(f(8.0))],
        ),
        i(
            "lod",
            &[mask(ty::OUTPUT, X | Y, &[0]), r(1), t0([0, 1, 2, 3]), s0()],
        ),
        ic("sampleinfo", 1, &[rd(0, Z), vec![ty::RASTERIZER << 12]]),
        ic("sampleinfo", 1, &[rd(0, W), t0([0, 0, 0, 0])]),
        i("mov", &[mask(ty::OUTPUT, Z | W, &[0]), r(0)]),
    ]);
    let Some(got) = ps_decl_run("lod", p) else {
        return;
    };
    for px in got.chunks(4) {
        let (c, u) = (f32::from_bits(px[0]), f32::from_bits(px[1]));
        assert!((c - 2.0).abs() < 0.01, "clamped lod {c}");
        assert!((u - 5.0).abs() < 0.01, "unclamped lod {u}");
        // one sample for the rasterizer, none for a single-sample texture (bits of a uint)
        assert_eq!(px[2], 1, "rasterizer samples");
        assert_eq!(px[3], 0, "texture samples");
    }
}

// ------------------------------------------------------------------ constant buffers and indexing

/// A source indexed `type[first][imm + rN.c]`.
fn dyn_idx(t: u32, s: [u32; 4], first: u32, rel: (u32, u32), imm: u32) -> Vec<u32> {
    let sel = s[0] | s[1] << 2 | s[2] << 4 | s[3] << 6;
    let mut v = vec![
        2 | 1 << 2 | sel << 4 | t << 12 | 2 << 20 | 3 << 25,
        first,
        imm,
    ];
    v.extend(sc(TEMP, rel.1, &[rel.0]));
    v
}

#[test]
fn constant_buffer_and_indexable_temps() {
    let cb = |s, n| swz(ty::CONSTANT_BUFFER, s, &[0, n]);
    let st = |at: u32| i("store_raw", &[mask(ty::UAV, XYZW, &[0]), l1(at), r(0)]);
    let id = [0, 1, 2, 3];
    let p = vec![
        dcl(
            "dcl_constantbuffer",
            0,
            &[swz(ty::CONSTANT_BUFFER, id, &[0, 4])],
            &[],
        ),
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_temps", 0, &[], &[2]),
        dcl("dcl_indexableTemp", 0, &[], &[0, 4, 4]),
        dcl("dcl_thread_group", 0, &[], &[1, 1, 1]),
        i("mov", &[rd(0, XYZW), cb(id, 2)]),
        st(0),
        i("mov", &[rd(1, X), l1(2)]),
        i(
            "mov",
            &[rd(0, XYZW), dyn_idx(ty::CONSTANT_BUFFER, id, 0, (1, 0), 1)],
        ),
        st(16),
        i("add", &[rd(0, XYZW), cb([2, 3, 0, 1], 1), neg(cb(id, 0))]),
        st(32),
        // x0[r1.x] = cb0[3]; read it back through another index
        i("mov", &[mask(ty::INDEXABLE_TEMP, XYZW, &[0, 1]), cb(id, 3)]),
        i("mov", &[rd(1, X), l1(0)]),
        i(
            "mov",
            &[
                rd(0, XYZW),
                dyn_idx(ty::INDEXABLE_TEMP, [3, 2, 1, 0], 0, (1, 0), 1),
            ],
        ),
        st(48),
        i("ret", &[]),
    ];
    let cbuf: Vec<u32> = (0..16).map(|k| f(k as f32 + 0.5)).collect();
    let Some(res) = exec(
        "cbuffer",
        p,
        [1, 1, 1],
        &[Res::Cbuf(0, cbuf.clone()), Res::Uav(0, vec![SENT; 16])],
    ) else {
        return;
    };
    let g = |k: usize| f32::from_bits(cbuf[k]);
    let mut want = Vec::new();
    want.extend_from_slice(&cbuf[8..12]);
    want.extend_from_slice(&cbuf[12..16]);
    want.extend([
        f(g(6) - g(0)),
        f(g(7) - g(1)),
        f(g(4) - g(2)),
        f(g(5) - g(3)),
    ]);
    want.extend([cbuf[15], cbuf[14], cbuf[13], cbuf[12]]);
    check("cbuffer", &res[0], &want);
}

// ------------------------------------------------------------------ control flow

const NZ: u32 = 1 << 7;

#[test]
fn loops_and_branches() {
    let n = |k: u32| c1([k, 0, 0, 0], k * k.saturating_sub(1) / 2);
    // sum of 0..n by a loop with a breakc
    alu(
        "loop",
        vec![
            i("mov", &[rd(2, X), l1(0)]),
            i("mov", &[rd(3, X), l1(0)]),
            i("loop", &[]),
            i("ige", &[rd(3, Y), rc(3, 0), rc(1, 0)]),
            ic("breakc", NZ, &[rc(3, 1)]),
            i("iadd", &[rd(2, X), rc(2, 0), rc(3, 0)]),
            i("iadd", &[rd(3, X), rc(3, 0), l1(1)]),
            i("endloop", &[]),
        ],
        &[n(0), n(1), n(5), n(10)],
    );
    // continuec: only the even values count
    alu(
        "continue",
        vec![
            i("mov", &[rd(2, X), l1(0)]),
            i("mov", &[rd(3, X), l1(0)]),
            i("loop", &[]),
            i("ige", &[rd(3, Y), rc(3, 0), rc(1, 0)]),
            ic("breakc", NZ, &[rc(3, 1)]),
            i("and", &[rd(3, Z), rc(3, 0), l1(1)]),
            i("iadd", &[rd(3, W), rc(3, 0), l1(0)]),
            i("iadd", &[rd(3, X), rc(3, 0), l1(1)]),
            ic("continuec", NZ, &[rc(3, 2)]),
            i("iadd", &[rd(2, X), rc(2, 0), rc(3, 3)]),
            i("endloop", &[]),
        ],
        &[
            c1([10, 0, 0, 0], 20),
            c1([0, 0, 0, 0], 0),
            c1([7, 0, 0, 0], 12),
        ],
    );
    // nested loops, the inner one leaves early
    alu(
        "nested",
        vec![
            i("mov", &[rd(2, X), l1(0)]),
            i("mov", &[rd(3, X), l1(0)]),
            i("loop", &[]),
            i("ige", &[rd(3, Z), rc(3, 0), rc(1, 0)]),
            ic("breakc", NZ, &[rc(3, 2)]),
            i("mov", &[rd(3, Y), l1(0)]),
            i("loop", &[]),
            i("ige", &[rd(3, Z), rc(3, 1), l1(3)]),
            ic("breakc", NZ, &[rc(3, 2)]),
            i("iadd", &[rd(2, X), rc(2, 0), l1(1)]),
            i("iadd", &[rd(3, Y), rc(3, 1), l1(1)]),
            i("endloop", &[]),
            i("iadd", &[rd(3, X), rc(3, 0), l1(1)]),
            i("endloop", &[]),
        ],
        &[c1([4, 0, 0, 0], 12), c1([0, 0, 0, 0], 0)],
    );
    alu(
        "if_else",
        vec![
            ic("if", NZ, &[rc(1, 0)]),
            i("mov", &[rd(2, X), l1(1)]),
            ic("if", 0, &[rc(1, 1)]),
            i("mov", &[rd(2, Y), l1(2)]),
            i("else", &[]),
            i("mov", &[rd(2, Y), l1(3)]),
            i("endif", &[]),
            i("else", &[]),
            i("mov", &[rd(2, X), l1(4)]),
            i("endif", &[]),
        ],
        &[
            ([1, 0, 0, 0], [1, 2, 0, 0]),
            ([1, 1, 0, 0], [1, 3, 0, 0]),
            ([0, 1, 0, 0], [4, 0, 0, 0]),
            ([0x8000_0000, 0, 0, 0], [1, 2, 0, 0]),
        ],
    );
}

#[test]
fn switch_with_fallthrough() {
    alu(
        "switch",
        vec![
            i("mov", &[rd(2, X), l1(0)]),
            i("switch", &[rc(1, 0)]),
            i("case", &[l1(1)]),
            i("mov", &[rd(2, X), l1(10)]),
            i("break", &[]),
            i("case", &[l1(2)]),
            i("mov", &[rd(2, X), l1(20)]),
            i("case", &[l1(3)]),
            i("iadd", &[rd(2, X), rc(2, 0), l1(5)]),
            i("break", &[]),
            i("default", &[]),
            i("mov", &[rd(2, X), l1(99)]),
            i("break", &[]),
            i("endswitch", &[]),
        ],
        &[
            c1([0, 0, 0, 0], 99),
            c1([1, 0, 0, 0], 10),
            c1([2, 0, 0, 0], 25),
            c1([3, 0, 0, 0], 5),
            c1([4, 0, 0, 0], 99),
        ],
    );
}

#[test]
fn early_return() {
    let st = |at: u32, v: u32| i("store_raw", &[mask(ty::UAV, X, &[0]), l1(at), l1(v)]);
    let p = vec![
        dcl("dcl_uav_raw", 0, &[reg(ty::UAV, 0)], &[]),
        dcl("dcl_thread_group", 0, &[], &[1, 1, 1]),
        st(0, 1),
        ic("retc", NZ, &[l1(0)]),
        st(4, 2),
        ic("retc", NZ, &[l1(1)]),
        st(8, 3),
        i("ret", &[]),
    ];
    let Some(res) = exec("retc", p, [1, 1, 1], &[Res::Uav(0, vec![SENT; 4])]) else {
        return;
    };
    check("retc", &res[0], &[1, 2, SENT, SENT]);
}

#[test]
fn pixel_discard() {
    let body = vec![
        i("lt", &[rd(0, X), pos(0), fl(2.0)]),
        ic("discard", NZ, &[rc(0, 0)]),
        i("mov", &[mask(ty::OUTPUT, XYZW, &[0]), l4([f(1.0); 4])]),
    ];
    let Some(got) = ps_run("discard", body, [4, 4], &[]) else {
        return;
    };
    let want: Vec<[u32; 4]> = (0..16)
        .map(|k| if k % 4 < 2 { [0; 4] } else { [f(1.0); 4] })
        .collect();
    compare4("discard", &got, &want);
}

// ------------------------------------------------------------------ more sampling

/// An instruction with a sample-controls extended token (offsets of 4 bits, `u v w`).
fn with_offset(mut inst: Vec<u32>, u: i32, v: i32, w: i32) -> Vec<u32> {
    inst[0] |= 1 << 31;
    let e = 1 | ((u as u32 & 15) << 9) | ((v as u32 & 15) << 13) | ((w as u32 & 15) << 17);
    inst.insert(1, e);
    // the length token field counts the extension
    inst[0] = (inst[0] & !(0x7f << 24)) | (((inst.len() as u32) & 0x7f) << 24);
    inst
}

#[test]
fn texture_offsets_and_gradients() {
    let c = |x: f32| (x + 0.5) / 4.0;
    let sl = |u, v| {
        i(
            "sample_l",
            &[
                rd(0, XYZW),
                l4([f(c(u)), f(c(v)), 0, 0]),
                t0([0, 1, 2, 3]),
                s0(),
                fl(0.0),
            ],
        )
    };
    let ldi = i("ld", &[rd(0, XYZW), l4([1, 1, 0, 0]), t0([0, 1, 2, 3])]);
    let sd = i(
        "sample_d",
        &[
            rd(0, XYZW),
            l4([f(c(1.0)), f(c(1.0)), 0, 0]),
            t0([0, 1, 2, 3]),
            s0(),
            // one texel a pixel: still level 0
            l4([f(0.25), 0, 0, 0]),
            l4([0, f(0.25), 0, 0]),
        ],
    );
    let sd2 = i(
        "sample_d",
        &[
            rd(0, XYZW),
            l4([f(0.5), f(0.5), 0, 0]),
            t0([0, 1, 2, 3]),
            s0(),
            // two texels a pixel: level 1
            l4([f(0.5), 0, 0, 0]),
            l4([0, f(0.5), 0, 0]),
        ],
    );
    let Some(got) = texture_run(
        "offsets",
        vec![
            vec![with_offset(sl(0.0, 0.0), 1, 2, 0)],
            vec![with_offset(sl(2.0, 3.0), -1, -2, 0)],
            vec![with_offset(ldi, 2, 1, 0)],
            vec![sd],
            vec![sd2],
        ],
        false,
    ) else {
        return;
    };
    compare4(
        "offsets",
        &got,
        &[
            texel0(1, 2),
            texel0(1, 1),
            texel0(3, 2),
            texel0(1, 1),
            [f(51.0), f(61.0), f(73.0), f(83.0)],
        ],
    );
}

#[test]
fn texture_compare_sampling() {
    let one = f(1.0);
    let sc_ = |name: &str, r: f32| {
        i(
            name,
            &[
                rd(0, XYZW),
                l4([f(0.125), f(0.125), 0, 0]),
                t0([0, 1, 2, 3]),
                reg(ty::SAMPLER, 0),
                fl(r),
            ],
        )
    };
    let Some(got) = depth_run(
        "sample_c",
        vec![
            vec![sc_("sample_c_lz", 0.0)],
            vec![sc_("sample_c_lz", 0.5)],
            vec![sc_("sample_c", 0.0)],
        ],
    ) else {
        return;
    };
    // depth at texel (0,0) is 0: a reference of 0 passes, 0.5 does not
    compare4("sample_c", &got, &[[one; 4], [0; 4], [one; 4]]);
}

#[test]
fn transcendental_accuracy() {
    // exp/log are base two; results within a few ulp
    let Some(g) = dev() else { return };
    let g = g.as_ref().unwrap_or_else(|e| panic!("{e}"));
    let body = vec![
        i("exp", &[rd(2, X), rc(1, 0)]),
        i("log", &[rd(2, Y), rc(1, 1)]),
        i("sincos", &[rd(2, Z), rd(2, W), rc(1, 2)]),
    ];
    let words = spirv_of(&alu_program(body));
    let ins: Vec<[f32; 3]> = vec![[3.0, 8.0, 0.5], [-1.0, 1.0, 1.0], [0.5, 0.25, 3.0]];
    let mut input = vec![0u32; 64 * 4];
    for (k, a) in ins.iter().enumerate() {
        for j in 0..3 {
            input[4 * k + j] = f(a[j]);
        }
    }
    let out = g
        .run(
            &words,
            [1, 1, 1],
            &[Res::Srv(0, input), Res::Uav(0, vec![0; 64 * 4])],
        )
        .unwrap();
    for (k, a) in ins.iter().enumerate() {
        let got: Vec<f32> = out[0][4 * k..4 * k + 4]
            .iter()
            .map(|&b| f32::from_bits(b))
            .collect();
        let want = [a[0].exp2(), a[1].log2(), a[2].sin(), a[2].cos()];
        for j in 0..4 {
            assert!(
                (got[j] - want[j]).abs() <= 1e-5 * want[j].abs().max(1.0),
                "case {k} lane {j}: {got:?} vs {want:?}"
            );
        }
    }
}
