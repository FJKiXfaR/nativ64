//! The lane index of a pixel program, where only its place in the quad is observed.
//!
//! A pixel wave is built of whole 2x2 quads: lanes `4q..4q+3` are the pixels `(0,0)`, `(1,0)`,
//! `(0,1)`, `(1,1)` of one quad aligned on even pixel coordinates. Which `q` a quad gets is the
//! rasterizer's choice, but `lane & 3` is `(x & 1) | (y & 1) << 1`, whatever the host's subgroup
//! width. So `v_mbcnt(-1, a)` can be run as `a + (lane & 3)` when every reader of the result
//! depends on its two low bits alone (the usual 2x2 dither of a filter tap).

use super::super::gfx10::Instr;
use super::super::ir::{Func, Inst, Reg, Src, Term, Val, ValDef};
use crate::fx::HashSet;

/// What of a value derived from the lane index is the same as on the console.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Known {
    /// Its low `n` bits (`n` is 1 or 2).
    Low(u32),
    /// A wave64 `v_mbcnt_lo(-1, a)`: it stops at 32, so only the `v_mbcnt_hi(-1, .)` that
    /// completes it may read it.
    LoHalf,
}

fn plain(i: &Instr) -> bool {
    i.sdwa.is_none() && i.dpp.is_none() && i.mods == Default::default()
}

fn all_ones(inst: &Inst) -> bool {
    inst.srcs.first().and_then(|s| s.first()) == Some(&Src::Const(u32::MAX))
}

fn exec_of(inst: &Inst) -> [Option<Src>; 2] {
    [Reg::ExecLo, Reg::ExecHi].map(|r| inst.imps.iter().find(|(x, _)| *x == r).map(|p| p.1))
}

/// Whether `inst` is a `v_mbcnt` of an all-ones mask in a pixel program whose result can be
/// computed from the lane's place in its quad (see the module).
pub(crate) fn quad_lane_suffices(f: &Func, inst: &Inst) -> bool {
    if !plain(&inst.instr) || !all_ones(inst) {
        return false;
    }
    let Some(&(_, dst)) = inst.dsts.first() else {
        return false;
    };
    let known = match inst.instr.name() {
        "v_mbcnt_lo_u32_b32" if f.wave32 => Known::Low(2),
        "v_mbcnt_lo_u32_b32" => Known::LoHalf,
        // the high half adds `lane - 32` where the low one stopped: only the pair is the lane
        "v_mbcnt_hi_u32_b32" if !f.wave32 => {
            let Some(&Src::Val(acc)) = inst.srcs.get(1).and_then(|s| s.first()) else {
                return false;
            };
            let ValDef::Inst { block, index } = f.vals[acc.0 as usize].def else {
                return false;
            };
            let lo = &f.blocks[block].insts[index];
            if lo.instr.name() != "v_mbcnt_lo_u32_b32" || !all_ones(lo) {
                return false;
            }
            Known::Low(2)
        }
        _ => return false,
    };
    readers_agree(f, dst, known)
}

/// Whether every reader of `v` sees only what `known` says matches the console.
fn readers_agree(f: &Func, v: Val, known: Known) -> bool {
    let mut work = vec![(v, known)];
    let mut seen = HashSet::default();
    while let Some((x, k)) = work.pop() {
        if !seen.insert((x, k)) {
            continue;
        }
        let me = Src::Val(x);
        let info = &f.vals[x.0 as usize];
        // the EXEC under which `x` was computed, when an instruction computed it
        let made_under = match info.def {
            ValDef::Inst { block, index } => Some(exec_of(&f.blocks[block].insts[index])),
            _ => None,
        };
        for blk in &f.blocks {
            for p in &blk.phis {
                if p.args.iter().any(|(_, a)| *a == me) {
                    work.push((p.dst, k));
                }
            }
            for inst in &blk.insts {
                for (n, operand) in inst.srcs.iter().enumerate() {
                    if !operand.contains(&me) {
                        continue;
                    }
                    match reads(inst, n, k) {
                        Read::Settled => {}
                        Read::Passes(d, k) => work.push((d, k)),
                        Read::Observes => return false,
                    }
                }
                for (r, s) in &inst.imps {
                    if *s != me {
                        continue;
                    }
                    let Some(&(_, d)) = inst.dsts.iter().find(|(d, _)| d == r) else {
                        return false;
                    };
                    // The old value a vector write keeps is that of the lanes outside its
                    // EXEC. Under the EXEC `x` was computed with, those lanes never got the
                    // computed value.
                    let untouched = matches!(r, Reg::V(_))
                        && made_under.is_some_and(|e| e[0].is_some() && e == exec_of(inst));
                    if !untouched {
                        work.push((d, k));
                    }
                }
            }
            if let Term::Branch { cond, .. } = &blk.term {
                if cond.iter().any(|(_, s)| *s == me) {
                    return false;
                }
            }
        }
        if seen.len() > 256 {
            return false;
        }
    }
    true
}

enum Read {
    /// The result is the console's, whole.
    Settled,
    /// The result is in turn only partly the console's.
    Passes(Val, Known),
    /// The read depends on more than what matches.
    Observes,
}

/// Source operand `n` of `inst` reads a value of which `k` matches the console.
fn reads(inst: &Inst, n: usize, k: Known) -> Read {
    if !plain(&inst.instr) {
        return Read::Observes;
    }
    let Some(&(_, d)) = inst.dsts.first() else {
        return Read::Observes;
    };
    let konst = |m: usize| match inst.srcs.get(m).and_then(|s| s.first()) {
        Some(&Src::Const(c)) => Some(c),
        _ => None,
    };
    let name = inst.instr.name();
    let Known::Low(bits) = k else {
        return if name == "v_mbcnt_hi_u32_b32" && n == 1 && all_ones(inst) {
            // the pair's own proof covers its result
            Read::Settled
        } else {
            Read::Observes
        };
    };
    let within = (1u32 << bits) - 1;
    match name {
        // low bits of a sum come from low bits of the terms (no carry out is written)
        "v_add_nc_u32" if inst.dsts.len() == 1 => Read::Passes(d, k),
        "v_and_b32" => match konst(1 - n.min(1)) {
            Some(c) if c & !within == 0 => Read::Settled,
            _ => Read::Observes,
        },
        "v_lshrrev_b32" if n == 1 => match konst(0).map(|c| c & 31) {
            Some(c) if c < bits => Read::Passes(d, Known::Low(bits - c)),
            _ => Read::Observes,
        },
        "v_bfe_u32" if n == 0 => match (konst(1), konst(2)) {
            (Some(at), Some(len)) if (at & 31) + (len & 31) <= bits => Read::Settled,
            _ => Read::Observes,
        },
        _ => Read::Observes,
    }
}
