//! SM4/SM5 token decoder: the version and length tokens, then instructions made of an opcode
//! token (with extended tokens), operands (type, selection, modifiers, index dimensions with
//! relative indices) and the declaration payloads.

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ProgramKind {
    Pixel,
    Vertex,
    Geometry,
    Hull,
    Domain,
    Compute,
    Other(u16),
}

impl ProgramKind {
    fn from_u16(v: u16) -> Self {
        match v {
            0 => Self::Pixel,
            1 => Self::Vertex,
            2 => Self::Geometry,
            3 => Self::Hull,
            4 => Self::Domain,
            5 => Self::Compute,
            n => Self::Other(n),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Pixel => "ps",
            Self::Vertex => "vs",
            Self::Geometry => "gs",
            Self::Hull => "hs",
            Self::Domain => "ds",
            Self::Compute => "cs",
            Self::Other(_) => "??",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Fewer than the two header tokens, or a length that disagrees with the chunk.
    Header,
    /// An instruction's length is zero or reaches past the program.
    Length { at: usize },
}

/// Opcode names by number (`D3D10_SB_OPCODE_TYPE` and the D3D11 additions); `""` is unassigned.
const NAMES: [&str; 218] = [
    "add",
    "and",
    "break",
    "breakc",
    "call",
    "callc",
    "case",
    "continue",
    "continuec",
    "cut",
    "default",
    "deriv_rtx",
    "deriv_rty",
    "discard",
    "div",
    "dp2",
    "dp3",
    "dp4",
    "else",
    "emit",
    "emitthencut",
    "endif",
    "endloop",
    "endswitch",
    "eq",
    "exp",
    "frc",
    "ftoi",
    "ftou",
    "ge",
    "iadd",
    "if",
    "ieq",
    "ige",
    "ilt",
    "imad",
    "imax",
    "imin",
    "imul",
    "ine",
    "ineg",
    "ishl",
    "ishr",
    "itof",
    "label",
    "ld",
    "ld_ms",
    "log",
    "loop",
    "lt",
    "mad",
    "min",
    "max",
    "customdata",
    "mov",
    "movc",
    "mul",
    "ne",
    "nop",
    "not",
    "or",
    "resinfo",
    "ret",
    "retc",
    "round_ne",
    "round_ni",
    "round_pi",
    "round_z",
    "rsq",
    "sample",
    "sample_c",
    "sample_c_lz",
    "sample_l",
    "sample_d",
    "sample_b",
    "sqrt",
    "switch",
    "sincos",
    "udiv",
    "ult",
    "uge",
    "umul",
    "umad",
    "umax",
    "umin",
    "ushr",
    "utof",
    "xor",
    "dcl_resource",
    "dcl_constantbuffer",
    "dcl_sampler",
    "dcl_index_range",
    "dcl_gs_output_primitive_topology",
    "dcl_gs_input_primitive",
    "dcl_maxout",
    "dcl_input",
    "dcl_input_sgv",
    "dcl_input_siv",
    "dcl_input_ps",
    "dcl_input_ps_sgv",
    "dcl_input_ps_siv",
    "dcl_output",
    "dcl_output_sgv",
    "dcl_output_siv",
    "dcl_temps",
    "dcl_indexableTemp",
    "dcl_globalFlags",
    "",
    "lod",
    "gather4",
    "samplepos",
    "sampleinfo",
    "",
    "hs_decls",
    "hs_control_point_phase",
    "hs_fork_phase",
    "hs_join_phase",
    "emit_stream",
    "cut_stream",
    "emitthencut_stream",
    "interface_call",
    "bufinfo",
    "deriv_rtx_coarse",
    "deriv_rtx_fine",
    "deriv_rty_coarse",
    "deriv_rty_fine",
    "gather4_c",
    "gather4_po",
    "gather4_po_c",
    "rcp",
    "f32tof16",
    "f16tof32",
    "uaddc",
    "usubb",
    "countbits",
    "firstbit_hi",
    "firstbit_lo",
    "firstbit_shi",
    "ubfe",
    "ibfe",
    "bfi",
    "bfrev",
    "swapc",
    "dcl_stream",
    "dcl_function_body",
    "dcl_function_table",
    "dcl_interface",
    "dcl_input_control_point_count",
    "dcl_output_control_point_count",
    "dcl_tessellator_domain",
    "dcl_tessellator_partitioning",
    "dcl_tessellator_output_primitive",
    "dcl_hs_max_tessfactor",
    "dcl_hs_fork_phase_instance_count",
    "dcl_hs_join_phase_instance_count",
    "dcl_thread_group",
    "dcl_uav_typed",
    "dcl_uav_raw",
    "dcl_uav_structured",
    "dcl_tgsm_raw",
    "dcl_tgsm_structured",
    "dcl_resource_raw",
    "dcl_resource_structured",
    "ld_uav_typed",
    "store_uav_typed",
    "ld_raw",
    "store_raw",
    "ld_structured",
    "store_structured",
    "atomic_and",
    "atomic_or",
    "atomic_xor",
    "atomic_cmp_store",
    "atomic_iadd",
    "atomic_imax",
    "atomic_imin",
    "atomic_umax",
    "atomic_umin",
    "imm_atomic_alloc",
    "imm_atomic_consume",
    "imm_atomic_iadd",
    "imm_atomic_and",
    "imm_atomic_or",
    "imm_atomic_xor",
    "imm_atomic_exch",
    "imm_atomic_cmp_exch",
    "imm_atomic_imax",
    "imm_atomic_imin",
    "imm_atomic_umax",
    "imm_atomic_umin",
    "sync",
    "dadd",
    "dmax",
    "dmin",
    "dmul",
    "deq",
    "dge",
    "dlt",
    "dne",
    "dmov",
    "dmovc",
    "dtof",
    "ftod",
    "eval_snapped",
    "eval_sample_index",
    "eval_centroid",
    "dcl_gs_instance_count",
    "abort",
    "debugbreak",
    "",
    "ddiv",
    "dfma",
    "drcp",
    "msad",
    "dtoi",
    "dtou",
    "itod",
    "utod",
];

pub const OP_CUSTOMDATA: u32 = 53;

/// The mnemonic of an opcode number, `None` when it is not assigned.
pub fn opcode_name(op: u32) -> Option<&'static str> {
    NAMES.get(op as usize).copied().filter(|n| !n.is_empty())
}

/// Operands a declaration carries before its immediate payload; `None` for every other
/// instruction (all remaining tokens are operands).
fn decl_operands(op: u32) -> Option<usize> {
    Some(match op {
        88..=90 | 95..=103 | 143 | 156..=162 | 91 => 1,
        // dcl_temps, dcl_indexableTemp, dcl_globalFlags, gs/tess/thread-group declarations
        92..=94 | 104..=106 | 113..=116 | 147..=155 | 206 => 0,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Select {
    /// Write mask (bits x..w).
    Mask(u8),
    /// Four 2-bit component indices.
    Swizzle([u8; 4]),
    /// One component.
    Scalar(u8),
    /// No component selection (0-component operand or scalar).
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modifier {
    None,
    Neg,
    Abs,
    AbsNeg,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Index {
    Imm(u64),
    Rel(Box<Operand>),
    ImmRel(u64, Box<Operand>),
}

/// Operand types (`D3D10_SB_OPERAND_TYPE`).
pub mod ty {
    pub const TEMP: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const OUTPUT: u32 = 2;
    pub const INDEXABLE_TEMP: u32 = 3;
    pub const IMMEDIATE32: u32 = 4;
    pub const IMMEDIATE64: u32 = 5;
    pub const SAMPLER: u32 = 6;
    pub const RESOURCE: u32 = 7;
    pub const CONSTANT_BUFFER: u32 = 8;
    pub const IMMEDIATE_CONSTANT_BUFFER: u32 = 9;
    pub const OUTPUT_DEPTH: u32 = 12;
    pub const OUTPUT_CONTROL_POINT_ID: u32 = 22;
    pub const FORK_INSTANCE_ID: u32 = 23;
    pub const JOIN_INSTANCE_ID: u32 = 24;
    pub const INPUT_CONTROL_POINT: u32 = 25;
    pub const OUTPUT_CONTROL_POINT: u32 = 26;
    pub const INPUT_PATCH_CONSTANT: u32 = 27;
    pub const DOMAIN_POINT: u32 = 28;
    pub const NULL: u32 = 13;
    pub const RASTERIZER: u32 = 14;
    pub const UAV: u32 = 30;
    pub const TGSM: u32 = 31;
    pub const THREAD_ID: u32 = 32;
    pub const GROUP_ID: u32 = 33;
    pub const ID_IN_GROUP: u32 = 34;
    pub const ID_IN_GROUP_FLAT: u32 = 36;
}

const TYPE_NAMES: [&str; 43] = [
    "r",
    "v",
    "o",
    "x",
    "l",
    "d",
    "s",
    "t",
    "cb",
    "icb",
    "label",
    "vPrim",
    "oDepth",
    "null",
    "rasterizer",
    "oMask",
    "stream",
    "fb",
    "ft",
    "interface",
    "fi",
    "fo",
    "vOutputControlPointID",
    "vForkInstanceID",
    "vJoinInstanceID",
    "vicp",
    "vocp",
    "vpc",
    "vDomain",
    "this",
    "u",
    "g",
    "vThreadID",
    "vThreadGroupID",
    "vThreadIDInGroup",
    "vCoverage",
    "vThreadIDInGroupFlattened",
    "vGSInstanceID",
    "oDepthGE",
    "oDepthLE",
    "cycleCounter",
    "oStencilRef",
    "innerCoverage",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operand {
    pub ty: u32,
    /// 0, 1, 4 or "n" (3).
    pub comps: u8,
    pub select: Select,
    pub modifier: Modifier,
    pub indices: Vec<Index>,
    /// The literal of an immediate operand (1 or 4 words; 2 or 8 for 64-bit).
    pub imm: Vec<u32>,
}

impl Operand {
    pub fn type_name(&self) -> &'static str {
        TYPE_NAMES.get(self.ty as usize).copied().unwrap_or("?")
    }

    /// The first index when it is an immediate (register number).
    pub fn reg(&self) -> Option<u32> {
        match self.indices.first() {
            Some(Index::Imm(v)) | Some(Index::ImmRel(v, _)) => Some(*v as u32),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inst {
    pub opcode: u32,
    /// Bits 11..=23 of the opcode token.
    pub control: u32,
    /// Extended opcode tokens.
    pub ext: Vec<u32>,
    pub operands: Vec<Operand>,
    /// Immediate payload of a declaration, or the data of `customdata`.
    pub imm: Vec<u32>,
    /// False when the operand tokens did not decode (the raw words are in `imm`).
    pub valid: bool,
}

impl Inst {
    /// Saturate flag of an arithmetic instruction.
    pub fn saturate(&self) -> bool {
        self.control & (1 << 2) != 0
    }

    pub fn name(&self) -> Option<&'static str> {
        opcode_name(self.opcode)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub kind: ProgramKind,
    pub major: u8,
    pub minor: u8,
    pub insts: Vec<Inst>,
}

fn operand(w: &[u32], pos: &mut usize) -> Option<Operand> {
    let tok = *w.get(*pos)?;
    *pos += 1;
    let comps = (tok & 3) as u8;
    let mode = (tok >> 2) & 3;
    let sel = ((tok >> 4) & 0xff) as u8;
    let ty = (tok >> 12) & 0xff;
    let dims = ((tok >> 20) & 3) as usize;
    let select = match (comps, mode) {
        (2, 0) => Select::Mask(sel & 0xf),
        (2, 1) => Select::Swizzle([sel & 3, (sel >> 2) & 3, (sel >> 4) & 3, (sel >> 6) & 3]),
        (2, 2) => Select::Scalar(sel & 3),
        _ => Select::None,
    };
    let mut modifier = Modifier::None;
    let mut ext = tok >> 31 != 0;
    while ext {
        let e = *w.get(*pos)?;
        *pos += 1;
        if e & 0x3f == 1 {
            modifier = match (e >> 6) & 0xff {
                1 => Modifier::Neg,
                2 => Modifier::Abs,
                3 => Modifier::AbsNeg,
                _ => Modifier::None,
            };
        }
        ext = e >> 31 != 0;
    }
    let mut imm = Vec::new();
    if ty == ty::IMMEDIATE32 || ty == ty::IMMEDIATE64 {
        let per = if ty == ty::IMMEDIATE64 { 2 } else { 1 };
        let n = if comps == 2 { 4 } else { 1 } * per;
        imm = w.get(*pos..*pos + n)?.to_vec();
        *pos += n;
    }
    let mut indices = Vec::with_capacity(dims);
    for d in 0..dims {
        let repr = (tok >> (22 + 3 * d)) & 7;
        let imm_val = |pos: &mut usize, wide: bool| -> Option<u64> {
            let lo = *w.get(*pos)? as u64;
            *pos += 1;
            if wide {
                let hi = *w.get(*pos)? as u64;
                *pos += 1;
                Some(lo | hi << 32)
            } else {
                Some(lo)
            }
        };
        indices.push(match repr {
            0 | 1 => Index::Imm(imm_val(pos, repr == 1)?),
            2 => Index::Rel(Box::new(operand(w, pos)?)),
            3 | 4 => {
                let v = imm_val(pos, repr == 4)?;
                Index::ImmRel(v, Box::new(operand(w, pos)?))
            }
            _ => return None,
        });
    }
    Some(Operand {
        ty,
        comps,
        select,
        modifier,
        indices,
        imm,
    })
}

fn instruction(body: &[u32]) -> Inst {
    let tok = body[0];
    let opcode = tok & 0x7ff;
    let control = (tok >> 11) & 0x1fff;
    let mut pos = 1;
    let mut ext = Vec::new();
    let mut more = tok >> 31 != 0;
    while more && pos < body.len() {
        let e = body[pos];
        pos += 1;
        ext.push(e);
        more = e >> 31 != 0;
    }
    let mut inst = Inst {
        opcode,
        control,
        ext,
        operands: Vec::new(),
        imm: Vec::new(),
        valid: true,
    };
    let limit = decl_operands(opcode);
    while pos < body.len() && limit.is_none_or(|n| inst.operands.len() < n) {
        match operand(body, &mut pos) {
            Some(o) => inst.operands.push(o),
            None => {
                inst.valid = false;
                inst.operands.clear();
                inst.imm = body[1..].to_vec();
                return inst;
            }
        }
    }
    inst.imm = body[pos.min(body.len())..].to_vec();
    inst
}

/// Decodes the `SHEX`/`SHDR` chunk.
pub fn decode(chunk: &[u8]) -> Result<Program, Error> {
    if chunk.len() < 8 || !chunk.len().is_multiple_of(4) {
        return Err(Error::Header);
    }
    let w: Vec<u32> = chunk
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    let ver = w[0];
    let len = w[1] as usize;
    if len < 2 || len > w.len() {
        return Err(Error::Header);
    }
    let mut insts = Vec::new();
    let mut pos = 2;
    while pos < len {
        let tok = w[pos];
        let opcode = tok & 0x7ff;
        let n = if opcode == OP_CUSTOMDATA {
            *w.get(pos + 1).ok_or(Error::Length { at: pos })? as usize
        } else {
            ((tok >> 24) & 0x7f) as usize
        };
        if n == 0 || pos + n > len {
            return Err(Error::Length { at: pos });
        }
        if opcode == OP_CUSTOMDATA {
            insts.push(Inst {
                opcode,
                control: tok >> 11,
                ext: Vec::new(),
                operands: Vec::new(),
                imm: w[pos + 2..pos + n].to_vec(),
                valid: true,
            });
        } else {
            insts.push(instruction(&w[pos..pos + n]));
        }
        pos += n;
    }
    Ok(Program {
        kind: ProgramKind::from_u16((ver >> 16) as u16),
        major: ((ver >> 4) & 0xf) as u8,
        minor: (ver & 0xf) as u8,
        insts,
    })
}

/// Test helpers: token builders shared by this crate's tests.
#[cfg(test)]
pub(crate) mod build {
    pub fn op(opcode: u32, control: u32, operands: &[&[u32]], imm: &[u32]) -> Vec<u32> {
        let len = 1 + operands.iter().map(|o| o.len()).sum::<usize>() + imm.len();
        let mut v = vec![opcode | control << 11 | (len as u32) << 24];
        for o in operands {
            v.extend_from_slice(o);
        }
        v.extend_from_slice(imm);
        v
    }

    /// Operand token: 4-component with a write mask.
    pub fn mask(ty: u32, mask: u32, idx: &[u32]) -> Vec<u32> {
        let mut v = vec![2 | (mask << 4) | ty << 12 | (idx.len() as u32) << 20];
        v.extend_from_slice(idx);
        v
    }

    /// Operand token: 4-component with a swizzle (x,y,z,w = 0..3).
    pub fn swz(ty: u32, s: [u32; 4], idx: &[u32]) -> Vec<u32> {
        let sel = s[0] | s[1] << 2 | s[2] << 4 | s[3] << 6;
        let mut v = vec![2 | 1 << 2 | sel << 4 | ty << 12 | (idx.len() as u32) << 20];
        v.extend_from_slice(idx);
        v
    }

    pub fn shex(kind: u32, major: u32, insts: &[Vec<u32>]) -> Vec<u8> {
        let body: Vec<u32> = insts.iter().flatten().copied().collect();
        let mut w = vec![kind << 16 | major << 4, body.len() as u32 + 2];
        w.extend(body);
        w.iter().flat_map(|x| x.to_le_bytes()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::build::*;
    use super::*;

    #[test]
    fn decodes_mov_with_swizzle_and_dims() {
        // mov r0.xy, cb1[3].yxzw
        let mov = op(
            54,
            0,
            &[&mask(0, 0b0011, &[0]), &swz(8, [1, 0, 2, 3], &[1, 3])],
            &[],
        );
        let p = decode(&shex(1, 5, &[mov])).unwrap();
        assert_eq!(p.kind, ProgramKind::Vertex);
        assert_eq!(p.major, 5);
        let i = &p.insts[0];
        assert_eq!(i.name(), Some("mov"));
        assert!(i.valid);
        assert_eq!(i.operands[0].select, Select::Mask(3));
        assert_eq!(i.operands[1].select, Select::Swizzle([1, 0, 2, 3]));
        assert_eq!(i.operands[1].indices, vec![Index::Imm(1), Index::Imm(3)]);
    }

    #[test]
    fn modifier_and_saturate() {
        // add_sat r0.x, -r1.x, |r2.x|
        let neg = {
            let mut v = mask(0, 1, &[1]);
            v[0] |= 1 << 31;
            v.insert(1, 1 | 1 << 6); // extended: modifier = neg
            v
        };
        let abs = {
            let mut v = swz(0, [0; 4], &[2]);
            v[0] |= 1 << 31;
            v.insert(1, 1 | 2 << 6);
            v
        };
        let add = op(0, 1 << 2, &[&mask(0, 1, &[0]), &neg, &abs], &[]);
        let p = decode(&shex(0, 4, &[add])).unwrap();
        let i = &p.insts[0];
        assert!(i.saturate());
        assert_eq!(i.operands[1].modifier, Modifier::Neg);
        assert_eq!(i.operands[2].modifier, Modifier::Abs);
        assert_eq!(i.operands[2].reg(), Some(2));
    }

    #[test]
    fn immediates_and_relative_index() {
        // mov r0.xyzw, l(1, 2, 3, 4); mov r1.x, cb0[r2.x + 4].x
        let imm = vec![2 | 0xf << 4 | 4 << 12, 1, 2, 3, 4];
        let m1 = op(54, 0, &[&mask(0, 0xf, &[0]), &imm], &[]);
        let rel = {
            // cb0[r2.x + 4]: two dims, index1 = imm+relative
            let mut v = vec![2 | 2 << 2 | 8 << 12 | 2 << 20 | 3 << 25];
            v.push(0);
            v.push(4);
            v.extend(mask(0, 1, &[2]));
            v
        };
        let m2 = op(54, 0, &[&mask(0, 1, &[1]), &rel], &[]);
        let p = decode(&shex(1, 5, &[m1, m2])).unwrap();
        assert_eq!(p.insts[0].operands[1].imm, vec![1, 2, 3, 4]);
        match &p.insts[1].operands[1].indices[1] {
            Index::ImmRel(4, r) => assert_eq!(r.reg(), Some(2)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn declarations_keep_their_payload() {
        let temps = op(104, 0, &[], &[5]);
        let input_siv = op(97, 0, &[&mask(1, 0xf, &[0])], &[1]);
        let cb = op(89, 0, &[&swz(8, [0, 1, 2, 3], &[0, 7])], &[]);
        let p = decode(&shex(1, 5, &[temps, input_siv, cb, op(62, 0, &[], &[])])).unwrap();
        assert_eq!(p.insts[0].imm, vec![5]);
        assert_eq!(p.insts[1].operands.len(), 1);
        assert_eq!(p.insts[1].imm, vec![1]);
        assert_eq!(p.insts[2].name(), Some("dcl_constantbuffer"));
        assert_eq!(p.insts[3].name(), Some("ret"));
    }

    #[test]
    fn customdata_icb() {
        let mut v = vec![OP_CUSTOMDATA | 3 << 11, 2 + 4];
        v.extend([9, 8, 7, 6]);
        let p = decode(&shex(0, 5, &[v])).unwrap();
        assert_eq!(p.insts[0].imm, vec![9, 8, 7, 6]);
        assert_eq!(p.insts[0].control, 3);
    }

    #[test]
    fn bad_lengths_are_errors() {
        assert_eq!(decode(&[0; 4]).err(), Some(Error::Header));
        // an instruction whose length runs past the program
        let mut b = shex(0, 4, &[op(62, 0, &[], &[])]);
        b[11] = 0x05; // opcode token's length byte = 5
        assert!(matches!(decode(&b), Err(Error::Length { .. })));
    }

    #[test]
    fn truncated_operand_marks_invalid() {
        // mov with only the operand token of an indexed operand, index missing
        let m = op(54, 0, &[&[2 | 0xf << 4 | 8 << 12 | 1 << 20]], &[]);
        let p = decode(&shex(1, 4, &[m])).unwrap();
        assert!(!p.insts[0].valid);
    }

    #[test]
    fn unknown_opcode_has_no_name() {
        assert_eq!(opcode_name(0), Some("add"));
        assert_eq!(opcode_name(107), None);
        assert_eq!(opcode_name(2000), None);
    }
}
