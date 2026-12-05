//! Workgroup-memory address ranges: the dwords a DS instruction may touch, from unsigned bounds
//! of its address in every lane that runs it. Two accesses whose ranges are disjoint never
//! reach the same dword, so a write of one does not race with a read of the other.

use crate::fx::HashMap;

use crate::shader::gfx10::Enc;
use crate::shader::ir::{Func, Inst, Reg, Src, Val, ValDef};

/// Inclusive unsigned bounds of a 32-bit value; arithmetic that could wrap gives no bounds.
type Bounds = (u64, u64);

const MAX: u64 = u32::MAX as u64;

fn checked((lo, hi): Bounds) -> Option<Bounds> {
    (hi <= MAX).then_some((lo, hi))
}

pub(super) struct LdsRanges<'a> {
    f: &'a Func,
    /// `super::dependence::full_values`: EXEC values holding every invocation of the wave.
    full: Vec<bool>,
    /// Thread-id VGPRs and their largest value.
    thread_ids: &'a [(u16, u32)],
    memo: HashMap<Val, Option<Bounds>>,
}

impl<'a> LdsRanges<'a> {
    pub(super) fn new(f: &'a Func, thread_ids: &'a [(u16, u32)]) -> Self {
        LdsRanges {
            f,
            full: super::dependence::full_values(f),
            thread_ids,
            memo: HashMap::default(),
        }
    }

    fn src(&mut self, s: Option<&Src>) -> Option<Bounds> {
        match s? {
            Src::Const(c) => Some((u64::from(*c), u64::from(*c))),
            Src::Val(v) => self.val(*v),
            _ => None,
        }
    }

    /// The bounds of `v` in every lane, or `None`. A cycle (a loop-carried value) has none.
    fn val(&mut self, v: Val) -> Option<Bounds> {
        if let Some(b) = self.memo.get(&v) {
            return *b;
        }
        self.memo.insert(v, None);
        let b = self.compute(v);
        self.memo.insert(v, b);
        b
    }

    fn compute(&mut self, v: Val) -> Option<Bounds> {
        let f = self.f;
        let info = &f.vals[v.0 as usize];
        match info.def {
            ValDef::Arg => match info.reg {
                Reg::V(n) => self
                    .thread_ids
                    .iter()
                    .find(|(r, _)| *r == n)
                    .map(|&(_, max)| (0, u64::from(max))),
                _ => None,
            },
            ValDef::Phi { block, index } => {
                let args = &f.blocks[block].phis[index].args;
                let mut acc: Option<Bounds> = None;
                for (_, a) in args {
                    let b = self.src(Some(a))?;
                    acc = Some(acc.map_or(b, |(lo, hi)| (lo.min(b.0), hi.max(b.1))));
                }
                acc
            }
            ValDef::Inst { block, index } => {
                let i = &f.blocks[block].insts[index];
                let k = i.dsts.iter().position(|(_, d)| *d == v)?;
                let own = self.result(i, k)?;
                // The lanes EXEC leaves out keep the old value, unless EXEC holds them all.
                let all_lanes = {
                    let mut execs = i
                        .imps
                        .iter()
                        .filter(|(r, _)| matches!(r, Reg::ExecLo | Reg::ExecHi))
                        .peekable();
                    execs.peek().is_some()
                        && execs.all(|(_, a)| matches!(a, Src::Val(e) if self.full[e.0 as usize]))
                };
                let mut b = own;
                for (r, a) in &i.imps {
                    if *r == info.reg && !(matches!(r, Reg::V(_)) && all_lanes) {
                        let old = self.src(Some(a))?;
                        b = (b.0.min(old.0), b.1.max(old.1));
                    }
                }
                Some(b)
            }
        }
    }

    /// The bounds of result dword `k` of `i`, for the integer operations an address is made of.
    fn result(&mut self, i: &Inst, k: usize) -> Option<Bounds> {
        let n = i.instr.name();
        let m = &i.instr.mods;
        if k != 0
            || i.instr.dpp.is_some()
            || i.instr.sdwa.is_some()
            || m.abs != 0
            || m.neg != 0
            || m.opsel != 0
            || m.clamp
            || m.omod != 0
        {
            return None;
        }
        let s = |t: &mut Self, j: usize| t.src(i.srcs.get(j).and_then(|d| d.first()));
        let konst = |j: usize| match i.srcs.get(j).and_then(|d| d.first()) {
            Some(Src::Const(c)) => Some(u64::from(*c)),
            _ => None,
        };
        let shl = |(lo, hi): Bounds, by: u64| (by < 32).then(|| (lo << by, hi << by));
        let add = |a: Bounds, b: Bounds| (a.0 + b.0, a.1 + b.1);
        let mul = |a: Bounds, b: Bounds| (a.0 * b.0, a.1 * b.1);
        // a | b lies between the larger operand and their sum
        let or = |a: Bounds, b: Bounds| (a.0.max(b.0), a.1 + b.1);
        let u24 = |a: Bounds| (a.1 < 1 << 24).then_some(a);
        let b = match n {
            "v_mov_b32" | "s_mov_b32" | "v_readfirstlane_b32" => s(self, 0)?,
            "v_add_nc_u32" | "s_add_u32" => add(s(self, 0)?, s(self, 1)?),
            "v_lshlrev_b32" => shl(s(self, 1)?, konst(0)?)?,
            "s_lshl_b32" => shl(s(self, 0)?, konst(1)?)?,
            "v_lshrrev_b32" => {
                let (lo, hi) = s(self, 1)?;
                let by = konst(0)?;
                (by < 32).then(|| (lo >> by, hi >> by))?
            }
            "v_lshl_add_u32" => add(checked(shl(s(self, 0)?, konst(1)?)?)?, s(self, 2)?),
            "v_add_lshl_u32" => shl(checked(add(s(self, 0)?, s(self, 1)?))?, konst(2)?)?,
            "v_lshl_or_b32" => or(checked(shl(s(self, 0)?, konst(1)?)?)?, s(self, 2)?),
            "v_or_b32" | "s_or_b32" => or(s(self, 0)?, s(self, 1)?),
            "v_and_b32" | "s_and_b32" => (0, s(self, 0)?.1.min(s(self, 1)?.1)),
            "v_mul_u32_u24" => mul(u24(s(self, 0)?)?, u24(s(self, 1)?)?),
            "v_mul_lo_u32" | "s_mul_i32" => mul(s(self, 0)?, s(self, 1)?),
            "v_mad_u32_u24" => add(
                checked(mul(u24(s(self, 0)?)?, u24(s(self, 1)?)?))?,
                s(self, 2)?,
            ),
            "v_min_u32" => {
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                (a.0.min(b.0), a.1.min(b.1))
            }
            "v_max_u32" => {
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                (a.0.max(b.0), a.1.max(b.1))
            }
            "v_bfe_u32" => {
                let (_, hi) = s(self, 0)?;
                let (off, w) = (konst(1)? & 31, konst(2)? & 31);
                (0, ((1u64 << w) - 1).min(hi >> off))
            }
            _ => return None,
        };
        checked(b)
    }

    /// The dwords `i` (a DS instruction) may read or write, as inclusive ranges; `None` when
    /// they are unknown (any dword).
    pub(super) fn dwords(&mut self, i: &Inst) -> Option<Vec<Bounds>> {
        let instr = &i.instr;
        let name = instr.name();
        if instr.enc != Enc::Ds || instr.mem.gds {
            return None;
        }
        let rest = name.strip_prefix("ds_")?;
        let size = |s: &str| -> Option<u64> {
            let s = s.trim_end_matches("_d16_hi").trim_end_matches("_d16");
            Some(match s {
                "_b32" => 4,
                "_b64" => 8,
                "_b96" => 12,
                "_b128" => 16,
                "_u8" | "_i8" | "_b8" => 1,
                "_u16" | "_i16" | "_b16" => 2,
                _ => return None,
            })
        };
        let offset = instr.mem.offset as u32;
        // (byte offset, bytes) of each element
        let elems: Vec<(u64, u64)> = match rest
            .strip_prefix("read")
            .or_else(|| rest.strip_prefix("write"))
        {
            Some(r) if r.contains("addtid") => return None,
            Some(r) => {
                let pair = |r: &str, scale: u64| -> Option<Vec<(u64, u64)>> {
                    let bytes = size(r)?;
                    let (o0, o1) = (u64::from(offset & 0xff), u64::from(instr.mem.offset1));
                    Some(vec![(o0 * scale, bytes), (o1 * scale, bytes)])
                };
                if let Some(r) = r.strip_prefix("2st64") {
                    let bytes = size(r)?;
                    pair(r, bytes * 64)?
                } else if let Some(r) = r.strip_prefix('2') {
                    let bytes = size(r)?;
                    pair(r, bytes)?
                } else {
                    vec![(u64::from(offset & 0xffff), size(r)?)]
                }
            }
            None => {
                // the other LDS operations at one address: atomics of 32 or 64 bits
                if [
                    "2_", "2st64", "src2", "condxchg", "append", "consume", "gws", "ordered",
                    "swizzle", "permute", "nop", "barrier",
                ]
                .iter()
                .any(|p| rest.contains(p))
                {
                    return None;
                }
                let bytes = if rest.ends_with("64") { 8 } else { 4 };
                vec![(u64::from(offset & 0xffff), bytes)]
            }
        };
        let addr = self.src(i.srcs.first().and_then(|d| d.first()))?;
        elems
            .into_iter()
            .map(|(off, bytes)| {
                let (lo, hi) = checked((addr.0 + off, addr.1 + off + bytes - 1))?;
                Some((lo >> 2, hi >> 2))
            })
            .collect()
    }
}

/// Whether two dword ranges (`None`: every dword) may share a dword.
pub(super) fn may_overlap(a: &Option<Vec<Bounds>>, b: &Option<Vec<Bounds>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.iter().any(|x| b.iter().any(|y| x.0 <= y.1 && y.0 <= x.1)),
        _ => true,
    }
}
