//! Proven scalar reads of the constant data appended to a native program. Code addresses
//! stay symbolic: they are never substituted with host/device addresses or numeric zeros.

use spirv::{Op, StorageClass};

use super::{SpirvError, Tr, R};
use crate::shader::gfx10::Enc;
use crate::shader::ir::{Func, Inst, Reg, Src, Term, Val, ValDef};
use crate::shader::spirv::alu::{Backend, IBin, Unsupported};

/// Inclusive unsigned bounds. Only simple scalar expressions are understood; a loop
/// recurrence is only bounded as a counter (see `counted`), and other branch-dependent ranges
/// do not establish a proof.
pub(super) fn bounds(f: &Func, s: Src, depth: u32) -> Option<(u32, u32)> {
    if let Src::Const(k) = s {
        return Some((k, k));
    }
    let Src::Val(v) = s else { return None };
    if depth > 24 {
        return None;
    }
    match f.vals[v.0 as usize].def {
        ValDef::Arg => Some((0, u32::MAX)),
        ValDef::Phi { block, index } => {
            // a phi on a cycle never bounds by recursion: it is a counter or nothing
            if let Some(counter) = counted(f, v, depth) {
                return counter;
            }
            let mut range = None;
            for (_, s) in &f.blocks[block].phis[index].args {
                let (lo, hi) = bounds(f, *s, depth + 1)?;
                range = Some(match range {
                    None => (lo, hi),
                    Some((a, b)) => (lo.min(a), hi.max(b)),
                });
            }
            range
        }
        ValDef::Inst { block, index } => {
            let i = &f.blocks[block].insts[index];
            // SCC and the high half of a result are not the arithmetic result.
            let dst = i.dsts.iter().position(|d| d.1 == v)?;
            if i.instr.name() == "s_mov_b64" {
                return bounds(f, *i.srcs.first()?.get(dst)?, depth + 1);
            }
            // a 64-bit byte offset: a dword index sign-extended (`s_ashr_i32 hi, lo, 31`) and
            // scaled; the halves are bounded apart, the high one only when nothing reaches it
            if i.instr.name() == "s_lshl_b64" && dst < 2 {
                let &[lo, hi] = i.srcs.first()?.as_slice() else {
                    return None;
                };
                let Src::Const(k) = *i.srcs.get(1)?.first()? else {
                    return None;
                };
                let k = k & 63;
                let (a, b) = bounds(f, lo, depth + 1)?;
                if k >= 32 || bounds(f, hi, depth + 1)? != (0, 0) || b.checked_shl(k)? >> k != b {
                    return None;
                }
                return Some(if dst == 0 { (a << k, b << k) } else { (0, 0) });
            }
            if dst != 0 {
                return None;
            }
            let a = *i.srcs.first()?.first()?;
            if i.instr.name() == "s_mov_b32" {
                return bounds(f, a, depth + 1);
            }
            let b = *i.srcs.get(1)?.first()?;
            if i.instr.name() == "s_and_b32" {
                return match (a, b) {
                    (Src::Const(k), _) | (_, Src::Const(k)) => Some((0, k)),
                    _ => None,
                };
            }
            let (lo, hi) = bounds(f, a, depth + 1)?;
            let Src::Const(k) = b else { return None };
            match i.instr.name() {
                "s_lshl_b32" => {
                    let scale = 1u32 << (k & 31);
                    Some((lo.checked_mul(scale)?, hi.checked_mul(scale)?))
                }
                "s_lshr_b32" => Some((lo >> (k & 31), hi >> (k & 31))),
                // a non-negative value shifts like an unsigned one
                "s_ashr_i32" if hi < 1 << 31 => Some((lo >> (k & 31), hi >> (k & 31))),
                "s_add_u32" | "s_add_i32" => Some((lo.checked_add(k)?, hi.checked_add(k)?)),
                _ => None,
            }
        }
    }
}

/// The bounds of a loop counter, when `v` is a phi on a cycle (`None` when it is on none).
/// The cycle's values are phis, `s_mov_b32` copies and `+1` adds (`s_add_i32`/`s_add_u32`);
/// whatever else feeds them is bounded on its own. A copy or phi may read an add only past a
/// `s_cmp_eq_u32`/`s_cmp_lg_u32` of that add against a constant `n`, on the branch side where
/// they differ (a phi on that edge, a copy in a block whose only predecessor branches so), the
/// compare and the add in that predecessor. Then, by induction over the execution, while every
/// outside input lies in `[lo, n - 1]` the copies and phis do too and the adds in `[lo + 1, n]`:
/// an add exceeds the copies by one, and the only value it can exceed `n - 1` with is `n`, which
/// the guard keeps from them.
fn counted(f: &Func, v: Val, depth: u32) -> Option<Option<(u32, u32)>> {
    let add_of = |x: Val| -> Option<Src> {
        let ValDef::Inst { block, index } = f.vals[x.0 as usize].def else {
            return None;
        };
        let i = &f.blocks[block].insts[index];
        if !matches!(i.instr.name(), "s_add_i32" | "s_add_u32") || i.dsts.first()?.1 != x {
            return None;
        }
        match (*i.srcs.first()?.first()?, *i.srcs.get(1)?.first()?) {
            (Src::Const(1), y) | (y, Src::Const(1)) => Some(y),
            _ => None,
        }
    };
    let copy_of = |x: Val| -> Option<(Src, usize)> {
        let ValDef::Inst { block, index } = f.vals[x.0 as usize].def else {
            return None;
        };
        let i = &f.blocks[block].insts[index];
        if i.instr.name() != "s_mov_b32" || i.dsts.first()?.1 != x {
            return None;
        }
        Some((*i.srcs.first()?.first()?, block))
    };
    let phi_of = |x: Val| match f.vals[x.0 as usize].def {
        ValDef::Phi { block, index } => Some((block, index)),
        _ => None,
    };
    let internal = |x: Val| phi_of(x).is_some() || copy_of(x).is_some() || add_of(x).is_some();
    // the limit `n` when `pred` reaches `succ` only where `add != n`
    let guard = |add: Val, pred: usize, succ: usize| -> Option<u32> {
        let ValDef::Inst { block, .. } = f.vals[add.0 as usize].def else {
            return None;
        };
        let Term::Branch {
            op,
            cond,
            taken,
            fall,
        } = &f.blocks[pred].term
        else {
            return None;
        };
        let &[(Reg::Scc, Src::Val(c))] = cond.as_slice() else {
            return None;
        };
        let ValDef::Inst { block: cb, index } = f.vals[c.0 as usize].def else {
            return None;
        };
        let cmp = &f.blocks[cb].insts[index];
        if block != pred || cb != pred || taken == fall || cmp.dsts.first()?.1 != c {
            return None;
        }
        let n = match (*cmp.srcs.first()?.first()?, *cmp.srcs.get(1)?.first()?) {
            (Src::Val(x), Src::Const(n)) | (Src::Const(n), Src::Val(x)) if x == add => n,
            _ => return None,
        };
        let differ = match (cmp.instr.name(), *op) {
            ("s_cmp_eq_u32", "s_cbranch_scc0") | ("s_cmp_lg_u32", "s_cbranch_scc1") => *taken,
            ("s_cmp_eq_u32", "s_cbranch_scc1") | ("s_cmp_lg_u32", "s_cbranch_scc0") => *fall,
            _ => return None,
        };
        (differ == succ && n > 0).then_some(n)
    };
    let mut nodes = vec![v];
    let mut cyclic = false;
    let mut leaves = Vec::new();
    let mut limit: Option<u32> = None;
    let mut adds = false;
    let mut k = 0;
    while let Some(&x) = nodes.get(k) {
        k += 1;
        if nodes.len() > 64 {
            return cyclic.then_some(None);
        }
        // (input, the edge it is read on: none for an add)
        let ins: Vec<(Src, Option<(usize, usize)>)> = if let Some((b, i)) = phi_of(x) {
            f.blocks[b].phis[i]
                .args
                .iter()
                .map(|&(p, s)| (s, Some((p, b))))
                .collect()
        } else if let Some((s, b)) = copy_of(x) {
            // in the add's own block the copy may follow the add past no guard
            let edge = match f.blocks[b].preds.as_slice() {
                &[p] if p != b => Some((p, b)),
                _ => None,
            };
            vec![(s, edge)]
        } else {
            adds = true;
            vec![(add_of(x)?, None)]
        };
        for (s, edge) in ins {
            let Src::Val(y) = s else {
                leaves.push(s);
                continue;
            };
            if !internal(y) {
                leaves.push(s);
                continue;
            }
            cyclic |= y == v;
            if add_of(y).is_some() {
                // an add reads no add, and a copy or phi reads one only past its guard
                let n = edge.and_then(|(p, b)| guard(y, p, b));
                let Some(n) = n.filter(|n| limit.is_none_or(|l| l == *n)) else {
                    limit = Some(0);
                    continue;
                };
                limit = Some(n);
            }
            if !nodes.contains(&y) {
                nodes.push(y);
            }
        }
    }
    if !cyclic {
        return None;
    }
    if limit == Some(0) {
        return Some(None);
    }
    let mut range: Option<(u32, u32)> = None;
    for s in leaves {
        let Some((lo, hi)) = bounds(f, s, depth + 1) else {
            return Some(None);
        };
        range = Some(range.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
    }
    let Some((lo, hi)) = range else {
        return Some(None);
    };
    Some(match (adds, limit) {
        (false, _) => Some((lo, hi)),
        (true, Some(n)) if hi < n => Some((lo, n - 1)),
        _ => None,
    })
}

/// PC dwords are never ordinary integers. Low halves use a separate register bank
/// containing byte offsets into the program; high halves and carries stay symbolic.
#[derive(Clone, Copy, Debug)]
pub(super) enum CodeKind {
    Low(u32, u32),
    High,
    Carry,
}

pub(super) struct CodeValues {
    tainted: Vec<bool>,
    kinds: Vec<Option<CodeKind>>,
    visited: Vec<bool>,
}

fn refusal(name: &str, at: usize, reason: &str) -> SpirvError {
    SpirvError::Unsupported(Unsupported {
        chunk: 9,
        op: format!("PC-relative {name} at +{at:#x}: {reason}"),
    })
}

impl CodeValues {
    pub(super) fn has(&self, s: Src) -> bool {
        match s {
            Src::CodeLo(_) | Src::CodeHi => true,
            Src::Val(v) => self.tainted.get(v.0 as usize).copied().unwrap_or(false),
            _ => false,
        }
    }

    pub(super) fn kind(&self, s: Src) -> Option<CodeKind> {
        match s {
            Src::CodeLo(o) => Some(CodeKind::Low(o, o)),
            Src::CodeHi => Some(CodeKind::High),
            Src::Val(v) => self.kinds.get(v.0 as usize).copied().flatten(),
            _ => None,
        }
    }

    pub(super) fn new(f: &Func) -> R<Self> {
        let symbolic = |s: &Src| matches!(s, Src::CodeLo(_) | Src::CodeHi);
        if !f.blocks.iter().any(|b| {
            b.phis.iter().any(|p| p.args.iter().any(|a| symbolic(&a.1)))
                || b.insts.iter().any(|i| {
                    i.srcs
                        .iter()
                        .flatten()
                        .chain(i.imps.iter().map(|a| &a.1))
                        .any(symbolic)
                })
                || matches!(&b.term, Term::Branch { cond, .. } if cond.iter().any(|a| symbolic(&a.1)))
        }) {
            return Ok(Self {
                tainted: Vec::new(),
                kinds: Vec::new(),
                visited: Vec::new(),
            });
        }
        let mut this = Self {
            tainted: vec![false; f.vals.len()],
            kinds: vec![None; f.vals.len()],
            visited: vec![false; f.vals.len()],
        };
        // Propagate provenance even through unsupported instructions. Otherwise a copy,
        // phi or SCC use could disguise a code address as an ordinary numeric operand.
        let mut users = vec![Vec::new(); f.vals.len()];
        let mut work = Vec::new();
        let mut edges = |dst: Val, srcs: Vec<Src>| {
            for s in srcs {
                match s {
                    Src::Val(v) => users[v.0 as usize].push(dst),
                    Src::CodeLo(_) | Src::CodeHi if !this.tainted[dst.0 as usize] => {
                        this.tainted[dst.0 as usize] = true;
                        work.push(dst);
                    }
                    _ => {}
                }
            }
        };
        for b in &f.blocks {
            for p in &b.phis {
                edges(p.dst, p.args.iter().map(|a| a.1).collect());
            }
            for i in &b.insts {
                // A proven load consumes an address and produces numeric data.
                if i.instr.enc == Enc::Smem && i.instr.name().starts_with("s_load_dword") {
                    continue;
                }
                for (_, dst) in &i.dsts {
                    edges(
                        *dst,
                        i.srcs
                            .iter()
                            .flatten()
                            .copied()
                            .chain(i.imps.iter().map(|a| a.1))
                            .collect(),
                    );
                }
            }
        }
        while let Some(v) = work.pop() {
            for &u in &users[v.0 as usize] {
                if !this.tainted[u.0 as usize] {
                    this.tainted[u.0 as usize] = true;
                    work.push(u);
                }
            }
        }
        for n in 0..f.vals.len() {
            if this.tainted[n] {
                this.prove(f, Src::Val(Val(n as u32)), 0);
            }
        }
        for b in &f.blocks {
            for p in &b.phis {
                if this.has(Src::Val(p.dst)) && this.kind(Src::Val(p.dst)).is_none() {
                    return Err(refusal(
                        "phi",
                        b.at,
                        "code address has mixed, cyclic or unproved incoming values",
                    ));
                }
            }
            for i in &b.insts {
                if !i
                    .srcs
                    .iter()
                    .flatten()
                    .chain(i.imps.iter().map(|a| &a.1))
                    .any(|s| this.has(*s))
                {
                    continue;
                }
                if i.instr.enc == Enc::Smem && i.instr.name().starts_with("s_load_dword") {
                    if i.srcs.iter().skip(1).flatten().any(|s| this.has(*s))
                        || i.imps.iter().any(|a| this.has(a.1))
                    {
                        return Err(refusal(
                            i.instr.name(),
                            i.instr.at,
                            "a symbolic scalar offset has no proven unsigned bounds",
                        ));
                    }
                    // Validate the entire address in code_load, including its high half.
                    continue;
                }
                if i.dsts.is_empty()
                    || i.dsts
                        .iter()
                        .any(|(_, v)| this.has(Src::Val(*v)) && this.kind(Src::Val(*v)).is_none())
                {
                    return Err(refusal(i.instr.name(), i.instr.at,
                        "the program's own address outside a proven PC-relative construction; missing bounded scalar address proof"));
                }
            }
            if let Term::Branch { op, cond, .. } = &b.term {
                if cond.iter().any(|a| this.has(a.1)) {
                    return Err(refusal(
                        op,
                        b.at,
                        "a symbolic code address or carry controls a branch",
                    ));
                }
            }
        }
        Ok(this)
    }

    fn prove(&mut self, f: &Func, s: Src, depth: u32) -> Option<CodeKind> {
        if depth > 24 {
            return None;
        }
        let Src::Val(v) = s else {
            return self.kind(s);
        };
        if !self.has(s) {
            return None;
        }
        if let Some(k) = self.kind(s) {
            return Some(k);
        }
        if self.visited[v.0 as usize] {
            return None;
        }
        self.visited[v.0 as usize] = true;
        let k = match f.vals[v.0 as usize].def {
            ValDef::Arg => return None,
            ValDef::Phi { block, index } => {
                let mut merged = None;
                for (_, a) in &f.blocks[block].phis[index].args {
                    let k = self.prove(f, *a, depth + 1)?;
                    merged = Some(match (merged, k) {
                        (None, k) => k,
                        (Some(CodeKind::Low(a, b)), CodeKind::Low(c, d)) => {
                            CodeKind::Low(a.min(c), b.max(d))
                        }
                        (Some(CodeKind::High), CodeKind::High) => CodeKind::High,
                        _ => return None,
                    });
                }
                merged?
            }
            ValDef::Inst { block, index } => {
                let i = &f.blocks[block].insts[index];
                let dst = i.dsts.iter().position(|a| a.1 == v)?;
                match i.instr.name() {
                    "s_mov_b32" | "s_mov_b64" => {
                        self.prove(f, *i.srcs.first()?.get(dst)?, depth + 1)?
                    }
                    "s_add_u32" => {
                        let (a, b) = (i.srcs[0][0], i.srcs[1][0]);
                        let (base, offset) = if self.has(a) && !self.has(b) {
                            (a, b)
                        } else if self.has(b) && !self.has(a) {
                            (b, a)
                        } else {
                            return None;
                        };
                        let CodeKind::Low(lo, hi) = self.prove(f, base, depth + 1)? else {
                            return None;
                        };
                        let (a, b) = bounds(f, offset, 0)?;
                        let (lo, hi) = (lo.checked_add(a)?, hi.checked_add(b)?);
                        let data = f.code_data.as_ref()?;
                        let end = u64::from(data.at) + 4 * data.words.len() as u64;
                        if u64::from(hi) >= end {
                            return None;
                        }
                        if i.dsts[dst].0 == Reg::Scc {
                            CodeKind::Carry
                        } else {
                            CodeKind::Low(lo, hi)
                        }
                    }
                    "s_addc_u32" => {
                        let carry = i.imps.iter().find(|a| a.0 == Reg::Scc)?.1;
                        // the other addend is the high half of an offset proved below 2^32
                        let (high, zero) = high_and_zero(&i.srcs, |s| self.has(s))?;
                        if !matches!(self.prove(f, high, depth + 1)?, CodeKind::High)
                            || bounds(f, zero, 0) != Some((0, 0))
                            || !matches!(self.prove(f, carry, depth + 1)?, CodeKind::Carry)
                        {
                            return None;
                        }
                        // The high result's SCC is deliberately not a numeric zero.
                        if i.dsts[dst].0 == Reg::Scc {
                            CodeKind::Carry
                        } else {
                            CodeKind::High
                        }
                    }
                    _ => return None,
                }
            }
        };
        self.kinds[v.0 as usize] = Some(k);
        Some(k)
    }
}

/// Copies and phis must preserve the matching high half. In particular, a carry
/// from another add, an omitted addc, or independently selected halves are not a pair.
fn paired(f: &Func, low: Src, high: Src) -> bool {
    paired_in(f, low, high, 0, &mut 1024)
}

fn paired_in(f: &Func, low: Src, high: Src, depth: u32, budget: &mut u32) -> bool {
    if depth > 24 || *budget == 0 {
        return false;
    }
    *budget -= 1;
    for (s, other, is_low) in [(low, high, true), (high, low, false)] {
        let Src::Val(v) = s else {
            continue;
        };
        if let ValDef::Inst { block, index } = f.vals[v.0 as usize].def {
            let i = &f.blocks[block].insts[index];
            if matches!(i.instr.name(), "s_mov_b32" | "s_mov_b64") {
                let Some(dst) = i.dsts.iter().position(|a| a.1 == v) else {
                    return false;
                };
                let src = i.srcs[0][dst];
                return if is_low {
                    paired_in(f, src, other, depth + 1, budget)
                } else {
                    paired_in(f, other, src, depth + 1, budget)
                };
            }
        }
    }
    // Unwrap copies on BOTH halves before matching phis by predecessor. Expanding
    // a low phi before a copied high phi would incorrectly compare unrelated edges.
    for (s, other, is_low) in [(low, high, true), (high, low, false)] {
        let Src::Val(v) = s else {
            continue;
        };
        let ValDef::Phi { block, index } = f.vals[v.0 as usize].def else {
            continue;
        };
        let other_phi = if let Src::Val(v) = other {
            match f.vals[v.0 as usize].def {
                ValDef::Phi { block: b, index } if b == block => Some(&f.blocks[b].phis[index]),
                _ => None,
            }
        } else {
            None
        };
        return f.blocks[block].phis[index].args.iter().all(|(pred, src)| {
            let other = if let Some(p) = other_phi {
                let Some((_, src)) = p.args.iter().find(|a| a.0 == *pred) else {
                    return false;
                };
                *src
            } else {
                other
            };
            if is_low {
                paired_in(f, *src, other, depth + 1, budget)
            } else {
                paired_in(f, other, *src, depth + 1, budget)
            }
        });
    }
    if matches!((low, high), (Src::CodeLo(_), Src::CodeHi)) {
        return true;
    }
    let (Src::Val(lo), Src::Val(hi)) = (low, high) else {
        return false;
    };
    let (
        ValDef::Inst {
            block: lb,
            index: li,
        },
        ValDef::Inst {
            block: hb,
            index: hi_i,
        },
    ) = (f.vals[lo.0 as usize].def, f.vals[hi.0 as usize].def)
    else {
        return false;
    };
    let (add, carry) = (&f.blocks[lb].insts[li], &f.blocks[hb].insts[hi_i]);
    if add.instr.name() != "s_add_u32" || carry.instr.name() != "s_addc_u32" {
        return false;
    }
    // the high addend that is not zero is the one the base's high half pairs with
    let Some((high, _)) = high_and_zero(&carry.srcs, |s| bounds(f, s, 0) != Some((0, 0))) else {
        return false;
    };
    let scc = add
        .dsts
        .iter()
        .find(|a| a.0 == Reg::Scc)
        .map(|a| Src::Val(a.1));
    if scc.is_none() || carry.imps.iter().find(|a| a.0 == Reg::Scc).map(|a| a.1) != scc {
        return false;
    }
    paired_in(f, add.srcs[0][0], high, depth + 1, budget)
        || paired_in(f, add.srcs[1][0], high, depth + 1, budget)
}

/// The two addends of a `s_addc_u32` as (the one `is_high` holds for, the other), when it holds
/// for exactly one of them.
fn high_and_zero(srcs: &[Vec<Src>], is_high: impl Fn(Src) -> bool) -> Option<(Src, Src)> {
    let (a, b) = (*srcs.first()?.first()?, *srcs.get(1)?.first()?);
    match (is_high(a), is_high(b)) {
        (true, false) => Some((a, b)),
        (false, true) => Some((b, a)),
        _ => None,
    }
}

impl Tr<'_> {
    fn code_var(&mut self, reg: Reg) -> u32 {
        if let Some(&v) = self.code_vars.get(&reg) {
            return v;
        }
        let tu = self.g.t_u32();
        let ptr = self.g.t_ptr(StorageClass::Private, tu);
        let v = self.g.m.global_var(ptr, StorageClass::Private, None);
        self.g.m.name(v, &format!("code_offset_{reg}"));
        self.extra_iface.push(v);
        self.code_vars.insert(reg, v);
        v
    }

    fn code_read(&mut self, s: Src) -> R<u32> {
        match s {
            Src::CodeLo(o) => Ok(self.g.k(o)),
            Src::Val(v) if matches!(self.code_values.kind(s), Some(CodeKind::Low(..))) => {
                let var = self.code_var(self.f.vals[v.0 as usize].reg);
                let tu = self.g.t_u32();
                Ok(self.g.load(tu, var))
            }
            _ => super::bad("a code offset without a proof"),
        }
    }

    pub(super) fn code_address(&mut self, i: &Inst) -> R<bool> {
        if !i.dsts.iter().any(|a| self.code_values.has(Src::Val(a.1))) {
            return Ok(false);
        }
        for (dst, (reg, val)) in i.dsts.iter().enumerate() {
            match self.code_values.kind(Src::Val(*val)) {
                Some(CodeKind::Low(..)) => {
                    let value = if i.instr.name() == "s_add_u32" {
                        let (a, b) = (i.srcs[0][0], i.srcs[1][0]);
                        let (base, off) = if self.code_values.has(a) {
                            (a, b)
                        } else {
                            (b, a)
                        };
                        let a = self.code_read(base)?;
                        let b = self.read(off)?;
                        let b = self.bits_of(b);
                        self.g.ibin(IBin::Add, a, b)
                    } else {
                        self.code_read(i.srcs[0][dst])?
                    };
                    let var = self.code_var(*reg);
                    self.g.store(var, value);
                }
                Some(CodeKind::High | CodeKind::Carry) => {}
                None => {
                    let value = self.read(i.srcs[0][dst])?;
                    self.write(*reg, *val, value)?;
                }
            }
        }
        Ok(true)
    }

    pub(super) fn code_phi(&mut self, reg: Reg, dst: Val, src: Src) -> R<bool> {
        if !self.code_values.has(Src::Val(dst)) {
            return Ok(false);
        }
        if matches!(
            self.code_values.kind(Src::Val(dst)),
            Some(CodeKind::Low(..))
        ) {
            let value = self.code_read(src)?;
            let var = self.code_var(reg);
            self.g.store(var, value);
        }
        Ok(true)
    }
}

impl Tr<'_> {
    /// Intercept the load before the ordinary operand reader encounters its symbolic PC.
    pub(super) fn code_load(&mut self, i: &Inst) -> R<Option<Vec<u32>>> {
        let name = i.instr.name();
        if i.instr.enc != Enc::Smem || !name.starts_with("s_load_dword") {
            return Ok(None);
        }
        let Some([base, high]) = i.srcs.first().map(Vec::as_slice) else {
            return Ok(None);
        };
        if !self.code_values.has(*base) && !self.code_values.has(*high) {
            return Ok(None);
        }
        let refuse = |reason: &str| {
            super::SpirvError::Unsupported(Unsupported {
                chunk: 9,
                op: format!("PC-relative {name} at +{:#x}: {reason}", i.instr.at),
            })
        };
        let Some(CodeKind::Low(base_lo, base_hi)) = self.code_values.kind(*base) else {
            return Err(refuse("the low address has no proven code bounds"));
        };
        if !paired(self.f, *base, *high) {
            return Err(refuse(
                "the high address does not match the low address and its carry",
            ));
        }
        let n = match name {
            "s_load_dword" => 1,
            "s_load_dwordx2" => 2,
            "s_load_dwordx4" => 4,
            "s_load_dwordx8" => 8,
            "s_load_dwordx16" => 16,
            _ => return Err(refuse("unsupported load width")),
        };
        if i.dsts.len() != n as usize {
            return super::bad("a PC-relative load whose results do not match its width");
        }
        let off = i
            .srcs
            .get(1)
            .and_then(|s| s.first())
            .copied()
            .unwrap_or(Src::Const(0));
        let (lo, hi) = bounds(self.f, off, 0)
            .ok_or_else(|| refuse("the scalar offset has no proven unsigned bounds"))?;
        // RDNA2 7.2.1 masks EACH component's two low bits. A negative combined
        // immediate/SGPR offset is undefined and cannot establish a constant-data read.
        let imm = i64::from(i.instr.mem.offset & !3);
        let (lo, hi) = (lo & !3, hi & !3);
        if imm + i64::from(lo) < 0 {
            return Err(refuse("the combined offset may be negative"));
        }
        let start = i64::from(base_lo & !3) + imm + i64::from(lo);
        let end = i64::from(base_hi & !3) + imm + i64::from(hi) + i64::from(4 * n);
        let data = self
            .f
            .code_data
            .as_ref()
            .ok_or_else(|| refuse("no trailing constant data was retained"))?;
        let data_end = i64::from(data.at) + 4 * data.words.len() as i64;
        if start < i64::from(data.at) || end > data_end {
            return Err(refuse(
                "the complete load range is not within the binary's trailing constant data",
            ));
        }
        let (start, end) = (start as u32, end as u32);
        let count = (end - start) / 4;
        // Bound the initializer and its SPIR-V instruction size. Do not build an unbounded
        // selection tree or a runtime allocation for a huge native table.
        if count > 16384 {
            return Err(refuse("the constant array exceeds 16384 dwords"));
        }
        let tu = self.g.t_u32();
        let var = if let Some(&var) = self.code_arrays.get(&(start, end)) {
            var
        } else {
            let first = ((start - data.at) / 4) as usize;
            let values: Vec<_> = data.words[first..first + count as usize]
                .iter()
                .map(|&v| self.g.k(v))
                .collect();
            let size = self.g.k(count);
            let array = self.g.m.fresh_array(tu, size);
            let init = self.g.m.global(Op::ConstantComposite, Some(array), &values);
            let ptr = self.g.t_ptr(StorageClass::Private, array);
            let var = self.g.m.global_var(ptr, StorageClass::Private, Some(init));
            self.g.m.name(var, "native_constants");
            self.extra_iface.push(var);
            self.code_arrays.insert((start, end), var);
            var
        };
        let value = self.read(off)?;
        let value = self.bits_of(value);
        let two = self.g.k(2);
        let offset = self.g.op(Op::ShiftRightLogical, tu, &[value, two]);
        let base = self.code_read(*base)?;
        let base = self.g.op(Op::ShiftRightLogical, tu, &[base, two]);
        let index = self.g.ibin(IBin::Add, base, offset);
        let first = self.g.k((base_lo & !3) / 4 + lo / 4);
        let index = self.g.ibin(IBin::Sub, index, first);
        let ptr = self.g.t_ptr(StorageClass::Private, tu);
        let mut result = Vec::new();
        for j in 0..n {
            let j = self.g.k(j);
            let index = self.g.ibin(IBin::Add, index, j);
            let address = self.g.op(Op::AccessChain, ptr, &[var, index]);
            result.push(self.g.load(tu, address));
        }
        Ok(Some(result))
    }
}
