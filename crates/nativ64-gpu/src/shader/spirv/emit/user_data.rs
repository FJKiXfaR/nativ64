//! Scalar reads through a compute program's spilled-user-data address. Its byte zero
//! names user dword 16; the root block stores dwords 0..31 and 32..61 separately.

use spirv::Op;

use super::code_data::bounds;
use super::{Tr, R};
use crate::fx::HashMap;
use crate::shader::gfx10::Enc;
use crate::shader::ir::{Func, Inst, Reg, Src, ValDef};
use crate::shader::spirv::alu::{Backend, Ctx, Opd, Unsupported};

#[derive(Clone, Copy)]
pub(super) struct Load {
    /// A fixed index avoids address arithmetic; otherwise the proven index is dynamic.
    pub(super) first: Option<u32>,
}

fn definition(f: &Func, s: Src) -> Option<&Inst> {
    let Src::Val(v) = s else { return None };
    let ValDef::Inst { block, index } = f.vals[v.0 as usize].def else {
        return None;
    };
    Some(&f.blocks[block].insts[index])
}

/// Copies of either half of a pointer, including `s_mov_b64`.
fn uncopied(f: &Func, mut s: Src) -> Src {
    for _ in 0..24 {
        let Some(i) = definition(f, s) else { break };
        let Src::Val(v) = s else { break };
        let Some(dst) = i.dsts.iter().position(|d| d.1 == v) else {
            break;
        };
        match i.instr.name() {
            "s_mov_b32" | "s_mov_b64" => {
                let Some(&next) = i.srcs.first().and_then(|w| w.get(dst)) else {
                    break;
                };
                s = next;
            }
            _ => break,
        }
    }
    s
}

fn user_arg(f: &Func, s: Src, n: u16) -> bool {
    matches!(uncopied(f, s), Src::Val(v)
        if f.vals[v.0 as usize].def == ValDef::Arg && f.vals[v.0 as usize].reg == Reg::S(n))
}

fn high(f: &Func, s: Src) -> bool {
    let s = uncopied(f, s);
    if user_arg(f, s, 1) {
        return true;
    }
    let Some(i) = definition(f, s) else {
        return false;
    };
    // The address is 40 bits; upper bits may carry flags. Preserve all address bits.
    i.instr.name() == "s_and_b32"
        && i.dsts.first().is_some_and(|d| Src::Val(d.1) == s)
        && matches!(i.srcs.as_slice(), [a, b]
            if matches!((a.as_slice(), b.as_slice()),
                ([x], [Src::Const(k)]) | ([Src::Const(k)], [x])
                    if k & 0xff == 0xff && user_arg(f, *x, 1)))
}

/// Bounds on the byte displacement of a pointer from the spill base. A paired ADD/ADDC
/// must use the SAME low-half carry; a carry from another expression is not an address.
fn base_bounds(f: &Func, lo: Src, hi: Src, depth: u32) -> Option<(u32, u32)> {
    if depth > 24 {
        return None;
    }
    let (lo, hi) = (uncopied(f, lo), uncopied(f, hi));
    if user_arg(f, lo, 0) && high(f, hi) {
        return Some((0, 0));
    }
    let i = definition(f, lo)?;
    if i.dsts.first().map(|d| Src::Val(d.1)) != Some(lo) {
        return None;
    }
    let a = *i.srcs.first()?.first()?;
    let b = *i.srcs.get(1)?.first()?;
    // Clearing the base's ignored alignment bits preserves the spill address.
    if i.instr.name() == "s_and_b32" {
        return match (a, b) {
            (x, Src::Const(0xffff_fffc)) | (Src::Const(0xffff_fffc), x)
                if user_arg(f, x, 0) && high(f, hi) =>
            {
                Some((0, 0))
            }
            _ => None,
        };
    }
    if i.instr.name() != "s_add_u32" {
        return None;
    }
    // Match SCC explicitly (rather than accepting an arbitrary add-with-carry).
    let parent_hi = definition(f, hi).and_then(|h| {
        let carry = Src::Val(i.dsts.get(1)?.1);
        (h.instr.name() == "s_addc_u32"
            && h.dsts.first().map(|d| Src::Val(d.1)) == Some(hi)
            && h.srcs.get(1)?.as_slice() == [Src::Const(0)]
            && h.imps.iter().any(|&(r, s)| r == Reg::Scc && s == carry))
        .then(|| h.srcs[0][0])
    });
    for (pointer, addend) in [(a, b), (b, a)] {
        let Some((min, max)) = base_bounds(f, pointer, parent_hi.unwrap_or(hi), depth + 1) else {
            continue;
        };
        let Some((add_min, add_max)) = bounds(f, addend, 0) else {
            continue;
        };
        let (min, max) = (min.checked_add(add_min)?, max.checked_add(add_max)?);
        // Without ADDC, only offsets within the aligned base dword cannot wrap the low half.
        if parent_hi.is_some() || max < 4 {
            return Some((min, max));
        }
    }
    None
}

pub(super) fn loads(f: &Func, spill: bool) -> R<HashMap<(usize, usize), Load>> {
    let mut out = HashMap::default();
    if !spill {
        return Ok(out);
    }
    for (b, blk) in f.blocks.iter().enumerate() {
        for (k, i) in blk.insts.iter().enumerate() {
            if i.instr.enc != Enc::Smem || !i.instr.name().starts_with("s_load_dword") {
                continue;
            }
            let Some(&[lo, hi]) = i.srcs.first().map(Vec::as_slice) else {
                continue;
            };
            let Some((base_min, base_max)) = base_bounds(f, lo, hi, 0) else {
                continue;
            };
            let offset = i
                .srcs
                .get(1)
                .and_then(|s| s.first())
                .copied()
                .unwrap_or(Src::Const(0));
            let refuse = |reason: &str| {
                super::SpirvError::Unsupported(Unsupported {
                    chunk: 9,
                    op: format!("user-data load: {reason}"),
                })
            };
            let (min, max) = bounds(f, offset, 0).ok_or_else(|| {
                refuse("offset may exceed the root block (no proven unsigned bounds)")
            })?;
            // RDNA2 masks EACH component independently; SGPR offsets are unsigned,
            // the immediate is signed. A negative combined displacement is undefined.
            let imm = i64::from(i.instr.mem.offset & !3);
            if imm + i64::from(min & !3) < 0 {
                return Err(refuse(
                    "combined offset may be negative (outside the root block)",
                ));
            }
            let min = i64::from(base_min & !3) + imm + i64::from(min & !3);
            let max = i64::from(base_max & !3) + imm + i64::from(max & !3);
            let end = 32 + i64::from(super::stage::USER_HIGH_DWORDS);
            if min < 0 || 16 + max / 4 + i.dsts.len() as i64 > end {
                return Err(refuse(
                    "complete load range is outside the root block's user dwords 16..61",
                ));
            }
            let first = 16 + min / 4;
            out.insert(
                (b, k),
                Load {
                    first: (min == max).then_some(first as u32),
                },
            );
        }
    }
    Ok(out)
}

impl Tr<'_> {
    pub(super) fn user_data_load(
        &mut self,
        c: &Ctx<super::Gen>,
        load: Load,
        n: usize,
    ) -> R<Vec<Opd<super::Gen>>> {
        let root = self.root();
        if let Some(first) = load.first {
            return Ok((0..n)
                .map(|j| Opd::V(self.user_dword(root, first + j as u32)))
                .collect());
        }
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let lo = self.bits_of(c.srcs[0][0]);
        let original = self.user_dword(root, 0);
        let delta = self.g.op(Op::ISub, tu, &[lo, original]);
        let mask = self.g.k(!3);
        let delta = self.g.op(Op::BitwiseAnd, tu, &[delta, mask]);
        let mut byte = self.g.k((c.inst.instr.mem.offset & !3) as u32);
        byte = self.g.op(Op::IAdd, tu, &[byte, delta]);
        if let Some(&off) = c.srcs.get(1).and_then(|s| s.first()) {
            let off = self.bits_of(off);
            let off = self.g.op(Op::BitwiseAnd, tu, &[off, mask]);
            byte = self.g.op(Op::IAdd, tu, &[byte, off]);
        }
        let start = self.g.k(16 * 4);
        byte = self.g.op(Op::IAdd, tu, &[byte, start]);
        let t64 = self.t64();
        let root = self.g.op(Op::ConvertPtrToU, t64, &[root]);
        let boundary = self.g.k(32 * 4);
        let gap = self.g.k(520 - 32 * 4);
        let zero = self.g.k(0);
        let mut out = Vec::new();
        for j in 0..n {
            let j = self.g.k(4 * j as u32);
            let logical = self.g.op(Op::IAdd, tu, &[byte, j]);
            let high = self.g.op(Op::UGreaterThanEqual, tb, &[logical, boundary]);
            let skip = self.g.select(high, gap, zero);
            let physical = self.g.op(Op::IAdd, tu, &[logical, skip]);
            let physical = self.zext(physical);
            let address = self.add64(root, physical);
            out.push(Opd::V(self.bda_u32(address)));
        }
        Ok(out)
    }
}
