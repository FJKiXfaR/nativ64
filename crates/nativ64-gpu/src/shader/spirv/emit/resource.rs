//! Memory and resources of the vertex and pixel stages (chunk 9a, `docs/shaders.md`,
//! Resources and Chunk 9 design): which SMEM loads read a descriptor table, scalar and buffer
//! loads and stores as bounds-checked device-address accesses, and `image_sample*` on the
//! bindless arrays.
//!
//! A descriptor a table slot holds is never interpreted: the load that reads it writes the
//! slot's registry index into the first dword of its result (the rest is 0), and the
//! operands that use the descriptor find the object by that index. The words of such a
//! descriptor used as numbers are refused, so nothing can see the stand-in.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use spirv::GlslStd450Op as GL;
use spirv::{Capability, Decoration, Op, StorageClass};

use super::{bad, Gen, Opd, SpirvError, Tr, R};
use crate::shader::gfx10::Enc;
use crate::shader::io::{Class, StageIo};
use crate::shader::ir::{Func, Inst, Reg, Src, Term, Val, ValDef};
use crate::shader::resource::{legacy_typed, unified_typed, SamplerDesc, PACKED};
use crate::shader::spirv::alu::{Backend, Ctx, Unsupported};
use crate::shader::spirv::builder::inst;
use crate::shader::structure::{Guard, LaneUse};

fn refuse<T>(op: &str) -> R<T> {
    Err(SpirvError::Unsupported(Unsupported {
        chunk: 9,
        op: op.to_string(),
    }))
}

// ---------------------------------------------------------------------------------------
// Tracing

/// What the program's SMEM loads and descriptor operands are, found before emission.
pub(in crate::shader::spirv) struct Analysis {
    /// The SMEM loads that read a descriptor table: `(block, instruction)` → user SGPR.
    table_loads: HashMap<(usize, usize), u16>,
    /// Where each loaded descriptor dword comes from: the table's user SGPR and the byte
    /// offset in the table, when the program loads it at a constant one (chunk 10c: the used
    /// rows say whether such a slot is an SRV or a UAV).
    origin: HashMap<Val, (u16, u32)>,
    /// Every value that holds a dword of a loaded descriptor (the loads' results, and copies
    /// and phis of them).
    loaded: HashSet<Val>,
    /// The loaded values that are words 1 to 3 of an image descriptor (an 8-dword load) or
    /// word 2 of a buffer descriptor (a 4-dword load): the program may compute with them (a
    /// texture's size, a buffer's `num_records`).
    numeric: HashSet<Val>,
    /// The table loads whose numeric words the program computes with: they are read from the
    /// view table.
    numeric_loads: HashSet<(usize, usize)>,
    /// By the dword of a descriptor loaded from a used table: that table's user SGPR, so that an
    /// image whose descriptor is loaded at a run-time offset still finds its slot's kind when
    /// every row of the table names the same one.
    table_of_load: HashMap<Val, u16>,
    /// A raw scalar load or a built buffer has a base that does not trace to user data: an
    /// address the program read from memory or computed from it. Those instructions translate
    /// their address through the root block's window table at run time (`translate_va`), so the
    /// stage is not refused; the set names the `(block, instruction)` pairs.
    dynamic: HashSet<(usize, usize)>,
    /// Kept at false: every address form is translated now (`Translated::memory_addresses`).
    memory_addresses: bool,
    /// The program has an `image_store*` or `image_atomic*`: in a vertex or pixel program, which
    /// carries no used-resource rows, an image load through a descriptor without an origin
    /// might then read a UAV.
    image_writes: bool,
}

/// Whether `s` is computed from user data and constants only (scalar arithmetic, copies and
/// phis of such): a root descriptor's address, or a flag word of a buffer the code builds.
fn user_derived(f: &Func, s: Src, depth: u32) -> bool {
    let Src::Val(v) = s else {
        // a constant, or the code address the backend supplies (`s_getpc`): both safe
        return matches!(s, Src::Const(_) | Src::CodeLo(_) | Src::CodeHi);
    };
    if depth > 24 {
        return false;
    }
    let info = f.vals[v.0 as usize];
    match info.def {
        ValDef::Arg => matches!(info.reg, Reg::S(_)),
        ValDef::Phi { block, index } => f.blocks[block].phis[index]
            .args
            .iter()
            .all(|(_, a)| *a == s || user_derived(f, *a, depth + 1)),
        ValDef::Inst { .. } => {
            let Some(i) = def_inst(f, v) else {
                return false;
            };
            matches!(i.instr.enc, Enc::Sop1 | Enc::Sop2 | Enc::Sopk)
                && i.srcs
                    .iter()
                    .flatten()
                    .all(|a| user_derived(f, *a, depth + 1))
        }
    }
}

/// The operands of an `Enc::Flat` instruction (`global_*`, `flat_*`, `scratch_*`): the index
/// into `Inst::srcs` of the address and its dword count, of the data, and of the scalar base
/// (`None` where the opcode has none). `lower_flat` pushes the present ones in that order.
fn flat_parts(i: &Inst) -> (Option<(usize, usize)>, Option<usize>, Option<usize>) {
    use crate::shader::gfx10::ops::Slot;
    use crate::shader::gfx10::Operand;
    let (mut addr, mut data, mut saddr) = (None, None, None);
    let mut at = 0usize;
    for (slot, op) in i.instr.info.slots.iter().zip(&i.instr.operands) {
        match slot {
            Slot::FlatAddr => {
                if let Operand::Reg { count, .. } = op {
                    addr = Some((at, *count as usize));
                    at += 1;
                }
            }
            Slot::Vdata(_) => {
                data = Some(at);
                at += 1;
            }
            Slot::FlatSaddr => {
                if let Operand::Reg { .. } = op {
                    saddr = Some(at);
                    at += 1;
                }
            }
            _ => {}
        }
    }
    (addr, data, saddr)
}

/// Whether the program reads memory through an address that is not user data: a raw scalar
/// load, or a buffer the code builds (not loaded from a table), whose words are not
/// user-derived./// Whether the program reads memory through an address that is not user data: a raw scalar
/// load, or a buffer the code builds (not loaded from a table), whose words are not
/// user-derived.
/// The instructions whose address is not user data: it was read from memory (a buffer base, a
/// pointer chase) and must be translated through the root block's window table at run time.
fn dynamic_addresses(
    f: &Func,
    loaded: &HashSet<Val>,
    table_loads: &HashMap<(usize, usize), u16>,
) -> HashSet<(usize, usize)> {
    let is_loaded = |s: &Src| matches!(s, Src::Val(v) if loaded.contains(v));
    let mut dynamic = HashSet::new();
    for (b, blk) in f.blocks.iter().enumerate() {
        for (k, i) in blk.insts.iter().enumerate() {
            let name = i.instr.name();
            if matches!(i.instr.enc, Enc::Flat) {
                let (addr, _, saddr) = flat_parts(i);
                let mut words: Vec<Src> = Vec::new();
                if let Some((at, n)) = addr {
                    if let Some(w) = i.srcs.get(at) {
                        words.extend(w.iter().take(n).copied());
                    }
                }
                if let Some(at) = saddr {
                    if let Some(w) = i.srcs.get(at) {
                        words.extend(w.iter().copied());
                    }
                }
                // a global access's base is the translated root descriptor; the vector address
                // is an offset into it (a value read from memory is fine there). Without a
                // base the vector address *is* the address: it must be user data, else it is
                // translated through the window table.
                let base_only: Vec<Src> = match saddr {
                    Some(at) => i.srcs.get(at).map(|w| w.to_vec()).unwrap_or_default(),
                    None => words.clone(),
                };
                if base_only.is_empty()
                    || base_only.iter().any(is_loaded)
                    || !base_only.iter().all(|s| user_derived(f, *s, 0))
                {
                    dynamic.insert((b, k));
                }
                continue;
            }
            let words: Option<&[Src]> = match i.instr.enc {
                Enc::Smem if name.starts_with("s_load_dword") => {
                    if table_loads.contains_key(&(b, k))
                        || matches!(
                            i.srcs.first().map(Vec::as_slice),
                            Some([Src::CodeLo(_), Src::CodeHi])
                        )
                    {
                        None
                    } else {
                        i.srcs.first().map(Vec::as_slice)
                    }
                }
                Enc::Smem if name.starts_with("s_buffer_load") => i.srcs.first().map(Vec::as_slice),
                Enc::Mubuf | Enc::Mtbuf => {
                    i.srcs.len().checked_sub(2).map(|n| i.srcs[n].as_slice())
                }
                _ => None,
            };
            let Some(w) = words else { continue };
            if w.first().is_some_and(is_loaded) {
                // a loaded descriptor: a view-table index, not an address
                continue;
            }
            // only the buffer's base words (0, 1) are an address; the size, stride and format
            // may be computed from memory without any translation
            let base = &w[..w.len().min(2)];
            if !base.iter().all(|s| user_derived(f, *s, 0)) {
                dynamic.insert((b, k));
            }
        }
    }
    dynamic
}

fn def_inst(f: &Func, v: Val) -> Option<&Inst> {
    match f.vals[v.0 as usize].def {
        ValDef::Inst { block, index } => Some(&f.blocks[block].insts[index]),
        _ => None,
    }
}

/// The table user SGPR whose value `s` is plus an offset: the SGPR itself, copies, additions
/// of anything to such a value, phis whose inputs all agree.
fn table_of(f: &Func, tables: &BTreeSet<u16>, s: Src, depth: u32) -> Option<u16> {
    let Src::Val(v) = s else {
        return None;
    };
    if depth > 24 {
        return None;
    }
    let info = f.vals[v.0 as usize];
    match info.def {
        ValDef::Arg => match info.reg {
            Reg::S(n) if tables.contains(&n) => Some(n),
            _ => None,
        },
        ValDef::Phi { block, index } => {
            let mut found: Option<u16> = None;
            for (_, a) in &f.blocks[block].phis[index].args {
                if *a == s {
                    continue;
                }
                let n = table_of(f, tables, *a, depth + 1)?;
                if found.is_some_and(|x| x != n) {
                    return None;
                }
                found = Some(n);
            }
            found
        }
        ValDef::Inst { .. } => {
            let i = def_inst(f, v)?;
            if i.dsts.first().map(|d| d.1) != Some(v) {
                return None;
            }
            let at = |a: usize| i.srcs.get(a).and_then(|s| s.first()).copied();
            match i.instr.name() {
                "s_mov_b32" => table_of(f, tables, at(0)?, depth + 1),
                "s_add_u32" | "s_add_i32" => table_of(f, tables, at(0)?, depth + 1)
                    .or_else(|| table_of(f, tables, at(1)?, depth + 1)),
                _ => None,
            }
        }
    }
}

/// The table user SGPR whose value `s` is and the constant added to it: `table_of` where
/// every addition is of a constant.
fn table_addend(f: &Func, tables: &BTreeSet<u16>, s: Src, depth: u32) -> Option<(u16, u32)> {
    let Src::Val(v) = s else {
        return None;
    };
    if depth > 24 {
        return None;
    }
    let info = f.vals[v.0 as usize];
    match info.def {
        ValDef::Arg => match info.reg {
            Reg::S(n) if tables.contains(&n) => Some((n, 0)),
            _ => None,
        },
        ValDef::Phi { block, index } => {
            let mut found: Option<(u16, u32)> = None;
            for (_, a) in &f.blocks[block].phis[index].args {
                if *a == s {
                    continue;
                }
                let t = table_addend(f, tables, *a, depth + 1)?;
                if found.is_some_and(|x| x != t) {
                    return None;
                }
                found = Some(t);
            }
            found
        }
        ValDef::Inst { .. } => {
            let i = def_inst(f, v)?;
            if i.dsts.first().map(|d| d.1) != Some(v) {
                return None;
            }
            let at = |a: usize| i.srcs.get(a).and_then(|s| s.first()).copied();
            match i.instr.name() {
                "s_mov_b32" => table_addend(f, tables, at(0)?, depth + 1),
                "s_add_u32" | "s_add_i32" => {
                    let (a, b) = (at(0)?, at(1)?);
                    match (a, b) {
                        (x, Src::Const(k)) | (Src::Const(k), x) => {
                            let (n, c) = table_addend(f, tables, x, depth + 1)?;
                            Some((n, c.wrapping_add(k)))
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        }
    }
}

/// The high dword of a table address is 0: the constant, or the carry of an addition that
/// started from 0.
fn high_is_zero(f: &Func, s: Src, depth: u32) -> bool {
    match s {
        Src::Const(0) => true,
        Src::Val(v) if depth <= 24 => {
            let info = f.vals[v.0 as usize];
            match info.def {
                ValDef::Phi { block, index } => f.blocks[block].phis[index]
                    .args
                    .iter()
                    .all(|(_, a)| *a == s || high_is_zero(f, *a, depth + 1)),
                ValDef::Inst { .. } => {
                    let Some(i) = def_inst(f, v) else {
                        return false;
                    };
                    let at = |a: usize| i.srcs.get(a).and_then(|s| s.first()).copied();
                    match i.instr.name() {
                        "s_mov_b32" => at(0).is_some_and(|a| high_is_zero(f, a, depth + 1)),
                        "s_addc_u32" => [at(0), at(1)]
                            .into_iter()
                            .all(|a| a.is_some_and(|a| high_is_zero(f, a, depth + 1))),
                        _ => false,
                    }
                }
                ValDef::Arg => false,
            }
        }
        _ => false,
    }
}

fn is_copy(i: &Inst) -> bool {
    matches!(i.instr.name(), "s_mov_b32" | "s_mov_b64")
}

/// Whether operand `j` of `i` (of `n`) is a place a descriptor goes.
fn descriptor_operand(i: &Inst, j: usize, n: usize) -> bool {
    match i.instr.enc {
        Enc::Smem => i.instr.name().starts_with("s_buffer_load") && j == 0,
        Enc::Mubuf | Enc::Mtbuf => j + 2 == n,
        Enc::Mimg => j + 2 >= n,
        _ => false,
    }
}

pub(in crate::shader::spirv) fn analyze(
    f: &Func,
    tables: &BTreeSet<u16>,
    lanes: &HashMap<usize, LaneUse>,
    buffer_descriptor_words: bool,
) -> Result<Analysis, SpirvError> {
    let mut a = Analysis {
        table_loads: HashMap::new(),
        origin: HashMap::new(),
        loaded: HashSet::new(),
        dynamic: HashSet::new(),
        numeric: HashSet::new(),
        numeric_loads: HashSet::new(),
        table_of_load: HashMap::new(),
        memory_addresses: false,
        image_writes: f.blocks.iter().any(|blk| {
            blk.insts.iter().any(|i| {
                let n = i.instr.name();
                n.starts_with("image_store") || n.starts_with("image_atomic")
            })
        }),
    };
    for (b, blk) in f.blocks.iter().enumerate() {
        for (k, i) in blk.insts.iter().enumerate() {
            let name = i.instr.name();
            if i.instr.enc != Enc::Smem || !name.starts_with("s_load_dword") {
                continue;
            }
            let Some(&[lo, hi]) = i.srcs.first().map(Vec::as_slice) else {
                continue;
            };
            let Some(n) = table_of(f, tables, lo, 0) else {
                continue;
            };
            if !high_is_zero(f, hi, 0) {
                return refuse("a table address with a high dword");
            }
            a.table_loads.insert((b, k), n);
            a.loaded.extend(i.dsts.iter().map(|d| d.1));
            a.table_of_load.extend(i.dsts.iter().map(|d| (d.1, n)));
            if name == "s_load_dwordx8" {
                a.numeric.extend(i.dsts[1..4].iter().map(|d| d.1));
            } else if name == "s_load_dwordx4" {
                a.numeric.insert(i.dsts[2].1);
                if buffer_descriptor_words {
                    // The FFX native (FSPX) code reads the high address and format words of a
                    // buffer descriptor as numbers; our replay answers them as zero.
                    a.numeric.insert(i.dsts[1].1);
                    a.numeric.insert(i.dsts[3].1);
                }
            }
            // the slot's constant offset: what the program added to the table's address,
            // the immediate and a constant SGPR offset
            let soff = match i.srcs.get(1).and_then(|s| s.first()) {
                None => Some(0),
                Some(Src::Const(k)) => Some(*k),
                Some(_) => None,
            };
            if let (Some((t, add)), Some(soff)) = (table_addend(f, tables, lo, 0), soff) {
                let at = add
                    .wrapping_add(soff)
                    .wrapping_add(i.instr.mem.offset as u32);
                a.origin.extend(i.dsts.iter().map(|d| (d.1, (t, at))));
            }
        }
    }
    if a.loaded.is_empty() {
        a.dynamic = dynamic_addresses(f, &a.loaded, &a.table_loads);
        a.memory_addresses = false;
        return Ok(a);
    }
    // Spill slots (`LaneUse::SlotWrite` / `SlotRead`, an SGPR spilled to a VGPR lane): a slot
    // every write of which is a loaded descriptor dword passes it on like a copy.
    let mut slot_writes: HashMap<(u16, u8), Vec<Src>> = HashMap::new();
    let mut slot_reads: Vec<(Val, (u16, u8))> = Vec::new();
    for i in f.blocks.iter().flat_map(|blk| &blk.insts) {
        match lanes.get(&i.instr.at) {
            Some(&LaneUse::SlotWrite { vgpr, lane }) => {
                if let Some(&s) = i.srcs.first().and_then(|s| s.first()) {
                    slot_writes.entry((vgpr, lane)).or_default().push(s);
                }
            }
            Some(&LaneUse::SlotRead { vgpr, lane }) => {
                if let Some(d) = i.dsts.first() {
                    slot_reads.push((d.1, (vgpr, lane)));
                }
            }
            _ => {}
        }
    }
    let spilled = |a: &Analysis, slot: &(u16, u8)| {
        slot_writes.get(slot).is_some_and(|w| {
            w.iter()
                .all(|s| matches!(s, Src::Val(v) if a.loaded.contains(v) && !a.numeric.contains(v)))
        })
    };
    // copies, phis and spill slots of loaded dwords are loaded dwords
    loop {
        let before = (a.loaded.len(), a.origin.len(), a.numeric.len());
        for blk in &f.blocks {
            for p in &blk.phis {
                if !p.args.is_empty()
                    && p.args
                        .iter()
                        .all(|(_, s)| matches!(s, Src::Val(v) if a.loaded.contains(v)))
                {
                    a.loaded.insert(p.dst);
                    if p.args
                        .iter()
                        .all(|(_, s)| matches!(s, Src::Val(v) if a.numeric.contains(v)))
                    {
                        a.numeric.insert(p.dst);
                    }
                    let mut from = p.args.iter().filter_map(|(_, s)| match s {
                        Src::Val(v) if *v != p.dst => Some(a.origin.get(v).copied()),
                        _ => None,
                    });
                    if let Some(Some(o)) = from.next() {
                        if from.all(|x| x == Some(o)) {
                            a.origin.insert(p.dst, o);
                        }
                    }
                    let mut tables = p.args.iter().filter_map(|(_, s)| match s {
                        Src::Val(v) if *v != p.dst => a.table_of_load.get(v).copied(),
                        _ => None,
                    });
                    if let Some(t) = tables.next() {
                        if tables.all(|x| x == t) {
                            a.table_of_load.insert(p.dst, t);
                        }
                    }
                }
            }
            for i in blk.insts.iter().filter(|i| is_copy(i)) {
                for (j, (reg, val)) in i.dsts.iter().enumerate() {
                    let from = i.srcs.first().and_then(|s| s.get(j));
                    if *reg != Reg::Scc && matches!(from, Some(Src::Val(v)) if a.loaded.contains(v))
                    {
                        a.loaded.insert(*val);
                        if let Some(Src::Val(v)) = from {
                            if a.numeric.contains(v) {
                                a.numeric.insert(*val);
                            }
                            if let Some(&o) = a.origin.get(v) {
                                a.origin.insert(*val, o);
                            }
                            if let Some(&t) = a.table_of_load.get(v) {
                                a.table_of_load.insert(*val, t);
                            }
                        }
                    }
                }
            }
        }
        for (dst, slot) in &slot_reads {
            if a.loaded.contains(dst) || !spilled(&a, slot) {
                continue;
            }
            a.loaded.insert(*dst);
            let mut from = slot_writes[slot].iter().map(|s| match s {
                Src::Val(v) => a.origin.get(v).copied(),
                _ => None,
            });
            if let Some(Some(o)) = from.next() {
                if from.all(|x| x == Some(o)) {
                    a.origin.insert(*dst, o);
                }
            }
        }
        if (a.loaded.len(), a.origin.len(), a.numeric.len()) == before {
            break;
        }
    }
    // the write of a loaded dword to its spill slot is a copy
    let spill_copy = |i: &Inst| match lanes.get(&i.instr.at) {
        Some(&LaneUse::SlotWrite { vgpr, lane }) => spilled(&a, &(vgpr, lane)),
        _ => false,
    };
    let used_as_number = |s: Src, site: String| {
        let origin = match s {
            Src::Val(v) => a.origin.get(&v).copied(),
            _ => None,
        };
        let slot = match origin {
            Some((sgpr, offset)) => format!("table s{sgpr}+{offset:#x}"),
            None => "a dynamic or merged table slot".into(),
        };
        refuse(&format!("the words of a loaded descriptor used as numbers: {site}, {slot}; the requested dword is not reconstructed"))
    };
    // a loaded word that only a descriptor operand may hold
    let is_loaded =
        |s: &Src| matches!(s, Src::Val(v) if a.loaded.contains(v) && !a.numeric.contains(v));
    for blk in &f.blocks {
        for p in &blk.phis {
            if !a.loaded.contains(&p.dst) {
                if let Some((_, s)) = p.args.iter().find(|(_, s)| is_loaded(s)) {
                    return used_as_number(
                        *s,
                        format!("phi for {} at block +{:#x}", p.reg, blk.at),
                    );
                }
            }
        }
        for i in blk.insts.iter().filter(|i| !is_copy(i) && !spill_copy(i)) {
            let n = i.srcs.len();
            for (j, s) in i.srcs.iter().enumerate() {
                if !descriptor_operand(i, j, n) {
                    if let Some(&s) = s.iter().find(|s| is_loaded(s)) {
                        return used_as_number(
                            s,
                            format!("{} operand {j} at +{:#x}", i.instr.name(), i.instr.at),
                        );
                    }
                }
            }
        }
        if let Term::Branch { op, cond, .. } = &blk.term {
            if let Some((_, s)) = cond.iter().find(|(_, s)| is_loaded(s)) {
                return used_as_number(*s, format!("{op} at the end of block +{:#x}", blk.at));
            }
        }
    }
    // the loads whose numeric words something other than a descriptor operand or a copy reads
    let mut read: HashSet<Val> = HashSet::new();
    let numeric = |s: &Src| match s {
        Src::Val(v) if a.numeric.contains(v) => Some(*v),
        _ => None,
    };
    for blk in &f.blocks {
        let phis = blk.phis.iter().filter(|p| !a.numeric.contains(&p.dst));
        read.extend(phis.flat_map(|p| p.args.iter().filter_map(|(_, s)| numeric(s))));
        for i in blk.insts.iter().filter(|i| !is_copy(i)) {
            let n = i.srcs.len();
            for (j, s) in i.srcs.iter().enumerate() {
                if !descriptor_operand(i, j, n) {
                    read.extend(s.iter().filter_map(numeric));
                }
            }
        }
        if let Term::Branch { cond, .. } = &blk.term {
            read.extend(cond.iter().filter_map(|(_, s)| numeric(s)));
        }
    }
    // back through the copies and phis to the loads
    let mut seen = read.clone();
    let mut stack: Vec<Val> = read.into_iter().collect();
    while let Some(v) = stack.pop() {
        let from: Vec<Src> = match f.vals[v.0 as usize].def {
            ValDef::Phi { block, index } => f.blocks[block].phis[index]
                .args
                .iter()
                .map(|a| a.1)
                .collect(),
            ValDef::Inst { block, index } => {
                if a.table_loads.contains_key(&(block, index)) {
                    a.numeric_loads.insert((block, index));
                    continue;
                }
                let i = &f.blocks[block].insts[index];
                let k = i.dsts.iter().position(|d| d.1 == v);
                k.and_then(|k| i.srcs.first()?.get(k).copied())
                    .into_iter()
                    .collect()
            }
            ValDef::Arg => Vec::new(),
        };
        for s in from {
            if let Src::Val(u) = s {
                if seen.insert(u) {
                    stack.push(u);
                }
            }
        }
    }
    a.dynamic = dynamic_addresses(f, &a.loaded, &a.table_loads);
    a.memory_addresses = false;
    Ok(a)
}

// ---------------------------------------------------------------------------------------
// Emission state

/// The resource variables of the entry point, created on first use.
pub(in crate::shader::spirv) struct Res {
    analysis: Analysis,
    /// The root block pointer, computed in the entry block.
    pub(super) root: Option<u32>,
    /// Sampled-image arrays by image dimension: `(variable, image type)`.
    textures: BTreeMap<u8, (u32, u32)>,
    sampler_array: Option<u32>,
    /// The comparison variants (binding 4), read by the depth compares.
    sampler_cmp_array: Option<u32>,
    /// Storage-image arrays by image dimension: `(variable, image type)` (set 0, binding 1).
    images: BTreeMap<u8, (u32, u32)>,
    /// The same binding seen as `R32ui` images for the atomics, by image dimension.
    atomic_images: BTreeMap<u8, (u32, u32)>,
    /// The same, binding 3's `R64ui` views, for the 64-bit atomics.
    atomic64_images: BTreeMap<u8, (u32, u32)>,
    /// The workgroup memory (compute) and its size in dwords.
    lds: Option<u32>,
    /// Static samplers: set 1, binding k = `samplers[k]`.
    pub(super) samplers: Vec<SamplerDesc>,
    static_vars: Vec<u32>,
    /// The constant array of the unified formats' element decodings.
    formats: Option<u32>,
    /// A `Function` variable the guarded loads write their result to.
    tmp: Option<u32>,
    /// The same for the high dword of a 64-bit result.
    tmp_hi: Option<u32>,
    /// The entry materialized a `Src::CodeLo/CodeHi`: it reads its own code through the code
    /// buffer's device address in the root block.
    code: bool,
    /// The instruction being translated has an address the program read from memory: its
    /// address is translated through the window table (`translate_va`).
    dyn_inst: bool,
    /// A per-invocation cache of the last translated window: function variables holding
    /// `(va >> 12, its device page base, whether the last translate hit)`. A shader that walks
    /// one buffer touches the same window every time: the hit path is a compare and an add
    /// instead of the 13-load search.
    va_cache: Option<(u32, u32, u32)>,
}

impl Res {
    /// Whether the entry reads a texture or a sampler of the bindless set, and whether it reads
    /// memory through an address that is not user data.
    pub(in crate::shader::spirv) fn flags(&self) -> (bool, bool, bool, bool) {
        (
            !self.textures.is_empty()
                || !self.images.is_empty()
                || !self.atomic_images.is_empty()
                || !self.atomic64_images.is_empty()
                || self.sampler_array.is_some()
                || self.sampler_cmp_array.is_some()
                || !self.samplers.is_empty(),
            self.analysis.memory_addresses,
            !self.images.is_empty()
                || !self.atomic_images.is_empty()
                || !self.atomic64_images.is_empty(),
            self.code,
        )
    }

    pub(super) fn new(analysis: Analysis) -> Self {
        Self {
            analysis,
            root: None,
            textures: BTreeMap::new(),
            sampler_array: None,
            sampler_cmp_array: None,
            images: BTreeMap::new(),
            atomic_images: BTreeMap::new(),
            atomic64_images: BTreeMap::new(),
            lds: None,
            formats: None,
            samplers: Vec::new(),
            static_vars: Vec::new(),
            tmp: None,
            tmp_hi: None,
            code: false,
            dyn_inst: false,
            va_cache: None,
        }
    }
}

/// A buffer: base address and size in bytes (both 64-bit), stride (32-bit).
struct Buf {
    base: u32,
    size: u32,
    stride: u32,
    /// Whether the base is in a translated window: `translate_va`'s validity, an access
    /// outside every imported window reads 0 / is dropped.
    valid: Option<u32>,
}

/// `(set, binding)` of the bindless arrays (`docs/shaders.md`, Resources).
const SET_BINDLESS: u32 = 0;
const BIND_SAMPLED: u32 = 0;
const BIND_STORAGE: u32 = 1;
const BIND_SAMPLERS: u32 = 2;
/// The `R64_UINT` views of the 64-bit storage images (atomics only).
const BIND_ATOMIC64: u32 = 3;
/// The comparison variants of the heap samplers (`image_sample_c*`).
const BIND_SAMPLERS_CMP: u32 = 4;
/// The set of the static samplers.
const SET_STATIC: u32 = 1;

impl<'a> Tr<'a> {
    fn res(&mut self) -> &mut Res {
        &mut self.st().res
    }

    pub(super) fn t64(&mut self) -> u32 {
        self.g.m.capability(Capability::Int64);
        self.g.m.global(Op::TypeInt, None, &[64, 0])
    }

    pub(super) fn k64(&mut self, v: u64) -> u32 {
        let t = self.t64();
        self.g
            .m
            .global(Op::Constant, Some(t), &[v as u32, (v >> 32) as u32])
    }

    fn zext(&mut self, x: u32) -> u32 {
        let t = self.t64();
        self.g.op(Op::UConvert, t, &[x])
    }

    pub(super) fn add64(&mut self, a: u32, b: u32) -> u32 {
        let t = self.t64();
        self.g.op(Op::IAdd, t, &[a, b])
    }

    fn add_k64(&mut self, a: u32, k: u64) -> u32 {
        let k = self.k64(k);
        self.add64(a, k)
    }

    fn root(&self) -> u32 {
        self.stage
            .as_ref()
            .and_then(|s| s.res.root)
            .expect("the root block")
    }

    /// The device address of this stage's code slice (root block `code_base[slot]`), which the
    /// backend fills with the imported code buffer's address; `Src::CodeLo/CodeHi` materialize
    /// it into the console's "program's own address".
    pub(super) fn code_base(&mut self) -> R<u32> {
        if self.stage.is_none() {
            // the probe has no root block to name the code buffer in
            return Err(SpirvError::Unsupported(Unsupported {
                chunk: 9,
                op: "the program's own address outside a proven PC-relative constant load (a probe has no root block)".to_string(),
            }));
        }
        self.res().code = true;
        let root = self.root();
        let t64 = self.t64();
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, t64);
        let (member, slot) = (self.g.k(4), self.g.k(self.code_slot));
        let a = self.g.op(Op::AccessChain, p, &[root, member, slot]);
        // MemoryAccess Aligned, 8
        Ok(self.g.op(Op::Load, t64, &[a, 2, 8]))
    }

    /// A `u64` member of the root block (one of the small scalars after the arrays).
    fn root_member64(&mut self, member: u32) -> u32 {
        let root = self.root();
        let t64 = self.t64();
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, t64);
        let m = self.g.k(member);
        let a = self.g.op(Op::AccessChain, p, &[root, m]);
        self.g.op(Op::Load, t64, &[a, 2, 8])
    }

    /// The device address of the window table (root block member 5).
    fn windows_addr(&mut self) -> u32 {
        self.root_member64(5)
    }

    /// A `u64` at a device address.
    fn bda_u64(&mut self, addr: u32) -> u32 {
        let t64 = self.t64();
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, t64);
        let ptr = self.g.op(Op::ConvertUToPtr, p, &[addr]);
        // MemoryAccess Aligned, 8
        self.g.op(Op::Load, t64, &[ptr, 2, 8])
    }

    /// `(device address, valid)` of a title virtual address, through the per-invocation cache:
    /// a value in the same page as the last translated one reuses its window, the rest goes to
    /// the table search. The cache is updated with every result (a page that missed stays
    /// "no window" in the result because the search runs again next time the value changes
    /// pages).
    fn translate_va(&mut self, va: u32) -> (u32, u32) {
        let (t64, tb) = (self.t64(), self.g.t_bool());
        let (page_var, base_var, valid_cache) = match self.res().va_cache {
            Some((p, b, v)) => (p, b, v),
            None => {
                let p = self.tmp_var_of(t64);
                let b = self.tmp_var_of(t64);
                let v = self.tmp_var_of(tb);
                let zero = self.k64(0);
                let no = self.g.kb(false);
                self.g.store(p, zero);
                self.g.store(b, zero);
                self.g.store(v, no);
                self.res().va_cache = Some((p, b, v));
                (p, b, v)
            }
        };
        let (twelve, page_mask) = (self.k64(12), self.k64(!0xfff));
        let page = self.g.op(Op::ShiftRightLogical, t64, &[va, twelve]);
        let cached = self.g.load(t64, page_var);
        let same = self.g.op(Op::IEqual, tb, &[page, cached]);
        let was_valid = self.g.load(tb, valid_cache);
        let hit = self.g.op(Op::LogicalAnd, tb, &[same, was_valid]);
        let cached_base = self.g.load(t64, base_var);
        let mask12 = self.k64(0xfff);
        let off = self.g.op(Op::BitwiseAnd, t64, &[va, mask12]);
        let fast = {
            let t64 = self.t64();
            self.g.op(Op::IAdd, t64, &[cached_base, off])
        };
        // the slow path runs the table search and writes its result into the function
        // variables; both paths store the cache before the merge
        let dev_var = self.tmp_var_of(t64);
        let valid_var = self.tmp_var_of(tb);
        let (then, slow, next) = (self.g.m.id(), self.g.m.id(), self.g.m.id());
        self.g.op0(Op::SelectionMerge, &[next, 0]);
        self.g.term(Op::BranchConditional, &[hit, then, slow]);
        self.g.label(then);
        self.g.store(dev_var, fast);
        let yes = self.g.kb(true);
        self.g.store(valid_var, yes);
        if !self.g.terminated {
            self.g.branch(next);
        }
        self.g.label(slow);
        let (dev, ok) = self.translate_va_search(va);
        self.g.store(dev_var, dev);
        self.g.store(valid_var, ok);
        if !self.g.terminated {
            self.g.branch(next);
        }
        self.g.label(next);
        let dev = self.g.load(t64, dev_var);
        let ok = self.g.load(tb, valid_var);
        // cache the page, its device page base and whether it hit: a miss leaves the page
        // cached but invalid, so the next access to the same page runs the search again
        let base = self.g.op(Op::BitwiseAnd, t64, &[dev, page_mask]);
        self.g.store(page_var, page);
        self.g.store(base_var, base);
        self.g.store(valid_cache, ok);
        (dev, ok)
    }

    /// `(device address, valid)` of a title virtual address: a branchless binary search of the
    /// root block's window table (`{start, end, device}` records sorted by start; unused slots
    /// have `start = u64::MAX`). A miss reads as device address 0 and `valid` false, so the
    /// caller's guarded load reads 0 / its store is dropped.
    fn translate_va_search(&mut self, va: u32) -> (u32, u32) {
        let (t64, tu, tb) = (self.t64(), self.g.t_u32(), self.g.t_bool());
        let win = self.windows_addr();
        let stride = self.k64(24);
        // `lo | (1 << b) <= va` for the last record that starts at or before `va`
        let mut lo = self.g.k(0);
        for b in (0..13).rev() {
            let bit = self.g.k(1u32 << b);
            let mid = self.g.op(Op::BitwiseOr, tu, &[lo, bit]);
            let mid64 = self.g.op(Op::UConvert, t64, &[mid]);
            let off = self.g.op(Op::IMul, t64, &[mid64, stride]);
            let at = self.add64(win, off);
            let start = self.bda_u64(at);
            let le = self.g.op(Op::ULessThanEqual, tb, &[start, va]);
            lo = self.g.op(Op::Select, tu, &[le, mid, lo]);
        }
        let lo64 = self.g.op(Op::UConvert, t64, &[lo]);
        let off = self.g.op(Op::IMul, t64, &[lo64, stride]);
        let at = self.add64(win, off);
        let start = self.bda_u64(at);
        let eight = self.k64(8);
        let at8 = self.add64(at, eight);
        let end = self.bda_u64(at8);
        let sixteen = self.k64(16);
        let at16 = self.add64(at, sixteen);
        let device = self.bda_u64(at16);
        let ge = self.g.op(Op::UGreaterThanEqual, tb, &[va, start]);
        let lt = self.g.op(Op::ULessThan, tb, &[va, end]);
        let valid = self.g.op(Op::LogicalAnd, tb, &[ge, lt]);
        let delta = self.g.op(Op::ISub, t64, &[va, start]);
        let dev = self.add64(device, delta);
        let zero = self.k64(0);
        let dev = self.g.op(Op::Select, t64, &[valid, dev, zero]);
        (dev, valid)
    }

    /// `a && b` where either may be absent (always true).
    fn combine(&mut self, a: Option<u32>, b: Option<u32>) -> Option<u32> {
        match (a, b) {
            (None, x) | (x, None) => x,
            (Some(a), Some(b)) => {
                let tb = self.g.t_bool();
                Some(self.g.op(Op::LogicalAnd, tb, &[a, b]))
            }
        }
    }

    /// A `u32` at a device address.
    fn bda_u32(&mut self, addr: u32) -> u32 {
        let tu = self.g.t_u32();
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, tu);
        let ptr = self.g.op(Op::ConvertUToPtr, p, &[addr]);
        // MemoryAccess Aligned, 4
        self.g.op(Op::Load, tu, &[ptr, 2, 4])
    }

    fn bda_store_u32(&mut self, addr: u32, v: u32) {
        let tu = self.g.t_u32();
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, tu);
        let ptr = self.g.op(Op::ConvertUToPtr, p, &[addr]);
        self.g.op0(Op::Store, &[ptr, v, 2, 4]);
    }

    /// `table_base[n]` (member 1 of the root block).
    fn table_base(&mut self, n: u16) -> u32 {
        let t = self.t64();
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, t);
        let root = self.root();
        let (one, k) = (self.g.k(1), self.g.k(u32::from(n)));
        let a = self.g.op(Op::AccessChain, p, &[root, one, k]);
        self.g.op(Op::Load, t, &[a, 2, 8])
    }

    /// `table_reach[n]` (member 3 of the root block): the bytes imported from `table_base[n]`.
    fn table_reach(&mut self, n: u16) -> u32 {
        let tu = self.g.t_u32();
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, tu);
        let root = self.root();
        let (three, k) = (self.g.k(3), self.g.k(u32::from(n)));
        let a = self.g.op(Op::AccessChain, p, &[root, three, k]);
        self.g.op(Op::Load, tu, &[a, 2, 4])
    }

    /// `view_table` (member 2 of the root block).
    fn view_table(&mut self) -> u32 {
        let t = self.t64();
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, t);
        let root = self.root();
        let two = self.g.k(2);
        let a = self.g.op(Op::AccessChain, p, &[root, two]);
        self.g.op(Op::Load, t, &[a, 2, 8])
    }

    /// The `Function` variable a guarded access writes its result to.
    fn tmp_var(&mut self) -> u32 {
        if let Some(v) = self.res().tmp {
            return v;
        }
        let tu = self.g.t_u32();
        let pf = self.g.t_ptr(StorageClass::Function, tu);
        let v = self.g.m.id();
        self.g
            .locals
            .extend(inst(Op::Variable, &[pf, v, StorageClass::Function as u32]));
        self.res().tmp = Some(v);
        v
    }

    /// A function-scope variable of type `ty` (for the 64-bit values the tmp var is too narrow
    /// for).
    fn tmp_var_of(&mut self, ty: u32) -> u32 {
        let pf = self.g.t_ptr(StorageClass::Function, ty);
        let v = self.g.m.id();
        self.g
            .locals
            .extend(inst(Op::Variable, &[pf, v, StorageClass::Function as u32]));
        v
    }

    /// The `Function` variable of the high dword of a 64-bit result.
    fn tmp_hi_var(&mut self) -> u32 {
        if let Some(v) = self.res().tmp_hi {
            return v;
        }
        let tu = self.g.t_u32();
        let pf = self.g.t_ptr(StorageClass::Function, tu);
        let v = self.g.m.id();
        self.g
            .locals
            .extend(inst(Op::Variable, &[pf, v, StorageClass::Function as u32]));
        self.res().tmp_hi = Some(v);
        v
    }

    /// The value at `addr` when `valid`, else 0.
    fn guarded_load(&mut self, addr: u32, valid: u32) -> R<u32> {
        let tmp = self.tmp_var();
        let tu = self.g.t_u32();
        let zero = self.g.k(0);
        self.g.store(tmp, zero);
        self.guarded(Some(valid), |t| {
            let v = t.bda_u32(addr);
            t.g.store(tmp, v);
            Ok(())
        })?;
        Ok(self.g.load(tu, tmp))
    }

    fn and(&mut self, a: u32, b: Option<u32>) -> u32 {
        match b {
            Some(b) => {
                let tb = self.g.t_bool();
                self.g.op(Op::LogicalAnd, tb, &[a, b])
            }
            None => a,
        }
    }

    // -----------------------------------------------------------------------------------
    // Buffers

    /// A buffer a registry index names: the view table's record (`{kind, format, address,
    /// size, stride, 0, 0}`, 32 bytes). A record of another kind is an empty buffer.
    fn loaded_buf(&mut self, index: u32) -> Buf {
        let (tb, t64) = (self.g.t_bool(), self.t64());
        let rec = self.record(index);
        let at = |t: &mut Self, o: u64| {
            let a = t.add_k64(rec, o);
            t.bda_u32(a)
        };
        let kind = at(self, 0);
        let (lo, hi) = (at(self, 8), at(self, 12));
        let (size32, stride) = (at(self, 16), at(self, 20));
        let (lo, hi) = (self.zext(lo), self.zext(hi));
        let thirty_two = self.g.k(32);
        let hi = self.g.op(Op::ShiftLeftLogical, t64, &[hi, thirty_two]);
        let base = self.g.op(Op::BitwiseOr, t64, &[lo, hi]);
        let (all, one) = (self.g.k(u32::MAX), self.g.k(1));
        let unbounded = self.g.op(Op::IEqual, tb, &[size32, all]);
        let (s64, max) = (self.zext(size32), self.k64(u64::MAX));
        let size = self.g.op(Op::Select, t64, &[unbounded, max, s64]);
        let is_buf = self.g.op(Op::IEqual, tb, &[kind, one]);
        let none = self.k64(0);
        let size = self.g.op(Op::Select, t64, &[is_buf, size, none]);
        Buf {
            base,
            size,
            stride,
            valid: None,
        }
    }

    /// Words 1 to 3 of the image descriptor of the texture registry index `index` names, from
    /// its view record (kind 2); 0 for a record of another kind.
    fn texture_words(&mut self, index: u32) -> [u32; 3] {
        let rec = self.record(index);
        let tb = self.g.t_bool();
        let tu = self.g.t_u32();
        let kind = self.bda_u32(rec);
        let two = self.g.k(2);
        let is_texture = self.g.op(Op::IEqual, tb, &[kind, two]);
        [8, 12, 16].map(|o| {
            let a = self.add_k64(rec, o);
            let w = self.bda_u32(a);
            let zero = self.g.k(0);
            self.g.op(Op::Select, tu, &[is_texture, w, zero])
        })
    }

    /// Word 2 of the buffer descriptor of the registry index `index` names, from its view
    /// record (kind 1): the console's `num_records`, the size in bytes for a raw view (stride
    /// 0), else in elements of the stride (rounded up: a constant buffer's 16-byte rows);
    /// all ones for an unbounded size, 0 for a record of another kind.
    fn num_records(&mut self, index: u32) -> u32 {
        let rec = self.record(index);
        let (tb, tu) = (self.g.t_bool(), self.g.t_u32());
        let kind = self.bda_u32(rec);
        let at = self.add_k64(rec, 16);
        let size = self.bda_u32(at);
        let at = self.add_k64(rec, 20);
        let stride = self.bda_u32(at);
        let (zero, one, all) = (self.g.k(0), self.g.k(1), self.g.k(u32::MAX));
        // (size + stride - 1) / stride in 64 bits, a stride of 0 dividing by 1
        let raw = self.g.op(Op::IEqual, tb, &[stride, zero]);
        let div = self.g.select(raw, one, stride);
        let (s64, d64) = (self.zext(size), self.zext(div));
        let t64 = self.t64();
        let up = self.g.op(Op::IAdd, t64, &[s64, d64]);
        let k1 = self.k64(1);
        let up = self.g.op(Op::ISub, t64, &[up, k1]);
        let q = self.g.op(Op::UDiv, t64, &[up, d64]);
        let q = self.g.op(Op::UConvert, tu, &[q]);
        let unbounded = self.g.op(Op::IEqual, tb, &[size, all]);
        let q = self.g.select(unbounded, all, q);
        let is_buf = self.g.op(Op::IEqual, tb, &[kind, one]);
        self.g.select(is_buf, q, zero)
    }

    /// The address of view record `index`.
    fn record(&mut self, index: u32) -> u32 {
        let t64 = self.t64();
        let table = self.view_table();
        let i64 = self.zext(index);
        let five = self.g.k(5);
        let off = self.g.op(Op::ShiftLeftLogical, t64, &[i64, five]);
        self.add64(table, off)
    }

    /// A buffer built by the program: its four words are an RDNA2 V# (base in word 0 and
    /// the low 16 bits of word 1, stride in bits 16-29 of word 1, `num_records` in word 2;
    /// a stride scales `num_records`, -1 is unbounded).
    fn built_buf(&mut self, w: [u32; 4]) -> Buf {
        let (tb, tu, t64) = (self.g.t_bool(), self.g.t_u32(), self.t64());
        let (mask16, sixteen, mask14) = (self.g.k(0xffff), self.g.k(16), self.g.k(0x3fff));
        let hi = self.g.op(Op::BitwiseAnd, tu, &[w[1], mask16]);
        let (lo, hi) = (self.zext(w[0]), self.zext(hi));
        let thirty_two = self.g.k(32);
        let hi = self.g.op(Op::ShiftLeftLogical, t64, &[hi, thirty_two]);
        let base = self.g.op(Op::BitwiseOr, t64, &[lo, hi]);
        let sh = self.g.op(Op::ShiftRightLogical, tu, &[w[1], sixteen]);
        let stride = self.g.op(Op::BitwiseAnd, tu, &[sh, mask14]);
        let (all, zero) = (self.g.k(u32::MAX), self.g.k(0));
        let unbounded = self.g.op(Op::IEqual, tb, &[w[2], all]);
        let raw = self.g.op(Op::IEqual, tb, &[stride, zero]);
        let (n64, s64) = (self.zext(w[2]), self.zext(stride));
        let scaled = self.g.op(Op::IMul, t64, &[n64, s64]);
        let bytes = self.g.op(Op::Select, t64, &[raw, n64, scaled]);
        let max = self.k64(u64::MAX);
        let size = self.g.op(Op::Select, t64, &[unbounded, max, bytes]);
        Buf {
            base,
            size,
            stride,
            valid: None,
        }
    }

    /// The buffer a descriptor operand names: loaded from a table, or built by the code.
    fn buffer_of(&mut self, rsrc: &[Src], vals: &[Opd<Gen>]) -> R<Buf> {
        let loaded =
            matches!(rsrc.first(), Some(Src::Val(v)) if self.res().analysis.loaded.contains(v));
        if loaded {
            let index = self.bits_of(vals[0]);
            return Ok(self.loaded_buf(index));
        }
        if vals.len() < 4 {
            return bad("a buffer resource of fewer than four dwords");
        }
        let w = [0, 1, 2, 3].map(|k| self.bits_of(vals[k]));
        let mut buf = self.built_buf(w);
        if self.res().dyn_inst {
            // the base is a title virtual address read from memory: translate it through the
            // window table (a miss reads 0 / drops the access)
            let (dev, valid) = self.translate_va(buf.base);
            buf.base = dev;
            buf.valid = Some(valid);
        }
        Ok(buf)
    }

    /// The element decoding (`typed_code`) of the buffer a descriptor operand names: the view
    /// record's for a loaded one, else from the format of the V#'s word 3.
    fn resource_format(&mut self, rsrc: &[Src], vals: &[Opd<Gen>]) -> R<u32> {
        let loaded =
            matches!(rsrc.first(), Some(Src::Val(v)) if self.res().analysis.loaded.contains(v));
        if loaded {
            let index = self.bits_of(vals[0]);
            let rec = self.record(index);
            let at = self.add_k64(rec, 24);
            return Ok(self.bda_u32(at));
        }
        let Some(&w3) = vals.get(3) else {
            return bad("a buffer resource of fewer than four dwords");
        };
        let w3 = self.bits_of(w3);
        let tu = self.g.t_u32();
        let table = self.format_table();
        let (twelve, mask) = (self.g.k(12), self.g.k(0x7f));
        let x = self.g.op(Op::ShiftRightLogical, tu, &[w3, twelve]);
        let format = self.g.op(Op::BitwiseAnd, tu, &[x, mask]);
        let (level_bit, legacy_base) = (self.g.k(1 << 24), self.g.k(128));
        let level = self.g.op(Op::BitwiseAnd, tu, &[w3, level_bit]);
        let tb = self.g.t_bool();
        let zero = self.g.k(0);
        let unified = self.g.op(Op::INotEqual, tb, &[level, zero]);
        let legacy = self.g.op(Op::IAdd, tu, &[format, legacy_base]);
        let format = self.g.select(unified, format, legacy);
        let p = self.g.t_ptr(StorageClass::Private, tu);
        let a = self.g.op(Op::AccessChain, p, &[table, format]);
        Ok(self.g.load(tu, a))
    }

    /// DST_SEL from the original V# or the registered D3D12 view's component mapping.
    fn resource_selectors(&mut self, rsrc: &[Src], vals: &[Opd<Gen>]) -> R<u32> {
        let loaded =
            matches!(rsrc.first(), Some(Src::Val(v)) if self.res().analysis.loaded.contains(v));
        if loaded {
            let index = self.bits_of(vals[0]);
            let rec = self.record(index);
            let at = self.add_k64(rec, 28);
            return Ok(self.bda_u32(at));
        }
        let Some(&w3) = vals.get(3) else {
            return bad("a buffer resource of fewer than four dwords");
        };
        Ok(self.bits_of(w3))
    }

    /// Unified and legacy element decodings, selected by RESOURCE_LEVEL.
    fn format_table(&mut self) -> u32 {
        if let Some(v) = self.res().formats {
            return v;
        }
        let tu = self.g.t_u32();
        let n = self.g.k(256);
        let arr = self.g.m.global(Op::TypeArray, None, &[tu, n]);
        let codes: Vec<u32> = (0..128)
            .map(unified_typed)
            .chain((0..128).map(legacy_typed))
            .map(|code| self.g.k(code))
            .collect();
        let init = self.g.m.global(Op::ConstantComposite, Some(arr), &codes);
        let p = self.g.t_ptr(StorageClass::Private, arr);
        let var = self.g.m.global_var(p, StorageClass::Private, Some(init));
        self.g.m.name(var, "buffer_formats");
        self.st().vars.push(var);
        self.res().formats = Some(var);
        var
    }

    /// Component `j` of the element of decoding `format` at byte `off` of `buf` (address
    /// `at`), as the register's bits: converted from its numeric type; a component the format
    /// has not is 0, or 1 for the fourth; one outside the buffer reads as 0 bytes.
    fn typed_load(
        &mut self,
        buf: &Buf,
        off: u32,
        at: u32,
        format: u32,
        j: u32,
        active: Option<u32>,
    ) -> R<u32> {
        let (tu, tb, tf, t64) = (self.g.t_u32(), self.g.t_bool(), self.g.t_f32(), self.t64());
        let field = |t: &mut Self, shift: u32, mask: u32| {
            let (s, m) = (t.g.k(shift), t.g.k(mask));
            let x = t.g.op(Op::ShiftRightLogical, tu, &[format, s]);
            t.g.op(Op::BitwiseAnd, tu, &[x, m])
        };
        let count = field(self, 0, 7);
        let log2 = field(self, 3, 3);
        let numeric = field(self, 5, 7);
        let (one, jj) = (self.g.k(1), self.g.k(j));
        let present = self.g.op(Op::ULessThan, tb, &[jj, count]);
        // packed: one dword holds the four, 10, 10, 10 and 2 bits from bit 0
        let packed_log2 = self.g.k(PACKED);
        let packed = self.g.op(Op::IEqual, tb, &[log2, packed_log2]);
        let (four, zero) = (self.g.k(4), self.g.k(0));
        let size = self.g.op(Op::ShiftLeftLogical, tu, &[one, log2]);
        let size = self.g.select(packed, four, size);
        let skip = self.g.op(Op::IMul, tu, &[jj, size]);
        let skip = self.g.select(packed, zero, skip);
        let skip64 = self.zext(skip);
        let from = self.add64(off, skip64);
        let size64 = self.zext(size);
        let end = self.add64(from, size64);
        let inside = self.g.op(Op::ULessThanEqual, tb, &[end, buf.size]);
        let inside = self.and(inside, buf.valid);
        let ok = self.g.op(Op::LogicalAnd, tb, &[present, inside]);
        let ok = self.and(ok, active);
        // the aligned dword that holds the component
        let at = self.add64(at, skip64);
        let mask = self.k64(!3);
        let aligned = self.g.op(Op::BitwiseAnd, t64, &[at, mask]);
        let word = self.guarded_load(aligned, ok)?;
        let low = self.g.op(Op::UConvert, tu, &[at]);
        let (three, eight, all) = (self.g.k(3), self.g.k(8), self.g.k(u32::MAX));
        let byte = self.g.op(Op::BitwiseAnd, tu, &[low, three]);
        let shift = self.g.op(Op::IMul, tu, &[byte, eight]);
        let packed_shift = self.g.k(10 * j);
        let shift = self.g.select(packed, packed_shift, shift);
        let x = self.g.op(Op::ShiftRightLogical, tu, &[word, shift]);
        let bits = self.g.op(Op::ShiftLeftLogical, tu, &[eight, log2]);
        let packed_bits = self.g.k(if j == 3 { 2 } else { 10 });
        let bits = self.g.select(packed, packed_bits, bits);
        let word_bits = self.g.k(32);
        let unused = self.g.op(Op::ISub, tu, &[word_bits, bits]);
        let ones = self.g.op(Op::ShiftRightLogical, tu, &[all, unused]);
        let raw = self.g.op(Op::BitwiseAnd, tu, &[x, ones]);
        let signed = self.g.op(Op::BitFieldSExtract, tu, &[raw, zero, bits]);
        // the conversions
        let max = self.g.op(Op::ConvertUToF, tf, &[ones]);
        let f = self.g.op(Op::ConvertUToF, tf, &[raw]);
        let unorm = self.g.op(Op::FDiv, tf, &[f, max]);
        let unorm = self.g.as_bits(unorm);
        let half_max = self.g.op(Op::ShiftRightLogical, tu, &[ones, one]);
        let half_max = self.g.op(Op::ConvertUToF, tf, &[half_max]);
        let f = self.g.op(Op::ConvertSToF, tf, &[signed]);
        let snorm = self.g.op(Op::FDiv, tf, &[f, half_max]);
        let low = self.g.fconst(-1.0);
        let snorm = self.g.ext(tf, GL::FMax, &[snorm, low]);
        let snorm = self.g.as_bits(snorm);
        let half = self.g.unpack_half(raw);
        let is_half = self.g.op(Op::IEqual, tb, &[log2, one]);
        let float = self.g.select(is_half, half, raw);
        let mut value = raw; // uint
        for (kind, v) in [(0, unorm), (1, snorm), (3, signed), (4, float)] {
            let k = self.g.k(kind);
            let is = self.g.op(Op::IEqual, tb, &[numeric, k]);
            value = self.g.select(is, v, value);
        }
        // the default of a component the format has not
        let missing = if j == 3 {
            // uint (2) and sint (3) are the numeric types whose half is 1
            let half = self.g.op(Op::ShiftRightLogical, tu, &[numeric, one]);
            let integer = self.g.op(Op::IEqual, tb, &[half, one]);
            let float_one = self.g.k(1.0f32.to_bits());
            let v = self.g.select(integer, one, float_one);
            let any = self.g.op(Op::INotEqual, tb, &[count, zero]);
            self.g.select(any, v, zero)
        } else {
            zero
        };
        Ok(self.g.select(present, value, missing))
    }

    /// Whether the dword at byte `off + 4 * k` of `buf` is inside it.
    fn in_range(&mut self, buf: &Buf, off: u32, k: u64) -> u32 {
        let tb = self.g.t_bool();
        let end = self.add_k64(off, 4 * k + 4);
        let inside = self.g.op(Op::ULessThanEqual, tb, &[end, buf.size]);
        self.and(inside, buf.valid)
    }

    /// The SMEM address operands: the immediate plus the optional SGPR offset, as a `u64`.
    fn smem_offset(&mut self, c: &Ctx<Gen>) -> u32 {
        let imm = i64::from(c.inst.instr.mem.offset) as u64;
        let mut off = self.k64(imm);
        if let Some(&s) = c.srcs.get(1).and_then(|s| s.first()) {
            let s = self.bits_of(s);
            let z = self.zext(s);
            off = self.add64(off, z);
        }
        off
    }

    // -----------------------------------------------------------------------------------
    // Instructions

    /// The memory and resource instructions this chunk translates; `None` leaves the rest to
    /// the table, which refuses them as chunk 9.
    pub(super) fn resource_exec(
        &mut self,
        c: &Ctx<Gen>,
        b: usize,
        k: usize,
    ) -> R<Option<Vec<Opd<Gen>>>> {
        // an instruction whose address the program read from memory translates it through the
        // root block's window table (see `analyze`)
        self.res().dyn_inst = self.res().analysis.dynamic.contains(&(b, k));
        match c.inst.instr.enc {
            Enc::Smem => self.smem(c, b, k),
            Enc::Mubuf | Enc::Mtbuf => self.mubuf(c),
            Enc::Mimg if c.inst.instr.name().starts_with("image_load") => self.image_load(c),
            Enc::Mimg if c.inst.instr.name().starts_with("image_store") => self.image_store(c),
            Enc::Mimg if c.inst.instr.name().starts_with("image_atomic") => self.image_atomic(c),
            Enc::Mimg => self.image_sample(c),
            Enc::Ds => self.ds(c),
            Enc::Flat => self.flat(c),
            _ => Ok(None),
        }
    }

    /// `x` of `s_load_dwordx` / `s_buffer_load_dwordx`: the dwords loaded.
    fn dwords(name: &str, prefix: &str) -> Option<usize> {
        match name.strip_prefix(prefix)? {
            "" => Some(1),
            "x2" => Some(2),
            "x4" => Some(4),
            "x8" => Some(8),
            "x16" => Some(16),
            _ => None,
        }
    }

    fn smem(&mut self, c: &Ctx<Gen>, b: usize, k: usize) -> R<Option<Vec<Opd<Gen>>>> {
        let name = c.inst.instr.name();
        let buffer = name.starts_with("s_buffer_load");
        let Some(n) = Self::dwords(
            name,
            if buffer {
                "s_buffer_load_dword"
            } else {
                "s_load_dword"
            },
        ) else {
            return Ok(None);
        };
        if c.inst.dsts.len() != n {
            return bad("an SMEM load whose results do not match its width");
        }
        let tu = self.g.t_u32();
        let off = self.smem_offset(c);
        let mut out = Vec::new();
        if buffer && !self.is_fspx() {
            let buf = self.buffer_of(&c.inst.srcs[0], &c.srcs[0])?;
            for j in 0..n {
                let valid = self.in_range(&buf, off, j as u64);
                let a = self.add_k64(buf.base, 4 * j as u64);
                let a = self.add64(a, off);
                out.push(Opd::V(self.guarded_load(a, valid)?));
            }
            return Ok(Some(out));
        }
        if let Some(t) = self.res().analysis.table_loads.get(&(b, k)).copied() {
            // the slot: the table's base plus what the program added to its low dword
            let lo = self.bits_of(c.srcs[0][0]);
            let root = self.root();
            let index = self.io().root_index(t);
            let user = self.user_dword(root, u32::from(index));
            let delta = self.g.op(Op::ISub, tu, &[lo, user]);
            let delta = self.zext(delta);
            let base = self.table_base(index);
            let from = self.add64(delta, off);
            let slot = self.add64(base, from);
            // a slot past what is imported from the table base was never written (the import
            // holds every page the title touched there): it reads as zeros, and its device
            // address may not be mapped
            let reach = self.table_reach(index);
            let reach = self.zext(reach);
            let end = self.add_k64(from, 8);
            let tb = self.g.t_bool();
            let inside = self.g.op(Op::ULessThanEqual, tb, &[end, reach]);
            // our slots hold `"nVEW"` and the registry index; any other slot (never written,
            // a null descriptor, bytes the title wrote itself) names the null view, index 0:
            // its index would be any number, and the view table and descriptor arrays are only
            // as long as the registry
            let tag = self.guarded_load(slot, inside)?;
            let at = self.add_k64(slot, 4);
            let raw = self.guarded_load(at, inside)?;
            let ours = self.g.k(crate::d3d12::descriptor::VIEW_TAG);
            let tagged = self.g.op(Op::IEqual, tb, &[tag, ours]);
            let null = self.g.k(crate::d3d12::descriptor::NULL_VIEW);
            let index = self.g.select(tagged, raw, null);
            out.push(Opd::V(index));
            if self.res().analysis.numeric_loads.contains(&(b, k)) {
                if n == 8 {
                    out.extend(self.texture_words(index).map(Opd::V));
                } else {
                    let zero = self.g.k(0);
                    let records = self.num_records(index);
                    out.extend([Opd::V(zero), Opd::V(records)]);
                }
            }
            while out.len() < n {
                out.push(Opd::V(self.g.k(0)));
            }
            return Ok(Some(out));
        }
        // a raw load from an address the program has: a root descriptor or computed (an
        // address read from memory goes through the window table)
        let (lo, hi) = (self.bits_of(c.srcs[0][0]), self.bits_of(c.srcs[0][1]));
        let (lo, hi) = (self.zext(lo), self.zext(hi));
        let t64 = self.t64();
        let thirty_two = self.g.k(32);
        let hi = self.g.op(Op::ShiftLeftLogical, t64, &[hi, thirty_two]);
        let base = self.g.op(Op::BitwiseOr, t64, &[lo, hi]);
        let base = self.add64(base, off);
        let valid = if self.res().dyn_inst {
            let (dev, ok) = self.translate_va(base);
            Some((dev, ok))
        } else {
            None
        };
        let base = valid.map_or(base, |(dev, _)| dev);
        let ok = valid.map(|(_, ok)| ok);
        for j in 0..n {
            let a = self.add_k64(base, 4 * j as u64);
            let v = match ok {
                Some(ok) => self.guarded_load(a, ok)?,
                None => self.bda_u32(a),
            };
            out.push(Opd::V(v));
        }
        Ok(Some(out))
    }

    /// The result `new` of a vector instruction: the old value in the lanes that are off.
    fn lane_result(&mut self, c: &Ctx<Gen>, j: usize, new: u32) -> Opd<Gen> {
        let Some(act) = c.active else {
            return Opd::V(new);
        };
        let reg = c.inst.dsts[j].0;
        let old = match c.imps.iter().find(|(r, _)| *r == reg) {
            Some((_, Opd::V(v))) => *v,
            _ => new,
        };
        Opd::V(self.g.select(act, new, old))
    }

    /// `(lo, hi)` dwords as a `u64`.
    fn pair64(&mut self, lo: u32, hi: u32) -> u32 {
        let t = self.t64();
        let lo = self.zext(lo);
        let hi = self.zext(hi);
        let shift = self.g.k(32);
        let hi = self.g.op(Op::ShiftLeftLogical, t, &[hi, shift]);
        self.g.op(Op::BitwiseOr, t, &[lo, hi])
    }

    /// `global_load_*` / `global_store_*` and the `flat_*` twins: the address is the scalar
    /// base (`s[base:base+1]`, the translated device address of a root descriptor) plus the
    /// vector address (a `u64` pair, or a zero-extended dword when a base is present) plus the
    /// instruction's constant offset; the access is a raw device-address load or store (like
    /// the scalar `s_load` of a root descriptor). `scratch_*` and the flat atomics are refused.
    fn flat(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        use Op::*;
        let tu = self.g.t_u32();
        let i = &c.inst.instr;
        let name = i.name();
        if name.starts_with("scratch_") {
            return refuse(&format!("{name} (scratch memory)"));
        }
        let Some(rest) = name
            .strip_prefix("global_")
            .or_else(|| name.strip_prefix("flat_"))
        else {
            return refuse(name);
        };
        if rest.contains("atomic") {
            return refuse(&format!("{name} (flat/global atomics)"));
        }
        let (load, n, narrow) = match rest {
            "load_ubyte" => (true, 1, Some((1, false))),
            "load_sbyte" => (true, 1, Some((1, true))),
            "load_ushort" => (true, 1, Some((2, false))),
            "load_sshort" => (true, 1, Some((2, true))),
            "load_dword" => (true, 1, None),
            "load_dwordx2" => (true, 2, None),
            "load_dwordx3" => (true, 3, None),
            "load_dwordx4" => (true, 4, None),
            "store_dword" => (false, 1, None),
            "store_dwordx2" => (false, 2, None),
            "store_dwordx3" => (false, 3, None),
            "store_dwordx4" => (false, 4, None),
            _ => return refuse(name),
        };
        let (addr, data, saddr) = flat_parts(c.inst);
        let t64 = self.t64();
        // the offset counts as signed (the decoder already sign-extends it for global); adding
        // its two's complement to the address is the same whether or not it is
        let mut at = self.k64(i.mem.offset as i64 as u64);
        if let Some((idx, dwords)) = addr {
            let lo = self.bits_of(c.srcs[idx][0]);
            if dwords > 1 {
                let hi = self.bits_of(c.srcs[idx][1]);
                let pair = self.pair64(lo, hi);
                at = self.add64(at, pair);
            } else {
                let lo = self.zext(lo);
                at = self.add64(at, lo);
            }
        }
        if let Some(idx) = saddr {
            let lo = self.bits_of(c.srcs[idx][0]);
            let hi = self.bits_of(c.srcs[idx][1]);
            let pair = self.pair64(lo, hi);
            at = self.add64(at, pair);
        }
        // an address the program read from memory is a title virtual address: translate it
        // through the window table, and guard the access with whether it is mapped
        let mut valid: Option<u32> = None;
        if self.res().dyn_inst {
            let (dev, ok) = self.translate_va(at);
            at = dev;
            valid = Some(ok);
        }
        let mut out = Vec::new();
        if let Some((bytes, signed)) = narrow {
            // load the dword holding the bytes (the access is naturally aligned to its size)
            let mask = self.k64(!3u64);
            let aligned = self.g.op(BitwiseAnd, t64, &[at, mask]);
            // the import is page aligned, so the low bits of the title address are the low
            // bits of its device address: the dword holding the bytes is `at & !3`
            let ok = self.combine(valid, c.active);
            let d = match ok {
                Some(ok) => self.guarded_load(aligned, ok)?,
                None => self.bda_u32(aligned),
            };
            let three = self.k64(3);
            let bits_off = self.g.op(BitwiseAnd, t64, &[at, three]);
            let bits_off = self.g.op(UConvert, tu, &[bits_off]);
            let eight = self.g.k(8);
            let shift = self.g.op(IMul, tu, &[bits_off, eight]);
            let d = self.g.op(ShiftRightLogical, tu, &[d, shift]);
            let bits = 8 * bytes as u32;
            let ones = self.g.k((1u32 << bits) - 1);
            let v = self.g.op(BitwiseAnd, tu, &[d, ones]);
            let v = if signed {
                let zero = self.g.k(0);
                let kbits = self.g.k(bits);
                self.g.op(BitFieldSExtract, tu, &[v, zero, kbits])
            } else {
                v
            };
            out.push(self.lane_result(c, 0, v));
        } else if load {
            if c.inst.dsts.len() != n {
                return bad("a global load whose results do not match its width");
            }
            let ok = self.combine(valid, c.active);
            for j in 0..n {
                let a = self.add_k64(at, 4 * j as u64);
                let v = match ok {
                    Some(ok) => self.guarded_load(a, ok)?,
                    None => self.bda_u32(a),
                };
                out.push(self.lane_result(c, j, v));
            }
        } else {
            let Some(data) = data else {
                return bad("a global store without data");
            };
            if c.srcs[data].len() < n {
                return bad("a global store with too few data dwords");
            }
            let ok = self.combine(valid, c.active);
            for (j, s) in c.srcs[data].iter().take(n).enumerate() {
                let v = self.bits_of(*s);
                let a = self.add_k64(at, 4 * j as u64);
                match ok {
                    Some(ok) => self.guarded(Some(ok), |t| {
                        t.bda_store_u32(a, v);
                        Ok(())
                    })?,
                    None => self.bda_store_u32(a, v),
                }
            }
        }
        Ok(Some(out))
    }

    fn mubuf(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        // `[t]buffer_load_format_x..xyzw`: the components converted from a format (with a
        // `d16_` prefix, converted to halves two per dword); `buffer_store_format_x..xyzw`:
        // the components written in the buffer's format (a `d16_` store takes packed halves)
        let bare = name.strip_prefix('t').unwrap_or(name);
        let typed = bare
            .strip_prefix("buffer_load_format_")
            .and_then(Self::format_width);
        let typed_store = bare
            .strip_prefix("buffer_store_format_")
            .and_then(Self::format_width);
        let typed_half = typed.is_some_and(|(_, half)| half);
        let (load, n) = match name {
            _ if typed.is_some() => (true, typed.unwrap_or((1, false)).0),
            _ if typed_store.is_some() => (false, typed_store.unwrap_or((1, false)).0),
            "buffer_load_dword" => (true, 1),
            "buffer_load_dwordx2" => (true, 2),
            "buffer_load_dwordx3" => (true, 3),
            "buffer_load_dwordx4" => (true, 4),
            "buffer_store_dword" => (false, 1),
            "buffer_store_dwordx2" => (false, 2),
            "buffer_store_dwordx3" => (false, 3),
            "buffer_store_dwordx4" => (false, 4),
            // the atomics carry their data and result in the buffer instruction's slots; the
            // data dwords come as sources and the old value as a destination (GLC)
            n if n.starts_with("buffer_atomic_") => (false, 0),
            _ => return Ok(None),
        };
        let m = i.mem;
        if m.tfe {
            return refuse(&format!("{name} with tfe"));
        }
        let ns = c.srcs.len();
        let dst_words = if typed_half { n.div_ceil(2) } else { n };
        if ns < 2 || (load && c.inst.dsts.len() != dst_words) {
            return bad("a buffer instruction whose operands do not match its width");
        }
        let buf = self.buffer_of(&c.inst.srcs[ns - 2], &c.srcs[ns - 2])?;
        let t64 = self.t64();
        // offset = soffset + inst_offset + voffset (offen) + index * stride (idxen)
        let soff = self.bits_of(c.srcs[ns - 1][0]);
        let mut off = self.zext(soff);
        off = self.add_k64(off, u64::from(m.offset as u32));
        let addr = if load { 0 } else { 1 };
        let mut at = c
            .srcs
            .get(addr)
            .filter(|_| m.offen || m.idxen)
            .map(|v| v.iter());
        if m.idxen {
            let Some(&ix) = at.as_mut().and_then(|a| a.next()) else {
                return bad("a buffer index operand is missing");
            };
            let ix = self.bits_of(ix);
            let (ix, st) = (self.zext(ix), self.zext(buf.stride));
            let scaled = self.g.op(Op::IMul, t64, &[ix, st]);
            off = self.add64(off, scaled);
        }
        if m.offen {
            let Some(&vo) = at.as_mut().and_then(|a| a.next()) else {
                return bad("a buffer offset operand is missing");
            };
            let vo = self.bits_of(vo);
            let vo = self.zext(vo);
            off = self.add64(off, vo);
        }
        let base = self.add64(buf.base, off);
        if let Some(rest) = name.strip_prefix("buffer_atomic_") {
            return self.buffer_atomic(c, &buf, base, off, rest, name);
        }
        let mut out = Vec::new();
        if typed.is_some() {
            let format = if i.enc == Enc::Mtbuf {
                // the instruction's format overrides the resource's
                let code = unified_typed(m.format);
                if code == 0 {
                    return refuse(&format!("{name} of format {}", m.format));
                }
                self.g.k(code)
            } else {
                self.resource_format(&c.inst.srcs[ns - 2], &c.srcs[ns - 2])?
            };
            // Decode before swizzling: even an x-only load can select w or a constant.
            let selectors = self.resource_selectors(&c.inst.srcs[ns - 2], &c.srcs[ns - 2])?;
            let mut decoded = Vec::new();
            for j in 0..4 {
                decoded.push(self.typed_load(&buf, off, base, format, j, c.active)?);
            }
            let (tu, tb) = (self.g.t_u32(), self.g.t_bool());
            let tv = self.g.m.global(Op::TypeVector, None, &[tu, 4]);
            let vector = self.g.op(Op::CompositeConstruct, tv, &decoded);
            let (zero, one, three, four, seven) = (
                self.g.k(0),
                self.g.k(1),
                self.g.k(3),
                self.g.k(4),
                self.g.k(7),
            );
            let six = self.g.k(6);
            let numeric = self.g.op(Op::ShiftRightLogical, tu, &[format, six]);
            let integer = self.g.op(Op::IEqual, tb, &[numeric, one]);
            let float_one = self.g.k(1.0f32.to_bits());
            let constant_one = self.g.select(integer, one, float_one);
            for j in 0..n {
                let shift = self.g.k(3 * j as u32);
                let sel = self.g.op(Op::ShiftRightLogical, tu, &[selectors, shift]);
                let sel = self.g.op(Op::BitwiseAnd, tu, &[sel, seven]);
                let index = self.g.op(Op::BitwiseAnd, tu, &[sel, three]);
                let channel = self.g.op(Op::VectorExtractDynamic, tu, &[vector, index]);
                let is_channel = self.g.op(Op::UGreaterThanEqual, tb, &[sel, four]);
                let is_one = self.g.op(Op::IEqual, tb, &[sel, one]);
                let constant = self.g.select(is_one, constant_one, zero);
                let v = self.g.select(is_channel, channel, constant);
                out.push(self.lane_result(c, j, v));
            }
            if typed_half {
                let mut comps = Vec::new();
                for o in out {
                    match o {
                        Opd::V(v) => comps.push(v),
                        Opd::B(_) => return bad("a half component that is a mask"),
                    }
                }
                return Ok(Some(self.half_words(comps, numeric)?));
            }
            return Ok(Some(out));
        }
        if let Some(typed_store) = typed_store {
            let format = if i.enc == Enc::Mtbuf {
                // the instruction's format overrides the resource's
                let code = unified_typed(m.format);
                if code == 0 {
                    return refuse(&format!("{name} of format {}", m.format));
                }
                self.g.k(code)
            } else {
                self.resource_format(&c.inst.srcs[ns - 2], &c.srcs[ns - 2])?
            };
            let (width, half) = typed_store;
            return self.typed_store(c, &buf, base, off, format, width, half, name);
        }
        for j in 0..n {
            let valid = self.in_range(&buf, off, j as u64);
            let a = self.add_k64(base, 4 * j as u64);
            if load {
                let ok = self.and(valid, c.active);
                let v = self.guarded_load(a, ok)?;
                out.push(self.lane_result(c, j, v));
            } else {
                let Some(&d) = c.srcs[0].get(j) else {
                    return bad("a buffer store with too few data dwords");
                };
                let d = self.bits_of(d);
                let ok = self.and(valid, c.active);
                self.guarded(Some(ok), |t| {
                    t.bda_store_u32(a, d);
                    Ok(())
                })?;
            }
        }
        Ok(Some(out))
    }

    /// The component count of a `*_format_` opcode suffix and whether its data are halves
    /// (`d16_` prefixes them: components converted to halves, two per dword).
    fn format_width(suffix: &str) -> Option<(usize, bool)> {
        let (suffix, half) = match suffix.strip_prefix("d16_") {
            Some(r) => (r, true),
            None => (suffix, false),
        };
        let n = match suffix {
            "x" => 1,
            "xy" => 2,
            "xyz" => 3,
            "xyzw" => 4,
            _ => return None,
        };
        Some((n, half))
    }

    /// The destination words of a d16 load: each component converted to f16, two per dword (a
    /// lone last component leaves the high half zero). `numeric` is the format's numeric field.
    fn half_words(&mut self, comps: Vec<u32>, numeric: u32) -> R<Vec<Opd<Gen>>> {
        let tu = self.g.t_u32();
        let sixteen = self.g.k(16);
        let zero = self.g.k(0);
        let mut words = Vec::new();
        for pair in comps.chunks(2) {
            let lo = self.half_bits_of(pair[0], numeric);
            let hi = match pair.get(1) {
                Some(&h) => self.half_bits_of(h, numeric),
                None => zero,
            };
            let hi = self.g.op(Op::ShiftLeftLogical, tu, &[hi, sixteen]);
            let word = self.g.op(Op::BitwiseOr, tu, &[lo, hi]);
            words.push(Opd::V(word));
        }
        Ok(words)
    }

    /// The f16 bits of one component of a d16 load: the decoded value is f32 bits for the
    /// normalized and float formats, an integer for the integer ones.
    fn half_bits_of(&mut self, bits: u32, numeric: u32) -> u32 {
        let (tf, tu, tb) = (self.g.t_f32(), self.g.t_u32(), self.g.t_bool());
        let float = self.g.pack_half_rte(bits);
        let uint = self.g.op(Op::ConvertUToF, tf, &[bits]);
        let uint = self.g.as_bits(uint);
        let uint = self.g.pack_half_rte(uint);
        let ti = self.g.m.global(Op::TypeInt, None, &[32, 1]);
        let signed = self.g.op(Op::Bitcast, ti, &[bits]);
        let sint = self.g.op(Op::ConvertSToF, tf, &[signed]);
        let sint = self.g.as_bits(sint);
        let sint = self.g.pack_half_rte(sint);
        let two = self.g.k(2);
        let three = self.g.k(3);
        let is_uint = self.g.op(Op::IEqual, tb, &[numeric, two]);
        let is_sint = self.g.op(Op::IEqual, tb, &[numeric, three]);
        let v = self.g.select(is_uint, uint, float);
        let _ = tu;
        self.g.select(is_sint, sint, v)
    }

    /// Component `j` of a format store's data: a d16 store holds two halves per data dword, so
    /// the half is unpacked to the f32 bits the component conversion takes.
    fn store_data(&mut self, c: &Ctx<Gen>, j: usize, half: bool, name: &str) -> R<u32> {
        let at = if half { j / 2 } else { j };
        let Some(&d) = c.srcs[0].get(at) else {
            return bad(&format!("{name} with too few data dwords"));
        };
        let d = self.bits_of(d);
        if !half {
            return Ok(d);
        }
        let tu = self.g.t_u32();
        let x = if j.is_multiple_of(2) {
            d
        } else {
            let sh = self.g.k(16);
            self.g.op(Op::ShiftRightLogical, tu, &[d, sh])
        };
        let mask = self.g.k(0xffff);
        let x = self.g.op(Op::BitwiseAnd, tu, &[x, mask]);
        Ok(self.g.unpack_half(x))
    }

    /// `buffer_atomic_*`: an atomic on the dword (or, for the `_x2` forms, the 64-bit value) at
    /// the buffer address. GLC makes the old value the destination (the IR says so by giving
    /// one); a store outside the buffer does nothing. The compare-and-swap data is
    /// {new, compared} (the same order as the image atomic). `csub` and the float atomics stay
    /// refused.
    fn buffer_atomic(
        &mut self,
        c: &Ctx<Gen>,
        buf: &Buf,
        base: u32,
        off: u32,
        rest: &str,
        name: &str,
    ) -> R<Option<Vec<Opd<Gen>>>> {
        use Op::*;
        let wide = rest.ends_with("_x2");
        let rest = rest.strip_suffix("_x2").unwrap_or(rest);
        let (op, signed, ndata) = match rest {
            "swap" => (AtomicExchange, false, 1),
            "cmpswap" => (AtomicCompareExchange, false, 2),
            "add" => (AtomicIAdd, false, 1),
            "sub" => (AtomicISub, false, 1),
            "smin" => (AtomicSMin, true, 1),
            "umin" => (AtomicUMin, false, 1),
            "smax" => (AtomicSMax, true, 1),
            "umax" => (AtomicUMax, false, 1),
            "and" => (AtomicAnd, false, 1),
            "or" => (AtomicOr, false, 1),
            "xor" => (AtomicXor, false, 1),
            "inc" => (AtomicIAdd, false, 0),
            "dec" => (AtomicISub, false, 0),
            _ => return refuse(name),
        };
        // a 64-bit atomic takes two dwords per value, the old value two destination dwords
        let ndata = if wide { ndata * 2 } else { ndata };
        if wide && signed && !matches!(rest, "smin" | "smax") {
            return refuse(name);
        }
        if wide {
            self.g.m.extension("SPV_KHR_shader_atomic_int64");
            self.g.m.capability(spirv::Capability::Int64Atomics);
        }
        let dst_words = if wide { 2 } else { 1 };
        if c.inst.dsts.len() > dst_words {
            return bad("a buffer atomic with more results than it writes");
        }
        if wide && !c.inst.dsts.is_empty() && c.inst.dsts.len() != 2 {
            return refuse(&format!("{name} returning half of the old 64-bit value"));
        }
        let Some(data) = c.srcs.first() else {
            return bad("a buffer atomic without its data");
        };
        if data.len() != ndata {
            return bad("a buffer atomic whose data does not match its form");
        }
        let dwords: Vec<u32> = data.iter().map(|&d| self.bits_of(d)).collect();
        let tu = self.g.t_u32();
        let ti = self.g.m.global(Op::TypeInt, None, &[32, 1]);
        let t64 = self.t64();
        let ti64 = self.g.m.global(Op::TypeInt, None, &[64, 1]);
        let ty = if !wide {
            if signed {
                ti
            } else {
                tu
            }
        } else if signed {
            ti64
        } else {
            t64
        };
        // the value(s) the atomic takes: a 64-bit one is two dwords bitcast from a uvec2
        let uvec2 = self.g.m.global(Op::TypeVector, None, &[tu, 2]);
        let values: Vec<u32> = if wide {
            dwords
                .chunks(2)
                .map(|dw| {
                    let pair = self.g.op(CompositeConstruct, uvec2, dw);
                    let v = self.g.op(Bitcast, t64, &[pair]);
                    if signed {
                        self.g.op(Bitcast, ti64, &[v])
                    } else {
                        v
                    }
                })
                .collect()
        } else if signed {
            dwords
                .iter()
                .map(|&d| self.g.op(Bitcast, ti, &[d]))
                .collect()
        } else {
            dwords
        };
        let valid = if wide {
            let a = self.in_range(buf, off, 0);
            let b = self.in_range(buf, off, 1);
            self.and(a, Some(b))
        } else {
            self.in_range(buf, off, 0)
        };
        let ok = self.and(valid, c.active);
        let ret = !c.inst.dsts.is_empty();
        let tmp = if !ret {
            None
        } else if wide {
            Some(self.tmp_var_of(t64))
        } else {
            Some(self.tmp_var())
        };
        if let Some(tmp) = tmp {
            let zero = if wide { self.k64(0) } else { self.g.k(0) };
            self.g.store(tmp, zero);
        }
        self.guarded(Some(ok), |t| {
            let p = t.g.t_ptr(StorageClass::PhysicalStorageBuffer, ty);
            let ptr = t.g.op(ConvertUToPtr, p, &[base]);
            // scope Device, semantics none (relaxed)
            let (scope, sem) = (t.g.k(1), t.g.k(0));
            let one = if wide { t.k64(1) } else { t.g.k(1) };
            let old = if rest == "inc" || rest == "dec" {
                t.g.op(op, ty, &[ptr, scope, sem, one])
            } else if op == AtomicCompareExchange {
                // the data is {new value, compared value}
                t.g.op(op, ty, &[ptr, scope, sem, sem, values[0], values[1]])
            } else {
                t.g.op(op, ty, &[ptr, scope, sem, values[0]])
            };
            if let Some(tmp) = tmp {
                let old = if wide {
                    old
                } else if signed {
                    t.g.op(Bitcast, tu, &[old])
                } else {
                    old
                };
                t.g.store(tmp, old);
            }
            Ok(())
        })?;
        let Some(tmp) = tmp else {
            return Ok(Some(Vec::new()));
        };
        if !wide {
            let old = self.g.load(tu, tmp);
            return Ok(Some(vec![self.lane_result(c, 0, old)]));
        }
        // the old 64-bit value comes back in the two dwords of the destination
        let old = self.g.load(t64, tmp);
        let pair = self.g.op(Bitcast, uvec2, &[old]);
        let lo = self.g.op(CompositeExtract, tu, &[pair, 0]);
        let hi = self.g.op(CompositeExtract, tu, &[pair, 1]);
        Ok(Some(vec![
            self.lane_result(c, 0, lo),
            self.lane_result(c, 1, hi),
        ]))
    }

    /// `buffer_store_format_x..xyzw`: the value converted into the format's field and written
    /// back into the containing dword (the rest of the dword keeps its bytes: a store writes
    /// only the format's components, as the hardware does).
    #[allow(clippy::too_many_arguments)]
    fn typed_store(
        &mut self,
        c: &Ctx<Gen>,
        buf: &Buf,
        base: u32,
        off: u32,
        format: u32,
        width: usize,
        half: bool,
        name: &str,
    ) -> R<Option<Vec<Opd<Gen>>>> {
        // the format's fields: components (bits 0-2), log2 of the component size (3-4, PACKED
        // for one dword of 10, 10, 10 and 2 bits) and numeric type (5-7)
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let field = |t: &mut Self, shift: u32, mask: u32| {
            let s = t.g.k(shift);
            let m = t.g.k(mask);
            let x = t.g.op(Op::ShiftRightLogical, tu, &[format, s]);
            t.g.op(Op::BitwiseAnd, tu, &[x, m])
        };
        let count = field(self, 0, 7);
        let log2 = field(self, 3, 3);
        let numeric = field(self, 5, 7);
        let packed_k = self.g.k(PACKED);
        let packed = self.g.op(Op::IEqual, tb, &[log2, packed_k]);
        let one = self.g.k(1);
        let size = self.g.op(Op::ShiftLeftLogical, tu, &[one, log2]);
        let four = self.g.k(4);
        let size = self.g.select(packed, four, size);
        let three = self.g.k(3);
        let all = self.g.k(u32::MAX);
        let thirty_two = self.g.k(32);
        let wide = self.g.op(Op::ISub, tu, &[thirty_two, log2]);
        let _narrow = self.g.op(Op::ShiftRightLogical, tu, &[all, wide]);
        let packed_mask = if width == 4 {
            self.g.k(0x3)
        } else {
            self.g.k(0x3ff)
        };
        let clear = self.g.k(!3);
        let eight = self.g.k(8);
        let zero_u = self.g.k(0);
        for j in 0..width {
            let value = self.store_data(c, j, half, name)?;
            let jj = self.g.k(j as u32);
            let present = self.g.op(Op::ULessThan, tb, &[jj, count]);
            let skip = self.g.op(Op::IMul, tu, &[jj, size]);
            let skip = self.g.select(packed, zero_u, skip);
            let dword = self.g.op(Op::BitwiseAnd, tu, &[skip, clear]);
            let byte = self.g.op(Op::BitwiseAnd, tu, &[skip, three]);
            let byte_shift = self.g.op(Op::IMul, tu, &[byte, eight]);
            let packed_shift = self.g.k(if j == 3 { 30 } else { 10 * j as u32 });
            let shift = self.g.select(packed, packed_shift, byte_shift);
            let packed_bits = self.g.k(if j == 3 { 2 } else { 10 });
            let bits_unpacked = self.g.op(Op::ShiftLeftLogical, tu, &[one, log2]);
            let bits = self.g.select(packed, packed_bits, bits_unpacked);
            let wide = self.g.op(Op::ISub, tu, &[thirty_two, bits]);
            let mask = self.g.op(Op::ShiftRightLogical, tu, &[all, wide]);
            let mask = self.g.select(packed, packed_mask, mask);
            let raw = self.typed_store_value(value, log2, numeric, mask);
            let field_bits = self.g.op(Op::BitwiseAnd, tu, &[raw, mask]);
            let field_bits = self.g.op(Op::ShiftLeftLogical, tu, &[field_bits, shift]);
            let mask = self.g.op(Op::ShiftLeftLogical, tu, &[mask, shift]);
            let clear_mask = self.g.op(Op::Not, tu, &[mask]);
            let dword64 = self.zext(dword);
            let a = self.add64(base, dword64);
            let end = self.add64(off, dword64);
            let end = self.add_k64(end, 4);
            let valid = self.g.op(Op::ULessThanEqual, tb, &[end, buf.size]);
            let ok = self.and(valid, c.active);
            let ok = self.and(present, Some(ok));
            let word = self.guarded_load(a, ok)?;
            let cleared = self.g.op(Op::BitwiseAnd, tu, &[word, clear_mask]);
            let updated = self.g.op(Op::BitwiseOr, tu, &[cleared, field_bits]);
            self.guarded(Some(ok), |t| {
                t.bda_store_u32(a, updated);
                Ok(())
            })?;
        }
        Ok(Some(Vec::new()))
    }

    /// The bits a typed store writes for one component: the program's value converted to the
    /// format's numeric type. `log2` and `numeric` are the format's runtime fields, `mask` the
    /// field's mask (its maximum for unorm, twice its half for snorm).
    fn typed_store_value(&mut self, value: u32, log2: u32, numeric: u32, mask: u32) -> u32 {
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let tf = self.g.t_f32();
        let f = self.g.as_f32(value);
        let maxf = self.g.op(Op::ConvertUToF, tf, &[mask]);
        // unorm: clamp to [0, 1] times the maximum, rounded to nearest
        let zero_f = self.g.fconst(0.0);
        let one_f = self.g.fconst(1.0);
        let neg_one = self.g.fconst(-1.0);
        let half_f = self.g.fconst(0.5);
        let a = self.g.ext(tf, GL::FMax, &[f, zero_f]);
        let f01 = self.g.ext(tf, GL::FMin, &[a, one_f]);
        let scaled = self.g.op(Op::FMul, tf, &[f01, maxf]);
        let scaled = self.g.op(Op::FAdd, tf, &[scaled, half_f]);
        let unorm = self.g.op(Op::ConvertFToU, tu, &[scaled]);
        // snorm: clamp to [-1, 1] times half the maximum, rounded, two's complement in the bits
        let one = self.g.k(1);
        let half = self.g.op(Op::ShiftRightLogical, tu, &[mask, one]);
        let half = self.g.op(Op::ConvertUToF, tf, &[half]);
        let a = self.g.ext(tf, GL::FMax, &[f, neg_one]);
        let f11 = self.g.ext(tf, GL::FMin, &[a, one_f]);
        let scaled = self.g.op(Op::FMul, tf, &[f11, half]);
        let scaled = self.g.op(Op::FAdd, tf, &[scaled, half_f]);
        let ti = self.g.m.global(Op::TypeInt, None, &[32, 1]);
        let snorm = self.g.op(Op::ConvertFToS, ti, &[scaled]);
        let snorm = self.g.op(Op::Bitcast, tu, &[snorm]);
        // float: f32 bits as they are, an f16 field packed from the value
        let half_bits = {
            let v2 = self.g.m.global(Op::TypeVector, None, &[tf, 2]);
            let v = self.g.op(Op::CompositeConstruct, v2, &[f, zero_f]);
            let packed = self.g.ext(tu, GL::PackHalf2x16, &[v]);
            let k = self.g.k(0xffff);
            self.g.op(Op::BitwiseAnd, tu, &[packed, k])
        };
        let is_half = self.g.op(Op::IEqual, tb, &[log2, one]);
        let float = self.g.select(is_half, half_bits, value);
        // integers store their bits; the caller masks them to the field
        let mut raw = value;
        for (kind, candidate) in [(0u32, unorm), (1, snorm), (4, float)] {
            let k = self.g.k(kind);
            let is = self.g.op(Op::IEqual, tb, &[numeric, k]);
            raw = self.g.select(is, candidate, raw);
        }
        raw
    }

    // -----------------------------------------------------------------------------------
    // Images

    /// The `Dim` and arrayed flag of a MIMG dimension, and its coordinate count.
    fn image_dim(dim: u8) -> Option<(u32, u32, u32)> {
        // (SPIR-V Dim, arrayed, coordinates the address holds)
        match dim {
            0 => Some((0, 0, 1)),
            1 => Some((1, 0, 2)),
            2 => Some((2, 0, 3)),
            3 => Some((3, 0, 3)),
            5 => Some((1, 1, 3)),
            _ => None,
        }
    }

    /// The array of sampled images of this dimension (set 0, binding 0).
    fn texture_array(&mut self, dim: u8) -> (u32, u32) {
        if let Some(&t) = self.res().textures.get(&dim) {
            return t;
        }
        let (d, arrayed, _) = Self::image_dim(dim).expect("a dimension that was checked");
        self.g.m.capability(Capability::RuntimeDescriptorArray);
        self.g
            .m
            .capability(Capability::SampledImageArrayNonUniformIndexing);
        self.g.m.capability(Capability::ShaderNonUniform);
        if d == 0 {
            self.g.m.capability(Capability::Sampled1D);
        }
        let tf = self.g.t_f32();
        let img = self
            .g
            .m
            .global(Op::TypeImage, None, &[tf, d, 0, arrayed, 0, 1, 0]);
        let arr = self.g.m.global(Op::TypeRuntimeArray, None, &[img]);
        let var = self.global(StorageClass::UniformConstant, arr);
        self.g
            .m
            .decorate(var, Decoration::DescriptorSet, &[SET_BINDLESS]);
        self.g.m.decorate(var, Decoration::Binding, &[BIND_SAMPLED]);
        self.g.m.name(var, &format!("textures_dim{dim}"));
        self.res().textures.insert(dim, (var, img));
        (var, img)
    }

    fn t_sampler(&mut self) -> u32 {
        self.g.m.global(Op::TypeSampler, None, &[])
    }

    /// The array of samplers (set 0, binding 2), or (`cmp`) of their comparison variants
    /// (binding 4): a depth compare through a plain sampler is undefined.
    fn sampler_array(&mut self, cmp: bool) -> u32 {
        let have = if cmp {
            self.res().sampler_cmp_array
        } else {
            self.res().sampler_array
        };
        if let Some(v) = have {
            return v;
        }
        self.g.m.capability(Capability::RuntimeDescriptorArray);
        self.g
            .m
            .capability(Capability::SampledImageArrayNonUniformIndexing);
        self.g.m.capability(Capability::ShaderNonUniform);
        let s = self.t_sampler();
        let arr = self.g.m.global(Op::TypeRuntimeArray, None, &[s]);
        let var = self.global(StorageClass::UniformConstant, arr);
        self.g
            .m
            .decorate(var, Decoration::DescriptorSet, &[SET_BINDLESS]);
        self.g.m.decorate(
            var,
            Decoration::Binding,
            &[if cmp {
                BIND_SAMPLERS_CMP
            } else {
                BIND_SAMPLERS
            }],
        );
        self.g
            .m
            .name(var, if cmp { "samplers_cmp" } else { "samplers" });
        if cmp {
            self.res().sampler_cmp_array = Some(var);
        } else {
            self.res().sampler_array = Some(var);
        }
        var
    }

    /// The variable of static sampler `k` (set 1, binding k).
    fn static_sampler(&mut self, desc: SamplerDesc) -> u32 {
        let k = match self.res().samplers.iter().position(|d| *d == desc) {
            Some(k) => k,
            None => {
                self.res().samplers.push(desc);
                self.res().samplers.len() - 1
            }
        };
        if let Some(&v) = self.res().static_vars.get(k) {
            return v;
        }
        let s = self.t_sampler();
        let var = self.global(StorageClass::UniformConstant, s);
        self.g
            .m
            .decorate(var, Decoration::DescriptorSet, &[SET_STATIC]);
        self.g.m.decorate(var, Decoration::Binding, &[k as u32]);
        self.g.m.name(var, &format!("static_sampler{k}"));
        self.res().static_vars.push(var);
        var
    }

    fn non_uniform(&mut self, id: u32) -> u32 {
        self.g.m.decorate(id, Decoration::NonUniform, &[]);
        id
    }

    /// Element `index` of a descriptor array, loaded.
    fn array_element(&mut self, var: u32, elem: u32, index: u32) -> u32 {
        let p = self.g.t_ptr(StorageClass::UniformConstant, elem);
        let a = self.g.op(Op::AccessChain, p, &[var, index]);
        self.non_uniform(a);
        let v = self.g.load(elem, a);
        self.non_uniform(v)
    }

    /// The direction a cube face coordinate triple `(s, t, face)` stands for: the hardware's
    /// face coordinates are `sc / |ma| / 2 + 1.5` and `tc / |ma| / 2 + 1.5`, so the face
    /// plane coordinates in [-1, 1] are `2 * (x - 1.5)`; the face order is +X, -X, +Y, -Y,
    /// +Z, -Z with the usual `sc`, `tc` and `ma` of each.
    fn cube_direction(&mut self, s: u32, t: u32, face: u32) -> u32 {
        let (tf, tb) = (self.g.t_f32(), self.g.t_bool());
        let (c15, c2) = (self.g.fconst(1.5), self.g.fconst(2.0));
        let one = self.g.fconst(1.0);
        let plane = |t: &mut Self, x: u32| {
            let d = t.g.op(Op::FSub, tf, &[x, c15]);
            t.g.op(Op::FMul, tf, &[d, c2])
        };
        let (a, b) = (plane(self, s), plane(self, t));
        let (na, nb) = (
            self.g.op(Op::FNegate, tf, &[a]),
            self.g.op(Op::FNegate, tf, &[b]),
        );
        let mone = self.g.op(Op::FNegate, tf, &[one]);
        let tu = self.g.t_u32();
        let fi = self.g.op(Op::ConvertFToU, tu, &[face]);
        let pick = |t: &mut Self, vals: [u32; 6]| {
            let mut r = vals[5];
            for f in (0..5).rev() {
                let k = t.g.k(f as u32);
                let is = t.g.op(Op::IEqual, tb, &[fi, k]);
                r = t.g.op(Op::Select, tf, &[is, vals[f], r]);
            }
            r
        };
        // (x, y, z) of each face with |major| = 1 (sc: +X -z, -X +z, +Y +x, -Y +x, +Z +x, -Z -x;
        // tc: +X -y, -X -y, +Y +z, -Y -z, +Z -y, -Z -y)
        let x = pick(self, [one, mone, a, a, a, na]);
        let y = pick(self, [nb, nb, one, mone, nb, nb]);
        let z = pick(self, [na, a, b, nb, one, mone]);
        let v3 = self.g.m.global(Op::TypeVector, None, &[tf, 3]);
        self.g.op(Op::CompositeConstruct, v3, &[x, y, z])
    }

    /// Component `k` of a group of float address components starting at dword `at`: a dword
    /// each, or with `a16` two f16 per dword, the first in the low half.
    fn address_f32(&mut self, addr: &[Opd<Gen>], a16: bool, at: usize, k: usize) -> u32 {
        let tf = self.g.t_f32();
        if !a16 {
            let bits = self.bits_of(addr[at + k]);
            return self.g.as_f32(bits);
        }
        let w = self.bits_of(addr[at + k / 2]);
        let v2 = self.g.m.global(Op::TypeVector, None, &[tf, 2]);
        let pair = self.g.ext(v2, GL::UnpackHalf2x16, &[w]);
        self.g.op(Op::CompositeExtract, tf, &[pair, (k % 2) as u32])
    }

    /// The results of an image read in its destination dwords: one per channel, or with `d16`
    /// two f16 per dword, the first in the low half (the high half of an odd last dword 0).
    fn image_results(
        &mut self,
        c: &Ctx<Gen>,
        vals: Vec<u32>,
        d16: bool,
        what: &str,
    ) -> R<Vec<Opd<Gen>>> {
        let ndst = if d16 {
            vals.len().div_ceil(2)
        } else {
            vals.len()
        };
        if ndst != c.inst.dsts.len() {
            return bad(&format!("{what} whose results do not match its dmask"));
        }
        let mut out = Vec::new();
        if d16 {
            let (tf, tu) = (self.g.t_f32(), self.g.t_u32());
            let v2 = self.g.m.global(Op::TypeVector, None, &[tf, 2]);
            let zero = self.g.fconst(0.0);
            for (j, pair) in vals.chunks(2).enumerate() {
                let hi = pair.get(1).copied().unwrap_or(zero);
                let v = self.g.op(Op::CompositeConstruct, v2, &[pair[0], hi]);
                let packed = self.g.ext(tu, GL::PackHalf2x16, &[v]);
                out.push(self.lane_result(c, j, packed));
            }
        } else {
            for (j, x) in vals.into_iter().enumerate() {
                let bits = self.g.as_bits(x);
                out.push(self.lane_result(c, j, bits));
            }
        }
        Ok(out)
    }

    fn image_sample(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        let (explicit, zero_lod) = match name {
            "image_sample" => (false, false),
            "image_sample_l" => (true, false),
            "image_sample_lz" => (true, true),
            // depth compare at level 0
            "image_sample_c_lz" => (true, true),
            // base level, whatever the stage: nothing to derive
            "image_gather4_lz" | "image_gather4_lz_o" => (true, true),
            // explicit gradients, no level
            "image_sample_d" => (true, false),
            // the level an implicit sample would take
            "image_get_lod" => (false, false),
            _ => return Ok(None),
        };
        let grad = name == "image_sample_d";
        let gather = matches!(name, "image_gather4_lz" | "image_gather4_lz_o");
        let offset = name == "image_gather4_lz_o";
        let cmp = name == "image_sample_c_lz";
        let query = name == "image_get_lod";
        let m = i.img;
        if m.tfe || m.lwe || m.unorm {
            return refuse(&format!("{name} with tfe, lwe or unorm"));
        }
        let Some((_, _, ncoord)) = Self::image_dim(m.dim) else {
            return refuse(&format!("{name} on dimension {}", m.dim));
        };
        let ncoord = ncoord as usize;
        // a gather reads the four texels of a 2D footprint: not on a 1D or 3D image; SPIR-V has
        // no depth compare on a 3D image
        if (gather && !matches!(m.dim, 1 | 3 | 5)) || (cmp && m.dim == 2) {
            return refuse(&format!("{name} on dimension {}", m.dim));
        }
        if offset && m.dim == 3 {
            return refuse(&format!("{name} on dimension {}", m.dim));
        }
        let ns = c.srcs.len();
        if ns < 3 || c.srcs[ns - 2].len() < 8 || c.srcs[ns - 1].len() < 4 {
            return bad("an image sample whose operands do not match its form");
        }
        let nlod = usize::from(name == "image_sample_l");
        // the gradients: dx then dy, one component per dimension of the footprint
        let ngrad = match (grad, m.dim) {
            (false, _) => 0,
            (true, 0) => 1,
            (true, 1 | 5) => 2,
            (true, 2) => 3,
            // a cube's gradients are in face space, which is not decoded
            (true, d) => return refuse(&format!("{name} on dimension {d}")),
        };
        // the address: the compare value, the gradients dx then dy, the coordinates and the
        // level, a dword each; with a16 the coordinates and the level are f16 pairs, the
        // compare value and the gradients keep their dwords (16-bit gradients are the `_g16`
        // opcodes; llvm-mc takes 5 dwords for a 2D `image_sample_d ... a16`)
        let extra = usize::from(cmp);
        let at_coord = usize::from(offset) + extra + 2 * ngrad;
        let ncl = ncoord + nlod;
        let addr = &c.srcs[ns - 3];
        if addr.len() != at_coord + if m.a16 { ncl.div_ceil(2) } else { ncl } {
            return refuse(&format!("{name} with an address of {} dwords", addr.len()));
        }
        let texel_offset = if offset {
            let Some(word) = self.image_constant(c.inst.srcs[ns - 3][0], c.inst, 0) else {
                return refuse(&format!("{name} with a nonconstant texel offset"));
            };
            // RDNA packs signed six-bit offsets in successive bytes. ConstOffset needs
            // no optional gather feature; keep to Vulkan's portable [-8, 7] range.
            let xy = [0, 8].map(|shift| ((word << (26 - shift)) as i32) >> 26);
            if xy.iter().any(|&x| !(-8..=7).contains(&x)) {
                return refuse(&format!("{name} with a texel offset outside -8..7"));
            }
            let ti = self.g.m.global(Op::TypeInt, None, &[32, 1]);
            let v2 = self.g.m.global(Op::TypeVector, None, &[ti, 2]);
            let ks = xy.map(|x| self.g.m.global(Op::Constant, Some(ti), &[x as u32]));
            Some(self.g.m.global(Op::ConstantComposite, Some(v2), &ks))
        } else {
            None
        };
        let is_vertex = matches!(self.io(), StageIo::Vertex(_));
        if is_vertex && !explicit {
            return refuse("image_sample in a vertex stage");
        }
        // A compute or mesh program has no quad derivatives: the console's sample there runs
        // as the explicit level 0 form (the ISA derives the LOD from the stage: derivatives
        // of a non-pixel stage are zero). [unverified: no captured compute sample to compare]
        let lod0 = matches!(self.io(), StageIo::Compute(_) | StageIo::Mesh(_)) && !explicit;
        let chans: Vec<u32> = (0..4).filter(|ch| m.dmask >> ch & 1 != 0).collect();
        if gather {
            // one channel, four texels
            if chans.len() != 1 {
                return refuse(&format!("{name} with dmask {:#x}", m.dmask));
            }
        } else if cmp && m.dmask != 1 {
            // the comparison result is one value, in the first channel
            return refuse(&format!("{name} with dmask {:#x}", m.dmask));
        }
        // the resource: only a table slot has an image we can name
        let rsrc = &c.inst.srcs[ns - 2];
        let loaded = |t: &mut Self, s: Option<&Src>| matches!(s, Some(Src::Val(v)) if t.res().analysis.loaded.contains(v));
        if !loaded(self, rsrc.first()) {
            return refuse("an image that is not loaded from a table");
        }
        let (tex, img) = self.texture_array(m.dim);
        let index = self.bits_of(c.srcs[ns - 2][0]);
        self.non_uniform(index);
        let image = self.array_element(tex, img, index);
        // the sampler: loaded from a table, or four constant words (a comparison sampler for a
        // depth compare)
        let samp = &c.inst.srcs[ns - 1];
        let ts = self.t_sampler();
        let sampler = if loaded(self, samp.first()) {
            let arr = self.sampler_array(cmp);
            let si = self.bits_of(c.srcs[ns - 1][0]);
            self.non_uniform(si);
            self.array_element(arr, ts, si)
        } else if let [Src::Const(a), Src::Const(b), Src::Const(c2), Src::Const(d)] = &samp[..4] {
            let mut desc = SamplerDesc::from_words([*a, *b, *c2, *d]);
            desc.depth = cmp;
            let var = self.static_sampler(desc);
            self.g.load(ts, var)
        } else {
            if std::env::var_os("NATIV64_SAMPLER_DEBUG").is_some() {
                eprintln!(
                    "nativ64: sampler debug: {} at +{:#x}: operand words {:?}",
                    c.inst.instr.name(),
                    c.inst.instr.at,
                    samp
                );
            }
            return refuse("a sampler that is neither constant nor loaded from a table");
        };
        let tsi = self.g.m.global(Op::TypeSampledImage, None, &[img]);
        let si = self.g.op(Op::SampledImage, tsi, &[image, sampler]);
        self.non_uniform(si);
        // the coordinates
        let tf = self.g.t_f32();
        let mut cs = Vec::new();
        for k in 0..ncoord {
            cs.push(self.address_f32(addr, m.a16, at_coord, k));
        }
        // the level of an array's image takes no layer
        if query && m.dim == 5 {
            cs.pop();
        }
        let coord = if m.dim == 3 {
            self.cube_direction(cs[0], cs[1], cs[2])
        } else if cs.len() == 1 {
            cs[0]
        } else {
            let tv = self
                .g
                .m
                .global(Op::TypeVector, None, &[tf, cs.len() as u32]);
            self.g.op(Op::CompositeConstruct, tv, &cs)
        };
        let v4 = self.vec4(Class::Float);
        let res = if query {
            // x the level the sampler's clamps give, y the unclamped one (as D3D's
            // CalculateLevelOfDetail and ...Unclamped); z and w read 0
            self.g.m.capability(Capability::ImageQuery);
            let v2 = self.g.m.global(Op::TypeVector, None, &[tf, 2]);
            let q = self.g.op(Op::ImageQueryLod, v2, &[si, coord]);
            let x = self.g.op(Op::CompositeExtract, tf, &[q, 0]);
            let y = self.g.op(Op::CompositeExtract, tf, &[q, 1]);
            let zero = self.g.fconst(0.0);
            self.g.op(Op::CompositeConstruct, v4, &[x, y, zero, zero])
        } else if gather {
            let comp = self.g.k(chans[0]);
            match texel_offset {
                Some(off) => self.g.op(Op::ImageGather, v4, &[si, coord, comp, 8, off]),
                None => self.g.op(Op::ImageGather, v4, &[si, coord, comp]),
            }
        } else if cmp {
            let bits = self.bits_of(addr[0]);
            let dref = self.g.as_f32(bits);
            let lod = self.g.fconst(0.0);
            // ImageOperands Lod; the result is the comparison's, one value
            self.g.op(
                Op::ImageSampleDrefExplicitLod,
                tf,
                &[si, coord, dref, 2, lod],
            )
        } else if !explicit && !lod0 {
            self.g.op(Op::ImageSampleImplicitLod, v4, &[si, coord])
        } else if grad {
            let mut d = [0; 2];
            for (j, v) in d.iter_mut().enumerate() {
                let mut comps = Vec::new();
                for k in 0..ngrad {
                    comps.push(self.address_f32(addr, false, extra + j * ngrad, k));
                }
                *v = if ngrad == 1 {
                    comps[0]
                } else {
                    let tv = self.g.m.global(Op::TypeVector, None, &[tf, ngrad as u32]);
                    self.g.op(Op::CompositeConstruct, tv, &comps)
                };
            }
            // ImageOperands Grad
            self.g
                .op(Op::ImageSampleExplicitLod, v4, &[si, coord, 4, d[0], d[1]])
        } else {
            let lod = if zero_lod || lod0 {
                self.g.fconst(0.0)
            } else {
                self.address_f32(addr, m.a16, at_coord, ncoord)
            };
            // ImageOperands Lod
            self.g
                .op(Op::ImageSampleExplicitLod, v4, &[si, coord, 2, lod])
        };
        // a gather returns all four texels, the sample the channels of dmask
        let vals: Vec<u32> = if cmp {
            vec![res]
        } else {
            let picked: Vec<u32> = if gather { (0..4).collect() } else { chans };
            picked
                .into_iter()
                .map(|ch| self.g.op(Op::CompositeExtract, tf, &[res, ch]))
                .collect()
        };
        let what = if gather {
            "an image gather"
        } else {
            "an image sample"
        };
        Ok(Some(self.image_results(c, vals, m.d16, what)?))
    }

    /// A constant address word, including a VGPR copy that the sampling lanes all wrote.
    /// A predicated move can keep an old value: only use it when its EXEC is the sample's,
    /// or the structurer proved its write active on every path through the definition.
    fn image_constant(&self, s: Src, sample: &Inst, depth: u32) -> Option<u32> {
        if let Src::Const(k) = s {
            return Some(k);
        }
        let Src::Val(v) = s else { return None };
        if depth >= 24 {
            return None;
        }
        let ValDef::Inst { block, index } = self.f.vals[v.0 as usize].def else {
            return None;
        };
        let i = &self.f.blocks[block].insts[index];
        if i.instr.name() != "v_mov_b32" || i.instr.dpp.is_some() || i.instr.sdwa.is_some() {
            return None;
        }
        let exec = |i: &Inst| {
            i.imps
                .iter()
                .filter(|(r, _)| matches!(r, Reg::ExecLo | Reg::ExecHi))
                .copied()
                .collect::<Vec<_>>()
        };
        if self.s.guards[block][index] != Guard::Proved && exec(i) != exec(sample) {
            return None;
        }
        self.image_constant(*i.srcs.first()?.first()?, sample, depth + 1)
    }

    // -----------------------------------------------------------------------------------
    // Image loads and stores (chunk 10c)

    /// The array of storage images of this dimension (set 0, binding 1): the sampled type
    /// `f32`, no format (`StorageImageReadWithoutFormat` / `WriteWithoutFormat`).
    fn storage_array(&mut self, dim: u8) -> (u32, u32) {
        if let Some(&t) = self.res().images.get(&dim) {
            return t;
        }
        let (d, arrayed, _) = Self::image_dim(dim).expect("a dimension that was checked");
        for cap in [
            Capability::RuntimeDescriptorArray,
            Capability::StorageImageArrayNonUniformIndexing,
            Capability::ShaderNonUniform,
            Capability::StorageImageReadWithoutFormat,
            Capability::StorageImageWriteWithoutFormat,
        ] {
            self.g.m.capability(cap);
        }
        if d == 0 {
            self.g.m.capability(Capability::Image1D);
        }
        let tf = self.g.t_f32();
        // sampled 2 (storage), format Unknown
        let img = self
            .g
            .m
            .global(Op::TypeImage, None, &[tf, d, 0, arrayed, 0, 2, 0]);
        let arr = self.g.m.global(Op::TypeRuntimeArray, None, &[img]);
        let var = self.global(StorageClass::UniformConstant, arr);
        self.g
            .m
            .decorate(var, Decoration::DescriptorSet, &[SET_BINDLESS]);
        self.g.m.decorate(var, Decoration::Binding, &[BIND_STORAGE]);
        self.g.m.name(var, &format!("images_dim{dim}"));
        self.res().images.insert(dim, (var, img));
        (var, img)
    }

    /// `image_load*` / `image_store*` on a table slot: an SRV is fetched (`OpImageFetch`) and a
    /// UAV read (`OpImageRead`) or written (`OpImageWrite`), by the registry index in the slot.
    fn image_ls(&mut self, c: &Ctx<Gen>, store: bool) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        let mip = name.ends_with("_mip");
        let base = if store { "image_store" } else { "image_load" };
        if name.strip_suffix("_mip").unwrap_or(name) != base {
            return Ok(None);
        }
        let m = i.img;
        // d16 loads pack the channels as half pairs; a d16 store and the status dword of tfe
        // and lwe are not translated
        if (m.d16 && store) || m.tfe || m.lwe {
            return refuse(&format!("{name} with d16, tfe or lwe"));
        }
        let dim = match m.dim {
            0 | 1 | 2 | 5 => m.dim,
            d => return refuse(&format!("{name} on dimension {d}")),
        };
        let (_, _, ncoord) = Self::image_dim(dim).expect("a dimension that was checked");
        if store && m.dmask != 0xf {
            return refuse(&format!("{name} with dmask {:#x}", m.dmask));
        }
        let ns = c.srcs.len();
        let need = if store { 3 } else { 2 };
        if ns != need || c.srcs[ns - 1].len() < 8 {
            return bad("an image load or store whose operands do not match its form");
        }
        let addr = &c.srcs[ns - 2];
        let ncomp = ncoord as usize + usize::from(mip);
        let words = if m.a16 { ncomp.div_ceil(2) } else { ncomp };
        if addr.len() != words {
            return refuse(&format!("{name} with an address of {} dwords", addr.len()));
        }
        // the slot's kind: the used-resource row at the offset the descriptor was loaded from
        let rsrc = &c.inst.srcs[ns - 1];
        let first = match rsrc.first() {
            Some(Src::Val(v)) => Some(*v),
            _ => None,
        };
        let origin = first.and_then(|v| self.res().analysis.origin.get(&v).copied());
        let loaded = first.is_some_and(|v| self.res().analysis.loaded.contains(&v));
        if origin.is_none() && !loaded {
            return refuse("an image that is not loaded from a table slot at a constant offset");
        }
        // A descriptor loaded at a run-time offset has no row naming that offset: the table's
        // own rows still give its kind when they all name the same one.
        let table_kind = first
            .and_then(|v| self.res().analysis.table_of_load.get(&v).copied())
            .and_then(|sgpr| self.io().descriptor_kind_only(sgpr));
        // Only compute and mesh programs carry used-resource rows. A load in a vertex or pixel
        // program is taken as a read of an SRV (a typed texture fetch) [unverified: a UAV
        // load in a graphics stage would be read through the wrong binding].
        // An image store's resource is a UAV by the instruction's own semantics (the hardware
        // writes through it; an SRV would fault on the console), so a missing row does not
        // stop it when the descriptor came from a table the program uses.
        let store_kind = (store && loaded).then_some(3u8);
        let kind = match origin {
            Some((sgpr, offset)) => self
                .io()
                .descriptor_kind(sgpr, offset)
                .or(table_kind)
                .or(store_kind)
                .or_else(|| {
                    let graphics = matches!(self.io(), StageIo::Vertex(_) | StageIo::Pixel(_));
                    (!store && graphics).then_some(0)
                }),
            // a slot the program indexes at run time: a read is an SRV's when no row of the
            // program is a UAV (the rows do not say which slot is which)
            None => {
                let graphics = matches!(self.io(), StageIo::Vertex(_) | StageIo::Pixel(_));
                // a graphics stage has no rows to say the slot is an SRV: with an image write in
                // the program it may be the UAV that is written, which a fetch would misread
                if !store && graphics && self.res().analysis.image_writes {
                    return refuse(
                        "an image load through a descriptor without an origin in a vertex or \
                         pixel program that writes images",
                    );
                }
                table_kind
                    .or(store_kind)
                    .or_else(|| (!store && !self.io().has_uav_rows()).then_some(0))
            }
        };
        let Some(kind) = kind else {
            let slot = match origin {
                Some((sgpr, offset)) => format!("table s{sgpr}+{offset:#x}"),
                None => "a dynamic or merged table slot".into(),
            };
            return refuse(&format!("an image whose table slot no used-resource row names: {name} at +{:#x}, {slot}; SRV/UAV kind is unproved", c.inst.instr.at));
        };
        if (store && kind != 3) || !matches!(kind, 0 | 3) {
            return refuse(&format!("{name} on a resource of kind {kind}"));
        }
        if kind == 3 && mip {
            return refuse(&format!("{name} on a UAV"));
        }
        // the coordinates (and the mip level)
        let tu = self.g.t_u32();
        let mut comps = Vec::new();
        for k in 0..ncomp {
            let w = self.bits_of(addr[if m.a16 { k / 2 } else { k }]);
            comps.push(if m.a16 {
                let sh = self.g.k(16 * (k as u32 % 2));
                let x = self.g.op(Op::ShiftRightLogical, tu, &[w, sh]);
                let mask = self.g.k(0xffff);
                self.g.op(Op::BitwiseAnd, tu, &[x, mask])
            } else {
                w
            });
        }
        let coord = if ncoord == 1 {
            comps[0]
        } else {
            let tv = self.g.m.global(Op::TypeVector, None, &[tu, ncoord]);
            self.g
                .op(Op::CompositeConstruct, tv, &comps[..ncoord as usize])
        };
        let index = self.bits_of(c.srcs[ns - 1][0]);
        self.non_uniform(index);
        let tf = self.g.t_f32();
        let v4 = self.vec4(Class::Float);
        if store {
            let (var, img) = self.storage_array(dim);
            let image = self.array_element(var, img, index);
            if c.srcs[0].len() != 4 {
                return bad("an image store whose data is not four dwords");
            }
            let mut chans = Vec::new();
            for &d in &c.srcs[0] {
                let bits = self.bits_of(d);
                chans.push(self.g.as_f32(bits));
            }
            let texel = self.g.op(Op::CompositeConstruct, v4, &chans);
            self.guarded(c.active, |t| {
                t.g.op0(Op::ImageWrite, &[image, coord, texel]);
                Ok(())
            })?;
            return Ok(Some(Vec::new()));
        }
        let res = if kind == 0 {
            let (var, img) = self.texture_array(dim);
            let image = self.array_element(var, img, index);
            let lod = if mip {
                comps[ncoord as usize]
            } else {
                self.g.k(0)
            };
            // ImageOperands Lod
            self.g.op(Op::ImageFetch, v4, &[image, coord, 2, lod])
        } else {
            let (var, img) = self.storage_array(dim);
            let image = self.array_element(var, img, index);
            self.g.op(Op::ImageRead, v4, &[image, coord])
        };
        let mut vals = Vec::new();
        for ch in (0..4).filter(|ch| m.dmask >> ch & 1 != 0) {
            vals.push(self.g.op(Op::CompositeExtract, tf, &[res, ch]));
        }
        Ok(Some(self.image_results(c, vals, m.d16, "an image load")?))
    }

    fn image_load(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        self.image_ls(c, false)
    }

    fn image_store(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        self.image_ls(c, true)
    }

    /// The storage-image array of this dimension seen as `R32ui` images (set 0, binding 1,
    /// aliasing `storage_array`'s): atomics need a 32-bit integer format and sampled type.
    fn atomic_array(&mut self, dim: u8) -> (u32, u32) {
        if let Some(&t) = self.res().atomic_images.get(&dim) {
            return t;
        }
        let (d, arrayed, _) = Self::image_dim(dim).expect("a dimension that was checked");
        for cap in [
            Capability::RuntimeDescriptorArray,
            Capability::StorageImageArrayNonUniformIndexing,
            Capability::ShaderNonUniform,
        ] {
            self.g.m.capability(cap);
        }
        if d == 0 {
            self.g.m.capability(Capability::Image1D);
        }
        let tu = self.g.t_u32();
        // sampled 2 (storage), format R32ui (33)
        let img = self
            .g
            .m
            .global(Op::TypeImage, None, &[tu, d, 0, arrayed, 0, 2, 33]);
        let arr = self.g.m.global(Op::TypeRuntimeArray, None, &[img]);
        let var = self.global(StorageClass::UniformConstant, arr);
        self.g
            .m
            .decorate(var, Decoration::DescriptorSet, &[SET_BINDLESS]);
        self.g.m.decorate(var, Decoration::Binding, &[BIND_STORAGE]);
        self.g.m.name(var, &format!("atomic_images_dim{dim}"));
        self.res().atomic_images.insert(dim, (var, img));
        (var, img)
    }

    /// The storage views of binding 3 as `R64ui` images: 64-bit atomics take a 64-bit integer
    /// sampled type and format.
    fn atomic64_array(&mut self, dim: u8) -> (u32, u32) {
        if let Some(&t) = self.res().atomic64_images.get(&dim) {
            return t;
        }
        let (d, arrayed, _) = Self::image_dim(dim).expect("a dimension that was checked");
        for cap in [
            Capability::RuntimeDescriptorArray,
            Capability::StorageImageArrayNonUniformIndexing,
            Capability::ShaderNonUniform,
            Capability::Int64Atomics,
            Capability::Int64ImageEXT,
        ] {
            self.g.m.capability(cap);
        }
        self.g.m.extension("SPV_EXT_shader_image_int64");
        if d == 0 {
            self.g.m.capability(Capability::Image1D);
        }
        let t = self.t64();
        // sampled 2 (storage), format R64ui (40)
        let img = self
            .g
            .m
            .global(Op::TypeImage, None, &[t, d, 0, arrayed, 0, 2, 40]);
        let arr = self.g.m.global(Op::TypeRuntimeArray, None, &[img]);
        let var = self.global(StorageClass::UniformConstant, arr);
        self.g
            .m
            .decorate(var, Decoration::DescriptorSet, &[SET_BINDLESS]);
        self.g
            .m
            .decorate(var, Decoration::Binding, &[BIND_ATOMIC64]);
        self.g.m.name(var, &format!("atomic64_images_dim{dim}"));
        self.res().atomic64_images.insert(dim, (var, img));
        (var, img)
    }

    /// `image_atomic_*` of the unsigned and bitwise operations on a UAV: an atomic on the
    /// texel pointer of the `R32ui` image the registry index in the slot names, its old value
    /// returned with glc. The signed, wrapping and float forms are left to the table.
    fn image_atomic(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        let op = match name.strip_prefix("image_atomic_") {
            Some("swap") => Op::AtomicExchange,
            Some("cmpswap") => Op::AtomicCompareExchange,
            Some("add") => Op::AtomicIAdd,
            Some("sub") => Op::AtomicISub,
            Some("umin") => Op::AtomicUMin,
            Some("umax") => Op::AtomicUMax,
            Some("and") => Op::AtomicAnd,
            Some("or") => Op::AtomicOr,
            Some("xor") => Op::AtomicXor,
            _ => return Ok(None),
        };
        let cmp = op == Op::AtomicCompareExchange;
        let m = i.img;
        if m.d16 || m.tfe || m.lwe {
            return refuse(&format!("{name} with d16, tfe or lwe"));
        }
        let ndata = 1 + usize::from(cmp);
        // a dmask of twice the data dwords is a 64-bit atomic (an `R64ui` view of the
        // `R32G32` image, binding 3)
        let wide = u32::from(m.dmask) == (1 << (2 * ndata)) - 1;
        if wide && !self.host.image_int64 {
            return refuse(&format!("a 64-bit {name}"));
        }
        if !wide && u32::from(m.dmask) != (1 << ndata) - 1 {
            return refuse(&format!("{name} with dmask {:#x}", m.dmask));
        }
        if wide {
            // SPV_EXT_shader_image_atomic_int64: 64-bit image atomics
            self.g.m.extension("SPV_EXT_shader_image_atomic_int64");
            self.g.m.capability(Capability::Int64ImageEXT);
        }
        let dim = match m.dim {
            0 | 1 | 2 | 5 => m.dim,
            d => return refuse(&format!("{name} on dimension {d}")),
        };
        let (_, _, ncoord) = Self::image_dim(dim).expect("a dimension that was checked");
        if c.srcs.len() != 3 || c.srcs[2].len() < 8 || c.srcs[0].len() != ndata << u32::from(wide) {
            return bad("an image atomic whose operands do not match its form");
        }
        if c.inst.dsts.len() > 1 + usize::from(wide) {
            return bad("an image atomic with more than one result");
        }
        let addr = &c.srcs[1];
        let words = if m.a16 {
            (ncoord as usize).div_ceil(2)
        } else {
            ncoord as usize
        };
        if addr.len() != words {
            return refuse(&format!("{name} with an address of {} dwords", addr.len()));
        }
        // the slot: a UAV, as only a UAV takes an atomic; a used-resource row that says
        // otherwise is refused
        let first = match c.inst.srcs[2].first() {
            Some(Src::Val(v)) => Some(*v),
            _ => None,
        };
        let origin = first.and_then(|v| self.res().analysis.origin.get(&v).copied());
        let loaded = first.is_some_and(|v| self.res().analysis.loaded.contains(&v));
        if origin.is_none() && !loaded {
            return refuse("an image that is not loaded from a table slot at a constant offset");
        }
        let kind = origin
            .and_then(|(sgpr, off)| self.io().descriptor_kind(sgpr, off))
            .or_else(|| {
                first
                    .and_then(|v| self.res().analysis.table_of_load.get(&v).copied())
                    .and_then(|sgpr| self.io().descriptor_kind_only(sgpr))
            });
        if let Some(kind) = kind {
            if kind != 3 {
                return refuse(&format!("{name} on a resource of kind {kind}"));
            }
        }
        let tu = self.g.t_u32();
        let mut comps = Vec::new();
        for k in 0..ncoord as usize {
            let w = self.bits_of(addr[if m.a16 { k / 2 } else { k }]);
            comps.push(if m.a16 {
                let sh = self.g.k(16 * (k as u32 % 2));
                let x = self.g.op(Op::ShiftRightLogical, tu, &[w, sh]);
                let mask = self.g.k(0xffff);
                self.g.op(Op::BitwiseAnd, tu, &[x, mask])
            } else {
                w
            });
        }
        let coord = if ncoord == 1 {
            comps[0]
        } else {
            let tv = self.g.m.global(Op::TypeVector, None, &[tu, ncoord]);
            self.g.op(Op::CompositeConstruct, tv, &comps)
        };
        let data: Vec<u32> = c.srcs[0].iter().map(|&d| self.bits_of(d)).collect();
        let index = self.bits_of(c.srcs[2][0]);
        self.non_uniform(index);
        let (var, img) = if wide {
            self.atomic64_array(dim)
        } else {
            self.atomic_array(dim)
        };
        let pimg = self.g.t_ptr(StorageClass::UniformConstant, img);
        let pimg = self.g.op(Op::AccessChain, pimg, &[var, index]);
        self.non_uniform(pimg);
        // the element type of the texel pointer, and the data as such values
        let te = if wide { self.t64() } else { tu };
        let data: Vec<u32> = if wide {
            let tv2 = self.g.m.global(Op::TypeVector, None, &[tu, 2]);
            data.chunks(2)
                .map(|p| {
                    let pair = self.g.op(Op::CompositeConstruct, tv2, &[p[0], p[1]]);
                    self.g.op(Op::Bitcast, te, &[pair])
                })
                .collect()
        } else {
            data
        };
        let ret = !c.inst.dsts.is_empty();
        let tmp = if ret { Some(self.tmp_var()) } else { None };
        let tmp_hi = if ret && wide {
            Some(self.tmp_hi_var())
        } else {
            None
        };
        if let Some(tmp) = tmp {
            let zero = self.g.k(0);
            self.g.store(tmp, zero);
        }
        if let Some(tmp) = tmp_hi {
            let zero = self.g.k(0);
            self.g.store(tmp, zero);
        }
        self.guarded(c.active, |t| {
            let pt = t.g.t_ptr(StorageClass::Image, te);
            let sample = t.g.k(0);
            let texel = t.g.op(Op::ImageTexelPointer, pt, &[pimg, coord, sample]);
            t.non_uniform(texel);
            // scope Device, relaxed
            let (scope, sem) = (t.g.k(1), t.g.k(0));
            let old = if cmp {
                // the data is {new value, compared value}
                t.g.op(op, te, &[texel, scope, sem, sem, data[0], data[1]])
            } else {
                t.g.op(op, te, &[texel, scope, sem, data[0]])
            };
            if wide {
                let tv2 = t.g.m.global(Op::TypeVector, None, &[tu, 2]);
                let pair = t.g.op(Op::Bitcast, tv2, &[old]);
                let lo = t.g.op(Op::CompositeExtract, tu, &[pair, 0]);
                let hi = t.g.op(Op::CompositeExtract, tu, &[pair, 1]);
                if let (Some(a), Some(b)) = (tmp, tmp_hi) {
                    t.g.store(a, lo);
                    t.g.store(b, hi);
                }
            } else if let Some(tmp) = tmp {
                t.g.store(tmp, old);
            }
            Ok(())
        })?;
        let Some(tmp) = tmp else {
            return Ok(Some(Vec::new()));
        };
        let lo = self.g.load(tu, tmp);
        let mut out = vec![self.lane_result(c, 0, lo)];
        if let (Some(hi), true) = (tmp_hi, c.inst.dsts.len() > 1) {
            let hi = self.g.load(tu, hi);
            out.push(self.lane_result(c, 1, hi));
        }
        Ok(Some(out))
    }

    // -----------------------------------------------------------------------------------
    // Workgroup memory (chunk 10c)

    /// The workgroup memory: a `u32` array of the record's LDS size.
    fn lds(&mut self) -> R<(u32, u32)> {
        let bytes = match self.io() {
            StageIo::Compute(c) => c.lds_bytes,
            StageIo::Mesh(m) => m.lds_bytes,
            _ => return refuse("workgroup memory outside a compute or mesh program"),
        };
        let n = bytes.div_ceil(4);
        if n == 0 {
            return refuse("an LDS access in a program with no LDS");
        }
        if let Some(v) = self.res().lds {
            return Ok((v, n));
        }
        let tu = self.g.t_u32();
        let len = self.g.k(n);
        let arr = self.g.m.global(Op::TypeArray, None, &[tu, len]);
        let var = self.global(StorageClass::Workgroup, arr);
        self.g.m.name(var, "lds");
        self.res().lds = Some(var);
        Ok((var, n))
    }

    /// The 32-bit LDS atomics the emitter translates: the instruction, whether its type is
    /// signed and the value it adds (for inc/dec). The float, 64-bit, `rsub`, `mskor`,
    /// `wrxchg`, `cmpst` and `wrap` forms return `None` (the table refuses them by name).
    fn ds_atomic_kind(name: &str) -> Option<(Op, bool, Option<u32>)> {
        Some(match name {
            "ds_add_u32" | "ds_add_rtn_u32" => (Op::AtomicIAdd, false, None),
            "ds_sub_u32" | "ds_sub_rtn_u32" => (Op::AtomicISub, false, None),
            "ds_inc_u32" | "ds_inc_rtn_u32" => (Op::AtomicIAdd, false, Some(1)),
            "ds_dec_u32" | "ds_dec_rtn_u32" => (Op::AtomicISub, false, Some(1)),
            "ds_min_i32" | "ds_min_rtn_i32" => (Op::AtomicSMin, true, None),
            "ds_max_i32" | "ds_max_rtn_i32" => (Op::AtomicSMax, true, None),
            "ds_min_u32" | "ds_min_rtn_u32" => (Op::AtomicUMin, false, None),
            "ds_max_u32" | "ds_max_rtn_u32" => (Op::AtomicUMax, false, None),
            "ds_and_b32" | "ds_and_rtn_b32" => (Op::AtomicAnd, false, None),
            "ds_or_b32" | "ds_or_rtn_b32" => (Op::AtomicOr, false, None),
            "ds_xor_b32" | "ds_xor_rtn_b32" => (Op::AtomicXor, false, None),
            _ => return None,
        })
    }

    /// `ds_*_u32`/`ds_*_i32`/`ds_*_b32`: a workgroup-memory atomic (scope Workgroup, semantics
    /// none). The `_rtn_` forms give the old value (the IR gives a destination); a dword past
    /// the LDS does nothing.
    fn lds_atomic(
        &mut self,
        c: &Ctx<Gen>,
        kind: (Op, bool, Option<u32>),
        name: &str,
    ) -> R<Option<Vec<Opd<Gen>>>> {
        let (op, signed, add) = kind;
        let i = &c.inst.instr;
        if i.mem.gds {
            return refuse(&format!("{name} on GDS"));
        }
        let (var, n) = self.lds()?;
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let ti = self.g.m.global(Op::TypeInt, None, &[32, 1]);
        let ty = if signed { ti } else { tu };
        let Some(&a) = c.srcs.first().and_then(|s| s.first()) else {
            return bad("a DS atomic without its address");
        };
        let addr = self.bits_of(a);
        let k = self.g.k(i.mem.offset as u32 & 0xffff);
        let byte = self.g.op(Op::IAdd, tu, &[addr, k]);
        let two = self.g.k(2);
        let word = self.g.op(Op::ShiftRightLogical, tu, &[byte, two]);
        let nn = self.g.k(n);
        let inside = self.g.op(Op::ULessThan, tb, &[word, nn]);
        let ok = self.and(inside, c.active);
        let zero = self.g.k(0);
        let safe = self.g.select(inside, word, zero);
        let data = match add {
            Some(v) => Some(v),
            None => {
                let Some(&d) = c.srcs.get(1).and_then(|s| s.first()) else {
                    return bad(&format!("{name} without its data"));
                };
                Some(self.bits_of(d))
            }
        };
        let ret = !c.inst.dsts.is_empty();
        let tmp = if ret { Some(self.tmp_var()) } else { None };
        if let Some(tmp) = tmp {
            self.g.store(tmp, zero);
        }
        self.guarded(Some(ok), |t| {
            let p = t.g.t_ptr(StorageClass::Workgroup, ty);
            let ptr = t.g.op(Op::AccessChain, p, &[var, safe]);
            // scope Workgroup, semantics none (relaxed)
            let (scope, sem) = (t.g.k(2), t.g.k(0));
            let v = data.expect("the value of an LDS atomic");
            let v = if signed {
                t.g.op(Op::Bitcast, ti, &[v])
            } else {
                v
            };
            let old = t.g.op(op, ty, &[ptr, scope, sem, v]);
            if let Some(tmp) = tmp {
                let old = if signed {
                    t.g.op(Op::Bitcast, tu, &[old])
                } else {
                    old
                };
                t.g.store(tmp, old);
            }
            Ok(())
        })?;
        let Some(tmp) = tmp else {
            return Ok(Some(Vec::new()));
        };
        let old = self.g.load(tu, tmp);
        Ok(Some(vec![self.lane_result(c, 0, old)]))
    }

    /// `ds_read_u8` / `ds_read_i8` / `ds_read_u16` / `ds_read_i16`: one or two bytes of the
    /// workgroup dword at a byte address, zero- or sign-extended; a dword past the LDS reads 0.
    fn ds_read_narrow(
        &mut self,
        c: &Ctx<Gen>,
        bytes: u32,
        signed: bool,
        name: &str,
    ) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        if i.mem.gds {
            return refuse(&format!("{name} on GDS"));
        }
        let (var, n) = self.lds()?;
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let Some(&a) = c.srcs.first().and_then(|s| s.first()) else {
            return bad("a DS read without its address");
        };
        let addr = self.bits_of(a);
        let k = self.g.k(i.mem.offset as u32 & 0xffff);
        let byte = self.g.op(Op::IAdd, tu, &[addr, k]);
        let two = self.g.k(2);
        let word = self.g.op(Op::ShiftRightLogical, tu, &[byte, two]);
        let nn = self.g.k(n);
        let inside = self.g.op(Op::ULessThan, tb, &[word, nn]);
        let ok = self.and(inside, c.active);
        let zero = self.g.k(0);
        let safe = self.g.select(inside, word, zero);
        let three = self.g.k(3);
        let shift = self.g.op(Op::BitwiseAnd, tu, &[byte, three]);
        let eight_u = self.g.k(8);
        let shift = self.g.op(Op::IMul, tu, &[shift, eight_u]);
        let ptr = self.g.t_ptr(StorageClass::Workgroup, tu);
        let at = self.g.op(Op::AccessChain, ptr, &[var, safe]);
        let tmp = self.tmp_var();
        self.g.store(tmp, zero);
        self.guarded(Some(ok), |t| {
            let v = t.g.load(tu, at);
            t.g.store(tmp, v);
            Ok(())
        })?;
        let raw = self.g.load(tu, tmp);
        let bits = self.g.k(8 * bytes);
        let ones = {
            let one = self.g.k(1);
            let x = self.g.op(Op::ShiftLeftLogical, tu, &[one, bits]);
            self.g.op(Op::ISub, tu, &[x, one])
        };
        let shifted = self.g.op(Op::ShiftRightLogical, tu, &[raw, shift]);
        let v = self.g.op(Op::BitwiseAnd, tu, &[shifted, ones]);
        let v = if signed {
            self.g.op(Op::BitFieldSExtract, tu, &[v, zero, bits])
        } else {
            v
        };
        Ok(Some(vec![self.lane_result(c, 0, v)]))
    }

    /// `ds_write_b8` / `ds_write_b16`: one or two bytes written into the workgroup dword at a
    /// byte address, the other bytes of the dword kept (read-modify-write); a dword past the
    /// LDS does nothing.
    fn ds_write_narrow(
        &mut self,
        c: &Ctx<Gen>,
        bytes: u32,
        name: &str,
    ) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        if i.mem.gds {
            return refuse(&format!("{name} on GDS"));
        }
        let (var, n) = self.lds()?;
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let Some(&a) = c.srcs.first().and_then(|s| s.first()) else {
            return bad("a DS store without its address");
        };
        let Some(&d) = c.srcs.get(1).and_then(|s| s.first()) else {
            return bad(&format!("{name} without its data"));
        };
        let addr = self.bits_of(a);
        let data = self.bits_of(d);
        let k = self.g.k(i.mem.offset as u32 & 0xffff);
        let byte = self.g.op(Op::IAdd, tu, &[addr, k]);
        let two = self.g.k(2);
        let word = self.g.op(Op::ShiftRightLogical, tu, &[byte, two]);
        let nn = self.g.k(n);
        let inside = self.g.op(Op::ULessThan, tb, &[word, nn]);
        let ok = self.and(inside, c.active);
        let zero = self.g.k(0);
        let safe = self.g.select(inside, word, zero);
        let three = self.g.k(3);
        let shift = self.g.op(Op::BitwiseAnd, tu, &[byte, three]);
        let eight = self.g.k(8);
        let shift = self.g.op(Op::IMul, tu, &[shift, eight]);
        let field_mask = self.g.k((1u32 << (8 * bytes)) - 1);
        let mask = self.g.op(Op::ShiftLeftLogical, tu, &[field_mask, shift]);
        let field = self.g.op(Op::BitwiseAnd, tu, &[data, field_mask]);
        let field = self.g.op(Op::ShiftLeftLogical, tu, &[field, shift]);
        self.guarded(Some(ok), |t| {
            let ptr = t.g.t_ptr(StorageClass::Workgroup, tu);
            let at = t.g.op(Op::AccessChain, ptr, &[var, safe]);
            let old = t.g.load(tu, at);
            let not_mask = t.g.op(Op::Not, tu, &[mask]);
            let cleared = t.g.op(Op::BitwiseAnd, tu, &[old, not_mask]);
            let new = t.g.op(Op::BitwiseOr, tu, &[cleared, field]);
            t.g.store(at, new);
            Ok(())
        })?;
        Ok(Some(Vec::new()))
    }

    /// `ds_read*` / `ds_write*` (b32 to b128, the `2` and `2st64` pairs): byte address plus
    /// offset, divided by 4; a dword past the LDS reads 0 and its write is dropped.
    fn ds(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        let Some(rest) = name.strip_prefix("ds_") else {
            return Ok(None);
        };
        if let Some(kind) = Self::ds_atomic_kind(name) {
            return self.lds_atomic(c, kind, name);
        }
        let (read, rest) = match (rest.strip_prefix("read"), rest.strip_prefix("write")) {
            (Some(r), _) => (true, r),
            (_, Some(r)) => (false, r),
            _ => return Ok(None),
        };
        // the narrow stores write bytes inside a dword, read-modify-written; the narrow reads
        // take one or two bytes out of the dword that holds them
        match rest {
            "b8" | "_b8" => return self.ds_write_narrow(c, 1, name),
            "b16" | "_b16" => return self.ds_write_narrow(c, 2, name),
            "_u8" | "_u16" => {
                let bytes = if rest == "_u8" { 1 } else { 2 };
                return self.ds_read_narrow(c, bytes, false, name);
            }
            "_i8" | "_i16" => {
                let bytes = if rest == "_i8" { 1 } else { 2 };
                return self.ds_read_narrow(c, bytes, true, name);
            }
            _ => {}
        }
        // (elements, scale of the paired offsets in bytes, dwords per element)
        let (elems, scale, w) = match rest {
            "_b32" => (1, 0, 1),
            "_b64" => (1, 0, 2),
            "_b96" => (1, 0, 3),
            "_b128" => (1, 0, 4),
            "2_b32" => (2, 4, 1),
            "2_b64" => (2, 8, 2),
            "2st64_b32" => (2, 256, 1),
            "2st64_b64" => (2, 512, 2),
            _ => return Ok(None),
        };
        if i.mem.gds {
            return refuse(&format!("{name} on GDS"));
        }
        let (var, n) = self.lds()?;
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let Some(&addr) = c.srcs.first().and_then(|s| s.first()) else {
            return bad("a DS access without its address");
        };
        let addr = self.bits_of(addr);
        let offs: Vec<u32> = if elems == 1 {
            vec![i.mem.offset as u32 & 0xffff]
        } else {
            vec![
                (i.mem.offset as u32 & 0xff) * scale,
                u32::from(i.mem.offset1) * scale,
            ]
        };
        let p = self.g.t_ptr(StorageClass::Workgroup, tu);
        let two = self.g.k(2);
        let nn = self.g.k(n);
        let mut out = Vec::new();
        for (e, off) in offs.into_iter().enumerate() {
            let k = self.g.k(off);
            let byte = self.g.op(Op::IAdd, tu, &[addr, k]);
            let word = self.g.op(Op::ShiftRightLogical, tu, &[byte, two]);
            for j in 0..w {
                let kj = self.g.k(j as u32);
                let idx = self.g.op(Op::IAdd, tu, &[word, kj]);
                let inside = self.g.op(Op::ULessThan, tb, &[idx, nn]);
                if read {
                    let zero = self.g.k(0);
                    let safe = self.g.select(inside, idx, zero);
                    let ptr = self.g.op(Op::AccessChain, p, &[var, safe]);
                    let v = self.g.load(tu, ptr);
                    let v = self.g.select(inside, v, zero);
                    out.push(self.lane_result(c, e * w + j, v));
                } else {
                    let Some(&d) = c.srcs.get(1 + e).and_then(|s| s.get(j)) else {
                        return bad("a DS write with too few data dwords");
                    };
                    let d = self.bits_of(d);
                    let ok = self.and(inside, c.active);
                    self.guarded(Some(ok), |t| {
                        let ptr = t.g.op(Op::AccessChain, p, &[var, idx]);
                        t.g.store(ptr, d);
                        Ok(())
                    })?;
                }
            }
        }
        if read && out.len() != c.inst.dsts.len() {
            return bad("a DS read whose results do not match its width");
        }
        Ok(Some(out))
    }

    /// Whether the program has workgroup memory accesses or memory writes, which a barrier
    /// may order between threads.
    fn shares_memory(&self) -> bool {
        self.f.blocks.iter().flat_map(|b| &b.insts).any(|i| {
            let n = i.instr.name();
            i.instr.enc == Enc::Ds || ["_store", "_atomic"].iter().any(|p| n.contains(p))
        })
    }

    /// `s_barrier`: every invocation of the group meets here, so the group's memory is
    /// consistent. Refused outside a compute or mesh program and under a per-lane branch.
    pub(super) fn barrier(&mut self) -> R<()> {
        if !matches!(self.io(), StageIo::Compute(_) | StageIo::Mesh(_)) {
            return refuse("s_barrier outside a compute or mesh program");
        }
        // A mesh program that shares no memory between its threads has barriers only to
        // order its allocation and exports, which the entry point does itself.
        if matches!(self.io(), StageIo::Mesh(_)) && !self.shares_memory() {
            return Ok(());
        }
        if self.lane_ifs > 0 {
            if std::env::var_os("NATIV64_REFUSAL_DEBUG").is_some() {
                eprintln!(
                    "refusal: s_barrier under {} lane branches (stage {:?})",
                    self.lane_ifs,
                    matches!(self.io(), StageIo::Compute(_))
                );
            }
            return refuse("s_barrier under a per-lane branch");
        }
        // Execution Workgroup, Memory Workgroup, AcquireRelease | WorkgroupMemory
        let (wg, sem) = (self.g.k(2), self.g.k(0x108));
        self.g.op0(Op::ControlBarrier, &[wg, wg, sem]);
        Ok(())
    }
}
